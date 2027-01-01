//! Dedicated keyboard shortcuts sub-page (`tag = "shortcuts"`): lists all
//! 25 customizable actions grouped by category, plus a read-only reference for
//! fixed context shortcuts, with a modal key-capture window for rebinding.

use std::cell::RefCell;
use std::rc::Rc;

use gtk4::{gdk, glib, prelude::*};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::shortcuts::{
    self, FIXED_SHORTCUT_REFS, KeyChord, ShortcutAction, ShortcutCategory, ShortcutSettings,
};
use crate::theme;

/// Symmetric exterior margin that reserves space for the 32 px per-row reset
/// button (8 px gap + 32 px button) outside every `.boxed-list` while keeping
/// the card itself centered at 640 px inside the 720 px clamp.
const RESET_GAP_PX: i32 = 8;
const RESET_COL_PX: i32 = 32;
const SIDE_GUTTER_PX: i32 = RESET_GAP_PX + RESET_COL_PX;

/// Shell callbacks. `toast` must Weak-capture the window.
pub struct ShortcutsCtx {
    pub toast: Rc<dyn Fn(&str)>,
}

struct RowWidgets {
    action: ShortcutAction,
    keycaps: glib::WeakRef<gtk4::Box>,
    reset_btn: glib::WeakRef<gtk4::Button>,
}

