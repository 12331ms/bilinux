//! Comment writes for the comments panel: like / dislike, post, delete.
//! [`ReplyActions`] sends the request on the tokio runtime, keeps one
//! request per comment for votes, drops answers that arrive after the
//! host's generation changed (only a toast then), turns errors into the
//! Chinese toast text ([`error_text`]) and hands confirmed results to the
//! panel, which updates its lists (no optimistic updates). Also the
//! message / `root` / `parent` rule of a new comment ([`draft_for`]) and
//! the delete confirm dialog. Comment text is never logged.

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::Rc;

use bili_api::{Error, Reply, ReplyDraft, UploadedPic};
use gtk4::glib;
use gtk4::prelude::*;

use crate::interact::{RATE_LIMITED_TEXT, common_error_text};
use crate::panels::comments::CommentsHost;
use crate::reply_model::Vote;
use crate::runtime;
use crate::widgets::reply_composer::ReplyTo;

/// `reply/add` needs a captcha (no flow for it: the user posts on the web).
const CAPTCHA_CODE: i64 = 12015;

/// The one place comment write errors become Chinese text (PRD R10).
/// Other server codes show the server's message.
pub fn error_text(e: &Error) -> String {
    if let Some(text) = common_error_text(e) {
        return text.to_owned();
    }
    let fixed = match e {
        Error::Api { code: -509, .. } => RATE_LIMITED_TEXT,
        Error::Api {
            code: 12002 | 12052,
            ..
        } => "评论区已关闭",
        Error::Api { code: 12025, .. } => "评论字数过多",
        Error::Api { code: 12051, .. } => "重复评论，请勿刷屏",
        Error::Api { code: 12035, .. } => "你已被 UP 主拉黑，无法评论",
        Error::Api {
            code: CAPTCHA_CODE, ..
        } => "需要验证码，请到网页端发送",
        Error::Api { code: 12004, .. } => "无法对该评论操作",
        Error::Api { code: -403, .. } => "没有权限",
        Error::Api { message, .. } if !message.trim().is_empty() => {
            return message.trim().to_owned();
        }
        e => return e.to_string(),
    };
    fixed.to_owned()
}

/// Toast of a failed image upload: the common texts (login, csrf, rate
/// limit, risk control), a timeout hint, else the server's message, else
///「图片上传失败」.
pub fn upload_error_text(e: &Error) -> String {
    if let Some(text) = common_error_text(e) {
        return text.to_owned();
    }
    if e.is_timeout() {
        return "图片上传超时，请点击重试".to_owned();
    }
    match e {
        Error::Api { message, .. } if !message.trim().is_empty() => message.trim().to_owned(),
        _ => "图片上传失败".to_owned(),
    }
}

/// Message and position of a new comment typed as `text`. An explicit
/// `target` wins; otherwise the open thread's root (`thread_root`), else a
/// root comment. Replying to a child reply (its `root != 0`) prefixes the
/// web's「回复 @名字 :」 (plain text, not a mention).
pub fn draft_for(
    target: Option<&ReplyTo>,
    thread_root: Option<i64>,
    text: &str,
) -> (String, u64, u64) {
    let id = |rpid: i64| u64::try_from(rpid).unwrap_or(0);
    match target {
        Some(t) if t.root != 0 => (format!("回复 @{} :{text}", t.name), t.root, id(t.rpid)),
        Some(t) => (text.to_owned(), id(t.rpid), id(t.rpid)),
        None => match thread_root.map(id).filter(|&r| r != 0) {
            Some(root) => (text.to_owned(), root, root),
            None => (text.to_owned(), 0, 0),
        },
    }
}

/// A comment to post: `message` at `root` / `parent` ([`draft_for`]),
/// mentioning `at` (name → mid, see `reply_composer::mentions_in`), with
/// the uploaded `pictures` in order (an empty `message` is allowed then),
/// and `sync_to_dynamic` (only allowed on root comments by the caller).
/// `typed` is what the user typed (copied by the captcha toast's button).
pub struct NewPost {
    pub message: String,
    pub root: u64,
    pub parent: u64,
    pub at: Vec<(String, i64)>,
    pub pictures: Vec<UploadedPic>,
    pub sync_to_dynamic: bool,
    pub typed: String,
}

