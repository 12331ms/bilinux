//! Shared HTTP client: cookie jar, envelope parsing, WBI, risk-control retries.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use rand::Rng;
use reqwest::Method;
use reqwest::header::{CONTENT_TYPE, REFERER};
use reqwest_cookie_store::CookieStoreMutex;
use serde::de::DeserializeOwned;
use url::Url;

use crate::error::{Error, Result};
use crate::session::{Secret, Session};
use crate::wbi;

/// Desktop Chrome on Linux. Must not contain substrings like `python` or `curl`
/// that Bilibili's WAF treats as bots (HTTP 412 HTML).
pub const DESKTOP_USER_AGENT: &str = "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

const WBI_MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);
const GET_RETRY_MAX: u32 = 2;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);
const MAX_JSON_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_BINARY_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_TEXT_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_REDIRECTS: usize = 10;
// Evict idle pooled connections before common 30–60 s proxy/NAT/CDN silent TCP
// drops; zero background packets are sent while idle.
const POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(20);
const HTTP2_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(10);
const HTTP2_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(10);
const TCP_KEEPALIVE: Duration = Duration::from_secs(30);
const LOGIN_COOKIES: &[&str] = &[
    "SESSDATA",
    "bili_jct",
    "DedeUserID",
    "DedeUserID__ckMd5",
    "sid",
];

/// Tunables for [`Client`]. Host overrides exist so unit tests can point at a mock.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub user_agent: String,
    pub qr_ttl: Duration,
    /// How long [`Error::Blocked`] is sticky after an HTTP 412.
    pub block_cooldown: Duration,
    /// Per-request timeout for multipart uploads (longer than the default
    /// 30 s request timeout for slow links and large images).
    pub upload_timeout: Duration,
    pub api_base: String,
    pub passport_base: String,
    pub www_base: String,
    pub live_api_base: String,
    /// Search suggestion origin (`s.search.bilibili.com`).
    pub search_base: String,
    /// Message center origin (`message.bilibili.com`, e.g. `/x/sys-msg/*`).
    pub message_base: String,
    /// VC API origin (`api.vc.bilibili.com`, e.g. IM / whisper endpoints).
    pub vc_api_base: String,
    /// Playback heatmap metadata origin (BVC loader protocol).
    pub pbp_base: String,
    /// Persist a refreshed session to Secret Service *before* `confirm/refresh`.
    /// Tests set this false so wiremock flows do not need a keyring.
    pub persist_session: bool,
    /// When set, `b23.tv` / `bili2233.cn` requests are rewritten to this origin
    /// (wiremock). Production leaves it `None`.
    pub short_link_base: Option<String>,
}

impl Default for ClientConfig {
    fn default() -> Self {
        Self {
            user_agent: DESKTOP_USER_AGENT.to_owned(),
            qr_ttl: Duration::from_secs(180),
            block_cooldown: Duration::from_secs(30),
            upload_timeout: UPLOAD_TIMEOUT,
            api_base: "https://api.bilibili.com".into(),
            passport_base: "https://passport.bilibili.com".into(),
            www_base: "https://www.bilibili.com".into(),
            live_api_base: "https://api.live.bilibili.com".into(),
            search_base: "https://s.search.bilibili.com".into(),
            message_base: "https://message.bilibili.com".into(),
            vc_api_base: "https://api.vc.bilibili.com".into(),
            pbp_base: "https://bvc.bilivideo.com".into(),
            persist_session: true,
            short_link_base: None,
        }
    }
}

// A task can be queued before a switch but first polled after it. Capture
// its generation at submission, and compare only against the client it uses.
static LAST_SWITCH: AtomicU64 = AtomicU64::new(0);
tokio::task_local! {
    static SUBMITTED: u64;
}

#[derive(Clone)]
struct WbiCache {
    mixin_key: String,
    fetched_at: Instant,
}

#[derive(Clone)]
struct State {
    http: reqwest::Client,
    jar: Arc<CookieStoreMutex>,
    generation: u64,
    wbi: Option<WbiCache>,
    blocked_until: Option<Instant>,
    refresh_token: Option<Secret>,
    whisper_dev_id: Option<(u64, String)>,
}

impl State {
    fn ensure_current(&self) -> Result<()> {
        if SUBMITTED
            .try_with(|g| *g < self.generation)
            .unwrap_or(false)
        {
            return Err(Error::NotLoggedIn);
        }
        Ok(())
    }

    fn lock_jar(&self) -> std::sync::MutexGuard<'_, cookie_store::CookieStore> {
        self.jar.lock().unwrap_or_else(|p| p.into_inner())
    }
}

struct Inner {
    cfg: ClientConfig,
    state: RwLock<State>,
}

/// Cheap-to-clone Bilibili HTTP client (internal `Arc`).
#[derive(Clone)]
pub struct Client {
    inner: Arc<Inner>,
}

impl Client {
    pub fn new(cfg: ClientConfig) -> Result<Self> {
        let jar = Arc::new(CookieStoreMutex::default());
        let http = reqwest::Client::builder()
            .user_agent(&cfg.user_agent)
            .cookie_provider(Arc::clone(&jar))
            .gzip(true)
            .redirect(redirect_policy())
            // Without timeouts a stalled connection would hang boot or the QR
            // poll loop forever; a timeout also feeds the GET retry path.
            .connect_timeout(CONNECT_TIMEOUT)
            .timeout(REQUEST_TIMEOUT)
            .pool_idle_timeout(POOL_IDLE_TIMEOUT)
            .tcp_keepalive(TCP_KEEPALIVE)
            // Keep default `http2_keep_alive_while_idle(false)` so H2 PING only
            // runs during active in-flight streams (zero idle wakeups).
            .http2_keep_alive_interval(Some(HTTP2_KEEP_ALIVE_INTERVAL))
            .http2_keep_alive_timeout(HTTP2_KEEP_ALIVE_TIMEOUT)
            .build()
            .map_err(|e| Error::network("client_build", e))?;
        Ok(Self {
            inner: Arc::new(Inner {
                cfg,
                state: RwLock::new(State {
                    http,
                    jar,
                    generation: 0,
                    wbi: None,
                    blocked_until: None,
                    refresh_token: None,
                    whisper_dev_id: None,
                }),
            }),
        })
    }

    /// Bind a background operation (including retries and child operations)
    /// to the identity in effect when it was submitted to the runtime.
    pub fn scope_identity<F: Future>(future: F) -> impl Future<Output = F::Output> {
        let submitted = SUBMITTED
            .try_with(|g| *g)
            .unwrap_or_else(|_| LAST_SWITCH.load(Ordering::Acquire));
        SUBMITTED.scope(submitted, future)
    }

    /// Publish a validated, isolated login to all clones of the shell client.
    /// Requests already built retain the previous transport and cookie jar.
    /// The caller must retire the temporary client after handing it over.
    pub fn adopt_session(&self, prepared: &Client) {
        let same_user = self
            .self_uid()
            .is_some_and(|uid| prepared.self_uid() == Some(uid));
        let mut next = prepared.read_state().clone();
        let mut current = self.write_state();
        if same_user {
            next.generation = current.generation;
            next.whisper_dev_id = current.whisper_dev_id.take();
        } else {
            next.generation = LAST_SWITCH.fetch_add(1, Ordering::AcqRel) + 1;
        }
        next.blocked_until = next.blocked_until.max(current.blocked_until);
        *current = next;
    }

    fn http(&self) -> Result<reqwest::Client> {
        let state = self.read_state();
        state.ensure_current()?;
        Ok(state.http.clone())
    }

    pub fn config(&self) -> &ClientConfig {
        &self.inner.cfg
    }

