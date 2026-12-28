//! "Not interested" on home recommend cards: submit / undo on tokio, the
//! Chinese failure text and the toast. The state lives on the list item
//! (`FeedObject::dislike_state`), so it follows the item when its card is
//! recycled; the card only mirrors it. Success changes the card in place
//! (no toast); failure toasts and leaves the item as it was. Targets (aid,
//! track id, mid) are never logged.

use std::rc::Rc;

use bili_api::Client;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::pages::home::FeedObject;
use crate::runtime;
use crate::watch_later::ToastSlot;
use crate::widgets::feed_card::DislikeMenu;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Submit,
    Undo,
}

/// Chinese toast text for a failed dislike write.
pub fn error_text(op: Op, e: &bili_api::Error) -> String {
    if let Some(text) = crate::interact::common_error_text(e) {
        return text.to_owned();
    }
    match op {
        Op::Submit => "操作失败，请稍后再试".to_owned(),
        Op::Undo => "撤销失败，请稍后再试".to_owned(),
    }
}

/// [`DislikeMenu`] for the home recommend grid. All cards of the grid share
/// one toast slot, so repeated failures replace each other.
pub fn menu(client: &Client, toasts: &adw::ToastOverlay) -> DislikeMenu {
    let slot: ToastSlot = Rc::default();
    let submit = {
        let client = client.clone();
        let toasts = toasts.downgrade();
        let slot = Rc::clone(&slot);
        Rc::new(move |obj: &FeedObject, reason: u8| {
            run(&client, &toasts, &slot, obj, Op::Submit, reason);
        })
    };
    let undo = {
        let client = client.clone();
        let toasts = toasts.downgrade();
        Rc::new(move |obj: &FeedObject| {
            let reason = obj.dislike_state();
            if reason != 0 {
                run(&client, &toasts, &slot, obj, Op::Undo, reason);
            }
        })
    };
    DislikeMenu {
        on_dislike: submit,
        on_undo: undo,
    }
}

/// Send one request for `obj`; the item is busy (menu items and 撤销
/// insensitive) until it settles. Without a target (not a recommend item)
/// or while busy nothing is sent.
fn run(
    client: &Client,
    toasts: &glib::WeakRef<adw::ToastOverlay>,
    slot: &ToastSlot,
    obj: &FeedObject,
    op: Op,
    reason: u8,
) {
    if obj.dislike_busy() {
        return;
    }
    let Some(target) = obj.item().dislike.as_deref().cloned() else {
        return;
    };
    obj.set_dislike_busy(true);
    let client = client.clone();
    let toasts = toasts.clone();
    let slot = Rc::clone(slot);
    let weak = obj.downgrade();
    crate::runtime::spawn_for_identity(async move {
        let result = runtime::spawn(async move {
            match op {
                Op::Submit => client.feed_dislike(&target, reason).await,
                Op::Undo => client.feed_dislike_cancel(&target, reason).await,
            }
        })
        .await;
        let Some(obj) = weak.upgrade() else {
            return;
        };
        obj.set_dislike_busy(false);
        let message = match result {
            Ok(Ok(())) => {
                obj.set_dislike_state(match op {
                    Op::Submit => reason,
                    Op::Undo => 0,
                });
                return;
            }
            Ok(Err(e)) => {
                tracing::debug!(?op, error = %e, "feed dislike failed");
                error_text(op, &e)
            }
            Err(e) => {
                tracing::warn!(?op, error = %e, "feed dislike join failed");
                "后台任务失败".to_owned()
            }
        };
        if let Some(toasts) = toasts.upgrade() {
            crate::toasts::show_replacing(&toasts, &message, &slot);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::Error;

    #[test]
    fn failures_have_chinese_text() {
        let api = Error::Api {
            op: "feed_dislike",
            code: -400,
            message: "server text".into(),
        };
        assert_eq!(error_text(Op::Submit, &api), "操作失败，请稍后再试");
        assert_eq!(error_text(Op::Undo, &api), "撤销失败，请稍后再试");
        assert_eq!(error_text(Op::Submit, &Error::NotLoggedIn), "请先登录");
        assert_eq!(
            error_text(
                Op::Undo,
                &Error::CsrfInvalid {
                    op: "feed_dislike_cancel"
                }
            ),
            "登录已过期，请重新登录"
        );
    }
}