pub fn build_page(ctx: ShortcutsCtx) -> adw::NavigationPage {
    theme::install();
    let ShortcutsCtx { toast } = ctx;
    let initial = shortcuts::settings();

    let column = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(24)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(16)
        .margin_end(16)
        .css_classes([theme::SETTINGS_COLUMN])
        .build();

    let mut tracked_rows = Vec::with_capacity(ShortcutAction::COUNT);
    let mut size_groups = Vec::with_capacity(ShortcutAction::COUNT);
    for category in ShortcutCategory::ALL {
        let group = adw::PreferencesGroup::builder()
            .title(category.title())
            .hexpand(true)
            .build();
        let listbox = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .hexpand(true)
            .css_classes(["boxed-list"])
            .build();
        let gutter = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .width_request(RESET_COL_PX)
            .margin_start(RESET_GAP_PX)
            .margin_top(1)
            .margin_bottom(1)
            .build();

        for action in ShortcutAction::ALL
            .into_iter()
            .filter(|a| a.category() == category)
        {
            let mut builder = adw::ActionRow::builder()
                .title(action.title())
                .activatable(true);
            if let Some(sub) = action.subtitle() {
                builder = builder.subtitle(sub);
            }
            let row = builder.build();

            let keycaps = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(4)
                .halign(gtk4::Align::End)
                .valign(gtk4::Align::Center)
                .build();
            render_binding_keycaps(&keycaps, initial.binding(action));
            row.add_suffix(&keycaps);

            let is_default = initial.is_action_default(action);
            let reset_btn = gtk4::Button::builder()
                .icon_name(crate::icons::REFRESH)
                .tooltip_text("恢复默认快捷键")
                .halign(gtk4::Align::Center)
                .valign(gtk4::Align::Center)
                .sensitive(!is_default)
                .focusable(!is_default)
                .can_target(!is_default)
                .css_classes(["flat", theme::ICON_BTN, theme::SHORTCUT_RESET_BTN])
                .build();

            {
                let toast = Rc::clone(&toast);
                let row_weak = row.downgrade();
                reset_btn.connect_clicked(move |_| {
                    let parent = row_weak
                        .upgrade()
                        .and_then(|r| r.root())
                        .and_downcast::<gtk4::Window>();
                    let default = action.default_chord();
                    let conflict = shortcuts::with(|s| s.conflict_for(action, default));
                    if conflict.is_some() {
                        present_capture_dialog(
                            parent.as_ref(),
                            action,
                            Some(default),
                            Rc::clone(&toast),
                        );
                        return;
                    }
                    match shortcuts::set_binding(action, Some(default)) {
                        Ok(_) => toast(&format!("已恢复「{}」为默认快捷键", action.title())),
                        Err(e) => {
                            tracing::warn!(error = %e, "cannot reset shortcut");
                            toast(&format!("无法保存快捷键设置：{e}"));
                        }
                    }
                });
            }

            {
                let toast = Rc::clone(&toast);
                row.connect_activated(move |row| {
                    let parent = row.root().and_downcast::<gtk4::Window>();
                    present_capture_dialog(parent.as_ref(), action, None, Rc::clone(&toast));
                });
            }

            let slot = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .valign(gtk4::Align::Fill)
                .build();
            let center_wrap = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Vertical)
                .valign(gtk4::Align::Center)
                .vexpand(true)
                .build();
            center_wrap.append(&reset_btn);
            slot.append(&center_wrap);

            let sg = gtk4::SizeGroup::new(gtk4::SizeGroupMode::Vertical);
            sg.add_widget(&row);
            sg.add_widget(&slot);
            size_groups.push(sg);

            listbox.append(&row);
            gutter.append(&slot);

            tracked_rows.push(RowWidgets {
                action,
                keycaps: keycaps.downgrade(),
                reset_btn: reset_btn.downgrade(),
            });
        }

        let list_with_gutter = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .hexpand(true)
            .build();
        list_with_gutter.append(&listbox);
        list_with_gutter.append(&gutter);
        group.add(&list_with_gutter);

        let wrapper = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .hexpand(true)
            .build();
        wrapper.append(&gtk4::Box::builder().width_request(SIDE_GUTTER_PX).build());
        wrapper.append(&group);
        column.append(&wrapper);
    }

    column.append(&fixed_reference_group());

    let clamp = adw::Clamp::builder()
        .maximum_size(640 + SIDE_GUTTER_PX * 2)
        .tightening_threshold(640 + SIDE_GUTTER_PX * 2)
        .child(&column)
        .build();

    let scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .hexpand(true)
        .vexpand(true)
        .child(&clamp)
        .build();
    crate::widgets::smooth_scroll::install(&scroll);

    let header = crate::widgets::page_chrome::header_bar();
    let reset_all_btn = gtk4::Button::builder()
        .label("恢复默认")
        .valign(gtk4::Align::Center)
        .sensitive(!initial.is_default())
        .css_classes([theme::SETTINGS_PILL_BTN])
        .build();
    {
        let toast = Rc::clone(&toast);
        reset_all_btn.connect_clicked(move |btn| {
            let parent = btn.root().and_downcast::<gtk4::Window>();
            let toast = Rc::clone(&toast);
            present_reset_all_confirm(parent.as_ref(), move || match shortcuts::reset_all() {
                Ok(()) => toast("已恢复默认快捷键"),
                Err(e) => {
                    tracing::warn!(error = %e, "cannot reset all shortcuts");
                    toast(&format!("无法保存快捷键设置：{e}"));
                }
            });
        });
    }
    header.pack_end(&reset_all_btn);

    let toolbar = crate::widgets::page_chrome::page_toolbar(&header, &[], scroll.upcast_ref());
    let page = adw::NavigationPage::with_tag(&toolbar, "键盘快捷键", "shortcuts");

    let reset_all_weak = reset_all_btn.downgrade();
    let listener: shortcuts::Listener = Rc::new(move |s: &ShortcutSettings| {
        if let Some(btn) = reset_all_weak.upgrade() {
            btn.set_sensitive(!s.is_default());
        }
        for entry in &tracked_rows {
            if let Some(box_) = entry.keycaps.upgrade() {
                render_binding_keycaps(&box_, s.binding(entry.action));
            }
            if let Some(btn) = entry.reset_btn.upgrade() {
                let customized = !s.is_action_default(entry.action);
                btn.set_sensitive(customized);
                btn.set_focusable(customized);
                btn.set_can_target(customized);
            }
        }
    });
    shortcuts::subscribe(&listener);
    page.connect_destroy(move |_| {
        let _keep = (&listener, &size_groups);
    });

    page
}

fn present_reset_all_confirm(
    parent: Option<&impl glib::object::IsA<gtk4::Window>>,
    on_restore: impl Fn() + 'static,
) {
    crate::confirm_dialog::present_confirm(
        parent,
        crate::confirm_dialog::ConfirmSpec {
            heading: "恢复默认快捷键？",
            body: "当前自定义快捷键将全部恢复为默认设置。",
            warning: None,
            confirm_id: "restore",
            confirm_label: "恢复",
            tone: crate::confirm_dialog::ConfirmTone::DestructiveFill,
        },
        on_restore,
    );
}