    /// Opaque session epoch for rejecting results after account changes.
    pub fn identity_generation(&self) -> u64 {
        self.read_state().generation
    }

    /// Fingerprint cookies + ticket + WBI keys.
    ///
    /// Buvid and ticket failures degrade; only a total failure to obtain WBI keys
    /// returns `Err`.
    pub async fn init(&self) -> Result<()> {
        // Opening Mine reuses the shell client. Keep its existing device
        // identity and avoid a redundant SPI round trip before nav.
        let has_device = self
            .read_state()
            .lock_jar()
            .iter_unexpired()
            .any(|cookie| cookie.name() == "buvid3" && !cookie.value().is_empty());
        if !has_device {
            self.init_buvid().await;
        }
        if self.ticket_needs_refresh() {
            match self.refresh_ticket().await {
                Ok(()) => {}
                Err(e) => {
                    tracing::warn!(
                        target: "bili_api",
                        error = %e,
                        "bili_ticket failed, falling back to nav for WBI keys"
                    );
                }
            }
        }
        if self.cached_wbi().is_none() {
            self.refresh_wbi_from_nav().await?;
        }
        Ok(())
    }

    pub async fn logout(&self) -> Result<()> {
        if let Some(jct) = self.cookie_value("bili_jct") {
            let url = format!("{}/login/exit/v2", self.inner.cfg.passport_base);
            let form = [("biliCSRF", jct)];
            match self
                .post_form_envelope::<serde_json::Value>("logout", &url, &form)
                .await
            {
                Ok(_) | Err(Error::NotLoggedIn) => {}
                Err(e) => {
                    tracing::warn!(target: "bili_api", error = %e, "server logout failed");
                }
            }
        }
        self.clear_session();
        Ok(())
    }