pub struct ReplyActions {
    host: Rc<dyn CommentsHost>,
    /// Comments with a vote request in flight.
    busy: RefCell<HashSet<i64>>,
    sending: Cell<bool>,
}

impl ReplyActions {
    pub fn new(host: Rc<dyn CommentsHost>) -> Self {
        Self {
            host,
            busy: RefCell::new(HashSet::new()),
            sending: Cell::new(false),
        }
    }

    pub fn is_busy(&self, rpid: i64) -> bool {
        self.busy.borrow().contains(&rpid)
    }

    pub fn host_write_allowed(&self) -> bool {
        self.host.write_allowed()
    }

    /// Send `vote` on comment `rpid`. `on_busy(true / false)` marks the
    /// comment's items around the request; `done` runs only on success
    /// under the same generation. A second vote while one is in flight is
    /// ignored.
    pub fn vote(
        self: &Rc<Self>,
        rpid: i64,
        vote: Vote,
        on_busy: impl Fn(bool) + 'static,
        done: impl FnOnce() + 'static,
    ) {
        if !self.host.write_allowed() {
            return;
        }
        let Some(target) = self.host.target() else {
            return;
        };
        if !self.busy.borrow_mut().insert(rpid) {
            return;
        }
        on_busy(true);
        let client = self.host.client().clone();
        let generation = self.host.generation();
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let on = vote.on();
            let result = runtime::spawn(async move {
                match vote {
                    Vote::Like | Vote::Unlike => client.reply_like(target, rpid, on).await,
                    Vote::Dislike | Vote::Undislike => client.reply_dislike(target, rpid, on).await,
                }
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.busy.borrow_mut().remove(&rpid);
            on_busy(false);
            if this.host.generation() != generation {
                tracing::debug!(rpid, ?vote, "comment vote: stale generation, dropped");
                return;
            }
            match result {
                Ok(Ok(())) => {
                    tracing::debug!(rpid, ?vote, "comment vote ok");
                    done();
                }
                Ok(Err(e)) => {
                    tracing::warn!(rpid, ?vote, error = %e, "comment vote failed");
                    this.host.toast(&error_text(&e));
                }
                Err(e) => {
                    tracing::warn!(rpid, error = %e, "comment vote join failed");
                    this.host.toast("操作失败");
                }
            }
        });
    }

