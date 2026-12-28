//! Right-click menu on a danmaku over the picture: 「屏蔽此用户」,
//! 「屏蔽关键词…」 (a small dialog prefilled with the text) and 「复制」. The
//! comment under the pointer is found once per click
//! ([`crate::danmaku_layer::DanmakuLayer::hit_test`]); playback is not
//! paused.

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use danmaku::Danmaku;
use gtk4::gdk;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::danmaku_filter::{AddOutcome, BlockEditor, BlockKind, BlockRule};

/// Title length before the ellipsis (characters; keeps CJK width in 200..280px).
const TITLE_CHARS: i32 = 18;

const CANCEL: &str = "cancel";
const CONFIRM: &str = "confirm";

/// One menu per page; each right-click builds a fresh popover on the
/// picture overlay (unparented when it closes or on drop).
pub struct DanmakuMenu {
    editor: Rc<BlockEditor>,
    popover: RefCell<Option<gtk4::Popover>>,
}

impl Drop for DanmakuMenu {
    fn drop(&mut self) {
        if let Some(p) = self.popover.get_mut().take()
            && p.parent().is_some()
        {
            p.popdown();
            p.unparent();
        }
    }
}

impl DanmakuMenu {
    pub fn new(editor: Rc<BlockEditor>) -> Rc<Self> {
        Rc::new(Self {
            editor,
            popover: RefCell::new(None),
        })
    }

    /// Opens the menu for `item` at `(x, y)` in `overlay` coordinates.
    pub fn show(self: &Rc<Self>, overlay: &gtk4::Overlay, x: f64, y: f64, item: Danmaku) {
        self.close();
        let popover = gtk4::Popover::new();
        popover.set_focusable(false);
        popover.set_autohide(true);
        popover.set_has_arrow(false);
        popover.set_position(gtk4::PositionType::Bottom);
        popover.set_width_request(200);
        popover.set_css_classes(&["bilinux-osd-popover", "bilinux-dm-context-popover"]);

        let rows = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let title = gtk4::Label::builder()
            .label(format!("「{}」", item.text))
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .max_width_chars(TITLE_CHARS)
            .margin_start(12)
            .margin_end(12)
            .height_request(30)
            .css_classes(["bilinux-dm-context-title"])
            .build();
        rows.append(&title);
        let separator = gtk4::Separator::new(gtk4::Orientation::Horizontal);
        separator.add_css_class("bilinux-osd-hsep");
        rows.append(&separator);
        let user = item_button("屏蔽此用户");
        user.set_sensitive(!item.mid_hash.is_empty());
        if item.mid_hash.is_empty() {
            user.add_css_class("bilinux-osd-item-dis");
            let content = user.child().and_downcast::<gtk4::Box>().expect("row box");
            content.append(
                &gtk4::Label::builder()
                    .label("没有用户信息")
                    .css_classes(["bilinux-osd-reason"])
                    .build(),
            );
        }
        let keyword = item_button("屏蔽关键词…");
        let copy = item_button("复制");
        rows.append(&user);
        rows.append(&keyword);
        rows.append(&copy);
        popover.set_child(Some(&crate::controls::popover_focus_host(&rows)));
        popover.connect_unmap(crate::controls::release_popover_focus);

        let item = Rc::new(item);
        let weak = Rc::downgrade(self);
        {
            let (weak, item, pop) = (weak.clone(), Rc::clone(&item), popover.downgrade());
            user.connect_clicked(move |_| {
                popdown(&pop);
                if let Some(this) = weak.upgrade() {
                    this.block_user(&item);
                }
            });
        }
        {
            let (weak, item, pop) = (weak.clone(), Rc::clone(&item), popover.downgrade());
            let window = overlay
                .root()
                .and_downcast::<gtk4::Window>()
                .map(|w| w.downgrade());
            keyword.connect_clicked(move |_| {
                popdown(&pop);
                if let Some(this) = weak.upgrade() {
                    let parent = window.as_ref().and_then(|w| w.upgrade());
                    this.ask_keyword(&item.text, parent.as_ref());
                }
            });
        }
        {
            let (weak, item, pop) = (weak.clone(), Rc::clone(&item), popover.downgrade());
            copy.connect_clicked(move |b| {
                popdown(&pop);
                b.clipboard().set_text(&item.text);
                if let Some(this) = weak.upgrade() {
                    this.editor.toast("已复制弹幕");
                }
            });
        }
        {
            // Unparent once closed; an idle so it is not done inside the
            // popover's own signal emission.
            let weak = weak.clone();
            popover.connect_closed(move |pop| {
                let pop = pop.downgrade();
                let weak: Weak<Self> = weak.clone();
                gtk4::glib::idle_add_local_once(move || {
                    let Some(pop) = pop.upgrade() else {
                        return;
                    };
                    if let Some(this) = weak.upgrade() {
                        let current = this.popover.borrow().as_ref() == Some(&pop);
                        if current {
                            this.popover.borrow_mut().take();
                        }
                    }
                    if pop.parent().is_some() {
                        pop.unparent();
                    }
                });
            });
        }

        popover.set_parent(overlay);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        *self.popover.borrow_mut() = Some(popover.clone());
        popover.popup();
    }

