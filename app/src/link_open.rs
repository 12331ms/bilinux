//! Rich-text link routing: a clicked @ / link / timestamp in a comment or a
//! dynamic body ([`RichLink`]) opens an in-app page when one exists and the
//! system browser otherwise.
//!
//! [`route`] is the pure classification (unit-tested); [`LinkRouter`] runs
//! it against the shell's page openers. One router is built by the app
//! window and shared (`Rc`) by every comments host and dynamics grid; it
//! holds only weak shell callbacks.
//!
//! Logs carry the host of an address at most, never the URL (links may
//! carry `mid` and other identifying query parameters).

use std::cell::Cell;
use std::rc::Rc;

use bili_api::{ArticleRef, Client, ParsedInput, RichTarget, UrlKind};
use gtk4::glib;
use gtk4::prelude::*;

use crate::runtime;
use crate::vod::{self, VodRequest};

/// What a clickable rich-text run asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RichLink {
    /// An @ mention (`mid > 0`); `name` titles the space page.
    User { mid: i64, name: String },
    /// A link target from the API layer.
    Open(RichTarget),
    /// A comment timestamp (seconds): seek the current video. Only the
    /// player page's comments produce it.
    Seek(u32),
}

/// Click callback installed on rich-text widgets.
pub type LinkFn = Rc<dyn Fn(&RichLink)>;

/// Where a [`RichLink`] goes.
#[derive(Clone, PartialEq, Eq)]
pub(crate) enum Route {
    Space {
        mid: i64,
        name: String,
    },
    Search(String),
    Dynamic(String),
    Article(ArticleRef),
    /// Video, live room or short link: `vod::prepare_input_on`.
    Input(String),
    External(String),
    Seek(u32),
    /// Not an acceptable address (e.g. `javascript:`): nothing opens.
    Ignore,
}

impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Space { mid, name } => f
                .debug_struct("Space")
                .field("mid", mid)
                .field("name", name)
                .finish(),
            Self::Search(keyword) => f.debug_tuple("Search").field(keyword).finish(),
            Self::Dynamic(id) => f.debug_tuple("Dynamic").field(id).finish(),
            Self::Article(article) => f.debug_tuple("Article").field(article).finish(),
            // Reuse the API layer's URL redaction and variant names.
            Self::Input(url) => std::fmt::Debug::fmt(&UrlKind::Input(url.clone()), f),
            Self::External(url) => std::fmt::Debug::fmt(&UrlKind::External(url.clone()), f),
            Self::Seek(secs) => f.debug_tuple("Seek").field(secs).finish(),
            Self::Ignore => f.write_str("Ignore"),
        }
    }
}

/// Classify `link` (pure).
pub(crate) fn route(link: &RichLink) -> Route {
    match link {
        RichLink::User { mid, name } if *mid > 0 => Route::Space {
            mid: *mid,
            name: name.clone(),
        },
        RichLink::User { .. } => Route::Ignore,
        RichLink::Seek(secs) => Route::Seek(*secs),
        RichLink::Open(RichTarget::User(mid)) if *mid > 0 => Route::Space {
            mid: *mid,
            name: String::new(),
        },
        RichLink::Open(RichTarget::User(_)) => Route::Ignore,
        RichLink::Open(RichTarget::Pictures(_)) => Route::Ignore,
        RichLink::Open(RichTarget::Search(keyword)) => search(keyword),
        RichLink::Open(RichTarget::Url(url)) => match bili_api::classify_url(url) {
            None => Route::Ignore,
            Some(UrlKind::Input(url)) => match bili_api::parse_input(&url) {
                Some(ParsedInput::Article(article)) => Route::Article(article),
                _ => Route::Input(url),
            },
            Some(UrlKind::Space(mid)) => Route::Space {
                mid,
                name: String::new(),
            },
            Some(UrlKind::Dynamic(id)) => Route::Dynamic(id),
            Some(UrlKind::Search(keyword)) => search(&keyword),
            Some(UrlKind::External(url)) => Route::External(url),
        },
    }
}

