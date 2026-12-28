//! Watch-later add / remove shared by the detail page's toggle and the
//! feed card menu: the request, the Chinese error text, and the toast.
//! Callers keep their own button state; the bvid / aid are never logged.
//! Each call site passes its own [`ToastSlot`]: a new outcome replaces the
//! previous toast of that site instead of queueing behind it.

use std::cell::RefCell;
use std::rc::Rc;

use bili_api::Client;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::runtime;

pub const ADDED_TEXT: &str = "已加入稍后再看";
pub const REMOVED_TEXT: &str = "已移出稍后再看";
/// Tooltip of the watch-later controls without a session.
pub const LOGIN_TOOLTIP: &str = "登录后可用";

/// Last watch-later toast of one call site (see `toasts::show_replacing`).
pub type ToastSlot = Rc<RefCell<Option<adw::Toast>>>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Add,
    Remove,
}

/// Chinese toast text for a failed watch-later write.
pub fn error_text(op: Op, e: &bili_api::Error) -> String {
    use bili_api::Error;
    if let Some(text) = crate::interact::common_error_text(e) {
        return text.to_owned();
    }
    match (op, e) {
        (Op::Add, Error::Api { code: 90001, .. }) => "稍后再看列表已满".to_owned(),
        (Op::Add, Error::Api { code: 90003, .. }) => "稿件已失效".to_owned(),
        (Op::Add, _) => "加入稍后再看失败".to_owned(),
        (Op::Remove, _) => "移出稍后再看失败".to_owned(),
    }
}

/// Whether the client has the csrf cookie the writes need.
pub fn logged_in(client: &Client) -> bool {
    client.has_cookie("bili_jct")
}

/// Add `bvid` on tokio; toasts the outcome, then calls `done(ok)` on the
/// main thread.
pub fn add(
    client: &Client,
    toasts: &adw::ToastOverlay,
    slot: &ToastSlot,
    bvid: String,
    done: impl FnOnce(bool) + 'static,
) {
    let client = client.clone();
    run(
        Op::Add,
        toasts,
        slot,
        async move { client.toview_add(&bvid).await },
        done,
    );
}

/// Remove `aid` on tokio; toasts the outcome, then calls `done(ok)` on the
/// main thread.
pub fn remove(
    client: &Client,
    toasts: &adw::ToastOverlay,
    slot: &ToastSlot,
    aid: i64,
    done: impl FnOnce(bool) + 'static,
) {
    let client = client.clone();
    run(
        Op::Remove,
        toasts,
        slot,
        async move { client.toview_del(aid).await },
        done,
    );
}

fn run(
    op: Op,
    toasts: &adw::ToastOverlay,
    slot: &ToastSlot,
    fut: impl std::future::Future<Output = bili_api::Result<()>> + Send + 'static,
    done: impl FnOnce(bool) + 'static,
) {
    let toasts = toasts.downgrade();
    let slot = Rc::clone(slot);
    crate::runtime::spawn_for_identity(async move {
        let result = runtime::spawn(fut).await;
        let show = |message: &str| {
            if let Some(toasts) = toasts.upgrade() {
                crate::toasts::show_replacing(&toasts, message, &slot);
            }
        };
        let ok = match result {
            Ok(Ok(())) => {
                show(match op {
                    Op::Add => ADDED_TEXT,
                    Op::Remove => REMOVED_TEXT,
                });
                true
            }
            Ok(Err(e)) => {
                tracing::debug!(?op, error = %e, "watch-later write failed");
                show(&error_text(op, &e));
                false
            }
            Err(e) => {
                tracing::warn!(?op, error = %e, "watch-later join failed");
                show("后台任务失败");
                false
            }
        };
        done(ok);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::Error;

    fn api(code: i64) -> Error {
        Error::Api {
            op: "toview_add",
            code,
            message: "server text".into(),
        }
    }

    #[test]
    fn add_errors_map_known_codes() {
        assert_eq!(error_text(Op::Add, &api(90001)), "稍后再看列表已满");
        assert_eq!(error_text(Op::Add, &api(90003)), "稿件已失效");
        assert_eq!(error_text(Op::Add, &api(12345)), "加入稍后再看失败");
    }

    #[test]
    fn common_errors_win_for_both_ops() {
        assert_eq!(error_text(Op::Add, &Error::NotLoggedIn), "请先登录");
        assert_eq!(
            error_text(Op::Remove, &Error::CsrfInvalid { op: "toview_del" }),
            "登录已过期，请重新登录"
        );
        assert_eq!(
            error_text(Op::Add, &Error::RateLimited { op: "toview_add" }),
            crate::interact::RATE_LIMITED_TEXT
        );
    }

    #[test]
    fn remove_errors_are_generic() {
        assert_eq!(error_text(Op::Remove, &api(90001)), "移出稍后再看失败");
        assert_eq!(error_text(Op::Remove, &api(-400)), "移出稍后再看失败");
    }
}
