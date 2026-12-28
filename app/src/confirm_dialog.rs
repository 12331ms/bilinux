//! Unified centered confirmation dialogs (372 px wide, plain-text body,
//! secondary irreversible note, and consistent button tone / default focus).
//!
//! Tone rules:
//! - [`ConfirmTone::DestructiveFill`]: irreversible batch / container actions
//!   (filled red `--bilinux-destructive-fill`, default response = cancel).
//! - [`ConfirmTone::DestructiveText`]: single-item delete / logout / overwrite
//!   (red text `--bilinux-destructive-color`, default response = cancel).
//! - [`ConfirmTone::Suggested`]: non-destructive state switch (suggested accent,
//!   default response = confirm).

use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::theme;

pub const CANCEL: &str = "cancel";
pub const IRREVERSIBLE_NOTE: &str = "此操作不可恢复。";
pub const CONFIRM_WIDTH: i32 = 372;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfirmTone {
    /// Irreversible batch / destructive action: filled red, default = cancel.
    DestructiveFill,
    /// Single-item delete / overwrite / logout: red text, default = cancel.
    DestructiveText,
    /// Non-destructive state switch: suggested accent, default = confirm.
    Suggested,
}

pub struct ConfirmSpec<'a> {
    pub heading: &'a str,
    pub body: &'a str,
    pub warning: Option<&'a str>,
    pub confirm_id: &'a str,
    pub confirm_label: &'a str,
    pub tone: ConfirmTone,
}

pub fn default_response(tone: ConfirmTone, confirm_id: &str) -> &str {
    match tone {
        ConfirmTone::DestructiveFill | ConfirmTone::DestructiveText => CANCEL,
        ConfirmTone::Suggested => confirm_id,
    }
}

pub fn response_appearance(tone: ConfirmTone) -> adw::ResponseAppearance {
    match tone {
        ConfirmTone::DestructiveFill | ConfirmTone::DestructiveText => {
            adw::ResponseAppearance::Destructive
        }
        ConfirmTone::Suggested => adw::ResponseAppearance::Suggested,
    }
}