    /// Closes an open menu (page teardown).
    pub fn close(&self) {
        let old = self.popover.borrow_mut().take();
        if let Some(p) = old {
            p.popdown();
            if p.parent().is_some() {
                p.unparent();
            }
        }
    }

    fn block_user(self: &Rc<Self>, item: &Danmaku) {
        if item.mid_hash.is_empty() {
            return;
        }
        let rule = BlockRule {
            note: item.text.clone(),
            ..BlockRule::new(BlockKind::User, item.mid_hash.clone())
        };
        self.add_with_undo(rule);
    }

    /// 「屏蔽关键词…」: a dialog with the text prefilled; confirm adds it.
    fn ask_keyword(
        self: &Rc<Self>,
        text: &str,
        parent: Option<&gtk4::Window>,
    ) -> adw::MessageDialog {
        let dialog = adw::MessageDialog::new(parent, Some("屏蔽关键词"), None);
        dialog.set_width_request(372);
        dialog.set_body("包含这段文字的弹幕都不再显示");
        dialog.add_response(CANCEL, "取消");
        dialog.add_response(CONFIRM, "屏蔽");
        dialog.set_response_appearance(CONFIRM, adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some(CONFIRM));
        dialog.set_close_response(CANCEL);
        let entry = gtk4::Entry::builder()
            .text(text)
            .activates_default(true)
            .max_length(100)
            .height_request(34)
            .css_classes(["bilinux-dm-keyword-entry"])
            .build();
        dialog.set_extra_child(Some(&entry));
        dialog.set_response_enabled(CONFIRM, !text.trim().is_empty());
        {
            let dialog = dialog.downgrade();
            entry.connect_changed(move |e| {
                if let Some(d) = dialog.upgrade() {
                    d.set_response_enabled(CONFIRM, !e.text().trim().is_empty());
                }
            });
        }
        let weak = Rc::downgrade(self);
        let weak_entry = entry.downgrade();
        dialog.connect_response(Some(CONFIRM), move |_, _| {
            let Some(entry) = weak_entry.upgrade() else {
                return;
            };
            let text = entry.text().trim().to_owned();
            if let Some(this) = weak.upgrade()
                && !text.is_empty()
            {
                this.add_with_undo(BlockRule::new(BlockKind::Keyword, text));
            }
        });
        dialog.present();
        entry.grab_focus();
        dialog
    }

    /// Adds `rule`; toasts 「已屏蔽」 with 「撤销」 (removes it again), or
    /// 「已存在」.
    fn add_with_undo(&self, rule: BlockRule) {
        let (kind, filter) = (rule.kind, rule.filter.clone());
        match self.editor.add(rule) {
            AddOutcome::Added(_) => {
                let editor = Rc::downgrade(&self.editor);
                self.editor.toast_with_button("已屏蔽", "撤销", move || {
                    if let Some(editor) = editor.upgrade() {
                        editor.remove(kind, &filter);
                    }
                });
            }
            AddOutcome::Exists => self.editor.toast("已存在"),
            AddOutcome::Empty => {}
        }
    }
}

fn item_button(label: &str) -> gtk4::Button {
    let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    content.append(
        &gtk4::Label::builder()
            .label(label)
            .xalign(0.0)
            .hexpand(true)
            .build(),
    );
    let w = gtk4::Button::builder()
        .child(&content)
        .height_request(34)
        .css_classes(["bilinux-osd-item"])
        .build();
    w.set_can_focus(false);
    w.set_focusable(false);
    w
}