/// Search keyword without surrounding `#` (topic links); empty → nothing.
fn search(keyword: &str) -> Route {
    let keyword = keyword.trim().trim_matches('#').trim();
    if keyword.is_empty() {
        Route::Ignore
    } else {
        Route::Search(keyword.to_owned())
    }
}

/// An in-app open failed because the address could not be resolved to
/// anything the app shows (short link failed or led somewhere unknown):
/// the browser gets the original address instead.
pub(crate) fn falls_back_to_browser(err: &anyhow::Error) -> bool {
    use bili_api::Error;
    err.chain().any(|cause| {
        matches!(
            cause.downcast_ref::<Error>(),
            Some(
                Error::Decode { op: "parse", .. }
                    | Error::Network {
                        op: "short_link",
                        ..
                    }
                    | Error::Http {
                        op: "short_link",
                        ..
                    }
            )
        )
    })
}

/// Host of an address for logs (`mailto` addresses log the scheme only).
pub(crate) fn log_host(url: &str) -> &str {
    match url.split_once("://") {
        Some((_, rest)) => {
            let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
            // Drop any `user:pass@`.
            authority.rsplit('@').next().unwrap_or_default()
        }
        None => url.split(':').next().unwrap_or_default(),
    }
}

/// Shell page openers (weak on the shell side).
pub struct LinkHooks {
    pub open_space: Rc<dyn Fn(i64, String)>,
    pub open_search: Rc<dyn Fn(String)>,
    pub open_dynamic: Rc<dyn Fn(String)>,
    pub open_article: Rc<dyn Fn(ArticleRef)>,
    pub open_prepared: Rc<dyn Fn(vod::PreparedVod) -> anyhow::Result<()>>,
    pub open_live: Rc<dyn Fn(crate::live::LiveSession) -> anyhow::Result<()>>,
    pub toast: Rc<dyn Fn(&str)>,
}

pub struct LinkRouter {
    client: Client,
    window: glib::WeakRef<gtk4::Window>,
    hooks: LinkHooks,
    /// A video / live / short link is being prepared: further input links
    /// only toast until it settles.
    opening: Cell<bool>,
    open_gen: Cell<u32>,
}

fn open_guard_valid(
    current_gen: u32,
    ticket_gen: u32,
    current_switches: u64,
    ticket_switches: u64,
) -> bool {
    current_gen == ticket_gen && current_switches == ticket_switches
}

impl LinkRouter {
    pub fn new(client: Client, window: &impl IsA<gtk4::Window>, hooks: LinkHooks) -> Rc<Self> {
        Rc::new(Self {
            client,
            window: window.upcast_ref::<gtk4::Window>().downgrade(),
            hooks,
            opening: Cell::new(false),
            open_gen: Cell::new(0),
        })
    }

    /// Discard any in-flight rich-link open across logout / guest-mode transitions.
    pub fn reset_for_identity(&self) {
        self.open_gen.set(self.open_gen.get().wrapping_add(1));
        self.opening.set(false);
    }

    /// Open `link`. A [`RichLink::Seek`] is the comments host's business
    /// and is ignored here.
    pub fn open(self: &Rc<Self>, link: &RichLink) {
        match route(link) {
            Route::Space { mid, name } => (self.hooks.open_space)(mid, name),
            Route::Search(keyword) => (self.hooks.open_search)(keyword),
            Route::Dynamic(id) => (self.hooks.open_dynamic)(id),
            Route::Article(article) => (self.hooks.open_article)(article),
            Route::Input(url) => self.open_input(url),
            Route::External(url) => self.open_external(&url),
            Route::Seek(_) => tracing::debug!("rich link: seek outside a player page ignored"),
            Route::Ignore => tracing::debug!("rich link: no usable target"),
        }
    }