    pub fn load_session(&self, s: &Session) {
        self.insert_cookie("SESSDATA", s.sessdata().expose());
        self.insert_cookie("bili_jct", s.bili_jct().expose());
        self.insert_cookie("DedeUserID", s.dede_user_id());
        self.insert_cookie("DedeUserID__ckMd5", s.dede_user_id_ckmd5());
        if let Some(sid) = s.sid() {
            self.insert_cookie("sid", sid);
        }
        let new_uid = s
            .dede_user_id()
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&uid| uid > 0);
        let mut st = self.write_state();
        if st.ensure_current().is_err() {
            return;
        }
        st.refresh_token = Some(s.refresh_token().clone());
        if st
            .whisper_dev_id
            .as_ref()
            .is_some_and(|(uid, _)| Some(*uid) != new_uid)
        {
            st.whisper_dev_id = None;
        }
    }

    pub fn take_session(&self) -> Option<Session> {
        let sessdata = self.cookie_value("SESSDATA")?;
        let bili_jct = self.cookie_value("bili_jct")?;
        let dede_user_id = self.cookie_value("DedeUserID")?;
        let dede_user_id_ckmd5 = self.cookie_value("DedeUserID__ckMd5")?;
        let sid = self.cookie_value("sid");
        let refresh_token = self.clone_refresh_token()?;
        Some(Session::new(
            Secret::new(sessdata),
            Secret::new(bili_jct),
            dede_user_id,
            dede_user_id_ckmd5,
            sid,
            refresh_token,
        ))
    }

    pub fn clear_session(&self) {
        // Keep device cookies but detach the anonymous browser from any
        // outstanding Set-Cookie response for the outgoing account.
        let logged_in = self.read_state().refresh_token.is_some();
        let fresh = logged_in.then(|| Self::new(self.config().clone()));
        let mut st = self.write_state();
        if st.ensure_current().is_err() {
            return;
        }
        if st.refresh_token.is_some() {
            st.generation = LAST_SWITCH.fetch_add(1, Ordering::AcqRel) + 1;
        }
        if let Some(Ok(fresh)) = fresh {
            let clean = fresh.read_state();
            *clean.lock_jar() = st.lock_jar().clone();
            st.http = clean.http.clone();
            st.jar = clean.jar.clone();
        }
        {
            let mut jar = st.lock_jar();
            let mut remove = Vec::new();
            for c in jar.iter_any() {
                if LOGIN_COOKIES.iter().any(|n| *n == c.name()) {
                    remove.push((
                        c.domain
                            .as_cow()
                            .as_deref()
                            .or_else(|| c.domain())
                            .unwrap_or("")
                            .to_owned(),
                        c.path().unwrap_or("/").to_owned(),
                        c.name().to_owned(),
                    ));
                }
            }
            for (domain, path, name) in remove {
                // Missing cookies are already gone.
                let _ = jar.remove(&domain, &path, &name);
            }
        }
        st.refresh_token = None;
        st.whisper_dev_id = None;
    }

    pub fn has_cookie(&self, name: &str) -> bool {
        self.cookie_value(name).is_some()
    }

    /// Logged-in user's numeric mid from the `DedeUserID` cookie, if present
    /// and positive. Does not hit the network or log the value.
    pub fn self_uid(&self) -> Option<u64> {
        self.cookie_value("DedeUserID")?
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|&uid| uid > 0)
    }

    pub async fn get_signed<T: DeserializeOwned>(
        &self,
        url: &str,
        params: &[(&str, String)],
    ) -> Result<T> {
        self.get_signed_with(url, params, None).await
    }

    /// [`Self::get_signed`] with a Referer override, for endpoints whose web
    /// origin is not www.bilibili.com (space endpoints are visited from
    /// `https://space.bilibili.com/{mid}`).
    pub(crate) async fn get_signed_with<T: DeserializeOwned>(
        &self,
        url: &str,
        params: &[(&str, String)],
        referer: Option<&str>,
    ) -> Result<T> {
        self.get_signed_with_origin(url, params, referer, None)
            .await
    }

    /// [`Self::get_signed`] with both Referer and Origin overrides (e.g.
    /// `feed/space`).
    pub(crate) async fn get_signed_with_origin<T: DeserializeOwned>(
        &self,
        url: &str,
        params: &[(&str, String)],
        referer: Option<&str>,
        origin: Option<&str>,
    ) -> Result<T> {
        self.get_signed_payload("get_signed", url, params, referer, origin, Payload::Data)
            .await
    }

    /// PGC endpoints explicitly use `result`, never a fallback from `data`.
    pub(crate) async fn get_signed_result<T: DeserializeOwned>(
        &self,
        op: &'static str,
        url: &str,
        params: &[(&str, String)],
    ) -> Result<T> {
        self.get_signed_payload(op, url, params, None, None, Payload::Result)
            .await
            .map_err(result_error)
    }

    async fn get_signed_payload<T: DeserializeOwned>(
        &self,
        op: &'static str,
        url: &str,
        params: &[(&str, String)],
        referer: Option<&str>,
        origin: Option<&str>,
        payload: Payload,
    ) -> Result<T> {
        match self
            .signed_once(op, url, params, referer, origin, payload)
            .await
        {
            Err(Error::Api { code: -352, .. }) => {
                tracing::debug!(
                    target: "bili_api",
                    op,
                    code = -352,
                    "refreshing WBI and retrying once"
                );
                self.clear_wbi();
                self.refresh_wbi_from_nav().await?;
                self.signed_once(op, url, params, referer, origin, payload)
                    .await
            }
            other => other,
        }
    }

    /// Signed GET that returns a raw body (protobuf). HTTP 304 or an empty 2xx
    /// body is `Ok(None)`. JSON envelopes are mapped like [`Self::get_signed`].
    pub(crate) async fn get_signed_bytes(
        &self,
        op: &'static str,
        url: &str,
        params: &[(&str, String)],
    ) -> Result<Option<Bytes>> {
        match self.signed_bytes_once(op, url, params).await {
            Err(Error::Api { code: -352, .. }) => {
                tracing::debug!(
                    target: "bili_api",
                    op,
                    code = -352,
                    "refreshing WBI and retrying once"
                );
                self.clear_wbi();
                self.refresh_wbi_from_nav().await?;
                self.signed_bytes_once(op, url, params).await
            }
            other => other,
        }
    }

    pub async fn get_json<T: DeserializeOwned>(
        &self,
        url: &str,
        params: &[(&str, String)],
    ) -> Result<T> {
        self.get_json_with(url, params, None).await
    }

    /// Plain unsigned GET with an optional per-request `Referer` override
    /// (space collection endpoints check a `space.bilibili.com` Referer
    /// without changing global [`Self::referer_for`]).
    pub(crate) async fn get_json_with<T: DeserializeOwned>(
        &self,
        url: &str,
        params: &[(&str, String)],
        referer: Option<&str>,
    ) -> Result<T> {
        self.get_json_payload("get_json", url, params, referer, Payload::Data)
            .await
    }

    /// Unsigned GET write endpoint (e.g. `/x/sys-msg/update_cursor`): checks
    /// `v_voucher`, maps `-101` → `NotLoggedIn`, `-111` → `CsrfInvalid`,
    /// `-799` → `RateLimited`, allows an absent / null `data` field, and is
    /// never retried.
    pub(crate) async fn get_write_with(
        &self,
        op: &'static str,
        url: &str,
        params: &[(&str, String)],
        referer: Option<&str>,
    ) -> Result<serde_json::Value> {
        self.check_blocked(op)?;
        let pairs: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let full = join_url_query(url, &pairs);
        let referer = match referer {
            Some(r) => r.to_owned(),
            None => self.referer_for(&full).to_owned(),
        };
        let builder = self
            .http()?
            .request(Method::GET, &full)
            .header(REFERER, &referer);
        self.send_write(op, builder).await
    }

    pub(crate) async fn get_json_result<T: DeserializeOwned>(
        &self,
        op: &'static str,
        url: &str,
        params: &[(&str, String)],
    ) -> Result<T> {
        self.get_json_result_with(op, url, params, None).await
    }

    /// Plain unsigned GET expecting `result` payload with an optional per-request
    /// `Referer` override.
    pub(crate) async fn get_json_result_with<T: DeserializeOwned>(
        &self,
        op: &'static str,
        url: &str,
        params: &[(&str, String)],
        referer: Option<&str>,
    ) -> Result<T> {
        self.get_json_payload(op, url, params, referer, Payload::Result)
            .await
            .map_err(result_error)
    }

    async fn get_json_payload<T: DeserializeOwned>(
        &self,
        op: &'static str,
        url: &str,
        params: &[(&str, String)],
        referer: Option<&str>,
        payload: Payload,
    ) -> Result<T> {
        let pairs: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let full = join_url_query(url, &pairs);
        let resp = self
            .send_raw_with(op, Method::GET, full, None, referer, None)
            .await?;
        let value = self.json_value_payload(op, resp, payload).await?;
        envelope_payload(op, value, payload)
    }

    async fn signed_once<T: DeserializeOwned>(
        &self,
        op: &'static str,
        url: &str,
        params: &[(&str, String)],
        referer: Option<&str>,
        origin: Option<&str>,
        payload: Payload,
    ) -> Result<T> {
        let full = self.signed_url(url, params).await?;
        let resp = self
            .send_raw_with(op, Method::GET, full, None, referer, origin)
            .await?;
        let value = self.json_value_payload(op, resp, payload).await?;
        envelope_payload(op, value, payload)
    }

    async fn signed_bytes_once(
        &self,
        op: &'static str,
        url: &str,
        params: &[(&str, String)],
    ) -> Result<Option<Bytes>> {
        let full = self.signed_url(url, params).await?;
        let resp = self.send_raw(op, Method::GET, full, None).await?;
        self.response_bytes(op, resp).await
    }

    pub(crate) async fn signed_url(&self, url: &str, params: &[(&str, String)]) -> Result<String> {
        let mixin = self.ensure_wbi().await?;
        let pairs: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        let (query, w_rid) = wbi::sign(&pairs, &mixin, unix_secs());
        Ok(format!("{url}?{query}&w_rid={w_rid}"))
    }

    pub(crate) async fn response_bytes(
        &self,
        op: &'static str,
        resp: reqwest::Response,
    ) -> Result<Option<Bytes>> {
        let status = resp.status();
        if status.as_u16() == 304 {
            return Ok(None);
        }
        if status.as_u16() == 412 {
            self.mark_blocked();
            return Err(Error::Blocked { op });
        }
        if !status.is_success() {
            return Err(Error::Http {
                op,
                status: status.as_u16(),
            });
        }
        let json = content_type_is_json(&resp);
        let body = read_body_limited(op, resp, MAX_BINARY_BODY_BYTES).await?;
        if body.is_empty() {
            return Ok(None);
        }
        if json {
            return Err(json_bytes_error(op, &body));
        }
        Ok(Some(body))
    }

    pub(crate) async fn send_raw(
        &self,
        op: &'static str,
        method: Method,
        url: String,
        form: Option<&[(&str, String)]>,
    ) -> Result<reqwest::Response> {
        self.send_raw_with(op, method, url, form, None, None).await
    }

    /// [`Self::send_raw`] with per-request Referer and Origin overrides.
    pub(crate) async fn send_raw_with(
        &self,
        op: &'static str,
        method: Method,
        url: String,
        form: Option<&[(&str, String)]>,
        referer: Option<&str>,
        origin: Option<&str>,
    ) -> Result<reqwest::Response> {
        self.check_blocked(op)?;
        let referer = match referer {
            Some(r) => r.to_owned(),
            None => self.referer_for(&url).to_owned(),
        };
        let is_get = method == Method::GET;
        let mut retries = 0u32;
        loop {
            let mut builder = self
                .http()?
                .request(method.clone(), &url)
                .header(REFERER, &referer);
            if let Some(origin) = origin {
                builder = builder.header("Origin", origin);
            }
            if let Some(form) = form {
                builder = builder.form(form);
            }
            match builder.send().await {
                Ok(resp) => {
                    let status = resp.status();
                    if status.as_u16() == 412 {
                        self.mark_blocked();
                        return Err(Error::Blocked { op });
                    }
                    tracing::debug!(
                        target: "bili_api",
                        op,
                        status = status.as_u16(),
                        "response"
                    );
                    return Ok(resp);
                }
                Err(e) => {
                    let transient = e.is_connect() || e.is_timeout();
                    if is_get && retries < GET_RETRY_MAX && transient {
                        retries += 1;
                        tracing::debug!(
                            target: "bili_api",
                            op,
                            retry = retries,
                            timeout = e.is_timeout(),
                            connect = e.is_connect(),
                            "retrying transient request error"
                        );
                        tokio::time::sleep(Duration::from_millis(500 * u64::from(retries))).await;
                        continue;
                    }
                    tracing::debug!(
                        target: "bili_api",
                        op,
                        retry = retries,
                        timeout = e.is_timeout(),
                        connect = e.is_connect(),
                        "request network error"
                    );
                    return Err(Error::network(op, e));
                }
            }
        }
    }

    pub(crate) async fn json_value(
        &self,
        op: &'static str,
        resp: reqwest::Response,
    ) -> Result<serde_json::Value> {
        self.json_value_payload(op, resp, Payload::Data).await
    }

    /// Optional metadata on a separate CDN origin must not publish an API-wide
    /// risk cooldown. Use the shared bounded transport/decoder, without retries
    /// or the API block gate, so its failure cannot prevent a part switch.
    pub(crate) async fn optional_metadata_json(
        &self,
        op: &'static str,
        url: &str,
    ) -> Result<serde_json::Value> {
        let resp = self.optional_metadata_response(op, url).await?;
        self.json_value(op, resp).await
    }

    pub(crate) async fn optional_metadata_bytes(
        &self,
        op: &'static str,
        url: &str,
    ) -> Result<Vec<u8>> {
        let resp = self.optional_metadata_response(op, url).await?;
        Ok(self
            .response_bytes(op, resp)
            .await?
            .unwrap_or_default()
            .to_vec())
    }

    async fn optional_metadata_response(
        &self,
        op: &'static str,
        url: &str,
    ) -> Result<reqwest::Response> {
        let resp = self
            .http()?
            .request(Method::GET, url)
            .header(REFERER, self.referer_for(url))
            .send()
            .await
            .map_err(|e| Error::network(op, e))?;
        let status = resp.status().as_u16();
        tracing::debug!(target: "bili_api", op, status, "response");
        if status == 412 {
            return Err(Error::Blocked { op });
        }
        Ok(resp)
    }

    async fn json_value_payload(
        &self,
        op: &'static str,
        resp: reqwest::Response,
        payload: Payload,
    ) -> Result<serde_json::Value> {
        let status = resp.status();
        if status.as_u16() == 412 {
            self.mark_blocked();
            return Err(Error::Blocked { op });
        }
        if !status.is_success() {
            return Err(Error::Http {
                op,
                status: status.as_u16(),
            });
        }
        let body = read_body_limited(op, resp, MAX_JSON_BODY_BYTES).await?;
        let value: serde_json::Value = serde_json::from_slice(&body)
            .map_err(|_| Error::decode(op, "invalid JSON response"))?;
        if payload_has_v_voucher(&value, payload) {
            return Err(Error::RiskVerification { op });
        }
        Ok(value)
    }

    pub(crate) async fn get_text(&self, op: &'static str, url: &str) -> Result<String> {
        let resp = self.send_raw(op, Method::GET, url.to_owned(), None).await?;
        let status = resp.status();
        if status.as_u16() == 412 {
            self.mark_blocked();
            return Err(Error::Blocked { op });
        }
        if !status.is_success() {
            return Err(Error::Http {
                op,
                status: status.as_u16(),
            });
        }
        let body = read_body_limited(op, resp, MAX_TEXT_BODY_BYTES).await?;
        String::from_utf8(body.to_vec()).map_err(|_| Error::decode(op, "invalid UTF-8 response"))
    }

    pub(crate) async fn post_form_envelope<T: DeserializeOwned>(
        &self,
        op: &'static str,
        url: &str,
        form: &[(&str, String)],
    ) -> Result<T> {
        let resp = self
            .send_raw(op, Method::POST, url.to_owned(), Some(form))
            .await?;
        let value = self.json_value(op, resp).await?;
        envelope_data(op, value)
    }

    /// Form POST whose success envelope carries no `data` field at all
    /// (`{"code":0,...}`, e.g. relation modify), so the target type is `()`.
    /// Same mapping and overrides as [`Self::post_form_data`]; the success
    /// `data` (if any) is ignored.
    pub(crate) async fn post_form_with(
        &self,
        op: &'static str,
        url: &str,
        form: &[(&str, String)],
        referer: Option<&str>,
        origin: Option<&str>,
    ) -> Result<()> {
        self.post_form_data(op, url, form, referer, origin)
            .await
            .map(|_| ())
    }

    /// Form POST returning the success `data` (`Null` when absent). Error
    /// mapping matches [`envelope_data`], plus `-111` (stale csrf) →
    /// [`Error::CsrfInvalid`] and `data.v_voucher` →
    /// [`Error::RiskVerification`]. `Referer` / `Origin` overrides serve
    /// write endpoints that check the web origin they are posted from.
    /// POSTs are never retried.
    pub(crate) async fn post_form_data(
        &self,
        op: &'static str,
        url: &str,
        form: &[(&str, String)],
        referer: Option<&str>,
        origin: Option<&str>,
    ) -> Result<serde_json::Value> {
        self.check_blocked(op)?;
        let referer = match referer {
            Some(r) => r.to_owned(),
            None => self.referer_for(url).to_owned(),
        };
        let mut builder = self
            .http()?
            .request(Method::POST, url)
            .header(REFERER, &referer)
            .form(form);
        if let Some(origin) = origin {
            builder = builder.header("Origin", origin);
        }
        self.send_write(op, builder).await
    }

    /// Form POST whose URL query params are WBI-signed while the form body is
    /// kept outside the signature (e.g. `web_im/v1/web_im/send_msg`). Never
    /// retried; preserves 412 cooldown, `-101`, `-111`, `-799`, and `v_voucher`.
    pub(crate) async fn post_signed_form_data(
        &self,
        op: &'static str,
        url: &str,
        query_params: &[(&str, String)],
        form: &[(&str, String)],
        referer: Option<&str>,
        origin: Option<&str>,
    ) -> Result<serde_json::Value> {
        self.check_blocked(op)?;
        let full = self.signed_url(url, query_params).await?;
        let referer = match referer {
            Some(r) => r.to_owned(),
            None => self.referer_for(&full).to_owned(),
        };
        let mut builder = self
            .http()?
            .request(Method::POST, &full)
            .header(REFERER, &referer)
            .form(form);
        if let Some(origin) = origin {
            builder = builder.header("Origin", origin);
        }
        self.send_write(op, builder).await
    }

    /// [`Self::post_form_data`] with a JSON body (`application/json`);
    /// default Referer, same error mapping, never retried. Endpoints that
    /// take JSON expect `csrf` in the URL query, which the caller adds.
    pub(crate) async fn post_json_data(
        &self,
        op: &'static str,
        url: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.check_blocked(op)?;
        let builder = self
            .http()?
            .request(Method::POST, url)
            .header(REFERER, self.referer_for(url))
            .json(body);
        self.send_write(op, builder).await
    }

    /// [`Self::post_form_data`] with a `multipart/form-data` body (file
    /// uploads); default Referer, per-request `upload_timeout`, same error
    /// mapping, never retried.
    pub(crate) async fn post_multipart_data(
        &self,
        op: &'static str,
        url: &str,
        form: reqwest::multipart::Form,
    ) -> Result<serde_json::Value> {
        self.post_multipart_data_with(op, url, form, None, None)
            .await
    }

    /// [`Self::post_multipart_data`] with optional per-request `Referer` and
    /// `Origin` overrides (e.g. `biz=im` whisper uploads).
    pub(crate) async fn post_multipart_data_with(
        &self,
        op: &'static str,
        url: &str,
        form: reqwest::multipart::Form,
        referer: Option<&str>,
        origin: Option<&str>,
    ) -> Result<serde_json::Value> {
        self.check_blocked(op)?;
        let referer = match referer {
            Some(r) => r.to_owned(),
            None => self.referer_for(url).to_owned(),
        };
        let mut builder = self
            .http()?
            .request(Method::POST, url)
            .header(REFERER, &referer)
            .timeout(self.inner.cfg.upload_timeout)
            .multipart(form);
        if let Some(origin) = origin {
            builder = builder.header("Origin", origin);
        }
        self.send_write(op, builder).await
    }

    /// [`Self::post_form_data`] (default Referer) that also returns the
    /// success envelope's `message`: endpoints such as live `msg/send`
    /// report soft failures as `code 0` with a non-empty message.
    pub(crate) async fn post_form_data_with_message(
        &self,
        op: &'static str,
        url: &str,
        form: &[(&str, String)],
    ) -> Result<(String, serde_json::Value)> {
        self.check_blocked(op)?;
        let builder = self
            .http()?
            .request(Method::POST, url)
            .header(REFERER, self.referer_for(url))
            .form(form);
        let value = self.send_write_value(op, builder).await?;
        let message = value
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("")
            .to_owned();
        envelope_write(op, value).map(|data| (message, data))
    }

    /// Send a write request once and map its envelope ([`envelope_write`]).
    async fn send_write(
        &self,
        op: &'static str,
        builder: reqwest::RequestBuilder,
    ) -> Result<serde_json::Value> {
        let value = self.send_write_value(op, builder).await?;
        envelope_write(op, value)
    }

    /// Send a write request once; the raw JSON envelope (HTTP 412 mapped).
    async fn send_write_value(
        &self,
        op: &'static str,
        builder: reqwest::RequestBuilder,
    ) -> Result<serde_json::Value> {
        let resp = builder.send().await.map_err(|e| Error::network(op, e))?;
        let status = resp.status();
        if status.as_u16() == 412 {
            self.mark_blocked();
            return Err(Error::Blocked { op });
        }
        tracing::debug!(target: "bili_api", op, status = status.as_u16(), "response");
        self.json_value(op, resp).await
    }

    pub(crate) async fn get_envelope<T: DeserializeOwned>(
        &self,
        op: &'static str,
        url: &str,
    ) -> Result<T> {
        let resp = self.send_raw(op, Method::GET, url.to_owned(), None).await?;
        let value = self.json_value(op, resp).await?;
        envelope_data(op, value)
    }

    fn check_blocked(&self, op: &'static str) -> Result<()> {
        let st = self.read_state();
        if let Some(until) = st.blocked_until
            && Instant::now() < until
        {
            return Err(Error::Blocked { op });
        }
        Ok(())
    }

    fn mark_blocked(&self) {
        self.write_state().blocked_until = Some(Instant::now() + self.inner.cfg.block_cooldown);
    }

    fn referer_for(&self, url: &str) -> &'static str {
        let same_as_api = |base: &str| base == self.inner.cfg.api_base;
        if (!same_as_api(&self.inner.cfg.live_api_base)
            && url.starts_with(&self.inner.cfg.live_api_base))
            || url.contains("://api.live.bilibili.com")
            || url.contains("://live.bilibili.com")
        {
            "https://live.bilibili.com/"
        } else if (!same_as_api(&self.inner.cfg.message_base)
            && url.starts_with(&self.inner.cfg.message_base))
            || (!same_as_api(&self.inner.cfg.vc_api_base)
                && url.starts_with(&self.inner.cfg.vc_api_base))
            || url.contains("://message.bilibili.com")
            || url.contains("://api.vc.bilibili.com")
        {
            "https://message.bilibili.com/"
        } else {
            "https://www.bilibili.com/"
        }
    }

    pub(crate) fn insert_cookie(&self, name: &str, value: &str) {
        let Ok(url) = Url::parse(&self.inner.cfg.www_base) else {
            tracing::debug!(target: "bili_api", op = "cookie", "invalid www_base");
            return;
        };
        let header = cookie_set_line(name, value, &url);
        let state = self.read_state();
        if state.ensure_current().is_err() {
            return;
        }
        let mut jar = state.lock_jar();
        if jar.parse(&header, &url).is_err() {
            tracing::debug!(target: "bili_api", op = "cookie", name, "insert failed");
        }
    }

    pub(crate) fn cookie_value(&self, name: &str) -> Option<String> {
        let state = self.read_state();
        state.ensure_current().ok()?;
        let jar = state.lock_jar();
        jar.iter_any()
            .find(|c| c.name() == name)
            .map(|c| c.value().to_owned())
    }

    fn read_state(&self) -> std::sync::RwLockReadGuard<'_, State> {
        // A poisoned lock still holds the last keys; panicking would drop the session.
        self.inner.state.read().unwrap_or_else(|p| p.into_inner())
    }

    fn write_state(&self) -> std::sync::RwLockWriteGuard<'_, State> {
        self.inner.state.write().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn clone_refresh_token(&self) -> Option<Secret> {
        let state = self.read_state();
        state.ensure_current().ok()?;
        state.refresh_token.clone()
    }

    /// Process-scoped uppercase UUID v4 device id for whisper `send_msg`,
    /// cached per logged-in `uid` and cleared on logout / account switch.
    /// Never persisted or logged.
    pub(crate) fn whisper_dev_id(&self, uid: u64) -> String {
        if let Some((cached_uid, id)) = self.read_state().whisper_dev_id.as_ref()
            && *cached_uid == uid
        {
            return id.clone();
        }
        let mut st = self.write_state();
        if let Some((cached_uid, id)) = st.whisper_dev_id.as_ref()
            && *cached_uid == uid
        {
            return id.clone();
        }
        let id = generate_uuid_v4_upper();
        st.whisper_dev_id = Some((uid, id.clone()));
        id
    }

    pub(crate) fn set_wbi(&self, mixin_key: String) {
        self.write_state().wbi = Some(WbiCache {
            mixin_key,
            fetched_at: Instant::now(),
        });
    }

    pub(crate) fn clear_wbi(&self) {
        self.write_state().wbi = None;
    }

    pub(crate) fn cached_wbi(&self) -> Option<String> {
        let st = self.read_state();
        let w = st.wbi.as_ref()?;
        if w.fetched_at.elapsed() < WBI_MAX_AGE {
            Some(w.mixin_key.clone())
        } else {
            None
        }
    }

    pub(crate) async fn ensure_wbi(&self) -> Result<String> {
        if let Some(k) = self.cached_wbi() {
            return Ok(k);
        }
        self.refresh_wbi_from_nav().await
    }

    pub(crate) async fn refresh_wbi_from_nav(&self) -> Result<String> {
        let nav = self.nav().await?;
        let mixin = wbi::mixin_key(&nav.wbi_img.img_key(), &nav.wbi_img.sub_key());
        self.set_wbi(mixin.clone());
        Ok(mixin)
    }
}

