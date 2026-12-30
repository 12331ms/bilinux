//! Websocket worker: `getDanmuInfo` → `wss://{host}:{port}/sub` → auth →
//! heartbeats → frames → [`EventQueue`], with bounded reconnects.
//!
//! Runs as one task on the caller's tokio runtime and never touches GTK.
//! Logs carry host *indices* and error categories only: never the token,
//! cookies, the auth body or the websocket URL.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bili_api::{Client, DanmuInfo};
use futures_util::{SinkExt, StreamExt};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{Connector, MaybeTlsStream, WebSocketStream};

use crate::command::{self, Projected};
use crate::event::{LiveScEvent, SC_CAPACITY};
use crate::packet::{self, op, proto};
use crate::queue::{DEFAULT_CAPACITY, EventQueue};

const TARGET: &str = "bili_live";
const ORIGIN: &str = "https://live.bilibili.com";
/// Largest websocket message accepted; real frames are a few KiB.
const MAX_WS_MESSAGE: usize = 1024 * 1024;
/// Upper bound for the close handshake on cancel.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
/// Upper bound for writing one client packet. A peer that stops reading
/// would otherwise stall the session (and its read timeout) forever.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

/// Worker tunables. `Default` is the production setting.
#[derive(Debug, Clone)]
pub struct LiveDanmakuConfig {
    /// [`EventQueue`] capacity; the oldest event is dropped when full.
    pub capacity: usize,
    /// Heartbeat period after `auth_reply` (server drops at 60 s without one).
    pub heartbeat_interval: Duration,
    /// Reconnect when no frame at all arrived for this long.
    pub read_timeout: Duration,
    /// TCP + TLS + websocket handshake budget per host.
    pub connect_timeout: Duration,
    /// How long to wait for `auth_reply` after sending auth.
    pub auth_timeout: Duration,
    /// Delay before each reconnect attempt; once exhausted the worker stops
    /// in [`ConnState::Failed`].
    pub backoff: Vec<Duration>,
    /// A session that stayed connected this long resets the retry budget.
    pub stable_after: Duration,
    /// Distinct unknown command names counted by name; the rest go to
    /// [`LiveDanmakuStats::unknown_cmds_overflow`].
    pub max_cmd_names: usize,
    /// `wss` on `wss_port` (production). `false` uses plain `ws` on
    /// `ws_port`, only for local test servers.
    pub tls: bool,
}

impl Default for LiveDanmakuConfig {
    fn default() -> Self {
        Self {
            capacity: DEFAULT_CAPACITY,
            heartbeat_interval: Duration::from_secs(30),
            read_timeout: Duration::from_secs(60),
            connect_timeout: Duration::from_secs(10),
            auth_timeout: Duration::from_secs(10),
            backoff: [1, 2, 4, 8].map(Duration::from_secs).to_vec(),
            stable_after: Duration::from_secs(20),
            max_cmd_names: 64,
            tls: true,
        }
    }
}

/// Connection state published through [`LiveDanmakuHandle::status`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnState {
    /// First `getDanmuInfo` / connect / auth in progress.
    Connecting,
    /// `auth_reply` with `code 0` received.
    Connected,
    /// Waiting before reconnect attempt `n` (1-based).
    Reconnecting(u32),
    /// Retry budget exhausted (or a non-retryable error); the worker stopped.
    Failed,
    /// Stopped by [`LiveDanmakuHandle::cancel`] or by dropping the handle.
    Cancelled,
}

impl ConnState {
    /// The worker has stopped and the queue is closed.
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Failed | Self::Cancelled)
    }
}

/// Counters since spawn (across reconnects).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LiveDanmakuStats {
    /// Websocket binary messages handled.
    pub frames: u64,
    /// Plain packets decoded (after inflating).
    pub packets: u64,
    /// Packets that came out of a protover 2 (zlib) body.
    pub zlib_packets: u64,
    /// Packets that came out of a protover 3 (brotli) body.
    pub brotli_packets: u64,
    /// Frames (partly) discarded because of a [`crate::PacketError`].
    pub decode_errors: u64,
    /// `DANMU_MSG` projected into events (before queue drops).
    pub danmaku: u64,
    /// Super Chat commands projected into [`LiveScEvent`]s (adds and
    /// deletes, before queue drops).
    pub super_chats: u64,
    /// `DANMU_MSG` with a mode that is not drawn.
    pub danmaku_unsupported_mode: u64,
    /// Command bodies that are not JSON, lack `cmd`, or are `DANMU_MSG` with
    /// missing / mistyped fields.
    pub malformed_messages: u64,
    /// Events discarded by the full queue (mirror of [`EventQueue::dropped`]).
    pub dropped: u64,
    /// Discarded commands by name.
    pub unknown_cmds: BTreeMap<String, u64>,
    /// Discarded commands beyond `max_cmd_names` distinct names.
    pub unknown_cmds_overflow: u64,
    /// Packets with an op other than 3 / 5 / 8.
    pub other_ops: u64,
    pub heartbeat_replies: u64,
    /// Last popularity value from a heartbeat reply. Only proves the
    /// heartbeat was answered (observed as 1 in both offline and live rooms,
    /// 2026-11-14); never display it as a viewer count.
    pub popularity: Option<u32>,
    /// Successful auths (1 + successful reconnects).
    pub auth_ok: u64,
    /// Reconnect attempts scheduled.
    pub reconnects: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveDanmakuStatus {
    pub state: ConnState,
    pub stats: LiveDanmakuStats,
}

/// Latest audience counts from the existing room websocket. The two fields
/// are independent; unknown values stay hidden and disconnects clear both.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct LiveAudience {
    /// Platform-reported concurrent viewers, not high-energy rank users.
    pub online: Option<u64>,
    /// Cumulative viewers of the current broadcast, not concurrent viewers.
    pub watched: Option<u64>,
}

/// Owner side of a running worker. Dropping it cancels the worker.
pub struct LiveDanmakuHandle {
    cancel: watch::Sender<bool>,
    status: watch::Receiver<LiveDanmakuStatus>,
    audience: watch::Receiver<LiveAudience>,
    task: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for LiveDanmakuHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveDanmakuHandle")
            .field("state", &self.status.borrow().state)
            .finish_non_exhaustive()
    }
}

impl LiveDanmakuHandle {
    /// Asks the worker to close the websocket and stop. Idempotent.
    pub fn cancel(&self) {
        self.cancel.send_replace(true);
    }

    /// State and counters; updated once per handled frame and on every state
    /// change.
    pub fn status(&self) -> watch::Receiver<LiveDanmakuStatus> {
        self.status.clone()
    }

    /// Latest concurrent and cumulative viewers, independent of danmaku
    /// traffic. Each stays unknown until pushed; disconnects clear both.
    pub fn audience(&self) -> watch::Receiver<LiveAudience> {
        self.audience.clone()
    }

