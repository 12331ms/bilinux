//! 「屏蔽」 sub-page of the danmaku popover: type switches, the weight level,
//! and the keyword / regex / user rule lists with 「从云端同步」. Edits go
//! through [`BlockEditor`]; nothing here drives frames. Contract:
//!
//! The entry is the only focusable widget (player keys yield while it has
//! focus, see `Controls::on_key`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;

use crate::danmaku_filter::{AddOutcome, BlockEditor, BlockKind, BlockRule, Listener};
use crate::danmaku_layer::DanmakuLayer;
use crate::danmaku_panel::{
    note_label, row, row_slider, segmented, separator, subpage_header, unfocusable_tree,
    value_label,
};
use crate::danmaku_settings::{self, BLOCK_LEVEL_MAX};

/// Rule kinds in switcher order.
const KINDS: [(BlockKind, &str); 3] = [
    (BlockKind::Keyword, "关键词"),
    (BlockKind::Regex, "正则"),
    (BlockKind::User, "用户"),
];

/// Height cap of the rule list (logical px); it scrolls beyond.
const LIST_MAX_HEIGHT: i32 = 200;

pub struct BlockPage {
    /// The page widget (added to the popover's stack).
    pub root: gtk4::Box,
    /// 「‹ 返回」; the panel switches the stack back.
    pub back: gtk4::Button,
    layer: Rc<DanmakuLayer>,
    editor: Rc<BlockEditor>,
    /// Scroll / top / bottom / colour; active = hidden.
    types: [gtk4::ToggleButton; 4],
    level: gtk4::Scale,
    level_value: gtk4::Label,
    kinds: [gtk4::ToggleButton; 3],
    input_row: gtk4::Box,
    user_hint: gtk4::Label,
    entry: gtk4::Entry,
    add: gtk4::Button,
    duplicate: gtk4::Box,
    list: gtk4::Box,
    empty: gtk4::Label,
    sync: gtk4::Button,
    spinner: gtk4::Spinner,
    spinner_slot: gtk4::Box,
    list_scroll: gtk4::ScrolledWindow,
    sync_status: gtk4::Box,
    sync_status_label: gtk4::Label,
    sync_status_icon: gtk4::Image,
    kind: Cell<BlockKind>,
    updating: Cell<bool>,
    dragging: Cell<bool>,
    pending: Cell<bool>,
    listener: RefCell<Option<Rc<Listener>>>,
}