pub(crate) fn unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

pub(crate) fn unix_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn generate_uuid_v4_upper() -> String {
    let mut bytes = [0u8; 16];
    rand::thread_rng().fill(&mut bytes);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        bytes[0],
        bytes[1],
        bytes[2],
        bytes[3],
        bytes[4],
        bytes[5],
        bytes[6],
        bytes[7],
        bytes[8],
        bytes[9],
        bytes[10],
        bytes[11],
        bytes[12],
        bytes[13],
        bytes[14],
        bytes[15]
    )
}

fn is_https_downgrade(previous: &[Url], next: &Url) -> bool {
    previous.iter().any(|u| u.scheme() == "https") && next.scheme() != "https"
}

fn redirect_policy() -> reqwest::redirect::Policy {
    reqwest::redirect::Policy::custom(|attempt| {
        if attempt.previous().len() >= MAX_REDIRECTS {
            attempt.error("too many redirects")
        } else if is_https_downgrade(attempt.previous(), attempt.url()) {
            attempt.error("refusing HTTPS downgrade redirect")
        } else {
            attempt.follow()
        }
    })
}

async fn read_body_limited(
    op: &'static str,
    mut resp: reqwest::Response,
    limit: usize,
) -> Result<Bytes> {
    if let Some(len) = resp.content_length()
        && usize::try_from(len).is_ok_and(|n| n > limit)
    {
        return Err(Error::decode(op, "response too large"));
    }
    let mut out = Vec::new();
    while let Some(chunk) = resp.chunk().await.map_err(|e| Error::network(op, e))? {
        let next = out
            .len()
            .checked_add(chunk.len())
            .filter(|&n| n <= limit)
            .ok_or_else(|| Error::decode(op, "response too large"))?;
        out.reserve(next - out.len());
        out.extend_from_slice(&chunk);
    }
    Ok(Bytes::from(out))
}