fn fixed_reference_group() -> gtk4::Box {
    let group = adw::PreferencesGroup::builder()
        .title("其他固定快捷键")
        .description("以下快捷键随上下文固定生效，暂不支持自定义")
        .hexpand(true)
        .build();
    let listbox = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .hexpand(true)
        .css_classes(["boxed-list"])
        .build();
    for item in FIXED_SHORTCUT_REFS {
        let mut builder = adw::ActionRow::builder()
            .title(item.title)
            .activatable(false);
        if let Some(sub) = item.subtitle {
            builder = builder.subtitle(sub);
        }
        let row = builder.build();
        let alts = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Center)
            .build();
        for (i, tokens) in item.alternatives.iter().enumerate() {
            if i > 0 {
                alts.append(
                    &gtk4::Label::builder()
                        .label("/")
                        .css_classes(["dim-label"])
                        .build(),
                );
            }
            let chord_box = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(4)
                .valign(gtk4::Align::Center)
                .build();
            append_token_keycaps(&chord_box, tokens);
            alts.append(&chord_box);
        }
        row.add_suffix(&alts);
        listbox.append(&row);
    }
    let list_with_gutter = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .hexpand(true)
        .build();
    list_with_gutter.append(&listbox);
    list_with_gutter.append(
        &gtk4::Box::builder()
            .width_request(RESET_COL_PX)
            .margin_start(RESET_GAP_PX)
            .build(),
    );
    group.add(&list_with_gutter);

    let wrapper = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .hexpand(true)
        .build();
    wrapper.append(&gtk4::Box::builder().width_request(SIDE_GUTTER_PX).build());
    wrapper.append(&group);
    wrapper
}

fn clear_children(container: &gtk4::Box) {
    while let Some(child) = container.first_child() {
        container.remove(&child);
    }
}

fn append_token_keycaps(container: &gtk4::Box, tokens: &[impl AsRef<str>]) {
    for token in tokens {
        let label = gtk4::Label::builder()
            .label(token.as_ref())
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .css_classes([theme::SHORTCUT_KEYCAP])
            .build();
        container.append(&label);
    }
}

fn render_binding_keycaps(container: &gtk4::Box, binding: Option<KeyChord>) {
    clear_children(container);
    match binding {
        Some(chord) => {
            let tokens = chord.display_tokens();
            append_token_keycaps(container, &tokens);
        }
        None => {
            let label = gtk4::Label::builder()
                .label("未绑定")
                .css_classes(["dim-label", theme::SHORTCUT_UNBOUND])
                .build();
            container.append(&label);
        }
    }
}

fn commit_binding(
    action: ShortcutAction,
    chord: KeyChord,
    replaced: Option<ShortcutAction>,
    toast: &Rc<dyn Fn(&str)>,
) {
    match shortcuts::set_binding(action, Some(chord)) {
        Ok(_) => match replaced {
            Some(other) => toast(&format!(
                "已将 {} 改绑给「{}」，「{}」已清除",
                chord.display_string(),
                action.title(),
                other.title()
            )),
            None => toast(&format!(
                "已将「{}」快捷键设为 {}",
                action.title(),
                chord.display_string()
            )),
        },
        Err(e) => {
            tracing::warn!(error = %e, "cannot save shortcut binding");
            toast(&format!("无法保存快捷键设置：{e}"));
        }
    }
}