fn popdown(pop: &gtk4::glib::WeakRef<gtk4::Popover>) {
    if let Some(p) = pop.upgrade() {
        p.popdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use danmaku::Kind;
    use gtk4::glib;

    #[test]
    #[ignore = "needs Xvfb and an isolated BILINUX_CONFIG_DIR"]
    fn osd_context_menu_and_keyword_dialog() {
        gtk4::test_synced(|| {
            adw::init().expect("adw");
            let (controls, window, layer) = crate::controls::osd_test_controls(false);
            let overlay = window
                .child()
                .and_downcast::<gtk4::Overlay>()
                .expect("overlay");
            let editor = BlockEditor::new(&layer, overlay.upcast_ref());
            let menu = DanmakuMenu::new(editor.clone());
            let item = Danmaku {
                id: 1,
                time_ms: 0,
                kind: Kind::Scroll,
                size: 25,
                color: 0xffffff,
                text: "测试弹幕".into(),
                mid_hash: String::new(),
                weight: 0,
                own: false,
                rich: None,
            };
            window.present();
            let pump = || {
                while glib::MainContext::default().iteration(false) {}
            };
            pump();
            menu.show(&overlay, 120.0, 80.0, item);
            pump();
            let pop = menu.popover.borrow().as_ref().expect("popover").clone();
            assert!(pop.has_css_class("bilinux-osd-popover"));
            assert!(!pop.has_arrow());
            let rows = pop
                .child()
                .and_downcast::<gtk4::Stack>()
                .expect("focus host")
                .first_child()
                .and_downcast::<gtk4::Box>()
                .expect("rows");
            let title = rows
                .first_child()
                .and_downcast::<gtk4::Label>()
                .expect("title");
            assert_eq!(title.label().as_str(), "「测试弹幕」");
            assert_eq!(title.height_request(), 30);
            let separator = title.next_sibling().expect("separator");
            assert!(separator.is::<gtk4::Separator>());
            let user = separator
                .next_sibling()
                .and_downcast::<gtk4::Button>()
                .expect("user");
            assert!(!user.is_sensitive());
            assert_eq!(user.height_request(), 34);
            let reason = user
                .child()
                .and_downcast::<gtk4::Box>()
                .expect("content")
                .last_child()
                .and_downcast::<gtk4::Label>()
                .expect("reason");
            assert_eq!(reason.label().as_str(), "没有用户信息");
            pop.popdown();
            pump();
            assert!(pop.parent().is_none(), "closed popover is unparented");
            let dialog = menu.ask_keyword("测试关键词", Some(&window));
            pump();
            assert_eq!(dialog.width_request(), 372);
            let entry = dialog
                .extra_child()
                .and_downcast::<gtk4::Entry>()
                .expect("entry");
            assert_eq!(entry.height_request(), 34);
            assert_eq!(entry.text().as_str(), "测试关键词");
            assert!(
                gtk4::prelude::GtkWindowExt::focus(&dialog).is_some_and(|f| f
                    == *entry.upcast_ref::<gtk4::Widget>()
                    || f.is_ancestor(&entry))
            );
            dialog.response(CANCEL);
            pump();
            menu.close();
            editor.teardown();
            controls.teardown();
            layer.teardown();
            window.destroy();
        });
    }

    /// R3 (L15): exercise OSD popover open → `hide_now()` (split drag) →
    /// popover close → `hide_now()` → danmaku context menu reopen / close →
    /// teardown, checking state invariants and zero GTK criticals on stderr.
    #[test]
    #[ignore = "needs Xvfb and an isolated BILINUX_CONFIG_DIR"]
    fn osd_popover_hide_now_and_context_menu_teardown_no_critical() {
        gtk4::test_synced(|| {
            adw::init().expect("adw");
            let (controls, window, layer) = crate::controls::osd_test_controls(false);
            controls.set_danmaku(layer.clone());
            let overlay = window
                .child()
                .and_downcast::<gtk4::Overlay>()
                .expect("overlay");
            let editor = BlockEditor::new(&layer, overlay.upcast_ref());
            let menu = DanmakuMenu::new(editor.clone());
            let item = Danmaku {
                id: 2,
                time_ms: 0,
                kind: Kind::Scroll,
                size: 25,
                color: 0xffffff,
                text: "测试弹幕二".into(),
                mid_hash: "abc".into(),
                weight: 0,
                own: false,
                rich: None,
            };
            window.present();
            let pump = || {
                while glib::MainContext::default().iteration(false) {}
            };
            pump();

            // Open OSD "more" menu, attempt split-drag `hide_now()`, close menu, hide OSD.
            let more = controls.test_more();
            more.button.popup();
            pump();
            controls.hide_now();
            pump();
            more.popdown();
            pump();
            controls.hide_now();
            pump();

            // Open context menu twice in a row (re-entering close() while the
            // first popover's connect_closed idle is still pending), then close.
            menu.show(&overlay, 100.0, 60.0, item.clone());
            pump();
            let first = menu.popover.borrow().as_ref().expect("first").clone();
            menu.show(&overlay, 140.0, 90.0, item);
            pump();
            assert!(first.parent().is_none(), "replaced popover is unparented");
            let second = menu.popover.borrow().as_ref().expect("second").clone();
            assert!(second.parent().is_some());
            controls.hide_now();
            pump();
            menu.close();
            pump();
            assert!(second.parent().is_none(), "closed popover is unparented");

            editor.teardown();
            controls.teardown();
            layer.teardown();
            window.destroy();
            pump();
        });
    }
}