fn cookie_set_line(name: &str, value: &str, url: &Url) -> String {
    let host = url.host_str().unwrap_or("");
    let domain = if host.ends_with("bilibili.com") {
        "; Domain=.bilibili.com"
    } else {
        ""
    };
    let secure = if url.scheme() == "https" {
        "; Secure"
    } else {
        ""
    };
    let http_only = if url.scheme() == "https" && name == "SESSDATA" {
        "; HttpOnly"
    } else {
        ""
    };
    format!("{name}={value}{domain}; Path=/{secure}{http_only}")
}

pub(crate) fn join_url_query(url: &str, params: &[(&str, &str)]) -> String {
    if params.is_empty() {
        return url.to_owned();
    }
    let q = params
        .iter()
        .map(|(k, v)| {
            format!(
                "{}={}",
                wbi::encode_uri_component(k),
                wbi::encode_uri_component(v)
            )
        })
        .collect::<Vec<_>>()
        .join("&");
    format!("{url}?{q}")
}

fn content_type_is_json(resp: &reqwest::Response) -> bool {
    resp.headers()
        .get(CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|s| s.to_ascii_lowercase().contains("json"))
}

fn json_bytes_error(op: &'static str, body: &[u8]) -> Error {
    let value: serde_json::Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(_) => return Error::decode(op, "invalid json"),
    };
    if has_v_voucher(&value) {
        return Error::RiskVerification { op };
    }
    match envelope_data::<serde_json::Value>(op, value) {
        Ok(_) => Error::decode(op, "json envelope"),
        Err(e) => e,
    }
}