    /// Same path as the list pages: `prepare_input_on`, then the shell
    /// pushes the player / live / article page.
    fn open_input(self: &Rc<Self>, url: String) {
        if self.opening.replace(true) {
            (self.hooks.toast)("正在打开…");
            return;
        }
        tracing::debug!(host = log_host(&url), "rich link: open in app");
        let ticket = self.open_gen.get();
        let switches = crate::guest_mode::switches();
        let req = VodRequest::in_app(url.clone());
        let client = self.client.clone();
        let this = Rc::downgrade(self);
        crate::open_timing::begin();
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { vod::prepare_input_on(client, &req).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.open_gen.get() == ticket {
                this.opening.set(false);
            }
            if !open_guard_valid(
                this.open_gen.get(),
                ticket,
                crate::guest_mode::switches(),
                switches,
            ) {
                return;
            }
            let opened = match result {
                Ok(Ok(vod::Opened::Vod(prepared))) => (this.hooks.open_prepared)(*prepared),
                Ok(Ok(vod::Opened::Live(session))) => (this.hooks.open_live)(*session),
                Ok(Ok(vod::Opened::Article(article))) => {
                    (this.hooks.open_article)(article);
                    Ok(())
                }
                Ok(Err(e)) if falls_back_to_browser(&e) => {
                    tracing::debug!(host = log_host(&url), "rich link: unresolved, browser");
                    this.open_external(&url);
                    Ok(())
                }
                Ok(Err(e)) => {
                    tracing::warn!(error = %e, "rich link open failed");
                    (this.hooks.toast)(&format!("{e:#}"));
                    Ok(())
                }
                Err(e) => {
                    tracing::warn!(error = %e, "rich link open join failed");
                    (this.hooks.toast)("后台任务失败");
                    Ok(())
                }
            };
            if let Err(e) = opened {
                tracing::error!(error = %e, "cannot open page for rich link");
                (this.hooks.toast)(&format!("{e:#}"));
            }
        });
    }

    fn open_external(&self, url: &str) {
        tracing::debug!(host = log_host(url), "rich link: open in browser");
        let window = self.window.upgrade();
        let toast = Rc::clone(&self.hooks.toast);
        gtk4::UriLauncher::new(url).launch(
            window.as_ref(),
            None::<&gtk4::gio::Cancellable>,
            move |result| {
                if let Err(e) = result {
                    // GLib errors here name the handler, not the URI.
                    tracing::warn!(error = %e.message(), "browser launch failed");
                    toast("无法打开链接");
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn route_debug_hides_url_secrets() {
        for url in [
            "https://user:password@host.invalid/private?mid=fixture&token=fixture&sign=fixture",
            "invalid?token=fixture",
        ] {
            for route in [
                super::Route::Input(url.into()),
                super::Route::External(url.into()),
            ] {
                let formatted = format!("{route:?}");
                assert!(formatted.contains(if url.starts_with("https:") {
                    "https://host.invalid/…"
                } else {
                    "<redacted-url>"
                }));
                for sensitive in ["private", "mid=", "token=", "sign=", "user", "password"] {
                    assert!(!formatted.contains(sensitive));
                }
            }
        }
    }

    use super::*;

    fn open(url: &str) -> Route {
        route(&RichLink::Open(RichTarget::Url(url.to_owned())))
    }

    #[test]
    fn routes_users_searches_and_seeks() {
        assert_eq!(
            route(&RichLink::User {
                mid: 2,
                name: "甲".into()
            }),
            Route::Space {
                mid: 2,
                name: "甲".into()
            }
        );
        assert_eq!(
            route(&RichLink::User {
                mid: 0,
                name: "甲".into()
            }),
            Route::Ignore
        );
        assert_eq!(
            route(&RichLink::Open(RichTarget::User(5))),
            Route::Space {
                mid: 5,
                name: String::new()
            }
        );
        assert_eq!(
            route(&RichLink::Open(RichTarget::Search("#话题#".into()))),
            Route::Search("话题".into())
        );
        assert_eq!(
            route(&RichLink::Open(RichTarget::Search(" ## ".into()))),
            Route::Ignore
        );
        assert_eq!(route(&RichLink::Seek(205)), Route::Seek(205));
        assert_eq!(
            route(&RichLink::Open(RichTarget::Pictures(vec![
                bili_api::DynPic {
                    url: "https://i0.hdslb.com/bfs/new_dyn/a.jpg".into(),
                    width: 100,
                    height: 100,
                }
            ]))),
            Route::Ignore
        );
    }

    #[test]
    fn routes_bilibili_urls_in_app() {
        assert_eq!(
            open("https://www.bilibili.com/video/BV1GJ411x7h7"),
            Route::Input("https://www.bilibili.com/video/BV1GJ411x7h7".into())
        );
        assert_eq!(
            open("//live.bilibili.com/23929781"),
            Route::Input("https://live.bilibili.com/23929781".into())
        );
        assert_eq!(
            open("https://b23.tv/abc"),
            Route::Input("https://b23.tv/abc".into())
        );
        for url in [
            "https://www.bilibili.com/bangumi/play/ep1?t=0",
            "https://m.bilibili.com/bangumi/play/ss1",
        ] {
            assert_eq!(open(url), Route::Input(url.into()));
        }
        assert_eq!(
            open("//www.bilibili.com/read/cv41358718/"),
            Route::Article(ArticleRef::Cv(41358718))
        );
        assert_eq!(
            open("https://www.bilibili.com/opus/1056"),
            Route::Article(ArticleRef::Opus("1056".into()))
        );
        assert_eq!(
            open("https://space.bilibili.com/2"),
            Route::Space {
                mid: 2,
                name: String::new()
            }
        );
        assert_eq!(
            open("https://t.bilibili.com/99"),
            Route::Dynamic("99".into())
        );
        assert_eq!(
            open("//search.bilibili.com/all?keyword=%23x%23"),
            Route::Search("x".into())
        );
    }

    #[test]
    fn routes_the_rest_to_the_browser_or_nowhere() {
        assert_eq!(
            open("https://example.com/a"),
            Route::External("https://example.com/a".into())
        );
        assert_eq!(
            open("https://www.bilibili.com/bangumi/play/ep0"),
            Route::External("https://www.bilibili.com/bangumi/play/ep0".into())
        );
        assert_eq!(open("mailto:a@b.c"), Route::External("mailto:a@b.c".into()));
        assert_eq!(open("javascript:alert(1)"), Route::Ignore);
    }

    #[test]
    fn unresolved_short_links_fall_back_to_the_browser() {
        let decode = anyhow::Error::from(bili_api::Error::Decode {
            op: "parse",
            detail: "unrecognized video input".into(),
        })
        .context("parse/resolve");
        assert!(falls_back_to_browser(&decode));
        let http = anyhow::Error::from(bili_api::Error::Http {
            op: "short_link",
            status: 404,
        });
        assert!(falls_back_to_browser(&http));
        let view = anyhow::Error::from(bili_api::Error::Http {
            op: "view",
            status: 500,
        })
        .context("view");
        assert!(!falls_back_to_browser(&view));
        let pgc = anyhow::Error::from(bili_api::Error::Unsupported { op: "pgc_open" });
        assert!(!falls_back_to_browser(&pgc));
        assert!(!falls_back_to_browser(&anyhow::anyhow!("other")));
    }

    #[test]
    fn log_host_keeps_no_path_or_address() {
        assert_eq!(log_host("https://b23.tv/abc?mid=1"), "b23.tv");
        assert_eq!(log_host("https://user@x.com/p"), "x.com");
        assert_eq!(log_host("mailto:a@b.c"), "mailto");
    }

    struct ShortLinkMock {
        origin: String,
        requests: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
        stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
        worker: Option<std::thread::JoinHandle<()>>,
    }

    impl ShortLinkMock {
        fn start() -> Self {
            use std::io::{Read, Write};
            use std::sync::atomic::{AtomicBool, Ordering};
            use std::sync::{Arc, Mutex};
            use std::time::{Duration, Instant};

            let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind mock");
            listener.set_nonblocking(true).expect("nonblocking");
            let origin = format!("http://{}", listener.local_addr().expect("addr"));
            let requests = Arc::new(Mutex::new(Vec::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let season = crate::vod::playback::tests::season_body().to_string();
            let play = crate::vod::playback::tests::full_body().to_string();
            let nav = serde_json::json!({
                "code": 0,
                "data": {
                    "isLogin": false,
                    "mid": 0,
                    "uname": "",
                    "wbi_img": {
                        "img_url": "https://keys.example.test/0123456789abcdef0123456789abcdef.png",
                        "sub_url": "https://keys.example.test/fedcba9876543210fedcba9876543210.png"
                    }
                }
            })
            .to_string();
            let seen = Arc::clone(&requests);
            let finished = Arc::clone(&stop);
            let worker = std::thread::spawn(move || {
                let deadline = Instant::now() + Duration::from_secs(15);
                while !finished.load(Ordering::Acquire) && Instant::now() < deadline {
                    let (mut stream, _) = match listener.accept() {
                        Ok(conn) => conn,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        Err(_) => return,
                    };
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16384 {
                        match stream.read(&mut chunk) {
                            Ok(0) | Err(_) => break,
                            Ok(n) => buf.extend_from_slice(&chunk[..n]),
                        }
                    }
                    let line = String::from_utf8_lossy(&buf)
                        .lines()
                        .next()
                        .unwrap_or("")
                        .to_owned();
                    let path = line
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or("")
                        .split('?')
                        .next()
                        .unwrap_or("");
                    seen.lock().expect("lock").push(line.clone());
                    let response = match path {
                        "/pgc-ep" => {
                            "HTTP/1.1 302 Found\r\nLocation: https://www.bilibili.com/bangumi/play/ep3001?t=0\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                        }
                        "/pgc-ss" => {
                            "HTTP/1.1 302 Found\r\nLocation: https://m.bilibili.com/bangumi/play/ss1000\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                        }
                        "/artxyz" => {
                            "HTTP/1.1 302 Found\r\nLocation: https://www.bilibili.com/read/cv41358718\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                        }
                        "/pgc/view/web/season" => format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{season}",
                            season.len()
                        ),
                        "/pgc/player/web/v2/playurl" => format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{play}",
                            play.len()
                        ),
                        "/x/web-interface/nav" => format!(
                            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{nav}",
                            nav.len()
                        ),
                        _ => {
                            let body = r#"{"code":-404}"#;
                            format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                                body.len()
                            )
                        }
                    };
                    let _ = stream.write_all(response.as_bytes());
                }
            });
            Self {
                origin,
                requests,
                stop,
                worker: Some(worker),
            }
        }

        fn client(&self) -> Client {
            Client::new(bili_api::ClientConfig {
                api_base: self.origin.clone(),
                passport_base: self.origin.clone(),
                www_base: self.origin.clone(),
                live_api_base: self.origin.clone(),
                search_base: self.origin.clone(),
                short_link_base: Some(self.origin.clone()),
                persist_session: false,
                ..bili_api::ClientConfig::default()
            })
            .expect("mock client")
        }

        fn requests(&self) -> Vec<String> {
            self.requests.lock().expect("lock").clone()
        }
    }

    impl Drop for ShortLinkMock {
        fn drop(&mut self) {
            self.stop.store(true, std::sync::atomic::Ordering::Release);
            if let Some(worker) = self.worker.take() {
                let _ = worker.join();
            }
        }
    }

    #[test]
    fn prepare_input_on_resolves_pgc_and_short_links_without_ugc_requests() {
        let server = ShortLinkMock::start();
        let client = server.client();
        vod::shell_session_settled();

        for (input, expect_start) in [
            ("ss1000", None),
            ("ep3001", None),
            ("https://b23.tv/pgc-ep", Some(0.0)),
            ("https://b23.tv/pgc-ss", None),
        ] {
            let req = VodRequest {
                input: input.into(),
                qn: Some(32),
                codec: None,
                page: None,
                progress: true,
            };
            let opened =
                crate::vod::playback::tests::run(vod::prepare_input_on(client.clone(), &req))
                    .expect("prepare PGC input");
            let vod::Opened::Vod(prepared) = opened else {
                panic!("expected Opened::Vod for {input}");
            };
            assert!(matches!(
                &prepared.content,
                vod::VodContent::Pgc { season, current }
                    if season.season_id == 1000 && current.ep_id == 3001
            ));
            if let Some(start) = expect_start {
                assert_eq!(prepared.session.last_pos, start);
            }
        }

        let article = crate::vod::playback::tests::run(vod::prepare_input_on(
            client,
            &VodRequest {
                input: "https://b23.tv/artxyz".into(),
                qn: None,
                codec: None,
                page: None,
                progress: true,
            },
        ))
        .expect("prepare article short link");
        assert!(matches!(
            article,
            vod::Opened::Article(ArticleRef::Cv(41358718))
        ));

        for req in server.requests() {
            assert!(!req.contains("/x/player/wbi/playurl"));
            assert!(!req.contains("/x/player/v2"));
            assert!(!req.contains("/x/v2/history/shadow"));
            assert!(!req.contains("/x/click-interface/web/heartbeat"));
        }
    }

    #[test]
    #[ignore = "Xvfb/local mock/temp XDG_CONFIG_HOME only; no real network or keyring"]
    fn link_router_opens_b23_pgc_into_single_player_slot_and_rejects_second_open() {
        use std::cell::RefCell;

        let profile =
            std::path::PathBuf::from(std::env::var_os("XDG_CONFIG_HOME").expect("temp profile"));
        assert!(profile.starts_with("/tmp"));
        gtk4::init().expect("Xvfb");
        libadwaita::init().expect("adwaita");
        vod::shell_session_settled();

        let server = ShortLinkMock::start();
        let window = gtk4::Window::new();
        let slot: Rc<RefCell<Option<(u64, u64)>>> = Rc::new(RefCell::new(None));
        let toasts: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
        let opens = Rc::new(Cell::new(0usize));

        let router = LinkRouter::new(
            server.client(),
            &window,
            LinkHooks {
                open_space: Rc::new(|_, _| {}),
                open_search: Rc::new(|_| {}),
                open_dynamic: Rc::new(|_| {}),
                open_article: Rc::new(|_| {}),
                open_prepared: {
                    let slot = Rc::clone(&slot);
                    let toasts = Rc::clone(&toasts);
                    let opens = Rc::clone(&opens);
                    Rc::new(move |prepared| {
                        if slot.borrow().is_some() {
                            toasts
                                .borrow_mut()
                                .push("已有视频在播放，请先返回关闭当前播放".into());
                            return Ok(());
                        }
                        let vod::VodContent::Pgc { season, current } = &prepared.content else {
                            anyhow::bail!("expected PGC content");
                        };
                        *slot.borrow_mut() = Some((season.season_id, current.ep_id));
                        opens.set(opens.get() + 1);
                        Ok(())
                    })
                },
                open_live: Rc::new(|_| Ok(())),
                toast: {
                    let toasts = Rc::clone(&toasts);
                    Rc::new(move |msg| toasts.borrow_mut().push(msg.to_owned()))
                },
            },
        );

        let context = glib::MainContext::default();
        let pump = |until: &dyn Fn() -> bool| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                while context.pending() {
                    context.iteration(false);
                }
                if until() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(until(), "bounded LinkRouter probe");
        };

        router.open(&RichLink::Open(RichTarget::Url(
            "https://b23.tv/pgc-ep".into(),
        )));
        pump(&|| slot.borrow().is_some() && !router.opening.get());
        assert_eq!(*slot.borrow(), Some((1000, 3001)));
        assert_eq!(opens.get(), 1);

        // Second open while single slot is occupied rejects without creating a second player.
        router.open(&RichLink::Open(RichTarget::Url(
            "https://b23.tv/pgc-ss".into(),
        )));
        pump(&|| !toasts.borrow().is_empty() && !router.opening.get());
        assert_eq!(opens.get(), 1);
        assert_eq!(
            toasts.borrow().as_slice(),
            ["已有视频在播放，请先返回关闭当前播放"]
        );
    }

    #[test]
    fn routes_pgc_urls_in_app() {
        assert_eq!(
            open("https://www.bilibili.com/bangumi/play/ep606591"),
            Route::Input("https://www.bilibili.com/bangumi/play/ep606591".into())
        );
        assert_eq!(
            open("https://www.bilibili.com/bangumi/play/ss42290"),
            Route::Input("https://www.bilibili.com/bangumi/play/ss42290".into())
        );
    }

    #[test]
    fn open_ticket_invalidated_on_identity_reset() {
        assert!(open_guard_valid(0, 0, 1, 1));
        assert!(!open_guard_valid(1, 0, 1, 1));
        assert!(!open_guard_valid(0, 0, 2, 1));
    }
}