/// Present a modal `adw::Window` that captures a key chord in the Capture
/// phase. Using `adw::Window` instead of `adw::MessageDialog` ensures `Space`
/// and `Enter` are captured as bindings rather than activating dialog buttons.
fn present_capture_dialog(
    parent: Option<&gtk4::Window>,
    action: ShortcutAction,
    initial_conflict_chord: Option<KeyChord>,
    toast: Rc<dyn Fn(&str)>,
) -> adw::Window {
    theme::install();
    let current = shortcuts::settings();
    let current_binding = current.binding(action);

    let dialog = adw::Window::builder()
        .title(format!("设置「{}」快捷键", action.title()))
        .modal(true)
        .resizable(false)
        .default_width(420)
        .destroy_with_parent(true)
        .build();
    if let Some(parent) = parent {
        dialog.set_transient_for(Some(parent));
    }
    gtk4::prelude::GtkWindowExt::set_default_widget(&dialog, None::<&gtk4::Widget>);

    let header = adw::HeaderBar::builder()
        .show_end_title_buttons(false)
        .show_start_title_buttons(false)
        .build();
    let body = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(16)
        .margin_top(12)
        .margin_bottom(20)
        .margin_start(20)
        .margin_end(20)
        .build();

    let desc = gtk4::Label::builder()
        .label("请按下新的快捷键组合，按 Esc 取消")
        .halign(gtk4::Align::Center)
        .css_classes(["dim-label"])
        .build();

    let preview_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .halign(gtk4::Align::Fill)
        .valign(gtk4::Align::Center)
        .css_classes([theme::SHORTCUT_CAPTURE_BOX])
        .build();
    let preview_inner = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(4)
        .halign(gtk4::Align::Center)
        .hexpand(true)
        .build();
    preview_box.append(&preview_inner);
    render_binding_keycaps(&preview_inner, current_binding);

    let conflict_label = gtk4::Label::builder()
        .wrap(true)
        .justify(gtk4::Justification::Center)
        .halign(gtk4::Align::Center)
        .visible(false)
        .css_classes([theme::SHORTCUT_CAPTURE_CONFLICT])
        .build();

    let button_row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(8)
        .margin_top(4)
        .build();

    let clear_btn = gtk4::Button::builder()
        .label("清除绑定")
        .sensitive(current_binding.is_some())
        .focus_on_click(false)
        .css_classes(["flat", theme::DESTRUCTIVE_TEXT])
        .build();
    let reset_btn = gtk4::Button::builder()
        .label("恢复默认")
        .visible(!current.is_action_default(action))
        .focus_on_click(false)
        .css_classes(["flat", theme::SETTINGS_PILL_BTN])
        .build();
    let spacer = gtk4::Box::builder().hexpand(true).build();
    let cancel_btn = gtk4::Button::builder()
        .label("取消")
        .focus_on_click(false)
        .css_classes([theme::SETTINGS_PILL_BTN])
        .build();
    let replace_btn = gtk4::Button::builder()
        .label("替换")
        .visible(false)
        .focus_on_click(false)
        .css_classes([theme::SHORTCUT_REPLACE_BTN])
        .build();

    button_row.append(&clear_btn);
    button_row.append(&reset_btn);
    button_row.append(&spacer);
    button_row.append(&cancel_btn);
    button_row.append(&replace_btn);

    body.append(&desc);
    body.append(&preview_box);
    body.append(&conflict_label);
    body.append(&button_row);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_top_bar(&header);
    toolbar.set_content(Some(&body));
    dialog.set_content(Some(&toolbar));
    crate::app_window::reset_stale_focus_chain(dialog.upcast_ref());

    let pending_conflict: Rc<RefCell<Option<(KeyChord, ShortcutAction)>>> =
        Rc::new(RefCell::new(None));

    let apply_conflict = {
        let preview_inner = preview_inner.downgrade();
        let conflict_label = conflict_label.downgrade();
        let replace_btn = replace_btn.downgrade();
        let pending_conflict = Rc::clone(&pending_conflict);
        Rc::new(move |chord: KeyChord, other: ShortcutAction| {
            *pending_conflict.borrow_mut() = Some((chord, other));
            if let Some(preview) = preview_inner.upgrade() {
                render_binding_keycaps(&preview, Some(chord));
            }
            if let Some(lbl) = conflict_label.upgrade() {
                lbl.set_label(&format!(
                    "{} 已分配给「{}」",
                    chord.display_string(),
                    other.title()
                ));
                lbl.set_visible(true);
            }
            if let Some(btn) = replace_btn.upgrade() {
                btn.set_visible(true);
            }
        })
    };

    if let Some(chord) = initial_conflict_chord
        && let Some(other) = current.conflict_for(action, chord)
    {
        apply_conflict(chord, other);
    }

    {
        let dlg = dialog.downgrade();
        cancel_btn.connect_clicked(move |_| {
            if let Some(dlg) = dlg.upgrade() {
                dlg.close();
            }
        });
    }

    {
        let dlg = dialog.downgrade();
        let toast = Rc::clone(&toast);
        clear_btn.connect_clicked(move |_| {
            match shortcuts::set_binding(action, None) {
                Ok(_) => toast(&format!("已清除「{}」的快捷键", action.title())),
                Err(e) => {
                    tracing::warn!(error = %e, "cannot clear shortcut binding");
                    toast(&format!("无法保存快捷键设置：{e}"));
                }
            }
            if let Some(dlg) = dlg.upgrade() {
                dlg.close();
            }
        });
    }

    {
        let dlg = dialog.downgrade();
        let toast = Rc::clone(&toast);
        let apply_conflict = Rc::clone(&apply_conflict);
        reset_btn.connect_clicked(move |_| {
            let default = action.default_chord();
            if let Some(other) = shortcuts::with(|s| s.conflict_for(action, default)) {
                apply_conflict(default, other);
                return;
            }
            commit_binding(action, default, None, &toast);
            if let Some(dlg) = dlg.upgrade() {
                dlg.close();
            }
        });
    }

    {
        let dlg = dialog.downgrade();
        let toast = Rc::clone(&toast);
        let pending_conflict = Rc::clone(&pending_conflict);
        replace_btn.connect_clicked(move |_| {
            let pending = pending_conflict.borrow_mut().take();
            if let Some((chord, other)) = pending {
                commit_binding(action, chord, Some(other), &toast);
            }
            if let Some(dlg) = dlg.upgrade() {
                dlg.close();
            }
        });
    }

    let keys = gtk4::EventControllerKey::new();
    keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
    {
        let dlg = dialog.downgrade();
        let conflict_label = conflict_label.downgrade();
        let replace_btn = replace_btn.downgrade();
        let pending_conflict = Rc::clone(&pending_conflict);
        let toast = Rc::clone(&toast);
        keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(chord) = KeyChord::normalize(key, mods) else {
                // Standalone modifier key: keep waiting for the main key.
                return glib::Propagation::Stop;
            };
            if chord.mods.is_empty() && chord.key == gdk::Key::Escape {
                if let Some(dlg) = dlg.upgrade() {
                    dlg.close();
                }
                return glib::Propagation::Stop;
            }
            if chord.is_reserved_fixed() {
                *pending_conflict.borrow_mut() = None;
                if let Some(lbl) = conflict_label.upgrade() {
                    lbl.set_label("BackSpace 为固定返回键，无法绑定");
                    lbl.set_visible(true);
                }
                if let Some(btn) = replace_btn.upgrade() {
                    btn.set_visible(false);
                }
                return glib::Propagation::Stop;
            }
            let (existing, conflict) =
                shortcuts::with(|s| (s.binding(action), s.conflict_for(action, chord)));
            if existing == Some(chord) {
                if let Some(dlg) = dlg.upgrade() {
                    dlg.close();
                }
                return glib::Propagation::Stop;
            }
            if let Some(other) = conflict {
                apply_conflict(chord, other);
                return glib::Propagation::Stop;
            }
            commit_binding(action, chord, None, &toast);
            if let Some(dlg) = dlg.upgrade() {
                dlg.close();
            }
            glib::Propagation::Stop
        });
    }
    dialog.add_controller(keys);

    dialog.present();
    dialog
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::settings::tests::{descendants, isolate_widget_test, settle};
    use std::cell::Cell;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn send_capture_key(dialog: &adw::Window, key: gdk::Key, mods: gdk::ModifierType) {
        use gtk4::glib::translate::IntoGlib;
        let ctrl = dialog
            .observe_controllers()
            .into_iter()
            .filter_map(|o| o.ok().and_downcast::<gtk4::EventControllerKey>())
            .find(|c| c.propagation_phase() == gtk4::PropagationPhase::Capture)
            .expect("capture key controller");
        let _ = ctrl.emit_by_name::<bool>("key-pressed", &[&key.into_glib(), &0u32, &mods]);
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24' cargo test -p bilinux shortcuts_page_widget_checks -- --ignored --exact --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn shortcuts_page_widget_checks() {
        if isolate_widget_test("pages::shortcuts::tests::shortcuts_page_widget_checks") {
            return;
        }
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

        let messages = Rc::new(RefCell::new(Vec::<String>::new()));
        let sink = Rc::clone(&messages);
        let overlay = adw::ToastOverlay::new();
        let slot: crate::toasts::ToastSlot = Rc::default();
        let toast_slot = Rc::clone(&slot);
        let toast_overlay = overlay.clone();
        let page = build_page(ShortcutsCtx {
            toast: Rc::new(move |msg| {
                sink.borrow_mut().push(msg.to_owned());
                let was_live = crate::toasts::any_on(&toast_overlay);
                let old = toast_slot.borrow().clone();
                let dismissed = Rc::new(Cell::new(false));
                if let Some(old) = &old {
                    let flag = Rc::clone(&dismissed);
                    old.connect_dismissed(move |_| flag.set(true));
                }
                crate::toasts::show_replacing(&toast_overlay, msg, &toast_slot);
                if old.is_some() && was_live {
                    assert!(dismissed.get());
                }
                let current = toast_slot.borrow().clone().unwrap();
                assert!(current.custom_title().is_none());
                assert_eq!(current.title().as_deref(), Some(msg));
            }),
        });
        overlay.set_child(Some(&page));
        let window = gtk4::Window::builder()
            .default_width(960)
            .default_height(720)
            .child(&overlay)
            .build();
        crate::app_window::reset_stale_focus_chain(&window);
        window.present();
        settle(350);

        let widgets = descendants(page.upcast_ref());
        let groups: Vec<_> = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<adw::PreferencesGroup>().ok())
            .collect();
        assert_eq!(groups.len(), 4);
        assert_eq!(groups[0].title(), "播放控制");
        assert_eq!(groups[1].title(), "视频互动");
        assert_eq!(groups[2].title(), "窗口与标签");
        assert_eq!(groups[3].title(), "其他固定快捷键");

        let rows: Vec<_> = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<adw::ActionRow>().ok())
            .collect();
        let activatable_rows: Vec<_> = rows.iter().filter(|r| r.is_activatable()).collect();
        assert_eq!(activatable_rows.len(), ShortcutAction::COUNT);

        let header_reset = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<gtk4::Button>().ok())
            .find(|b| b.label().as_deref() == Some("恢复默认"))
            .expect("header reset button");
        assert!(!header_reset.is_sensitive());

        // No empty internal boxed-list should be visible inside any PreferencesGroup.
        let visible_boxed_lists: Vec<_> = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<gtk4::ListBox>().ok())
            .filter(|lb| lb.has_css_class("boxed-list") && lb.is_visible())
            .collect();
        assert_eq!(visible_boxed_lists.len(), 4);
        for lb in &visible_boxed_lists {
            assert!(
                lb.first_child().is_some(),
                "no empty boxed-list should remain visible"
            );
        }

        let reset_btns: Vec<_> = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<gtk4::Button>().ok())
            .filter(|b| b.has_css_class(theme::SHORTCUT_RESET_BTN))
            .collect();
        assert_eq!(reset_btns.len(), ShortcutAction::COUNT);
        for btn in &reset_btns {
            assert!(!btn.is_sensitive());
            assert!(!btn.can_target());
        }

        // Verify all keycaps sit flush to the same right X edge across all 4 groups.
        let keycap_right_edge = |title: &str| -> f32 {
            let row = rows
                .iter()
                .find(|r| r.title() == title)
                .unwrap_or_else(|| panic!("missing row {title}"));
            let max_x = descendants(row.upcast_ref())
                .into_iter()
                .filter(|w| w.has_css_class(theme::SHORTCUT_KEYCAP))
                .map(|w| {
                    let b = w.compute_bounds(&page).expect("keycap bounds");
                    b.x() + b.width()
                })
                .fold(f32::NEG_INFINITY, f32::max);
            assert!(max_x.is_finite(), "row {title} has no keycap");
            max_x
        };
        let assert_right_aligned = |phase: &str| {
            let ref_x = keycap_right_edge(ShortcutAction::PlayPause.title());
            for title in [
                ShortcutAction::ToggleWindowFill.title(),
                ShortcutAction::SpeedDown.title(),
                ShortcutAction::Like.title(),
                ShortcutAction::QuitApp.title(),
                FIXED_SHORTCUT_REFS[0].title,
            ] {
                let x = keycap_right_edge(title);
                assert!(
                    (x - ref_x).abs() <= 1.0,
                    "{phase}: row {title} right edge {x} != {ref_x}"
                );
            }
        };
        assert_right_aligned("default");

        // Verify exterior reset buttons sit outside their boxed-list and align vertically
        // for both single-line (PlayPause) and two-line (SpeedDown) rows.
        let play_idx = ShortcutAction::ALL
            .iter()
            .position(|a| *a == ShortcutAction::PlayPause)
            .unwrap();
        let speed_idx = ShortcutAction::ALL
            .iter()
            .position(|a| *a == ShortcutAction::SpeedDown)
            .unwrap();
        for (action, idx) in [
            (ShortcutAction::PlayPause, play_idx),
            (ShortcutAction::SpeedDown, speed_idx),
        ] {
            let row = activatable_rows
                .iter()
                .find(|r| r.title() == action.title())
                .unwrap();
            let lb = row
                .parent()
                .and_downcast::<gtk4::ListBox>()
                .expect("row listbox");
            let lb_bounds = lb.compute_bounds(&page).expect("listbox bounds");
            let row_bounds = row.compute_bounds(&page).expect("row bounds");
            let btn = &reset_btns[idx];
            assert!(
                !btn.is_ancestor(&lb),
                "reset button must live outside boxed-list"
            );
            let btn_bounds = btn.compute_bounds(&page).expect("reset btn bounds");
            assert!(
                btn_bounds.x() >= lb_bounds.x() + lb_bounds.width(),
                "reset btn x={} must be >= listbox right={}",
                btn_bounds.x(),
                lb_bounds.x() + lb_bounds.width()
            );
            let row_mid = row_bounds.y() + row_bounds.height() * 0.5;
            let btn_mid = btn_bounds.y() + btn_bounds.height() * 0.5;
            assert!(
                (row_mid - btn_mid).abs() <= 2.0,
                "{action:?}: reset btn mid {btn_mid} misaligned with row mid {row_mid}"
            );
        }

        // 1. Capture new key (PlayPause -> K).
        let play_row = activatable_rows
            .iter()
            .find(|r| r.title() == ShortcutAction::PlayPause.title())
            .expect("play row");
        play_row.emit_by_name::<()>("activated", &[]);
        settle(80);
        let dlg = gtk4::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<adw::Window>().ok())
            .find(|w| w.is_visible())
            .expect("capture dialog");
        assert_eq!(dlg.default_width(), 420);
        // Reserved BackSpace shows inline warning and keeps dialog open.
        send_capture_key(&dlg, gdk::Key::BackSpace, gdk::ModifierType::empty());
        settle(40);
        assert!(dlg.is_visible());
        assert!(
            descendants(dlg.upcast_ref())
                .iter()
                .filter_map(|w| w.clone().downcast::<gtk4::Label>().ok())
                .any(|l| l.label().contains("BackSpace"))
        );
        // Assign K -> saves immediately and closes.
        send_capture_key(&dlg, gdk::Key::k, gdk::ModifierType::empty());
        settle(80);
        assert!(!dlg.is_visible());
        drop(dlg);
        assert_eq!(
            shortcuts::settings().binding(ShortcutAction::PlayPause),
            KeyChord::normalize(gdk::Key::k, gdk::ModifierType::empty())
        );
        assert_eq!(
            shortcuts::load(&shortcuts::settings_path()).binding(ShortcutAction::PlayPause),
            KeyChord::normalize(gdk::Key::k, gdk::ModifierType::empty())
        );
        assert!(header_reset.is_sensitive());
        assert!(reset_btns[play_idx].is_sensitive());
        assert!(reset_btns[play_idx].can_target());
        assert_right_aligned("customized");

        // 2. Conflict + Replace (PlayPause -> M, clearing ToggleMute).
        play_row.emit_by_name::<()>("activated", &[]);
        settle(80);
        let dlg2 = gtk4::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<adw::Window>().ok())
            .find(|w| w.is_visible())
            .expect("capture dialog 2");
        send_capture_key(&dlg2, gdk::Key::m, gdk::ModifierType::empty());
        settle(40);
        assert!(dlg2.is_visible());
        let replace_btn = descendants(dlg2.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk4::Button>().ok())
            .find(|b| b.has_css_class(theme::SHORTCUT_REPLACE_BTN))
            .expect("replace button");
        assert!(replace_btn.is_visible());
        replace_btn.emit_clicked();
        settle(80);
        drop(replace_btn);
        drop(dlg2);
        assert_eq!(
            shortcuts::settings().binding(ShortcutAction::PlayPause),
            Some(ShortcutAction::ToggleMute.default_chord())
        );
        assert_eq!(
            shortcuts::settings().binding(ShortcutAction::ToggleMute),
            None
        );

        // 3. Esc cancels without mutating bindings.
        let mute_row = activatable_rows
            .iter()
            .find(|r| r.title() == ShortcutAction::ToggleMute.title())
            .expect("mute row");
        mute_row.emit_by_name::<()>("activated", &[]);
        settle(80);
        let dlg3 = gtk4::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<adw::Window>().ok())
            .find(|w| w.is_visible())
            .expect("capture dialog 3");
        send_capture_key(&dlg3, gdk::Key::Escape, gdk::ModifierType::empty());
        settle(80);
        drop(dlg3);
        assert_eq!(
            shortcuts::settings().binding(ShortcutAction::ToggleMute),
            None
        );

        // 4. Unbind (PlayPause -> None).
        play_row.emit_by_name::<()>("activated", &[]);
        settle(80);
        let dlg4 = gtk4::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<adw::Window>().ok())
            .find(|w| w.is_visible())
            .expect("capture dialog 4");
        let clear_btn = descendants(dlg4.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk4::Button>().ok())
            .find(|b| b.label().as_deref() == Some("清除绑定"))
            .expect("clear button");
        clear_btn.emit_clicked();
        settle(80);
        drop(clear_btn);
        drop(dlg4);
        assert_eq!(
            shortcuts::settings().binding(ShortcutAction::PlayPause),
            None
        );

        // 5. Single-row reset (PlayPause back to Space) via exterior gutter button.
        let play_reset = &reset_btns[play_idx];
        assert!(play_reset.is_sensitive());
        play_reset.emit_clicked();
        settle(80);
        assert!(!play_reset.is_sensitive());
        assert!(!play_reset.can_target());
        assert_eq!(
            shortcuts::settings().binding(ShortcutAction::PlayPause),
            Some(ShortcutAction::PlayPause.default_chord())
        );

        // 6. Reset-all confirmation dialog restores ToggleMute as well.
        header_reset.emit_clicked();
        settle(80);
        let confirm = gtk4::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
            .find(|w| w.is_visible())
            .expect("reset all confirm dialog");
        assert_eq!(confirm.heading().as_deref(), Some("恢复默认快捷键？"));
        confirm.response("restore");
        settle(80);
        drop(confirm);
        assert!(shortcuts::settings().is_default());
        assert!(!header_reset.is_sensitive());
        assert_eq!(
            messages.borrow().last().map(String::as_str),
            Some("已恢复默认快捷键")
        );

        // 7. Static page paints 0 frames.
        gtk4::prelude::GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
        settle(300);
        if let Some(toast) = slot.borrow_mut().take() {
            toast.dismiss();
        }
        settle(900);
        let paints = Rc::new(Cell::new(0u32));
        let counter = Rc::clone(&paints);
        window
            .frame_clock()
            .unwrap()
            .connect_after_paint(move |_| counter.set(counter.get() + 1));
        settle(250);
        assert_eq!(paints.get(), 0, "idle shortcuts page must not redraw");

        window.destroy();
        drop(reset_btns);
        drop(visible_boxed_lists);
        drop(header_reset);
        drop(activatable_rows);
        drop(widgets);
        drop(groups);
        drop(rows);
        drop(page);
        drop(window);
        settle(30);
        assert_eq!(criticals.load(Ordering::Relaxed), 0, "0 Gtk-CRITICAL");
    }
}