fn has_v_voucher(value: &serde_json::Value) -> bool {
    voucher_in(value, "data")
}

fn voucher_in(value: &serde_json::Value, key: &str) -> bool {
    value
        .get(key)
        .and_then(|d| d.get("v_voucher"))
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.is_empty())
}

fn payload_has_v_voucher(value: &serde_json::Value, payload: Payload) -> bool {
    match payload {
        // Legacy GET, byte responses and writes detect Data risk even with
        // a missing/nonzero code, before business mapping or WBI retry.
        Payload::Data => has_v_voucher(value),
        // Result business errors precede both success payloads; only this
        // explicit policy recognizes vouchers in either envelope field.
        Payload::Result => {
            value.get("code").and_then(|c| c.as_i64()) == Some(0)
                && (has_v_voucher(value) || voucher_in(value, "result"))
        }
    }
}

#[derive(Clone, Copy)]
enum Payload {
    Data,
    Result,
}

fn result_error(error: Error) -> Error {
    match error {
        // The shared WBI refresh may fail through a legacy Data endpoint.
        Error::Api { op, code, .. } => Error::Api {
            op,
            code,
            message: "request rejected".into(),
        },
        Error::Decode { op: "nav", .. } => Error::decode("nav", ".data.wbi_img"),
        other => other,
    }
}

/// Envelope whose success value carries a `data` payload.
pub(crate) fn envelope_data<T: DeserializeOwned>(
    op: &'static str,
    value: serde_json::Value,
) -> Result<T> {
    envelope_payload(op, value, Payload::Data)
}

fn envelope_payload<T: DeserializeOwned>(
    op: &'static str,
    value: serde_json::Value,
    payload: Payload,
) -> Result<T> {
    let code = value
        .get("code")
        .and_then(|c| c.as_i64())
        .ok_or_else(|| Error::decode(op, "missing .code"))?;
    let message = match payload {
        // Preserve legacy Data endpoint errors.
        Payload::Data => value.get("message").and_then(|m| m.as_str()).unwrap_or(""),
        // Server messages can echo signed URLs or credentials.
        Payload::Result => "request rejected",
    }
    .to_owned();
    tracing::debug!(target: "bili_api", op, code, "envelope");
    match code {
        0 => {
            if matches!(payload, Payload::Result) && payload_has_v_voucher(&value, payload) {
                return Err(Error::RiskVerification { op });
            }
            let (key, context) = match payload {
                Payload::Data => ("data", ".data"),
                Payload::Result => ("result", ".result"),
            };
            let data = value.get(key).cloned().unwrap_or(serde_json::Value::Null);
            if matches!(payload, Payload::Result) && data.is_null() {
                return Err(Error::decode(op, context));
            }
            serde_json::from_value(data).map_err(|e| match payload {
                Payload::Data => Error::decode_json(op, context, &e),
                Payload::Result => Error::decode(op, context),
            })
        }
        -101 => Err(Error::NotLoggedIn),
        // Rate limiting / safety policy; callers should back off, not retry.
        -799 => Err(Error::RateLimited { op }),
        other => Err(Error::Api {
            op,
            code: other,
            message,
        }),
    }
}