/// Build and present a unified 372 px confirmation `adw::MessageDialog`.
/// `on_confirm` is owned by the `response` handler (connected before `present`).
pub fn present_confirm(
    parent: Option<&impl IsA<gtk4::Window>>,
    spec: ConfirmSpec<'_>,
    on_confirm: impl Fn() + 'static,
) -> adw::MessageDialog {
    theme::install();
    let dialog = adw::MessageDialog::new(parent, Some(spec.heading), Some(spec.body));
    dialog.set_default_size(CONFIRM_WIDTH, -1);
    dialog.set_modal(true);
    dialog.set_destroy_with_parent(true);
    dialog.set_body_use_markup(false);

    if let Some(note) = spec.warning {
        let warn = gtk4::Label::builder()
            .label(note)
            .wrap(true)
            .justify(gtk4::Justification::Center)
            .halign(gtk4::Align::Center)
            .css_classes(["caption", "dim-label", theme::CONFIRM_WARN])
            .build();
        dialog.set_extra_child(Some(&warn));
    }

    dialog.add_response(CANCEL, "取消");
    dialog.add_response(spec.confirm_id, spec.confirm_label);
    dialog.set_response_appearance(spec.confirm_id, response_appearance(spec.tone));
    dialog.set_default_response(Some(default_response(spec.tone, spec.confirm_id)));
    dialog.set_close_response(CANCEL);

    let confirm_id = spec.confirm_id.to_owned();
    dialog.connect_response(None, move |_, response| {
        if response == confirm_id {
            on_confirm();
        }
    });

    match spec.tone {
        ConfirmTone::DestructiveFill => {
            dialog.add_css_class("fav-delete-dialog");
            let label = spec.confirm_label.to_owned();
            dialog.connect_map(move |dialog| {
                let dialog = dialog.clone();
                let label = label.clone();
                glib::idle_add_local_once(move || {
                    theme::mark_labeled_button_destructive(dialog.upcast_ref(), &label);
                });
            });
            dialog.present();
            theme::mark_labeled_button_destructive(dialog.upcast_ref(), spec.confirm_label);
        }
        ConfirmTone::DestructiveText => {
            let label = spec.confirm_label.to_owned();
            dialog.connect_map(move |dialog| {
                let dialog = dialog.clone();
                let label = label.clone();
                glib::idle_add_local_once(move || {
                    theme::mark_labeled_button_destructive_text(dialog.upcast_ref(), &label);
                });
            });
            dialog.present();
            theme::mark_labeled_button_destructive_text(dialog.upcast_ref(), spec.confirm_label);
        }
        ConfirmTone::Suggested => {
            dialog.present();
        }
    }

    dialog
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_rules_for_default_response_and_appearance() {
        assert_eq!(
            default_response(ConfirmTone::DestructiveFill, "delete"),
            CANCEL
        );
        assert_eq!(
            default_response(ConfirmTone::DestructiveText, "delete"),
            CANCEL
        );
        assert_eq!(default_response(ConfirmTone::Suggested, "ok"), "ok");
        assert_eq!(
            response_appearance(ConfirmTone::DestructiveFill),
            adw::ResponseAppearance::Destructive
        );
        assert_eq!(
            response_appearance(ConfirmTone::DestructiveText),
            adw::ResponseAppearance::Destructive
        );
        assert_eq!(
            response_appearance(ConfirmTone::Suggested),
            adw::ResponseAppearance::Suggested
        );
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24' cargo test -p bilinux confirm_dialog::tests::confirm_dialog_widget_checks -- --ignored --exact --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn confirm_dialog_widget_checks() {
        use std::cell::Cell;
        use std::rc::Rc;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU32, Ordering};
        use std::time::{Duration, Instant};

        let criticals = Arc::new(AtomicU32::new(0));
        {
            let criticals = Arc::clone(&criticals);
            glib::log_set_writer_func(move |level, fields| {
                if level == glib::LogLevel::Critical {
                    criticals.fetch_add(1, Ordering::Relaxed);
                }
                glib::log_writer_default(level, fields)
            });
        }
        gtk4::init().expect("display");
        adw::init().expect("adw");
        theme::install();

        let settle = |ms: u64| {
            let ctx = glib::MainContext::default();
            let until = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < until {
                while ctx.iteration(false) {}
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        let parent = gtk4::Window::new();
        parent.present();
        settle(50);

        // 1. DestructiveFill: plain-text body without HTML escaping, warning label, default cancel.
        let fill = present_confirm(
            Some(&parent),
            ConfirmSpec {
                heading: "删除收藏夹",
                body: "确定删除「A & B」？夹内内容会一并删除。",
                warning: Some(IRREVERSIBLE_NOTE),
                confirm_id: "delete",
                confirm_label: "删除",
                tone: ConfirmTone::DestructiveFill,
            },
            || {},
        );
        settle(50);
        assert_eq!(fill.default_width(), CONFIRM_WIDTH);
        assert!(!fill.is_body_use_markup());
        assert_eq!(fill.body(), "确定删除「A & B」？夹内内容会一并删除。");
        assert!(fill.has_css_class("fav-delete-dialog"));
        assert_eq!(fill.default_response().as_deref(), Some(CANCEL));
        let warn = fill
            .extra_child()
            .and_downcast::<gtk4::Label>()
            .expect("warning label");
        assert_eq!(warn.label(), IRREVERSIBLE_NOTE);
        assert!(warn.has_css_class(theme::CONFIRM_WARN));
        assert!(warn.has_css_class("dim-label"));
        fill.response(CANCEL);
        settle(30);

        // 2. DestructiveText: no fav-delete-dialog fill class, default cancel.
        let text = present_confirm(
            Some(&parent),
            ConfirmSpec {
                heading: "删除评论",
                body: "确定删除这条评论？",
                warning: Some(IRREVERSIBLE_NOTE),
                confirm_id: "delete",
                confirm_label: "删除",
                tone: ConfirmTone::DestructiveText,
            },
            || {},
        );
        settle(50);
        assert_eq!(text.default_width(), CONFIRM_WIDTH);
        assert!(!text.has_css_class("fav-delete-dialog"));
        assert_eq!(text.default_response().as_deref(), Some(CANCEL));
        text.response(CANCEL);
        settle(30);

        // 3. Suggested: default on confirm, 0 idle paints for 2000ms.
        let confirmed = Rc::new(Cell::new(false));
        let sug = {
            let confirmed = Rc::clone(&confirmed);
            present_confirm(
                Some(&parent),
                ConfirmSpec {
                    heading: "退出游客模式",
                    body: "将切回已保存的账号。",
                    warning: None,
                    confirm_id: "ok",
                    confirm_label: "退出",
                    tone: ConfirmTone::Suggested,
                },
                move || confirmed.set(true),
            )
        };
        settle(300);
        assert_eq!(sug.default_width(), CONFIRM_WIDTH);
        assert_eq!(sug.default_response().as_deref(), Some("ok"));
        let paints = Rc::new(Cell::new(0u32));
        if let Some(clock) = sug.frame_clock() {
            let paints = Rc::clone(&paints);
            clock.connect_after_paint(move |_| paints.set(paints.get() + 1));
        }
        settle(2000);
        assert_eq!(
            paints.get(),
            0,
            "static confirm dialog must paint 0 idle frames"
        );
        sug.response("ok");
        settle(30);
        assert!(confirmed.get());
        parent.close();
        assert_eq!(criticals.load(Ordering::Relaxed), 0, "0 Gtk-CRITICAL");
    }
}