    pub fn is_finished(&self) -> bool {
        self.task.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Waits for the worker task to end (after [`Self::cancel`] or a
    /// terminal failure).
    pub async fn join(mut self) {
        if let Some(task) = self.task.take() {
            // A panicked or aborted worker has nothing left to report.
            let _ = task.await;
        }
    }
}

impl Drop for LiveDanmakuHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

/// Entry point.
pub struct LiveDanmaku;

impl LiveDanmaku {
    /// Starts the worker for `room_id` (the long id) on `rt`. Returns the
    /// handle, the danmaku queue and a separate Super Chat queue (capacity
    /// [`SC_CAPACITY`]); both close when the worker stops.
    ///
    /// The auth `uid` / `buvid` come from `client`'s cookie jar (see
    /// [`bili_api::DanmuInfo`]), so they always match the session that
    /// fetched the token.
    pub fn spawn(
        rt: &tokio::runtime::Handle,
        client: Client,
        room_id: u64,
        config: LiveDanmakuConfig,
    ) -> (LiveDanmakuHandle, EventQueue, EventQueue<LiveScEvent>) {
        let queue = EventQueue::new(config.capacity);
        let sc_queue = EventQueue::with_capacity(SC_CAPACITY);
        let (cancel_tx, cancel_rx) = watch::channel(false);
        let initial = LiveDanmakuStatus {
            state: ConnState::Connecting,
            stats: LiveDanmakuStats::default(),
        };
        let (status_tx, status_rx) = watch::channel(initial);
        let (audience_tx, audience_rx) = watch::channel(LiveAudience::default());
        let worker = Worker {
            client,
            room_id,
            cfg: config,
            queue: queue.clone(),
            sc_queue: sc_queue.clone(),
            status: status_tx,
            audience: audience_tx,
            cancel: cancel_rx,
            state: ConnState::Connecting,
            stats: LiveDanmakuStats::default(),
        };
        let task = rt.spawn(worker.run());
        (
            LiveDanmakuHandle {
                cancel: cancel_tx,
                status: status_rx,
                audience: audience_rx,
                task: Some(task),
            },
            queue,
            sc_queue,
        )
    }
}

struct Worker {
    client: Client,
    room_id: u64,
    cfg: LiveDanmakuConfig,
    queue: EventQueue,
    sc_queue: EventQueue<LiveScEvent>,
    status: watch::Sender<LiveDanmakuStatus>,
    audience: watch::Sender<LiveAudience>,
    cancel: watch::Receiver<bool>,
    state: ConnState,
    stats: LiveDanmakuStats,
}

enum Connect {
    Cancelled,
    Failed,
    Open(Box<Ws>),
}

enum Sent {
    Ok,
    Cancelled,
    Failed(&'static str),
}

enum SessionEnd {
    Cancelled,
    Closed { stable: bool, auth_rejected: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AuthReply {
    None,
    Ok,
    Rejected,
}

/// Resolves when cancel is requested or the handle is gone.
async fn cancelled(cancel: &watch::Receiver<bool>) {
    let mut rx = cancel.clone();
    // Err means the handle was dropped, which is also a cancel.
    let _ = rx.wait_for(|c| *c).await;
}

async fn or_cancel<F: Future>(cancel: &watch::Receiver<bool>, fut: F) -> Option<F::Output> {
    tokio::select! {
        biased;
        () = cancelled(cancel) => None,
        out = fut => Some(out),
    }
}

/// Writes one client packet; gives up on cancel or after [`SEND_TIMEOUT`].
async fn send_packet(
    cancel: &watch::Receiver<bool>,
    ws: &mut Ws,
    op_code: u32,
    body: &[u8],
) -> Sent {
    let frame = packet::encode_packet(op_code, body);
    let send = tokio::time::timeout(SEND_TIMEOUT, ws.send(Message::Binary(frame.into())));
    match or_cancel(cancel, send).await {
        None => Sent::Cancelled,
        Some(Err(_elapsed)) => Sent::Failed("send_timeout"),
        Some(Ok(Err(e))) => Sent::Failed(ws_error_kind(&e)),
        Some(Ok(Ok(()))) => Sent::Ok,
    }
}

impl Worker {
    async fn run(mut self) {
        let end = self.run_loop().await;
        self.queue.close();
        self.sc_queue.close();
        self.set_state(end);
        tracing::debug!(target: TARGET, state = ?end, "live danmaku worker stopped");
    }

    async fn run_loop(&mut self) -> ConnState {
        let connector = if self.cfg.tls {
            match tls_connector() {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(target: TARGET, error = %e, "TLS setup failed");
                    return ConnState::Failed;
                }
            }
        } else {
            Connector::Plain
        };
        let mut failures = 0u32;
        let mut info: Option<DanmuInfo> = None;
        let mut next_host = 0usize;
        loop {
            if info.as_ref().is_none_or(|i| next_host >= i.hosts.len()) {
                info = None;
                let fetch = self.client.live_danmu_info(self.room_id);
                match or_cancel(&self.cancel, fetch).await {
                    None => return ConnState::Cancelled,
                    Some(Ok(i)) => {
                        info = Some(i);
                        next_host = 0;
                    }
                    Some(Err(e)) => {
                        tracing::warn!(target: TARGET, error = %e, "getDanmuInfo failed");
                        // Risk control: retrying only digs deeper. `-799` asks
                        // callers not to retry; HTTP 412 is a sticky cooldown.
                        if matches!(
                            e,
                            bili_api::Error::RiskVerification { .. }
                                | bili_api::Error::RateLimited { .. }
                                | bili_api::Error::Blocked { .. }
                        ) {
                            return ConnState::Failed;
                        }
                    }
                }
            }
            if let Some(i) = &info {
                let idx = next_host;
                next_host += 1;
                match self.session(i, idx, &connector).await {
                    SessionEnd::Cancelled => return ConnState::Cancelled,
                    SessionEnd::Closed {
                        stable,
                        auth_rejected,
                    } => {
                        if stable {
                            failures = 0;
                        }
                        if auth_rejected {
                            // The token may be stale: fetch a new one.
                            info = None;
                        }
                    }
                }
            }
            failures += 1;
            let Some(delay) = self.cfg.backoff.get(failures as usize - 1).copied() else {
                tracing::warn!(target: TARGET, failures, "live danmaku retry budget exhausted");
                return ConnState::Failed;
            };
            self.stats.reconnects += 1;
            self.set_state(ConnState::Reconnecting(failures));
            if or_cancel(&self.cancel, tokio::time::sleep(delay))
                .await
                .is_none()
            {
                return ConnState::Cancelled;
            }
        }
    }

    async fn session(&mut self, info: &DanmuInfo, idx: usize, connector: &Connector) -> SessionEnd {
        let closed = SessionEnd::Closed {
            stable: false,
            auth_rejected: false,
        };
        let mut ws = match self.connect(info, idx, connector).await {
            Connect::Cancelled => return SessionEnd::Cancelled,
            Connect::Failed => return closed,
            Connect::Open(ws) => *ws,
        };
        match send_packet(&self.cancel, &mut ws, op::AUTH, &self.auth_body(info)).await {
            Sent::Ok => {}
            Sent::Cancelled => return SessionEnd::Cancelled,
            Sent::Failed(kind) => {
                tracing::warn!(target: TARGET, host = idx, kind, "auth send failed");
                return closed;
            }
        }

        let started = Instant::now();
        let mut connected_at: Option<Instant> = None;
        let mut last_rx = started;
        let mut auth_rejected = false;
        let mut heartbeat = tokio::time::interval(self.cfg.heartbeat_interval);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let cancel = self.cancel.clone();
        loop {
            let deadline = match connected_at {
                None => started + self.cfg.auth_timeout,
                Some(_) => last_rx + self.cfg.read_timeout,
            };
            tokio::select! {
                biased;
                () = cancelled(&cancel) => {
                    // Best effort close frame; the socket is dropped either way.
                    let _ = tokio::time::timeout(CLOSE_TIMEOUT, ws.close(None)).await;
                    return SessionEnd::Cancelled;
                }
                _ = heartbeat.tick(), if connected_at.is_some() => {
                    match send_packet(&cancel, &mut ws, op::HEARTBEAT, &[]).await {
                        Sent::Ok => {}
                        // The cancel branch above closes the socket next turn.
                        Sent::Cancelled => continue,
                        Sent::Failed(kind) => {
                            tracing::warn!(target: TARGET, host = idx, kind, "heartbeat send failed");
                            break;
                        }
                    }
                }
                () = tokio::time::sleep_until(deadline.into()) => {
                    let what = if connected_at.is_some() { "read timeout" } else { "auth reply timeout" };
                    tracing::warn!(target: TARGET, host = idx, "live danmaku {what}");
                    break;
                }
                msg = ws.next() => match msg {
                    Some(Ok(Message::Binary(data))) => {
                        last_rx = Instant::now();
                        match self.handle_frame(&data, last_rx) {
                            AuthReply::None => {}
                            AuthReply::Ok => {
                                if connected_at.is_none() {
                                    connected_at = Some(last_rx);
                                    self.stats.auth_ok += 1;
                                    // First heartbeat right away, then every interval.
                                    heartbeat.reset_immediately();
                                    tracing::info!(target: TARGET, host = idx, "live danmaku connected");
                                    self.state = ConnState::Connected;
                                }
                            }
                            AuthReply::Rejected => {
                                tracing::warn!(target: TARGET, host = idx, "live danmaku auth rejected");
                                auth_rejected = true;
                            }
                        }
                        self.publish();
                        if auth_rejected {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => {
                        tracing::info!(target: TARGET, host = idx, "live danmaku closed by server");
                        break;
                    }
                    // Ping / pong / text still prove the connection is alive;
                    // tungstenite answers pings itself.
                    Some(Ok(_)) => last_rx = Instant::now(),
                    Some(Err(e)) => {
                        tracing::warn!(target: TARGET, host = idx, kind = ws_error_kind(&e), "live danmaku read failed");
                        break;
                    }
                }
            }
        }
        SessionEnd::Closed {
            stable: connected_at.is_some_and(|t| t.elapsed() >= self.cfg.stable_after),
            auth_rejected,
        }
    }

    async fn connect(&self, info: &DanmuInfo, idx: usize, connector: &Connector) -> Connect {
        let host = &info.hosts[idx];
        let (scheme, port) = if self.cfg.tls {
            ("wss", host.wss_port)
        } else {
            ("ws", host.ws_port)
        };
        if port == 0 {
            tracing::warn!(target: TARGET, host = idx, "danmaku host has no port for {scheme}");
            return Connect::Failed;
        }
        let Ok(mut request) = format!("{scheme}://{}:{port}/sub", host.host).into_client_request()
        else {
            tracing::warn!(target: TARGET, host = idx, "invalid danmaku host");
            return Connect::Failed;
        };
        let headers = request.headers_mut();
        if let Ok(ua) = HeaderValue::from_str(&self.client.config().user_agent) {
            headers.insert("User-Agent", ua);
        }
        headers.insert("Origin", HeaderValue::from_static(ORIGIN));
        let ws_cfg = WebSocketConfig::default()
            .max_message_size(Some(MAX_WS_MESSAGE))
            .max_frame_size(Some(MAX_WS_MESSAGE));
        let connect = tokio::time::timeout(
            self.cfg.connect_timeout,
            tokio_tungstenite::connect_async_tls_with_config(
                request,
                Some(ws_cfg),
                true,
                Some(connector.clone()),
            ),
        );
        match or_cancel(&self.cancel, connect).await {
            None => Connect::Cancelled,
            Some(Err(_elapsed)) => {
                tracing::warn!(target: TARGET, host = idx, "live danmaku connect timeout");
                Connect::Failed
            }
            Some(Ok(Err(e))) => {
                tracing::warn!(target: TARGET, host = idx, kind = ws_error_kind(&e), "live danmaku connect failed");
                Connect::Failed
            }
            Some(Ok(Ok((ws, _response)))) => Connect::Open(Box::new(ws)),
        }
    }

    /// The auth JSON. Holds the token: never log it.
    fn auth_body(&self, info: &DanmuInfo) -> Vec<u8> {
        let mut v = serde_json::json!({
            "uid": info.uid,
            "roomid": self.room_id,
            "protover": 3,
            "platform": "web",
            "type": 2,
            "key": info.token.expose(),
        });
        if let Some(buvid) = &info.buvid {
            v["buvid"] = serde_json::Value::from(buvid.expose());
        }
        // Serializing a `Value` cannot fail.
        serde_json::to_vec(&v).unwrap_or_default()
    }

    /// Decodes one frame, updates counters and pushes its events in one batch.
    fn handle_frame(&mut self, frame: &[u8], received: Instant) -> AuthReply {
        let stats = &mut self.stats;
        let max_names = self.cfg.max_cmd_names;
        stats.frames += 1;
        let mut events = Vec::new();
        let mut scs = Vec::new();
        let mut auth = AuthReply::None;
        let result = packet::decode_frame(frame, &mut |p| {
            stats.packets += 1;
            match p.wrapper {
                Some(proto::ZLIB) => stats.zlib_packets += 1,
                Some(proto::BROTLI) => stats.brotli_packets += 1,
                _ => {}
            }
            match p.op {
                op::MESSAGE => match command::project(p.body, received) {
                    Projected::Online(count) => {
                        self.audience.send_if_modified(|audience| {
                            if audience.online == Some(count) {
                                return false;
                            }
                            audience.online = Some(count);
                            true
                        });
                    }
                    Projected::Watched(count) => {
                        self.audience.send_if_modified(|audience| {
                            if audience.watched == Some(count) {
                                return false;
                            }
                            audience.watched = Some(count);
                            true
                        });
                    }
                    Projected::Ignored => {}
                    Projected::Danmaku(ev) => {
                        stats.danmaku += 1;
                        events.push(ev);
                    }
                    Projected::SuperChat(ev) => {
                        stats.super_chats += 1;
                        scs.push(ev);
                    }
                    Projected::Other(name) => count_cmd(stats, name, max_names),
                    Projected::UnsupportedMode => stats.danmaku_unsupported_mode += 1,
                    Projected::Malformed => stats.malformed_messages += 1,
                },
                op::HEARTBEAT_REPLY => {
                    stats.heartbeat_replies += 1;
                    if let Some(pop) = packet::heartbeat_popularity(p.body) {
                        stats.popularity = Some(pop);
                    }
                }
                op::AUTH_REPLY => auth = auth_reply(p.body),
                _ => stats.other_ops += 1,
            }
        });
        if let Err(e) = result {
            stats.decode_errors += 1;
            tracing::debug!(target: TARGET, kind = e.category(), "live danmaku frame decode error");
        }
        if !events.is_empty() {
            self.queue.push_batch(events);
        }
        if !scs.is_empty() {
            self.sc_queue.push_batch(scs);
        }
        auth
    }

    fn set_state(&mut self, state: ConnState) {
        if state != ConnState::Connected {
            self.audience.send_if_modified(|audience| {
                if *audience == LiveAudience::default() {
                    return false;
                }
                *audience = LiveAudience::default();
                true
            });
        }
        self.state = state;
        self.publish();
    }

    fn publish(&mut self) {
        self.stats.dropped = self.queue.dropped();
        let status = LiveDanmakuStatus {
            state: self.state,
            stats: self.stats.clone(),
        };
        self.status.send_replace(status);
    }
}

fn count_cmd(stats: &mut LiveDanmakuStats, name: String, max_names: usize) {
    if let Some(n) = stats.unknown_cmds.get_mut(&name) {
        *n += 1;
    } else if stats.unknown_cmds.len() < max_names {
        stats.unknown_cmds.insert(name, 1);
    } else {
        stats.unknown_cmds_overflow += 1;
    }
}

fn auth_reply(body: &[u8]) -> AuthReply {
    #[derive(serde::Deserialize)]
    struct Reply {
        code: i64,
    }
    match serde_json::from_slice::<Reply>(body) {
        Ok(Reply { code: 0 }) => AuthReply::Ok,
        _ => AuthReply::Rejected,
    }
}

/// Same TLS policy as reqwest's default client: rustls with aws-lc-rs and
/// the platform verifier.
fn tls_connector() -> Result<Connector, rustls::Error> {
    use rustls_platform_verifier::BuilderVerifierExt;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_platform_verifier()?
        .with_no_client_auth();
    Ok(Connector::Rustls(Arc::new(config)))
}

/// Error category for logs; tungstenite's own `Display` can carry URLs.
fn ws_error_kind(e: &tungstenite::Error) -> &'static str {
    use tungstenite::Error as E;
    match e {
        E::ConnectionClosed | E::AlreadyClosed => "closed",
        E::Io(_) => "io",
        E::Tls(_) => "tls",
        E::Capacity(_) => "capacity",
        E::Protocol(_) => "protocol",
        E::WriteBufferFull(_) => "write_buffer_full",
        E::Utf8(_) => "utf8",
        E::AttackAttempt => "attack_attempt",
        E::Url(_) => "url",
        E::Http(_) => "http_status",
        E::HttpFormat(_) => "http_format",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::command::tests::danmu_json;
    use crate::packet::encode_with;
    use crate::packet::tests::{brotli_compress, zlib};
    use bili_api::ClientConfig;
    use serde_json::{Value, json};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    const TOKEN: &str = "fixture-ws-token";
    const ROOM: u64 = 7734200;
    const WAIT: Duration = Duration::from_secs(5);

    type ServerWs = WebSocketStream<TcpStream>;

    /// Local websocket server; `script(conn_index, ws)` runs per connection.
    struct FakeServer {
        port: u16,
        conns: Arc<AtomicUsize>,
    }

    async fn fake_server<F, Fut>(script: F) -> FakeServer
    where
        F: Fn(usize, ServerWs) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let port = listener.local_addr().expect("addr").port();
        let conns = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&conns);
        let script = Arc::new(script);
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let n = counter.fetch_add(1, Ordering::SeqCst);
                let script = Arc::clone(&script);
                tokio::spawn(async move {
                    if let Ok(ws) = tokio_tungstenite::accept_async(tcp).await {
                        script(n, ws).await;
                    }
                });
            }
        });
        FakeServer { port, conns }
    }

    impl FakeServer {
        fn conns(&self) -> usize {
            self.conns.load(Ordering::SeqCst)
        }
    }

    /// A port with nothing listening.
    async fn dead_port() -> u16 {
        let l = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        l.local_addr().expect("addr").port()
    }

    async fn read_packet(ws: &mut ServerWs) -> Option<(u32, Vec<u8>)> {
        loop {
            match ws.next().await? {
                Ok(Message::Binary(b)) => {
                    let mut out = None;
                    decode_frame_one(&b, &mut out);
                    return out;
                }
                Ok(Message::Close(_)) | Err(_) => return None,
                Ok(_) => {}
            }
        }
    }

    fn decode_frame_one(frame: &[u8], out: &mut Option<(u32, Vec<u8>)>) {
        packet::decode_frame(frame, &mut |p| {
            if out.is_none() {
                *out = Some((p.op, p.body.to_vec()));
            }
        })
        .expect("client packet");
    }

    async fn expect_auth(ws: &mut ServerWs) -> Value {
        let (op_code, body) = read_packet(ws).await.expect("auth packet");
        assert_eq!(op_code, op::AUTH);
        serde_json::from_slice(&body).expect("auth json")
    }

    async fn send(ws: &mut ServerWs, frame: Vec<u8>) {
        // The client may already be gone in reconnect tests.
        let _ = ws.send(Message::Binary(frame.into())).await;
    }

    fn auth_reply(code: i64) -> Vec<u8> {
        encode_with(
            op::AUTH_REPLY,
            proto::RAW,
            json!({"code": code}).to_string().as_bytes(),
        )
    }

    fn msg(v: &Value) -> Vec<u8> {
        encode_with(op::MESSAGE, proto::JSON, v.to_string().as_bytes())
    }

    fn dm(text: &str) -> Vec<u8> {
        msg(&danmu_json(text, 1, 0xFF_FFFF, 1_761_000_000_000))
    }

    /// Answers heartbeats with a popularity value until the client leaves.
    async fn serve_heartbeats(ws: &mut ServerWs, popularity: u32, seen: &AtomicUsize) {
        while let Some((op_code, _)) = read_packet(ws).await {
            if op_code == op::HEARTBEAT {
                seen.fetch_add(1, Ordering::SeqCst);
                send(
                    ws,
                    encode_with(op::HEARTBEAT_REPLY, proto::RAW, &popularity.to_be_bytes()),
                )
                .await;
            }
        }
    }

    fn host(port: u16) -> Value {
        json!({"host": "127.0.0.1", "port": 2243, "wss_port": 443, "ws_port": port})
    }

    async fn mount_nav(server: &MockServer) {
        Mock::given(method("GET"))
            .and(path("/x/web-interface/nav"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": -101, "message": "账号未登录",
                "data": {"isLogin": false, "wbi_img": {
                    "img_url": "https://i0.hdslb.com/bfs/wbi/7cd084941338484aae1ad9425b84077c.png",
                    "sub_url": "https://i0.hdslb.com/bfs/wbi/4932caff0ff746eab6f01bf08b70ac45.png"
                }}
            })))
            .mount(server)
            .await;
    }

    async fn mock_api(hosts: Vec<Value>) -> MockServer {
        let server = MockServer::start().await;
        mount_nav(&server).await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v1/index/getDanmuInfo"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "message": "0",
                "data": {"token": TOKEN, "host_list": hosts}
            })))
            .mount(&server)
            .await;
        server
    }

    async fn info_requests(api: &MockServer) -> usize {
        api.received_requests()
            .await
            .unwrap_or_default()
            .iter()
            .filter(|r| r.url.path().ends_with("getDanmuInfo"))
            .count()
    }

    fn client(api: &MockServer) -> Client {
        Client::new(ClientConfig {
            api_base: api.uri(),
            live_api_base: api.uri(),
            www_base: api.uri(),
            passport_base: api.uri(),
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client")
    }

    fn cfg() -> LiveDanmakuConfig {
        LiveDanmakuConfig {
            tls: false,
            heartbeat_interval: Duration::from_secs(10),
            read_timeout: Duration::from_secs(5),
            connect_timeout: Duration::from_secs(2),
            auth_timeout: Duration::from_secs(2),
            backoff: vec![Duration::from_millis(10); 4],
            stable_after: Duration::from_secs(20),
            ..LiveDanmakuConfig::default()
        }
    }

    fn spawn(api: &MockServer, cfg: LiveDanmakuConfig) -> (LiveDanmakuHandle, EventQueue) {
        let (h, q, _sc) = spawn_with_sc(api, cfg);
        (h, q)
    }

    fn spawn_with_sc(
        api: &MockServer,
        cfg: LiveDanmakuConfig,
    ) -> (LiveDanmakuHandle, EventQueue, EventQueue<LiveScEvent>) {
        LiveDanmaku::spawn(&tokio::runtime::Handle::current(), client(api), ROOM, cfg)
    }

    async fn wait_status(
        h: &LiveDanmakuHandle,
        what: &str,
        pred: impl FnMut(&LiveDanmakuStatus) -> bool,
    ) -> LiveDanmakuStatus {
        let mut rx = h.status();
        let r =
            tokio::time::timeout(WAIT, async { rx.wait_for(pred).await.map(|s| s.clone()) }).await;
        match r {
            Ok(Ok(s)) => s,
            _ => panic!("timed out waiting for {what}: {:?}", *h.status().borrow()),
        }
    }

    async fn wait_until(what: &str, mut cond: impl FnMut() -> bool) {
        let start = Instant::now();
        while !cond() {
            assert!(start.elapsed() < WAIT, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn audience_worker() -> (Worker, watch::Receiver<LiveAudience>) {
        let (status, _) = watch::channel(LiveDanmakuStatus {
            state: ConnState::Connected,
            stats: LiveDanmakuStats::default(),
        });
        let (_cancel, cancel_rx) = watch::channel(false);
        let (audience, rx) = watch::channel(LiveAudience::default());
        let worker = Worker {
            client: Client::new(ClientConfig {
                persist_session: false,
                ..ClientConfig::default()
            })
            .expect("client"),
            room_id: ROOM,
            cfg: cfg(),
            queue: EventQueue::new(8),
            sc_queue: EventQueue::with_capacity(8),
            status,
            audience,
            cancel: cancel_rx,
            state: ConnState::Connected,
            stats: LiveDanmakuStats::default(),
        };
        (worker, rx)
    }

    fn online_count(count: u64) -> Vec<u8> {
        msg(&json!({"cmd": "ONLINE_RANK_COUNT", "data": {
            "count": 42, "online_count": count, "online_count_text": "1万+"
        }}))
    }

    fn watched_count(count: u64) -> Vec<u8> {
        msg(&json!({"cmd": "WATCHED_CHANGE", "data": {"num": count}}))
    }

    #[tokio::test]
    async fn audience_channel_merges_independent_fields_and_coalesces_counts() {
        let (mut worker, mut rx) = audience_worker();
        assert_eq!(*rx.borrow_and_update(), LiveAudience::default());
        worker.handle_frame(&online_count(0), Instant::now());
        assert!(rx.has_changed().expect("open"));
        assert_eq!(
            *rx.borrow_and_update(),
            LiveAudience {
                online: Some(0),
                watched: None
            }
        );
        worker.handle_frame(&watched_count(0), Instant::now());
        assert_eq!(
            *rx.borrow_and_update(),
            LiveAudience {
                online: Some(0),
                watched: Some(0)
            }
        );
        worker.handle_frame(&online_count(0), Instant::now());
        worker.handle_frame(&watched_count(0), Instant::now());
        assert!(
            !rx.has_changed().expect("open"),
            "duplicate counts must not wake consumers"
        );
        worker.handle_frame(&online_count(137), Instant::now());
        assert_eq!(
            *rx.borrow_and_update(),
            LiveAudience {
                online: Some(137),
                watched: Some(0)
            }
        );
        worker.handle_frame(&watched_count(12_345), Instant::now());
        assert_eq!(
            *rx.borrow_and_update(),
            LiveAudience {
                online: Some(137),
                watched: Some(12_345)
            }
        );
        worker.handle_frame(&online_count(11_072), Instant::now());
        worker.handle_frame(&watched_count(12_346), Instant::now());
        assert_eq!(
            *rx.borrow_and_update(),
            LiveAudience {
                online: Some(11_072),
                watched: Some(12_346)
            },
            "slow consumers see the latest values of both fields without a 9999 cap"
        );
        worker.handle_frame(&online_count(11_199), Instant::now());
        assert_eq!(
            *rx.borrow_and_update(),
            LiveAudience {
                online: Some(11_199),
                watched: Some(12_346)
            }
        );
        worker.handle_frame(&online_count(11_199), Instant::now());
        worker.handle_frame(&watched_count(12_346), Instant::now());
        assert!(!rx.has_changed().expect("open"));
        assert!(
            worker.queue.drain().is_empty() && worker.sc_queue.drain().is_empty(),
            "audience updates must not enter drawing queues"
        );
    }

    #[tokio::test]
    async fn audience_ignores_legacy_counts_corrupt_fields_and_unrelated_traffic() {
        let (mut worker, mut rx) = audience_worker();
        worker.handle_frame(&online_count(137), Instant::now());
        worker.handle_frame(&watched_count(500), Instant::now());
        let expected = *rx.borrow_and_update();
        for data in [
            json!({"count": 77}),
            json!({}),
            json!({"online_count_text": "1万+"}),
        ] {
            worker.handle_frame(
                &msg(&json!({"cmd": "ONLINE_RANK_COUNT", "data": data})),
                Instant::now(),
            );
        }
        assert_eq!(
            worker.stats.malformed_messages, 0,
            "legacy fields are ignored, not corrupt"
        );
        assert!(!worker.stats.unknown_cmds.contains_key("ONLINE_RANK_COUNT"));
        for value in [
            json!(-1),
            json!(1.5),
            json!("137"),
            json!(null),
            json!(true),
            json!({}),
            json!([]),
        ] {
            worker.handle_frame(&msg(&json!({"cmd": "ONLINE_RANK_COUNT", "data": {"online_count": value, "count": 77}})), Instant::now());
            assert!(
                !rx.has_changed().expect("open"),
                "invalid counts must not wake consumers"
            );
            assert_eq!(*rx.borrow(), expected);
        }
        worker.handle_frame(
            &msg(&json!({"cmd": "ONLINE_RANK_COUNT", "data": null})),
            Instant::now(),
        );
        worker.handle_frame(&msg(&json!({"cmd": "ONLINE_RANK_COUNT"})), Instant::now());
        worker.handle_frame(
            &msg(&json!({"cmd": "WATCHED_CHANGE", "data": {"num": -1}})),
            Instant::now(),
        );
        worker.handle_frame(
            &encode_with(
                op::MESSAGE,
                proto::JSON,
                br#"{"cmd":"ONLINE_RANK_COUNT","data":{"online_count":}}"#,
            ),
            Instant::now(),
        );
        worker.handle_frame(&dm("ordinary traffic"), Instant::now());
        worker.handle_frame(
            &encode_with(op::HEARTBEAT_REPLY, proto::RAW, &4321u32.to_be_bytes()),
            Instant::now(),
        );
        assert_eq!(worker.stats.malformed_messages, 11);
        assert_eq!(worker.stats.popularity, Some(4321));
        assert_eq!(worker.queue.drain().len(), 1);
        assert!(
            !rx.has_changed().expect("open"),
            "heartbeat and danmaku must not wake audience consumers"
        );
        assert_eq!(*rx.borrow(), expected);
    }

    #[tokio::test]
    async fn audience_clears_both_fields_on_disconnect_and_accepts_new_session_counts() {
        let (mut worker, mut rx) = audience_worker();
        for state in [
            ConnState::Connecting,
            ConnState::Reconnecting(1),
            ConnState::Failed,
            ConnState::Cancelled,
        ] {
            worker.handle_frame(&online_count(11_072), Instant::now());
            worker.handle_frame(&watched_count(29_210), Instant::now());
            rx.borrow_and_update();
            worker.set_state(state);
            assert!(rx.has_changed().expect("open"));
            assert_eq!(
                *rx.borrow_and_update(),
                LiveAudience::default(),
                "disconnect {state:?}"
            );
            worker.set_state(state);
            assert!(
                !rx.has_changed().expect("open"),
                "clearing unknown counts is silent"
            );
            worker.set_state(ConnState::Connected);
            assert!(
                !rx.has_changed().expect("open"),
                "reconnect waits for new count messages"
            );
        }
        worker.handle_frame(&online_count(7), Instant::now());
        assert_eq!(
            *rx.borrow_and_update(),
            LiveAudience {
                online: Some(7),
                watched: None
            }
        );
        worker.handle_frame(&watched_count(9), Instant::now());
        assert_eq!(
            *rx.borrow_and_update(),
            LiveAudience {
                online: Some(7),
                watched: Some(9)
            }
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn audience_uses_the_existing_websocket_and_handle_subscription() {
        let server = fake_server(|_, mut ws| async move {
            expect_auth(&mut ws).await;
            send(&mut ws, auth_reply(0)).await;
            let mut frame = online_count(137);
            frame.extend(watched_count(29_210));
            send(
                &mut ws,
                encode_with(op::MESSAGE, proto::BROTLI, &brotli_compress(&frame)),
            )
            .await;
            serve_heartbeats(&mut ws, 1, &AtomicUsize::new(0)).await;
        })
        .await;
        let api = mock_api(vec![host(server.port)]).await;
        let (handle, queue, sc_queue) = spawn_with_sc(&api, cfg());
        let mut rx = handle.audience();
        let expected = LiveAudience {
            online: Some(137),
            watched: Some(29_210),
        };
        tokio::time::timeout(WAIT, rx.wait_for(|audience| *audience == expected))
            .await
            .expect("count delivery")
            .expect("open");
        assert_eq!(server.conns(), 1);
        assert!(queue.drain().is_empty() && sc_queue.drain().is_empty());
        handle.cancel();
        handle.join().await;
        assert_eq!(
            *rx.borrow_and_update(),
            LiveAudience::default(),
            "worker shutdown clears the subscription"
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn auth_heartbeat_and_all_protocol_versions() {
        let auth_seen: Arc<Mutex<Option<Value>>> = Arc::default();
        let heartbeats = Arc::new(AtomicUsize::new(0));
        let closed_by_client = Arc::new(AtomicUsize::new(0));
        let (a, hb, closed) = (
            Arc::clone(&auth_seen),
            Arc::clone(&heartbeats),
            Arc::clone(&closed_by_client),
        );
        let server = fake_server(move |_, mut ws| {
            let (a, hb, closed) = (Arc::clone(&a), Arc::clone(&hb), Arc::clone(&closed));
            async move {
                let auth = expect_auth(&mut ws).await;
                *a.lock().expect("lock") = Some(auth);
                send(&mut ws, auth_reply(0)).await;
                // protover 3: two danmaku and an unknown command.
                let mut run = dm("b1");
                run.extend(dm("b2"));
                run.extend(msg(&json!({"cmd": "INTERACT_WORD_V2", "data": {}})));
                send(
                    &mut ws,
                    encode_with(op::MESSAGE, proto::BROTLI, &brotli_compress(&run)),
                )
                .await;
                // protover 2: one danmaku and another unknown command.
                let mut run = dm("z1");
                run.extend(msg(&json!({"cmd": "LIKE_INFO_V3_UPDATE"})));
                send(&mut ws, encode_with(op::MESSAGE, proto::ZLIB, &zlib(&run))).await;
                // protover 0, two packets in one frame, one with mode 7.
                let mut frame = dm("p1");
                frame.extend(msg(&danmu_json("adv", 7, 0, 1)));
                send(&mut ws, frame).await;
                // Corrupt compressed body, then the connection keeps going.
                send(
                    &mut ws,
                    encode_with(op::MESSAGE, proto::ZLIB, b"\x00garbage"),
                )
                .await;
                send(&mut ws, dm("after")).await;
                serve_heartbeats(&mut ws, 4321, &hb).await;
                closed.fetch_add(1, Ordering::SeqCst);
            }
        })
        .await;
        let api = mock_api(vec![host(server.port)]).await;
        let (h, q) = spawn(
            &api,
            LiveDanmakuConfig {
                heartbeat_interval: Duration::from_millis(40),
                ..cfg()
            },
        );
        let st = wait_status(&h, "events and heartbeats", |s| {
            s.stats.danmaku >= 5 && s.stats.heartbeat_replies >= 2
        })
        .await;
        assert_eq!(st.state, ConnState::Connected);
        let auth = auth_seen.lock().expect("lock").clone().expect("auth");
        assert_eq!(
            auth,
            json!({"uid": 0, "roomid": ROOM, "protover": 3, "platform": "web", "type": 2, "key": TOKEN})
        );
        let texts: Vec<_> = q.drain().into_iter().map(|e| e.text).collect();
        assert_eq!(texts, ["b1", "b2", "z1", "p1", "after"]);
        let s = &st.stats;
        assert_eq!(s.brotli_packets, 3);
        assert_eq!(s.zlib_packets, 2);
        assert_eq!(s.decode_errors, 1);
        assert_eq!(s.danmaku_unsupported_mode, 1);
        assert_eq!(s.popularity, Some(4321));
        assert_eq!(s.auth_ok, 1);
        assert_eq!(
            s.unknown_cmds,
            BTreeMap::from([
                ("INTERACT_WORD_V2".to_owned(), 1),
                ("LIKE_INFO_V3_UPDATE".to_owned(), 1)
            ])
        );
        assert!(heartbeats.load(Ordering::SeqCst) >= 2);
        assert_eq!(server.conns(), 1);

        h.cancel();
        let st = wait_status(&h, "cancelled", |s| s.state == ConnState::Cancelled).await;
        assert!(q.is_closed());
        assert_eq!(st.stats.reconnects, 0);
        wait_until("server sees close", || {
            closed_by_client.load(Ordering::SeqCst) == 1
        })
        .await;
        h.join().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn super_chats_go_to_their_own_queue() {
        use crate::command::tests::super_chat_json;
        let server = fake_server(|_, mut ws| async move {
            expect_auth(&mut ws).await;
            send(&mut ws, auth_reply(0)).await;
            let mut frame = dm("d1");
            frame.extend(msg(&super_chat_json(9, 30, "sc")));
            frame.extend(msg(
                &json!({"cmd": "SUPER_CHAT_MESSAGE_DELETE", "data": {"ids": [9]}}),
            ));
            send(&mut ws, frame).await;
            while read_packet(&mut ws).await.is_some() {}
        })
        .await;
        let api = mock_api(vec![host(server.port)]).await;
        let (h, q, sc) = spawn_with_sc(
            &api,
            LiveDanmakuConfig {
                capacity: 1,
                ..cfg()
            },
        );
        let st = wait_status(&h, "sc", |s| s.stats.super_chats == 2).await;
        assert_eq!(st.stats.danmaku, 1);
        assert!(st.stats.unknown_cmds.is_empty());
        assert_eq!(q.drain().len(), 1);
        assert_eq!(sc.capacity(), SC_CAPACITY);
        let got = sc.drain();
        assert!(
            matches!(&got[..], [LiveScEvent::Add(a), LiveScEvent::Delete(d)] if a.id == 9 && d == &[9])
        );
        h.cancel();
        wait_status(&h, "cancelled", |s| s.state == ConnState::Cancelled).await;
        assert!(sc.is_closed());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reconnect_cycles_hosts_then_refetches_token_then_fails() {
        let script = |_, mut ws: ServerWs| async move {
            expect_auth(&mut ws).await;
            send(&mut ws, auth_reply(0)).await;
            // Server-side disconnect right after auth.
            drop(ws);
        };
        let a = fake_server(script).await;
        let b = fake_server(script).await;
        let api = mock_api(vec![host(a.port), host(b.port)]).await;
        let (h, q) = spawn(&api, cfg());
        let st = wait_status(&h, "failed", |s| s.state == ConnState::Failed).await;
        // A, B, refetch, A, B, refetch, A → budget of 4 exhausted.
        assert_eq!((a.conns(), b.conns()), (3, 2));
        assert_eq!(info_requests(&api).await, 3);
        assert_eq!(st.stats.reconnects, 4);
        assert_eq!(st.stats.auth_ok, 5);
        assert!(q.is_closed());
        h.join().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unreachable_hosts_and_api_errors_use_the_budget() {
        let api = mock_api(vec![host(dead_port().await)]).await;
        let (h, _q) = spawn(&api, cfg());
        let st = wait_status(&h, "failed", |s| s.state.is_terminal()).await;
        assert_eq!(st.state, ConnState::Failed);
        assert_eq!(st.stats.reconnects, 4);

        let api = MockServer::start().await;
        mount_nav(&api).await;
        Mock::given(method("GET"))
            .and(path("/xlive/web-room/v1/index/getDanmuInfo"))
            .respond_with(ResponseTemplate::new(500))
            .expect(5)
            .mount(&api)
            .await;
        let (h, _q) = spawn(&api, cfg());
        let st = wait_status(&h, "failed", |s| s.state.is_terminal()).await;
        assert_eq!(st.state, ConnState::Failed);
        h.join().await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn risk_control_errors_fail_without_retry() {
        for resp in [
            ResponseTemplate::new(200).set_body_json(json!({"code": -799, "message": "x"})),
            ResponseTemplate::new(412).set_body_string("<html>blocked</html>"),
        ] {
            let api = MockServer::start().await;
            mount_nav(&api).await;
            Mock::given(method("GET"))
                .and(path("/xlive/web-room/v1/index/getDanmuInfo"))
                .respond_with(resp)
                .expect(1)
                .mount(&api)
                .await;
            let (h, q) = spawn(&api, cfg());
            let st = wait_status(&h, "failed", |s| s.state.is_terminal()).await;
            assert_eq!(st.state, ConnState::Failed);
            assert_eq!(st.stats.reconnects, 0);
            assert!(q.is_closed());
            h.join().await;
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn stable_sessions_reset_the_budget() {
        let server = fake_server(|_, mut ws| async move {
            expect_auth(&mut ws).await;
            send(&mut ws, auth_reply(0)).await;
            // Well past `stable_after` so a slow scheduler cannot make a
            // session look unstable.
            tokio::time::sleep(Duration::from_millis(150)).await;
        })
        .await;
        let api = mock_api(vec![host(server.port)]).await;
        let (h, _q) = spawn(
            &api,
            LiveDanmakuConfig {
                backoff: vec![Duration::from_millis(5)],
                stable_after: Duration::from_millis(20),
                ..cfg()
            },
        );
        // With a budget of one retry, four sessions are only possible if
        // every stable session resets it.
        let st = wait_status(&h, "four sessions", |s| s.stats.auth_ok >= 4).await;
        assert_ne!(st.state, ConnState::Failed);
        assert!(server.conns() >= 4);
        h.cancel();
        wait_status(&h, "cancelled", |s| s.state == ConnState::Cancelled).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn silent_server_hits_read_timeout() {
        let server = fake_server(|_, mut ws| async move {
            expect_auth(&mut ws).await;
            send(&mut ws, auth_reply(0)).await;
            // Read (and ignore heartbeats) but never answer.
            while read_packet(&mut ws).await.is_some() {}
        })
        .await;
        let api = mock_api(vec![host(server.port)]).await;
        let (h, _q) = spawn(
            &api,
            LiveDanmakuConfig {
                read_timeout: Duration::from_millis(100),
                ..cfg()
            },
        );
        wait_status(&h, "reconnect", |s| s.stats.auth_ok >= 2).await;
        assert!(server.conns() >= 2);
        h.cancel();
        wait_status(&h, "cancelled", |s| s.state == ConnState::Cancelled).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn missing_or_rejected_auth_reply() {
        // No reply at all: auth timeout, then the next attempt.
        let server = fake_server(|_, mut ws| async move {
            expect_auth(&mut ws).await;
            while read_packet(&mut ws).await.is_some() {}
        })
        .await;
        let api = mock_api(vec![host(server.port)]).await;
        let (h, _q) = spawn(
            &api,
            LiveDanmakuConfig {
                auth_timeout: Duration::from_millis(80),
                ..cfg()
            },
        );
        wait_until("second attempt", || server.conns() >= 2).await;
        assert_eq!(h.status().borrow().stats.auth_ok, 0);
        drop(h);

        // Rejected: the token is refetched before trying any other host.
        let a = fake_server(|_, mut ws| async move {
            expect_auth(&mut ws).await;
            send(&mut ws, auth_reply(-101)).await;
            while read_packet(&mut ws).await.is_some() {}
        })
        .await;
        let b = fake_server(|_, mut ws| async move {
            expect_auth(&mut ws).await;
        })
        .await;
        let api = mock_api(vec![host(a.port), host(b.port)]).await;
        let (h, _q) = spawn(&api, cfg());
        wait_until("a twice", || a.conns() >= 2).await;
        assert_eq!(b.conns(), 0);
        assert!(info_requests(&api).await >= 2);
        h.cancel();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn flood_through_worker_is_bounded() {
        const N: usize = 2000;
        let server = fake_server(|_, mut ws| async move {
            expect_auth(&mut ws).await;
            send(&mut ws, auth_reply(0)).await;
            let mut run = Vec::new();
            for i in 0..N {
                run.extend(dm(&i.to_string()));
            }
            send(
                &mut ws,
                encode_with(op::MESSAGE, proto::BROTLI, &brotli_compress(&run)),
            )
            .await;
            while read_packet(&mut ws).await.is_some() {}
        })
        .await;
        let api = mock_api(vec![host(server.port)]).await;
        let (h, q) = spawn(
            &api,
            LiveDanmakuConfig {
                capacity: 64,
                ..cfg()
            },
        );
        let st = wait_status(&h, "flood", |s| s.stats.danmaku == N as u64).await;
        assert_eq!(st.stats.dropped, (N - 64) as u64);
        assert_eq!(q.len(), 64);
        let got = q.drain();
        assert_eq!(got.first().map(|e| e.text.as_str()), Some("1936"));
        assert_eq!(got.last().map(|e| e.text.as_str()), Some("1999"));
        // One frame, one receive instant.
        assert!(got.iter().all(|e| e.received == got[0].received));
        h.cancel();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropping_the_handle_stops_the_worker() {
        let closed = Arc::new(AtomicUsize::new(0));
        let c = Arc::clone(&closed);
        let server = fake_server(move |_, mut ws| {
            let c = Arc::clone(&c);
            async move {
                expect_auth(&mut ws).await;
                send(&mut ws, auth_reply(0)).await;
                while read_packet(&mut ws).await.is_some() {}
                c.fetch_add(1, Ordering::SeqCst);
            }
        })
        .await;
        let api = mock_api(vec![host(server.port)]).await;
        let (h, q) = spawn(&api, cfg());
        let mut status = h.status();
        wait_status(&h, "connected", |s| s.state == ConnState::Connected).await;
        drop(h);
        tokio::time::timeout(WAIT, status.wait_for(|s| s.state == ConnState::Cancelled))
            .await
            .expect("cancel on drop")
            .expect("status");
        tokio::time::timeout(WAIT, q.wait())
            .await
            .expect("queue closed");
        assert!(q.is_closed());
        wait_until("server sees close", || closed.load(Ordering::SeqCst) == 1).await;
    }

    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Capture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().expect("lock").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Process-wide capture of `bili_live` / `bili_api` logs at TRACE. Global
    /// rather than `set_default`: a thread-scoped subscriber misses events
    /// whose callsite interest another test thread cached first. Every other
    /// test in this binary that runs afterwards is scanned as well.
    fn global_capture() -> &'static Capture {
        static CAPTURE: std::sync::OnceLock<Capture> = std::sync::OnceLock::new();
        CAPTURE.get_or_init(|| {
            let capture = Capture::default();
            let writer = capture.clone();
            let subscriber = tracing_subscriber::fmt()
                // hyper / reqwest are capped at info by the app (CAPPED_TARGETS).
                .with_env_filter("bili_live=trace,bili_api=trace")
                .with_writer(move || writer.clone())
                .with_ansi(false)
                .without_time()
                .finish();
            tracing::subscriber::set_global_default(subscriber).expect("global subscriber");
            capture
        })
    }

    /// Every worker log path (connect failure, auth rejection, decode error,
    /// cancel) at TRACE: no token, host name, port or URL.
    #[test]
    fn logs_and_debug_never_carry_secrets_or_hosts() {
        let capture = global_capture();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("rt");
        let ports = rt.block_on(async {
            let rejecting = fake_server(|n, mut ws| async move {
                expect_auth(&mut ws).await;
                if n == 0 {
                    send(&mut ws, auth_reply(-101)).await;
                } else {
                    send(&mut ws, auth_reply(0)).await;
                    send(&mut ws, encode_with(op::MESSAGE, proto::BROTLI, b"bad")).await;
                }
                while read_packet(&mut ws).await.is_some() {}
            })
            .await;
            let dead = dead_port().await;
            let api = mock_api(vec![host(dead), host(rejecting.port)]).await;
            let (h, q) = spawn(&api, cfg());
            wait_status(&h, "decode error", |s| s.stats.decode_errors >= 1).await;
            let debug = [
                format!("{h:?}"),
                format!("{q:?}"),
                format!("{:?}", *h.status().borrow()),
            ];
            h.cancel();
            wait_status(&h, "cancelled", |s| s.state == ConnState::Cancelled).await;
            for d in debug {
                assert!(!d.contains(TOKEN), "{d}");
            }
            (dead, rejecting.port)
        });
        let logs = String::from_utf8(capture.0.lock().expect("lock").clone()).expect("utf8");
        assert!(logs.contains("auth rejected"), "{logs}");
        assert!(logs.contains("connect failed"), "{logs}");
        assert!(logs.contains("decode error"), "{logs}");
        for needle in [
            TOKEN.to_owned(),
            "127.0.0.1".to_owned(),
            "ws://".to_owned(),
            "/sub".to_owned(),
            ports.0.to_string(),
            ports.1.to_string(),
        ] {
            assert!(!logs.contains(&needle), "{needle} in logs:\n{logs}");
        }
    }

    #[test]
    fn auth_reply_codes() {
        assert!(super::auth_reply(br#"{"code":0}"#) == AuthReply::Ok);
        assert!(super::auth_reply(br#"{"code":-101}"#) == AuthReply::Rejected);
        assert!(super::auth_reply(b"") == AuthReply::Rejected);
    }

    #[test]
    fn tls_connector_builds() {
        assert!(matches!(tls_connector(), Ok(Connector::Rustls(_))));
    }

    #[test]
    fn cmd_name_cap() {
        let mut s = LiveDanmakuStats::default();
        for name in ["A", "B", "A", "C"] {
            count_cmd(&mut s, name.to_owned(), 2);
        }
        assert_eq!(
            s.unknown_cmds,
            BTreeMap::from([("A".into(), 2), ("B".into(), 1)])
        );
        assert_eq!(s.unknown_cmds_overflow, 1);
    }
}