/// Envelope for form-POST write endpoints. Success returns `data` (`Null`
/// when absent: `/x/relation/modify` and friends reply
/// `{"code":0,"message":"0","ttl":1}`). The error mapping matches
/// [`envelope_data`], plus `-111` (csrf check failed, the session cookie is
/// stale) → [`Error::CsrfInvalid`]. `data.v_voucher` is checked again here
/// so a gaia-intercepted write is never mistaken for success.
fn envelope_write(op: &'static str, value: serde_json::Value) -> Result<serde_json::Value> {
    if has_v_voucher(&value) {
        return Err(Error::RiskVerification { op });
    }
    let code = value
        .get("code")
        .and_then(|c| c.as_i64())
        .ok_or_else(|| Error::decode(op, "missing .code"))?;
    let message = value
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or("")
        .to_owned();
    tracing::debug!(target: "bili_api", op, code, "envelope");
    match code {
        0 => Ok(value
            .get("data")
            .cloned()
            .unwrap_or(serde_json::Value::Null)),
        -101 => Err(Error::NotLoggedIn),
        -111 => Err(Error::CsrfInvalid { op }),
        // Rate limiting / safety policy; callers should back off, not retry.
        -799 => Err(Error::RateLimited { op }),
        other => Err(Error::Api {
            op,
            code: other,
            message,
        }),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    #[derive(Debug, Deserialize)]
    struct Ignore {}

    pub(crate) async fn mock_client(server: &MockServer) -> Client {
        Client::new(ClientConfig {
            api_base: server.uri(),
            passport_base: server.uri(),
            www_base: server.uri(),
            live_api_base: server.uri(),
            search_base: server.uri(),
            message_base: server.uri(),
            vc_api_base: server.uri(),
            pbp_base: server.uri(),
            block_cooldown: Duration::from_secs(60),
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client")
    }

    #[tokio::test]
    async fn repeated_init_reuses_device_ticket_and_wbi() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/frontend/finger/spi"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "data": {"b_3": "device", "b_4": "secondary"}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        client.insert_cookie("bili_ticket_expires", &(unix_secs() + 172_800).to_string());
        client.set_wbi("cached".into());
        client.init().await.unwrap();
        client.init().await.unwrap();
        assert_eq!(server.received_requests().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn queued_work_cannot_borrow_the_next_identity() {
        let client = Client::new(ClientConfig::default()).unwrap();
        client.insert_cookie("DedeUserID", "1001");
        let old = client.clone();
        let pending = Client::scope_identity(async {
            assert_eq!(old.self_uid(), None);
            assert!(matches!(old.http(), Err(Error::NotLoggedIn)));
            Client::scope_identity(async {
                assert!(matches!(old.http(), Err(Error::NotLoggedIn)));
            })
            .await;
            old.clear_session();
        });
        let next = Client::new(ClientConfig::default()).unwrap();
        next.insert_cookie("DedeUserID", "1002");
        client.adopt_session(&next);
        pending.await;
        Client::scope_identity(async {
            assert_eq!(old.self_uid(), Some(1002));
            assert!(old.http().is_ok());
        })
        .await;
    }

    #[tokio::test]
    async fn late_response_writes_only_the_retired_jar() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/late"))
            .respond_with(
                ResponseTemplate::new(200).insert_header("set-cookie", "DedeUserID=1001; Path=/"),
            )
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let pending = client.http().unwrap().get(format!("{}/late", server.uri()));
        let next = mock_client(&server).await;
        next.insert_cookie("DedeUserID", "1002");
        client.adopt_session(&next);
        pending.send().await.unwrap();
        assert_eq!(client.self_uid(), Some(1002));
    }

    #[tokio::test]
    async fn guest_keeps_device_cookies_and_rejects_late_login_cookies() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/old"))
            .respond_with(
                ResponseTemplate::new(200).insert_header("set-cookie", "DedeUserID=1001; Path=/"),
            )
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        client.insert_cookie("buvid3", "device");
        client.insert_cookie("DedeUserID", "1001");
        client.write_state().refresh_token = Some(Secret::new(""));
        let old = client.http().unwrap().get(format!("{}/old", server.uri()));
        client.clear_session();
        old.send().await.unwrap();
        assert!(client.has_cookie("buvid3"));
        assert_eq!(client.self_uid(), None);
    }

    pub(crate) fn nav_body(code: i64, login: bool) -> serde_json::Value {
        json!({
            "code": code,
            "message": if login { "OK" } else { "账号未登录" },
            "data": {
                "isLogin": login,
                "uname": if login { "tester" } else { "" },
                "mid": if login { 1 } else { 0 },
                "face": "",
                "wbi_img": {
                    "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                    "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                }
            }
        })
    }

    pub(crate) async fn mount_nav(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/x/web-interface/nav"))
            .respond_with(ResponseTemplate::new(200).set_body_json(nav_body(-101, false)))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn signed_request_retries_once_on_minus_352() {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v1/index/getDanmuInfo"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -352,
                "message": "风控",
                "data": {}
            })))
            .up_to_n_times(1)
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v1/index/getDanmuInfo"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {}
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let url = format!("{}/xlive/web-room/v1/index/getDanmuInfo", server.uri());
        let _: Ignore = client
            .get_signed(&url, &[("id", "1".to_owned()), ("type", "0".to_owned())])
            .await
            .expect("retry succeeded");
    }

    #[tokio::test]
    async fn legacy_data_voucher_precedes_missing_or_nonzero_code_without_retries() {
        for code in [
            None,
            Some(0),
            Some(-352),
            Some(-101),
            Some(-799),
            Some(-111),
        ] {
            let server = MockServer::start().await;
            mount_nav(&server).await;
            let mut body = json!({"data":{"v_voucher":"dummy-challenge"}});
            if let Some(code) = code {
                body["code"] = json!(code);
            }
            for (verb, count) in [("GET", 3), ("POST", 2)] {
                Mock::given(method(verb))
                    .and(path("/legacy-risk"))
                    .respond_with(ResponseTemplate::new(200).set_body_json(body.clone()))
                    .expect(count)
                    .mount(&server)
                    .await;
            }
            let client = mock_client(&server).await;
            let url = format!("{}/legacy-risk", server.uri());
            assert!(matches!(
                client.get_json::<serde_json::Value>(&url, &[]).await,
                Err(Error::RiskVerification { .. })
            ));
            assert!(matches!(
                client.get_signed::<serde_json::Value>(&url, &[]).await,
                Err(Error::RiskVerification { .. })
            ));
            assert!(matches!(
                client.get_signed_bytes("legacy_bytes", &url, &[]).await,
                Err(Error::RiskVerification { .. })
            ));
            assert!(matches!(
                client
                    .post_form_with("legacy_write", &url, &[], None, None)
                    .await,
                Err(Error::RiskVerification { .. })
            ));
            assert!(matches!(
                client
                    .post_form_envelope::<serde_json::Value>("legacy_post", &url, &[])
                    .await,
                Err(Error::RiskVerification { .. })
            ));
            let requests = server.received_requests().await.expect("requests");
            assert_eq!(
                requests
                    .iter()
                    .filter(|r| r.url.path() == "/x/web-interface/nav")
                    .count(),
                1,
                "a Data voucher must not refresh WBI"
            );
        }
    }

    #[test]
    fn result_voucher_policy_is_explicit_and_business_first() {
        for code in [None, Some(-352), Some(-404), Some(-799), Some(-101)] {
            for key in ["data", "result"] {
                let mut body = json!({});
                body[key]["v_voucher"] = json!("dummy-challenge");
                if let Some(code) = code {
                    body["code"] = json!(code);
                }
                assert!(!payload_has_v_voucher(&body, Payload::Result));
                let err = envelope_payload::<serde_json::Value>("pgc_test", body, Payload::Result)
                    .expect_err("business or missing code");
                match (code, err) {
                    (None, Error::Decode { detail, .. }) => assert_eq!(detail, "missing .code"),
                    (Some(-352 | -404), Error::Api { .. })
                    | (Some(-799), Error::RateLimited { .. })
                    | (Some(-101), Error::NotLoggedIn) => {}
                    (_, err) => panic!("unexpected Result error: {err:?}"),
                }
            }
        }
    }

    #[tokio::test]
    async fn http_412_sets_cooldown_and_does_not_retry() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/view"))
            .respond_with(ResponseTemplate::new(412).set_body_string("<html>blocked</html>"))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let url = format!("{}/x/web-interface/view", server.uri());
        let first: Result<Ignore> = client.get_json(&url, &[]).await;
        assert!(matches!(first, Err(Error::Blocked { .. })), "{first:?}");
        let second: Result<Ignore> = client.get_json(&url, &[]).await;
        assert!(matches!(second, Err(Error::Blocked { .. })), "{second:?}");
    }

    #[tokio::test]
    async fn not_logged_in_is_not_retried() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/view"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -101,
                "message": "账号未登录",
                "data": {}
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let url = format!("{}/x/web-interface/view", server.uri());
        let err: Result<Ignore> = client.get_json(&url, &[]).await;
        assert!(matches!(err, Err(Error::NotLoggedIn)), "{err:?}");
    }

    #[tokio::test]
    async fn minus_799_maps_to_rate_limited() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/view"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -799,
                "message": "请求过于频繁",
                "data": {}
            })))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let url = format!("{}/x/web-interface/view", server.uri());
        let err: Result<Ignore> = client.get_json(&url, &[]).await;
        assert!(matches!(err, Err(Error::RateLimited { .. })), "{err:?}");
    }

    #[tokio::test]
    async fn post_form_accepts_success_without_data() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/relation/modify"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "ttl": 1
            })))
            .expect(1)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let url = format!("{}/x/relation/modify", server.uri());
        client
            .post_form_with(
                "relation_modify",
                &url,
                &[("fid", "42".to_owned())],
                None,
                None,
            )
            .await
            .expect("data-less success");
    }

    #[tokio::test]
    async fn post_form_maps_error_codes() {
        for (code, check) in [(-101_i64, 0), (-111, 1), (-799, 2), (22002, 3)] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/x/relation/modify"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                    "code": code,
                    "message": "m"
                })))
                .expect(1)
                .mount(&server)
                .await;
            let client = mock_client(&server).await;
            let url = format!("{}/x/relation/modify", server.uri());
            let err = client
                .post_form_with(
                    "relation_modify",
                    &url,
                    &[("fid", "42".to_owned())],
                    None,
                    None,
                )
                .await
                .expect_err("error envelope");
            match (check, &err) {
                (0, Error::NotLoggedIn)
                | (1, Error::CsrfInvalid { .. })
                | (2, Error::RateLimited { .. })
                | (3, Error::Api { .. }) => {}
                _ => panic!("code {code}: unexpected {err:?}"),
            }
        }
    }

    #[tokio::test]
    async fn post_form_v_voucher_maps_to_risk_verification() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/relation/modify"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"v_voucher": "voucher-1"}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let url = format!("{}/x/relation/modify", server.uri());
        let err = client
            .post_form_with(
                "relation_modify",
                &url,
                &[("fid", "42".to_owned())],
                None,
                None,
            )
            .await
            .expect_err("v_voucher");
        assert!(matches!(err, Error::RiskVerification { .. }), "{err:?}");
    }

    #[tokio::test]
    async fn post_form_sends_referer_and_origin_overrides() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/x/relation/modify"))
            .and(wiremock::matchers::header(
                "referer",
                "https://space.bilibili.com/42/dynamic",
            ))
            .and(wiremock::matchers::header(
                "origin",
                "https://space.bilibili.com",
            ))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0"
            })))
            .expect(1)
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let url = format!("{}/x/relation/modify", server.uri());
        client
            .post_form_with(
                "relation_modify",
                &url,
                &[("fid", "42".to_owned())],
                Some("https://space.bilibili.com/42/dynamic"),
                Some("https://space.bilibili.com"),
            )
            .await
            .expect("post with headers");
    }

    #[test]
    fn referer_for_routes_message_vc_live_and_api_bases() {
        let client = Client::new(ClientConfig {
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client");
        assert_eq!(
            client.referer_for("https://api.bilibili.com/x/msgfeed/unread"),
            "https://www.bilibili.com/"
        );
        assert_eq!(
            client.referer_for("https://api.live.bilibili.com/room/v1/Room/get_info"),
            "https://live.bilibili.com/"
        );
        assert_eq!(
            client.referer_for("https://message.bilibili.com/x/sys-msg/query_notify_list"),
            "https://message.bilibili.com/"
        );
        assert_eq!(
            client
                .referer_for("https://api.vc.bilibili.com/session_svr/v1/session_svr/get_sessions"),
            "https://message.bilibili.com/"
        );
        // When a mock server shares one localhost origin across bases, api_base
        // requests still receive the default www Referer.
        let shared = Client::new(ClientConfig {
            api_base: "http://127.0.0.1:9999".into(),
            live_api_base: "http://127.0.0.1:9999".into(),
            message_base: "http://127.0.0.1:9999".into(),
            vc_api_base: "http://127.0.0.1:9999".into(),
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("shared client");
        assert_eq!(
            shared.referer_for("http://127.0.0.1:9999/x/msgfeed/unread"),
            "https://www.bilibili.com/"
        );
    }

    #[tokio::test]
    async fn get_write_with_maps_errors_respects_412_and_never_retries() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/write/rate"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": -799, "message": "too fast"})),
            )
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/write/voucher"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0,
                "message": "0",
                "data": {"v_voucher": "voucher_write_test"}
            })))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/write/waf"))
            .respond_with(ResponseTemplate::new(412).set_body_string("<html>waf</html>"))
            .expect(1)
            .mount(&server)
            .await;

        let client = Client::new(ClientConfig {
            api_base: server.uri(),
            message_base: server.uri(),
            vc_api_base: server.uri(),
            pbp_base: server.uri(),
            block_cooldown: Duration::from_secs(60),
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client");

        let err = client
            .get_write_with("w_rate", &format!("{}/write/rate", server.uri()), &[], None)
            .await
            .expect_err("-799");
        assert!(
            matches!(err, Error::RateLimited { op: "w_rate" }),
            "{err:?}"
        );

        let err = client
            .get_write_with(
                "w_voucher",
                &format!("{}/write/voucher", server.uri()),
                &[],
                None,
            )
            .await
            .expect_err("v_voucher");
        assert!(
            matches!(err, Error::RiskVerification { op: "w_voucher" }),
            "{err:?}"
        );

        // Connect failure must NOT incur the GET retry backoff (500ms+1000ms) and must strip csrf.
        let closed = std::net::TcpListener::bind("127.0.0.1:0").expect("ephemeral port");
        let closed_port = closed.local_addr().expect("addr").port();
        drop(closed);
        let started = Instant::now();
        let err = client
            .get_write_with(
                "w_conn",
                &format!("http://127.0.0.1:{closed_port}/write/conn"),
                &[("csrf", "secret-csrf-token".to_owned())],
                None,
            )
            .await
            .expect_err("connect refused");
        assert!(
            started.elapsed() < Duration::from_millis(400),
            "write GET unexpectedly retried ({:?})",
            started.elapsed()
        );
        assert!(
            matches!(err, Error::Network { op: "w_conn", .. }),
            "{err:?}"
        );
        let shown = format!("{err} {err:?}");
        assert!(!shown.contains("secret-csrf-token"), "{shown}");

        // HTTP 412 enters cooldown and subsequent write fails without hitting network.
        let err = client
            .get_write_with("w_waf", &format!("{}/write/waf", server.uri()), &[], None)
            .await
            .expect_err("412");
        assert!(matches!(err, Error::Blocked { op: "w_waf" }), "{err:?}");
        let err = client
            .get_write_with("w_waf2", &format!("{}/write/waf", server.uri()), &[], None)
            .await
            .expect_err("cooldown");
        assert!(matches!(err, Error::Blocked { op: "w_waf2" }), "{err:?}");
    }

    #[test]
    fn cookie_set_line_marks_https_cookies_secure_and_sessdata_httponly() {
        let https = Url::parse("https://api.bilibili.com/").expect("url");
        let sess = cookie_set_line("SESSDATA", "abc", &https);
        assert!(sess.contains("; Domain=.bilibili.com"));
        assert!(sess.contains("; Secure"));
        assert!(sess.contains("; HttpOnly"));
        let jct = cookie_set_line("bili_jct", "def", &https);
        assert!(jct.contains("; Secure"));
        assert!(!jct.contains("; HttpOnly"));

        let http = Url::parse("http://127.0.0.1:8080/").expect("url");
        let local = cookie_set_line("SESSDATA", "abc", &http);
        assert!(!local.contains("Secure"));
        assert!(!local.contains("HttpOnly"));
    }

    #[test]
    fn redirect_policy_rejects_https_downgrade() {
        let prev = vec![Url::parse("https://api.bilibili.com/x").expect("url")];
        let down = Url::parse("http://api.bilibili.com/y").expect("url");
        let stay = Url::parse("https://www.bilibili.com/y").expect("url");
        assert!(is_https_downgrade(&prev, &down));
        assert!(!is_https_downgrade(&prev, &stay));
        assert!(!is_https_downgrade(
            &[Url::parse("http://127.0.0.1/x").expect("url")],
            &down
        ));
    }

    #[tokio::test]
    async fn read_body_limited_rejects_oversized_response() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/big"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(vec![b'a'; 1024]))
            .mount(&server)
            .await;
        let http = reqwest::Client::new();
        let resp = http
            .get(format!("{}/big", server.uri()))
            .send()
            .await
            .expect("send");
        let err = read_body_limited("big", resp, 512)
            .await
            .expect_err("must reject body over limit");
        assert!(matches!(err, Error::Decode { op: "big", .. }), "{err:?}");

        let resp_ok = http
            .get(format!("{}/big", server.uri()))
            .send()
            .await
            .expect("send");
        let body = read_body_limited("big", resp_ok, 1024)
            .await
            .expect("exact limit ok");
        assert_eq!(body.len(), 1024);
    }
}