impl BlockPage {
    pub fn new(layer: Rc<DanmakuLayer>, editor: Rc<BlockEditor>) -> Rc<Self> {
        let root = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        root.set_focusable(false);
        let sync = gtk4::Button::builder()
            .icon_name(crate::icons::SYNC)
            .tooltip_text("从云端同步")
            .focusable(false)
            .css_classes(["flat", "bilinux-dm-icon-btn"])
            .build();
        let spinner = gtk4::Spinner::builder()
            .width_request(16)
            .height_request(16)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .focusable(false)
            .build();
        let spinner_slot = gtk4::Box::builder()
            .width_request(32)
            .height_request(32)
            .homogeneous(true)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .visible(false)
            .build();
        spinner_slot.append(&spinner);
        let slot = gtk4::Box::builder()
            .width_request(32)
            .height_request(32)
            .build();
        slot.append(&sync);
        slot.append(&spinner_slot);
        let (header, back) = subpage_header("屏蔽", Some(slot.upcast_ref()));
        root.append(&header);
        root.append(&separator());
        let types = ["滚动", "顶部", "底部", "彩色"].map(toggle);
        root.append(&row("屏蔽类型", &segmented(&types, false)));
        let level = gtk4::Scale::with_range(
            gtk4::Orientation::Horizontal,
            0.0,
            f64::from(BLOCK_LEVEL_MAX),
            1.0,
        );
        level.set_draw_value(false);
        level.set_digits(0);
        level.set_increments(1.0, 1.0);
        level.set_round_digits(0);
        level.set_focusable(false);
        level.set_width_request(140);
        level.set_valign(gtk4::Align::Center);
        level.add_css_class("bilinux-dm-scale");
        level.set_tooltip_text(Some("隐藏权重低于所选等级的弹幕，0 为不屏蔽"));
        let level_value = value_label();
        root.append(&row_slider("屏蔽等级", &level, &level_value));
        let kinds = KINDS.map(|(_, title)| toggle(title));
        kinds[1].set_group(Some(&kinds[0]));
        kinds[2].set_group(Some(&kinds[0]));
        kinds[0].set_active(true);
        root.append(&segmented(&kinds, true));
        let entry = gtk4::Entry::builder()
            .hexpand(true)
            .width_chars(10)
            .max_width_chars(10)
            .max_length(100)
            .css_classes(["bilinux-dm-block-entry"])
            .build();
        let add = gtk4::Button::builder()
            .label("添加")
            .focusable(false)
            .css_classes(["bilinux-dm-add"])
            .build();
        let input_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        input_row.append(&entry);
        input_row.append(&add);
        root.append(&input_row);
        let duplicate = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        let warning = gtk4::Image::from_icon_name(crate::icons::WARNING);
        warning.set_pixel_size(12);
        warning.add_css_class("bilinux-dm-error");
        let duplicate_label = note_label();
        duplicate_label.set_label("已存在");
        duplicate_label.add_css_class("bilinux-dm-error");
        duplicate.append(&warning);
        duplicate.append(&duplicate_label);
        duplicate.set_visible(false);
        root.append(&duplicate);
        let user_hint = note_label();
        user_hint.set_label("在视频上右键弹幕可屏蔽发送者");
        user_hint.set_height_request(34);
        user_hint.set_visible(false);
        root.append(&user_hint);
        let list = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let empty = note_label();
        let list_box = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        list_box.append(&empty);
        list_box.append(&list);
        let list_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_height(true)
            .max_content_height(LIST_MAX_HEIGHT)
            .child(&list_box)
            .focusable(false)
            .css_classes(["bilinux-dm-dimmed"])
            .build();
        crate::widgets::smooth_scroll::install(&list_scroll);
        root.append(&list_scroll);
        let sync_status = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        let sync_status_icon = gtk4::Image::from_icon_name(crate::icons::WARNING);
        sync_status_icon.set_pixel_size(12);
        sync_status_icon.add_css_class("bilinux-dm-error");
        let sync_status_label = note_label();
        sync_status.append(&sync_status_icon);
        sync_status.append(&sync_status_label);
        sync_status.set_visible(false);
        root.append(&sync_status);
        unfocusable_tree(root.upcast_ref());
        let this = Rc::new(Self {
            root,
            back,
            layer,
            editor,
            types,
            level,
            level_value,
            kinds,
            input_row,
            user_hint,
            entry,
            add: add.clone(),
            duplicate,
            list,
            empty,
            sync,
            spinner,
            spinner_slot,
            list_scroll,
            sync_status,
            sync_status_label,
            sync_status_icon,
            kind: Cell::new(BlockKind::Keyword),
            updating: Cell::new(false),
            dragging: Cell::new(false),
            pending: Cell::new(false),
            listener: RefCell::new(None),
        });
        this.bind(&add);
        this.refresh();
        let weak = Rc::downgrade(&this);
        this.root.connect_unmap(move |_| {
            if let Some(this) = weak.upgrade() {
                this.spinner.stop();
            }
        });
        let weak = Rc::downgrade(&this);
        this.root.connect_map(move |_| {
            if let Some(this) = weak.upgrade() {
                this.refresh_sync_state();
            }
        });
        this
    }

    pub(crate) fn rule_count(&self) -> usize {
        self.editor.rules().len()
    }

    /// Re-reads settings, rules and the login state (popover shown).
    pub fn refresh(&self) {
        self.updating.set(true);
        let s = self.layer.settings();
        for (b, on) in
            self.types
                .iter()
                .zip([s.block_scroll, s.block_top, s.block_bottom, s.block_color])
        {
            b.set_active(on);
        }
        self.level.set_value(f64::from(s.block_level));
        self.updating.set(false);
        self.refresh_level_label();
        self.refresh_rules();
    }

    /// Settled slider changes still pending (popover closed mid-drag).
    pub fn flush_pending(&self) {
        if self.pending.replace(false) {
            self.apply_settings();
        }
    }