    /// Upload one composer image (`mime` sniffed by the composer).
    /// `done(Ok(pic))` / `done(Err(()))` (after the error toast) run under
    /// the same generation; from an older one `done` still runs but without
    /// a toast (the composer ignores ids it no longer holds). Several
    /// uploads may run at once. Only
    /// sizes, dimensions and the result are logged.
    pub fn upload(
        self: &Rc<Self>,
        bytes: glib::Bytes,
        mime: &'static str,
        done: impl FnOnce(Result<UploadedPic, ()>) + 'static,
    ) {
        if !self.host.write_allowed() {
            done(Err(()));
            return;
        }
        let client = self.host.client().clone();
        let generation = self.host.generation();
        let len = bytes.len();
        tracing::debug!(bytes = len, mime, "comment picture upload");
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result =
                runtime::spawn(async move { client.upload_bfs(bytes.to_vec(), mime).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.host.generation() != generation {
                // No toast. `done` still runs: a bumped generation does not
                // always clear the composer (a failed video switch bumps it
                // without `on_video_changed`), and an entry never answered
                // would stay uploading forever. The composer drops ids it
                // no longer holds.
                tracing::debug!(
                    bytes = len,
                    "comment picture upload: stale generation, no toast"
                );
                done(match result {
                    Ok(Ok(pic)) => Ok(pic),
                    _ => Err(()),
                });
                return;
            }
            match result {
                Ok(Ok(pic)) => {
                    tracing::debug!(
                        bytes = len,
                        width = pic.width,
                        height = pic.height,
                        size_kb = pic.size_kb,
                        "comment picture upload ok"
                    );
                    done(Ok(pic));
                }
                Ok(Err(e)) => {
                    tracing::warn!(bytes = len, error = %e, "comment picture upload failed");
                    this.host.toast(&upload_error_text(&e));
                    done(Err(()));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "comment picture upload join failed");
                    this.host.toast("图片上传失败");
                    done(Err(()));
                }
            }
        });
    }

    /// Post `post` (see [`NewPost`]). `done(Ok(reply))` runs under
    /// the same generation on success (`reply` is `None` when the server
    /// returned none), `done(Err(()))` on failure after the error toast.
    /// From an older generation only a toast is shown and `done(Err(()))`
    /// runs (nothing to insert; the composer must not stay busy when the
    /// generation moved without a reset, e.g. a failed video switch).
    /// `typed` is what the user typed (copied by the captcha toast's
    /// button). Returns `false` without sending (and without ever calling
    /// `done`) when there is no subject or a post is still in flight — e.g.
    /// one sent before the subject changed.
    #[must_use]
    pub fn post(
        self: &Rc<Self>,
        post: NewPost,
        done: impl FnOnce(Result<Option<Reply>, ()>) + 'static,
    ) -> bool {
        if !self.host.write_allowed() {
            return false;
        }
        let NewPost {
            message,
            root,
            parent,
            at,
            pictures,
            sync_to_dynamic,
            typed,
        } = post;
        let Some(target) = self.host.target() else {
            return false;
        };
        if self.sending.replace(true) {
            return false;
        }
        let client = self.host.client().clone();
        let generation = self.host.generation();
        let chars = message.chars().count();
        // Mentions are comment content: their count only.
        tracing::debug!(
            root,
            parent,
            chars,
            mentions = at.len(),
            pictures = pictures.len(),
            sync_to_dynamic,
            "comment post"
        );
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move {
                let draft = ReplyDraft {
                    message: &message,
                    root,
                    parent,
                    at: &at,
                    pictures: &pictures,
                    sync_to_dynamic,
                };
                client.reply_add(target, draft).await
            })
            .await;
            let Some(this) = this.upgrade() else {
                return;
            };
            this.sending.set(false);
            let current = this.host.generation() == generation;
            match result {
                Ok(Ok(posted)) => {
                    tracing::debug!(
                        rpid = posted.rpid,
                        has_reply = posted.reply.is_some(),
                        current,
                        "comment post ok"
                    );
                    if current {
                        done(Ok(posted.reply));
                    } else {
                        this.host.toast("发送成功");
                        done(Err(()));
                    }
                }
                Ok(Err(e)) => {
                    tracing::warn!(root, parent, error = %e, "comment post failed");
                    let text = error_text(&e);
                    if matches!(
                        e,
                        Error::Api {
                            code: CAPTCHA_CODE,
                            ..
                        }
                    ) {
                        this.host.toast_with_button(
                            &text,
                            "复制内容",
                            Box::new(move || copy_text(&typed)),
                        );
                    } else {
                        this.host.toast(&text);
                    }
                    done(Err(()));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "comment post join failed");
                    this.host.toast("发送失败");
                    done(Err(()));
                }
            }
        });
        true
    }

    /// Delete comment `rpid` (own). `done` runs on success (12022 counts)
    /// under the same generation.
    pub fn delete(self: &Rc<Self>, rpid: i64, done: impl FnOnce() + 'static) {
        if !self.host.write_allowed() {
            return;
        }
        let Some(target) = self.host.target() else {
            return;
        };
        let client = self.host.client().clone();
        let generation = self.host.generation();
        let this = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let result = runtime::spawn(async move { client.reply_del(target, rpid).await }).await;
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.host.generation() != generation {
                tracing::debug!(rpid, "comment delete: stale generation, dropped");
                return;
            }
            match result {
                Ok(Ok(())) => {
                    tracing::debug!(rpid, "comment delete ok");
                    done();
                }
                Ok(Err(e)) => {
                    tracing::warn!(rpid, error = %e, "comment delete failed");
                    this.host.toast(&error_text(&e));
                }
                Err(e) => {
                    tracing::warn!(rpid, error = %e, "comment delete join failed");
                    this.host.toast("删除失败");
                }
            }
        });
    }
}