    fn bind(self: &Rc<Self>, add: &gtk4::Button) {
        // Weak captures only: these handlers live on widgets this page owns.
        for b in &self.types {
            let this = Rc::downgrade(self);
            b.connect_toggled(move |_| {
                if let Some(this) = this.upgrade() {
                    this.apply_settings();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.level.connect_value_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_level_changed();
                }
            });
            // Same press..release bracket as the appearance sliders: the
            // relayout waits for release while dragging.
            let legacy = gtk4::EventControllerLegacy::new();
            legacy.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let this = Rc::downgrade(self);
            legacy.connect_event(move |_, event| {
                use gtk4::gdk::EventType;
                if let Some(this) = this.upgrade() {
                    match event.event_type() {
                        EventType::ButtonPress | EventType::TouchBegin => this.dragging.set(true),
                        EventType::ButtonRelease | EventType::TouchEnd | EventType::TouchCancel => {
                            this.dragging.set(false);
                            this.flush_pending();
                        }
                        _ => {}
                    }
                }
                gtk4::glib::Propagation::Proceed
            });
            self.level.add_controller(legacy);
        }
        for (i, b) in self.kinds.iter().enumerate() {
            let this = Rc::downgrade(self);
            b.connect_toggled(move |b| {
                if b.is_active()
                    && let Some(this) = this.upgrade()
                {
                    this.kind.set(KINDS[i].0);
                    this.refresh_rules();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            add.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.add_from_entry();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.entry.connect_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.update_input_state();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.entry.connect_activate(move |_| {
                if let Some(this) = this.upgrade() {
                    this.add_from_entry();
                }
            });
        }
        {
            let editor = Rc::downgrade(&self.editor);
            self.sync.connect_clicked(move |_| {
                if let Some(editor) = editor.upgrade() {
                    editor.sync();
                }
            });
        }
        let this = Rc::downgrade(self);
        let listener: Rc<Listener> = Rc::new(move || {
            if let Some(this) = this.upgrade() {
                this.refresh_rules();
            }
        });
        self.editor.subscribe(&listener);
        *self.listener.borrow_mut() = Some(listener);
    }

    fn on_level_changed(&self) {
        if self.updating.get() {
            return;
        }
        self.refresh_level_label();
        if self.dragging.get() {
            self.pending.set(true);
        } else {
            self.apply_settings();
        }
    }

    /// Type switches and level → settings (saved; the layer re-lays out).
    fn apply_settings(&self) {
        if self.updating.get() {
            return;
        }
        self.pending.set(false);
        let mut s = self.layer.settings();
        s.block_scroll = self.types[0].is_active();
        s.block_top = self.types[1].is_active();
        s.block_bottom = self.types[2].is_active();
        s.block_color = self.types[3].is_active();
        s.block_level = level_of(self.level.value());
        self.layer.apply_settings(s);
        if let Err(e) =
            danmaku_settings::save(&danmaku_settings::settings_path(), &self.layer.settings())
        {
            tracing::warn!(error = %e, "cannot save danmaku settings");
        }
    }

    fn refresh_level_label(&self) {
        self.level_value
            .set_label(&level_text(level_of(self.level.value())));
    }

    fn add_from_entry(&self) {
        let kind = self.kind.get();
        if kind == BlockKind::User {
            return;
        }
        let text = self.entry.text().trim().to_owned();
        if text.is_empty() || self.editor.rules().iter().any(|r| r.same_key(kind, &text)) {
            return;
        }
        match self.editor.add(BlockRule::new(kind, text)) {
            AddOutcome::Added(_) => self.entry.set_text(""),
            AddOutcome::Exists => self.update_input_state(),
            AddOutcome::Empty => {}
        }
    }

    /// Rebuilds the list of the selected kind (a handful of rows).
    fn refresh_rules(&self) {
        let kind = self.kind.get();
        let user = kind == BlockKind::User;
        self.input_row.set_visible(!user);
        self.user_hint.set_visible(user);
        self.entry.set_placeholder_text(Some(match kind {
            BlockKind::Keyword => "输入关键词",
            BlockKind::Regex => "正则，如 /^2+3+$/i",
            BlockKind::User => "",
        }));

        self.refresh_sync_state();
        self.update_input_state();

        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let rules: Vec<BlockRule> = self
            .editor
            .rules()
            .into_iter()
            .filter(|r| r.kind == kind)
            .collect();
        self.empty.set_label(empty_text(kind));
        self.empty.set_visible(rules.is_empty());
        for rule in rules {
            self.list.append(&self.rule_row(rule));
        }
    }

    fn update_input_state(&self) {
        let kind = self.kind.get();
        let text = self.entry.text();
        let trimmed = text.trim();
        let exists = !trimmed.is_empty()
            && self
                .editor
                .rules()
                .iter()
                .any(|r| r.same_key(kind, trimmed));
        self.add
            .set_sensitive(kind != BlockKind::User && !trimmed.is_empty() && !exists);
        self.duplicate
            .set_visible(kind != BlockKind::User && exists);
    }

    fn refresh_sync_state(&self) {
        let syncing = self.editor.syncing();
        let logged_in = self.editor.logged_in();
        self.sync.set_sensitive(logged_in && !syncing);
        self.sync.set_tooltip_text(Some(if logged_in {
            "从云端同步"
        } else {
            "登录后可用"
        }));
        self.sync.set_visible(!syncing);
        self.spinner_slot.set_visible(syncing);
        if syncing && self.root.is_mapped() {
            self.spinner.start();
        } else {
            self.spinner.stop();
        }
        self.list_scroll.set_sensitive(!syncing);
        let error = self.editor.sync_error();
        self.sync_status.set_visible(syncing || error.is_some());
        self.sync_status_icon
            .set_visible(!syncing && error.is_some());
        if syncing {
            self.sync_status_label.remove_css_class("bilinux-dm-error");
            self.sync_status_label.set_label("同步中…");
        } else if let Some(error) = error {
            self.sync_status_label.add_css_class("bilinux-dm-error");
            self.sync_status_label
                .set_label(&format!("同步失败：{error}"));
        }
    }

    fn rule_row(&self, rule: BlockRule) -> gtk4::Box {
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        row.add_css_class("bilinux-dm-rule");
        if rule.kind == BlockKind::User {
            row.add_css_class("bilinux-dm-rule-two");
        }
        if !rule.enabled {
            row.add_css_class("bilinux-dm-rule-off");
        }
        let text = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        text.set_valign(gtk4::Align::Center);
        text.set_hexpand(true);
        let main = gtk4::Label::builder()
            .label(&rule.filter)
            .xalign(0.0)
            .ellipsize(pango::EllipsizeMode::End)
            .max_width_chars(20)
            .tooltip_text(&rule.filter)
            .build();
        if matches!(rule.kind, BlockKind::Regex | BlockKind::User) {
            main.add_css_class("bilinux-dm-mono");
        }
        text.append(&main);
        if rule.kind == BlockKind::User && !rule.note.is_empty() {
            text.append(
                &gtk4::Label::builder()
                    .label(&rule.note)
                    .xalign(0.0)
                    .ellipsize(pango::EllipsizeMode::End)
                    .max_width_chars(20)
                    .css_classes(["bilinux-dm-dim", "bilinux-dm-note"])
                    .build(),
            );
        }
        row.append(&text);
        if regex_invalid(&rule) {
            row.append(
                &gtk4::Label::builder()
                    .label("无效")
                    .css_classes(["bilinux-dm-bad"])
                    .tooltip_text("正则无法解析，不参与屏蔽")
                    .build(),
            );
        }
        let on = gtk4::Switch::new();
        on.add_css_class("bilinux-dm-switch");
        on.add_css_class("bilinux-dm-switch-sm");
        on.set_focusable(false);
        on.set_valign(gtk4::Align::Center);
        on.set_active(rule.enabled);
        on.set_tooltip_text(Some("启用"));
        {
            let editor = Rc::downgrade(&self.editor);
            let (kind, filter) = (rule.kind, rule.filter.clone());
            on.connect_active_notify(move |on| {
                if let Some(editor) = editor.upgrade() {
                    editor.set_enabled(kind, &filter, on.is_active());
                }
            });
        }
        row.append(&on);
        let del = gtk4::Button::from_icon_name(crate::icons::DELETE);
        del.add_css_class("flat");
        del.add_css_class("bilinux-dm-icon-btn-sm");
        del.set_focusable(false);
        del.set_valign(gtk4::Align::Center);
        del.set_tooltip_text(Some("删除"));
        {
            let editor = Rc::downgrade(&self.editor);
            let (kind, filter) = (rule.kind, rule.filter);
            del.connect_clicked(move |_| {
                if let Some(editor) = editor.upgrade() {
                    editor.remove_with_undo(kind, &filter);
                }
            });
        }
        row.append(&del);
        unfocusable_tree(row.upcast_ref());
        row
    }
}

fn toggle(label: &str) -> gtk4::ToggleButton {
    let w = gtk4::ToggleButton::with_label(label);
    w.set_can_focus(false);
    w.set_focusable(false);
    w
}

fn level_of(value: f64) -> u32 {
    if value.is_finite() {
        (value.round().max(0.0) as u32).min(BLOCK_LEVEL_MAX)
    } else {
        0
    }
}

fn level_text(level: u32) -> String {
    if level == 0 {
        "不屏蔽".to_owned()
    } else {
        format!("{level} 级")
    }
}

fn empty_text(kind: BlockKind) -> &'static str {
    match kind {
        BlockKind::Keyword => "还没有关键词",
        BlockKind::Regex => "还没有正则",
        BlockKind::User => "还没有屏蔽的用户",
    }
}

/// A regex rule whose source does not compile (shown as 「无效」; it never
/// matches).
fn regex_invalid(rule: &BlockRule) -> bool {
    rule.kind == BlockKind::Regex && danmaku::filter::compile_regex(&rule.filter).is_none()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn check_block_widgets(page: &Rc<BlockPage>) {
        use crate::pages::settings::tests::{descendants, settle};
        assert!(page.root.can_focus(), "root must permit entry focus");
        assert!(!page.root.is_focusable());
        assert!(page.entry.grab_focus());
        page.entry.set_text("new keyword");
        assert!(page.add.is_sensitive());
        page.add.emit_clicked();
        assert_eq!(page.rule_count(), 1);
        assert!(page.entry.text().is_empty());
        page.entry.set_text("  NEW KEYWORD  ");
        assert!(!page.add.is_sensitive());
        assert!(page.duplicate.is_visible());
        page.entry.emit_activate();
        assert_eq!(page.rule_count(), 1);
        page.kinds[1].set_active(true);
        assert!(page.add.is_sensitive(), "different kind is not a duplicate");
        assert!(!page.duplicate.is_visible());
        page.entry.set_text("/(/");
        page.add.emit_clicked();
        assert!(
            descendants(page.list.upcast_ref())
                .iter()
                .any(|w| w.has_css_class("bilinux-dm-bad"))
        );
        page.kinds[2].set_active(true);
        assert!(!page.input_row.is_visible());
        assert!(!page.duplicate.is_visible());
        assert!(page.user_hint.is_visible());
        assert_eq!(page.user_hint.height_request(), 34);
        assert_eq!(page.empty.label(), "还没有屏蔽的用户");
        let mut user = BlockRule::new(BlockKind::User, "fixture-user");
        user.note = "fixture note".into();
        user.enabled = false;
        page.editor.add(user);
        assert!(
            descendants(page.list.upcast_ref())
                .iter()
                .any(|w| w.has_css_class("bilinux-dm-rule-off"))
        );
        assert!(
            descendants(page.list.upcast_ref())
                .iter()
                .any(|w| w.has_css_class("bilinux-dm-mono"))
        );
        page.editor.set_sync_state_for_test(true, None);
        assert!(!page.sync.is_visible());
        assert!(!page.list_scroll.is_sensitive());
        assert!(page.spinner.is_spinning());
        settle(50);
        let bounds = page.spinner.compute_bounds(&page.spinner_slot).unwrap();
        assert_eq!(page.spinner.width(), 16);
        assert_eq!(page.spinner.height(), 16);
        assert!((bounds.x() - 8.0).abs() < 1.0 && (bounds.y() - 8.0).abs() < 1.0);
        assert_eq!(page.sync_status_label.label(), "同步中…");
        page.editor.set_sync_state_for_test(false, Some("网络错误"));
        assert!(!page.spinner.is_spinning());
        assert!(page.list_scroll.is_sensitive());
        assert!(page.sync_status_label.has_css_class("bilinux-dm-error"));
        assert_eq!(page.sync_status_label.label(), "同步失败：网络错误");
        page.editor.set_sync_state_for_test(false, None);
        assert!(!page.sync_status.is_visible());
        assert!(!page.sync.is_sensitive(), "offline editor cannot sync");
        assert_eq!(page.sync.tooltip_text().as_deref(), Some("登录后可用"));
        page.kinds[0].set_active(true);
        assert!(page.entry.grab_focus());
        for widget in descendants(page.root.upcast_ref()) {
            if widget.is::<gtk4::Entry>() || widget.is_ancestor(&page.entry) {
                continue;
            }
            assert!(
                !widget.is_focusable(),
                "only the entry can focus: {}",
                widget.type_()
            );
        }
        settle(50);
    }

    #[test]
    fn empty_lists_have_kind_specific_copy() {
        assert_eq!(empty_text(BlockKind::Keyword), "还没有关键词");
        assert_eq!(empty_text(BlockKind::Regex), "还没有正则");
        assert_eq!(empty_text(BlockKind::User), "还没有屏蔽的用户");
    }

    #[test]
    fn level_rounds_and_clamps() {
        assert_eq!(level_of(0.4), 0);
        assert_eq!(level_of(3.6), 4);
        assert_eq!(level_of(-1.0), 0);
        assert_eq!(level_of(99.0), BLOCK_LEVEL_MAX);
        assert_eq!(level_of(f64::NAN), 0);
        assert_eq!(level_text(0), "不屏蔽");
        assert_eq!(level_text(7), "7 级");
    }

    #[test]
    fn invalid_regex_is_flagged() {
        assert!(regex_invalid(&BlockRule::new(BlockKind::Regex, "/(/")));
        assert!(!regex_invalid(&BlockRule::new(BlockKind::Regex, "/a+/i")));
        // Only regex rules are compiled.
        assert!(!regex_invalid(&BlockRule::new(BlockKind::Keyword, "(")));
    }
}