fn copy_text(text: &str) {
    if let Some(display) = gtk4::gdk::Display::default() {
        display.clipboard().set_text(text);
    }
}

/// Centred「删除评论」confirm. `on_delete` is owned by the response
/// handler (connected before `present`): a `MessageDialog` closes before it
/// emits `response`, so nothing else may own the confirm state.
pub fn confirm_delete(parent: Option<&gtk4::Window>, on_delete: impl Fn() + 'static) {
    crate::confirm_dialog::present_confirm(
        parent,
        crate::confirm_dialog::ConfirmSpec {
            heading: "删除评论",
            body: "确定删除这条评论？",
            warning: Some(crate::confirm_dialog::IRREVERSIBLE_NOTE),
            confirm_id: "delete",
            confirm_label: "删除",
            tone: crate::confirm_dialog::ConfirmTone::DestructiveText,
        },
        on_delete,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn api(code: i64, message: &str) -> Error {
        Error::Api {
            op: "x",
            code,
            message: message.to_owned(),
        }
    }

    #[test]
    fn error_text_covers_the_r10_list() {
        assert_eq!(error_text(&Error::NotLoggedIn), "请先登录");
        assert_eq!(
            error_text(&Error::CsrfInvalid { op: "x" }),
            "登录已过期，请重新登录"
        );
        assert_eq!(
            error_text(&Error::RateLimited { op: "x" }),
            RATE_LIMITED_TEXT
        );
        assert_eq!(error_text(&api(-509, "x")), RATE_LIMITED_TEXT);
        assert_eq!(
            error_text(&Error::RiskVerification { op: "x" }),
            "触发 B 站风控，请稍后再试"
        );
        assert_eq!(error_text(&api(12002, "x")), "评论区已关闭");
        assert_eq!(error_text(&api(12052, "x")), "评论区已关闭");
        assert_eq!(error_text(&api(12025, "x")), "评论字数过多");
        assert_eq!(error_text(&api(12051, "x")), "重复评论，请勿刷屏");
        assert_eq!(error_text(&api(12035, "x")), "你已被 UP 主拉黑，无法评论");
        assert_eq!(error_text(&api(12015, "x")), "需要验证码，请到网页端发送");
        assert_eq!(error_text(&api(12004, "x")), "无法对该评论操作");
        assert_eq!(error_text(&api(-403, "x")), "没有权限");
        assert_eq!(error_text(&api(12016, " 含有敏感信息 ")), "含有敏感信息");
        assert!(error_text(&api(12016, "")).contains("12016"));
    }

    #[test]
    fn upload_error_text_falls_back() {
        assert_eq!(upload_error_text(&Error::NotLoggedIn), "请先登录");
        assert_eq!(upload_error_text(&api(4_100_001, " 参数错误 ")), "参数错误");
        assert_eq!(upload_error_text(&api(4_100_001, "")), "图片上传失败");
        assert_eq!(
            upload_error_text(&Error::Http {
                op: "upload_bfs",
                status: 500
            }),
            "图片上传失败"
        );
    }

    #[test]
    fn upload_error_text_maps_timeout() {
        use std::time::Duration;
        let err = runtime::handle().block_on(async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind");
            let addr = listener.local_addr().expect("addr");
            let stall = tokio::spawn(async move {
                if let Ok((_sock, _)) = listener.accept().await {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            });
            let base = format!("http://{addr}");
            let client = bili_api::Client::new(bili_api::ClientConfig {
                api_base: base.clone(),
                www_base: base,
                upload_timeout: Duration::from_millis(60),
                persist_session: false,
                ..bili_api::ClientConfig::default()
            })
            .expect("client");
            client.load_session(&bili_api::Session::new(
                bili_api::Secret::new("test-sessdata"),
                bili_api::Secret::new("test-bili-jct"),
                "2222".into(),
                "test-ckmd5".into(),
                None,
                bili_api::Secret::new("test-refresh-token"),
            ));
            let err = client
                .upload_bfs(vec![1], "image/png")
                .await
                .expect_err("timeout");
            stall.abort();
            err
        });
        assert!(err.is_timeout(), "expected timeout, got {err:?}");
        assert_eq!(upload_error_text(&err), "图片上传超时，请点击重试");
    }

    fn to(rpid: i64, root: u64, name: &str) -> ReplyTo {
        ReplyTo {
            rpid,
            root,
            name: name.to_owned(),
            mid: 1000,
            face: String::new(),
        }
    }

    #[test]
    fn draft_root_parent_and_prefix() {
        // Root comment.
        assert_eq!(draft_for(None, None, "你好"), ("你好".into(), 0, 0));
        // Thread open, no explicit target: reply to its root.
        assert_eq!(draft_for(None, Some(7), "你好"), ("你好".into(), 7, 7));
        // Replying to a root comment from the main list: no prefix.
        assert_eq!(
            draft_for(Some(&to(7, 0, "楼主")), None, "a\nb"),
            ("a\nb".into(), 7, 7)
        );
        // Replying to a child reply N of root R: root = R, parent = N,
        // web prefix.
        assert_eq!(
            draft_for(Some(&to(9, 7, "某人")), Some(7), "好的"),
            ("回复 @某人 :好的".into(), 7, 9)
        );
        // An explicit target wins over the thread root.
        assert_eq!(
            draft_for(Some(&to(5, 0, "x")), Some(7), "t"),
            ("t".into(), 5, 5)
        );
    }
}

#[cfg(test)]
mod capability_tests {
    use super::*;
    use crate::cover_cache::CoverCache;
    use bili_api::{Client, ClientConfig, ReplyTarget};

    struct Host {
        client: Client,
        cache: Rc<CoverCache>,
        writable: Cell<bool>,
        generation: Cell<u32>,
        notices: RefCell<Vec<String>>,
    }
    impl CommentsHost for Host {
        fn client(&self) -> &Client {
            &self.client
        }
        fn cache(&self) -> &Rc<CoverCache> {
            &self.cache
        }
        fn generation(&self) -> u32 {
            self.generation.get()
        }
        fn target(&self) -> Option<ReplyTarget> {
            Some(ReplyTarget::archive(4001))
        }
        fn write_allowed(&self) -> bool {
            self.writable.get()
        }
        fn toast(&self, text: &str) {
            self.notices.borrow_mut().push(text.to_owned());
        }
        fn open_space(&self, _: i64, _: String) {}
    }
    fn post() -> NewPost {
        NewPost {
            message: "fixture".into(),
            root: 0,
            parent: 0,
            at: Vec::new(),
            pictures: Vec::new(),
            sync_to_dynamic: false,
            typed: "fixture".into(),
        }
    }

    #[test]
    fn pgc_readonly_actual_write_entrypoints_refuse_before_busy_or_scheduling() {
        let ctx = glib::MainContext::new();
        ctx.with_thread_default(|| {
            let client = Client::new(ClientConfig {
                api_base: "http://127.0.0.1:9".into(),
                ..Default::default()
            })
            .expect("anonymous local-only client");
            let host = Rc::new(Host {
                cache: CoverCache::new(client.clone()),
                client,
                writable: Cell::new(false),
                generation: Cell::new(0),
                notices: RefCell::new(Vec::new()),
            });
            let actions = Rc::new(ReplyActions::new(host.clone()));
            let busy = Rc::new(Cell::new(0));
            let succeeded = Rc::new(Cell::new(0));
            let b = busy.clone();
            let s = succeeded.clone();
            actions.vote(
                12,
                Vote::Like,
                move |_| b.set(b.get() + 1),
                move || s.set(s.get() + 1),
            );
            let s = succeeded.clone();
            assert!(!actions.post(post(), move |_| s.set(s.get() + 1)));
            let uploaded = Rc::new(Cell::new(false));
            let u = uploaded.clone();
            actions.upload(
                glib::Bytes::from_static(b"fixture"),
                "image/png",
                move |result| {
                    assert!(result.is_err());
                    u.set(true);
                },
            );
            let s = succeeded.clone();
            actions.delete(12, move || s.set(s.get() + 1));
            assert!(uploaded.get(), "refused upload still exits waiting");
            assert_eq!(busy.get(), 0);
            assert_eq!(succeeded.get(), 0);
            assert!(!actions.is_busy(12) && !actions.sending.get());
            assert!(
                !ctx.pending(),
                "no network continuation scheduled by any refused write"
            );
            assert!(host.notices.borrow().is_empty());
            // Same anonymous client, only the BUSINESS gate changes. Missing
            // cookies cannot explain the rejected scheduling/busy assertions.
            host.writable.set(true);
            let b = busy.clone();
            actions.vote(
                12,
                Vote::Like,
                move |_| b.set(b.get() + 1),
                || panic!("no credential writes"),
            );
            assert!(actions.is_busy(12));
            assert_eq!(busy.get(), 1);
            assert!(ctx.pending());
            assert!(actions.post(post(), |r| assert!(r.is_err())));
            assert!(actions.sending.get());
            actions.delete(12, || panic!("no credential writes"));
            let u = uploaded.clone();
            uploaded.set(false);
            actions.upload(
                glib::Bytes::from_static(b"fixture"),
                "image/png",
                move |r| {
                    assert!(r.is_err());
                    u.set(true);
                },
            );
            assert!(
                !uploaded.get(),
                "allowed upload schedules, unlike immediate refusal"
            );
            ctx.block_on(async {
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                while (actions.sending.get() || actions.is_busy(12) || !uploaded.get())
                    && std::time::Instant::now() < deadline
                {
                    glib::timeout_future(std::time::Duration::from_millis(5)).await;
                }
            });
            assert!(!actions.sending.get() && !actions.is_busy(12) && uploaded.get());
        })
        .expect("isolated context");
    }

    #[test]
    fn post_forwards_sync_to_dynamic_flag_and_respects_write_gate() {
        use crate::vod::playback::tests::LocalMock;
        use serde_json::json;

        let ok =
            || json!({"code": 0, "message": "0", "ttl": 1, "data": {"rpid": 7100, "reply": null}});
        let server = LocalMock::new(vec![("/x/v2/reply/add", vec![ok(), ok()])]);

        let ctx = glib::MainContext::new();
        ctx.with_thread_default(|| {
            let client = server.logged_in_client();
            let host = Rc::new(Host {
                cache: CoverCache::new(client.clone()),
                client,
                writable: Cell::new(false),
                generation: Cell::new(0),
                notices: RefCell::new(Vec::new()),
            });
            let actions = Rc::new(ReplyActions::new(host.clone()));

            // Read-only host refuses even with sync_to_dynamic=true.
            let sync_post = NewPost {
                sync_to_dynamic: true,
                ..post()
            };
            assert!(!actions.post(sync_post, |_| panic!("must not run")));
            assert!(server.post_bodies("/x/v2/reply/add").is_empty());

            // Writable host forwards sync_to_dynamic=1 when true, omits when false.
            host.writable.set(true);
            for sync in [true, false] {
                let done = Rc::new(Cell::new(false));
                let d = done.clone();
                let sent = actions.post(
                    NewPost {
                        sync_to_dynamic: sync,
                        ..post()
                    },
                    move |res| {
                        assert!(res.is_ok());
                        d.set(true);
                    },
                );
                assert!(sent);
                ctx.block_on(async {
                    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
                    while !done.get() && std::time::Instant::now() < deadline {
                        glib::timeout_future(std::time::Duration::from_millis(5)).await;
                    }
                });
                assert!(done.get());
            }

            let bodies = server.post_bodies("/x/v2/reply/add");
            assert_eq!(bodies.len(), 2);
            assert!(
                bodies[0].split('&').any(|pair| pair == "sync_to_dynamic=1"),
                "expected sync_to_dynamic=1 in {}",
                bodies[0]
            );
            assert!(
                !bodies[1]
                    .split('&')
                    .any(|pair| pair.starts_with("sync_to_dynamic=")),
                "sync_to_dynamic must be omitted when false: {}",
                bodies[1]
            );
        })
        .expect("isolated context");
    }
}
