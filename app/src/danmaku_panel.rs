//! OSD danmaku settings popover. Appearance changes go through
//! [`DanmakuLayer::apply_settings`]; nothing here drives frames.
//!
//! The fps cap row only exists on pages that use the libass fallback (render
//! mode `ass` or `BILINUX_DM_RENDER=ass`); in overlay mode it is hidden and the stored
//! `fps_cap` is carried through unchanged.
//!
//! The render mode row opens a sub-page inside the same popover (a nested
//! dropdown popover is unreadable over the translucent OSD). The choice only
//! takes effect for the next page (it is read when a page is built, see
//! [`crate::danmaku_layer::resolve`]); the two lines at the bottom of the
//! sub-page state the path in use and whether the selection differs.
//!
//! VOD pages also get a 「屏蔽」 row opening [`BlockPage`] in the same
//! stack.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::prelude::*;

use crate::danmaku_block_page::BlockPage;
use crate::danmaku_filter::{BlockEditor, Listener};
use crate::danmaku_layer::{
    ActivePath, DanmakuLayer, DmRender, EnvRender, PathStatus, RenderPlan, StatusReason,
};
use crate::danmaku_settings::{self, Area, Border, DanmakuSettings, FpsCap, RenderMode};
use crate::widgets::stat_icon::{StatGlyph, StatIcon};

/// Render mode choices in sub-page order: title and one-line description.
const RENDER_OPTIONS: [(&str, &str); 3] = [
    ("自动", "推荐"),
    ("兼容", "弹幕或画面显示异常时使用；开销较高"),
    ("libass", "旧方案；开销较高"),
];

pub struct DanmakuPanel {
    pub button: gtk4::MenuButton,
    popover: gtk4::Popover,
    updating: Cell<bool>,
    dragging: Cell<bool>,
    pending: Cell<bool>,
    layer: Rc<DanmakuLayer>,
    enabled: gtk4::Switch,
    opacity: gtk4::Scale,
    opacity_value: gtk4::Label,
    font: gtk4::Scale,
    font_value: gtk4::Label,
    scroll: gtk4::Scale,
    scroll_value: gtk4::Label,
    outline: gtk4::ToggleButton,
    heavy: gtk4::ToggleButton,
    shadow: gtk4::ToggleButton,
    bold: gtk4::Switch,
    area: [gtk4::ToggleButton; 4],
    dim_rows: Vec<gtk4::Box>,
    cover_row: gtk4::Box,
    dm_icon: StatIcon,
    cover_letterbox: gtk4::Switch,
    fps: [gtk4::CheckButton; 5],
    fps_value: gtk4::Label,
    /// One toggle per [`RENDER_OPTIONS`] entry, in a single group.
    render: [gtk4::CheckButton; 3],
    render_list: gtk4::Box,
    /// Title of the selected render mode on the main page row.
    render_value: gtk4::Label,
    /// Path in use + GTK version, and the "next video" / override hint.
    status: gtk4::Label,
    pending_hint: gtk4::Label,
    pending_row: gtk4::Box,
    pending_icon: gtk4::Image,
    block_count: gtk4::Label,
    block_listener: RefCell<Option<Rc<Listener>>>,
    /// Whether the fps cap row is shown (libass fallback only).
    fps_shown: bool,
    /// 「屏蔽」 sub-page (VOD only).
    block: Option<Rc<BlockPage>>,
}

impl DanmakuPanel {
    /// `editor`: the VOD block rules; `None` (live) leaves out the 「屏蔽」
    /// row.
    pub fn new(
        layer: Rc<DanmakuLayer>,
        editor: Option<Rc<BlockEditor>>,
        on_hold: impl Fn(bool) + 'static,
    ) -> Rc<Self> {
        crate::theme::install();
        let enabled = switch();
        let opacity = slider(10.0, 100.0, 5.0, 0);
        let opacity_value = value_label();
        let font = slider(40.0, 160.0, 10.0, 0);
        let font_value = value_label();
        let scroll = slider(3.0, 12.0, 0.5, 1);
        let scroll_value = value_label();
        let outline = toggle("描边");
        let heavy = toggle("重墨");
        let shadow = toggle("投影");
        heavy.set_group(Some(&outline));
        shadow.set_group(Some(&outline));
        let bold = switch();
        let area = ["1/4", "半屏", "3/4", "全屏"].map(toggle);
        for button in &area[1..] {
            button.set_group(Some(&area[0]));
        }
        let cover_letterbox = switch();
        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        content.append(&row("显示弹幕", &enabled));
        let opacity_row = row_slider("不透明度", &opacity, &opacity_value);
        let area_row = row("显示区域", &segmented(&area, false));
        let cover_row = row("覆盖黑边", &cover_letterbox);
        if !cover_letterbox_editable(layer.render()) {
            cover_row.set_tooltip_text(Some("libass 渲染方式不支持覆盖黑边"));
        }
        for row in [&opacity_row, &area_row, &cover_row] {
            content.append(row);
        }
        content.append(&separator());
        let style = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        style.add_css_class("bilinux-dm-dimmed");
        style.append(&row_slider("字号", &font, &font_value));
        style.append(&row_slider("滚动时长", &scroll, &scroll_value));
        style.append(&row(
            "描边",
            &segmented(&[outline.clone(), heavy.clone(), shadow.clone()], false),
        ));
        style.append(&row("粗体", &bold));
        content.append(&style);
        content.append(&separator());
        let render_value = value_label();
        let open_render = nav_button("渲染方式", &render_value);
        content.append(&open_render);
        let block_count = value_label();
        let block = editor
            .as_ref()
            .map(|editor| BlockPage::new(Rc::clone(&layer), Rc::clone(editor)));
        let open_block = block.as_ref().map(|_| {
            let button = nav_button("屏蔽", &block_count);
            content.append(&button);
            button
        });
        let fps_shown = fps_cap_editable(layer.render());
        let fps_value = value_label();
        let open_fps = nav_button("帧率上限", &fps_value);
        open_fps.set_visible(fps_shown);
        content.append(&open_fps);
        content.append(&separator());
        let reset = gtk4::Button::with_label("恢复默认");
        reset.add_css_class("flat");
        reset.set_halign(gtk4::Align::End);
        reset.set_focusable(false);
        content.append(&reset);

        let render_page = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let (header, back) = subpage_header("渲染方式", None);
        render_page.append(&header);
        render_page.append(&separator());
        let render_list = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        render_list.add_css_class("bilinux-dm-dimmed");
        let mut checks = Vec::new();
        for (title, desc) in RENDER_OPTIONS {
            let (button, check) = radio_option_row(title, Some(desc), checks.first());
            render_list.append(&button);
            checks.push(check);
        }
        let render: [gtk4::CheckButton; 3] = checks.try_into().expect("three render options");
        render_page.append(&render_list);
        render_page.append(&separator());
        let status = note_label();
        render_page.append(&status);
        let pending_hint = note_label();
        pending_hint.remove_css_class("bilinux-dm-dim");
        let pending_icon = gtk4::Image::from_icon_name(crate::icons::INFO);
        pending_icon.set_pixel_size(12);
        let pending_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        pending_row.append(&pending_icon);
        pending_row.append(&pending_hint);
        render_page.append(&pending_row);

        let fps_page = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let (header, fps_back) = subpage_header("帧率上限", None);
        fps_page.append(&header);
        fps_page.append(&separator());
        let mut checks = Vec::new();
        for title in ["跟随显示器", "144", "120", "60", "不补帧"] {
            let (button, check) = radio_option_row(title, None, checks.first());
            fps_page.append(&button);
            checks.push(check);
        }
        let fps: [gtk4::CheckButton; 5] = checks.try_into().expect("five fps options");
        unfocusable_tree(content.upcast_ref());
        unfocusable_tree(render_page.upcast_ref());
        unfocusable_tree(fps_page.upcast_ref());
        let stack = gtk4::Stack::builder()
            .transition_type(gtk4::StackTransitionType::SlideLeftRight)
            .transition_duration(200)
            .vhomogeneous(false)
            .hhomogeneous(true)
            .width_request(314)
            .focusable(false)
            .build();
        stack.add_named(&content, Some("main"));
        stack.add_named(&render_page, Some("render"));
        stack.add_named(&fps_page, Some("fps"));
        if let Some(block) = &block {
            stack.add_named(&block.root, Some("block"));
        }
        for (button, name) in [
            (&open_render, "render"),
            (&open_fps, "fps"),
            (&back, "main"),
            (&fps_back, "main"),
        ] {
            wire_navigation(button, &stack, name);
        }
        if let (Some(block), Some(open)) = (&block, &open_block) {
            wire_navigation(open, &stack, "block");
            wire_navigation(&block.back, &stack, "main");
        }
        // Focusable container (controls stay non-focusable) avoids GTK 4.24
        // `gtk_popover_show` calling `gtk_widget_is_ancestor(NULL, popover)`.
        stack.set_focusable(true);
        let popover = gtk4::Popover::builder()
            .child(&stack)
            .autohide(true)
            .has_arrow(false)
            .position(gtk4::PositionType::Top)
            .width_request(340)
            .focusable(false)
            .css_classes(["bilinux-dm-popover"])
            .build();
        popover.set_offset(0, -6);
        let dm_icon = StatIcon::with_size(StatGlyph::Danmaku, 16);
        dm_icon.set_halign(gtk4::Align::Center);
        let button = gtk4::MenuButton::builder()
            .child(&dm_icon)
            .width_request(32)
            .height_request(32)
            .tooltip_text("弹幕设置")
            .css_classes(["bilinux-osd-icon"])
            // MenuButton overrides its popover's position from `direction`;
            // Up keeps the popover anchored above the bottom OSD bar even when
            // switching to shorter subpages (`render` / `fps`).
            .direction(gtk4::ArrowType::Up)
            // Do not disable can-focus: the block entry is a descendant.
            .focusable(false)
            .has_frame(false)
            .popover(&popover)
            .build();
        let mut child = button.first_child();
        while let Some(w) = child {
            if !w.is::<gtk4::Popover>() {
                w.set_focusable(false);
                w.set_focus_on_click(false);
            }
            child = w.next_sibling();
        }
        let this = Rc::new(Self {
            button,
            popover: popover.clone(),
            updating: Cell::new(false),
            dragging: Cell::new(false),
            pending: Cell::new(false),
            layer,
            enabled,
            opacity,
            opacity_value,
            font,
            font_value,
            scroll,
            scroll_value,
            outline,
            heavy,
            shadow,
            bold,
            area,
            cover_letterbox,
            cover_row,
            dim_rows: vec![opacity_row, area_row, style],
            dm_icon,
            fps,
            fps_value,
            render,
            render_list,
            render_value,
            status,
            pending_hint,
            pending_row,
            pending_icon,
            fps_shown,
            block,
            block_count,
            block_listener: RefCell::new(None),
        });
        if let Some(editor) = editor {
            let weak = Rc::downgrade(&this);
            let listener: Rc<Listener> = Rc::new(move || {
                if let Some(this) = weak.upgrade() {
                    this.refresh_block_count();
                }
            });
            editor.subscribe(&listener);
            *this.block_listener.borrow_mut() = Some(listener);
        }
        this.sync();
        this.bind(reset);
        let on_hold = Rc::new(on_hold);
        {
            let on_hold = Rc::clone(&on_hold);
            let button = this.button.downgrade();
            popover.connect_show(move |_| {
                if let Some(button) = button.upgrade() {
                    button.add_css_class("bilinux-osd-open");
                }
                on_hold(true);
            });
        }
        {
            // Re-read the path in use: the subsurface may have failed since.
            let this = Rc::downgrade(&this);
            popover.connect_show(move |_| {
                if let Some(this) = this.upgrade() {
                    this.sync();
                    if let Some(block) = &this.block {
                        block.refresh();
                    }
                }
            });
        }
        {
            let on_hold = Rc::clone(&on_hold);
            let button = this.button.downgrade();
            popover.connect_closed(move |_| {
                if let Some(button) = button.upgrade() {
                    button.remove_css_class("bilinux-osd-open");
                }
                on_hold(false);
            });
        }
        {
            // Reopening starts from the main page, without a slide.
            let stack = stack.downgrade();
            popover.connect_closed(move |_| {
                if let Some(stack) = stack.upgrade() {
                    stack.set_visible_child_full("main", gtk4::StackTransitionType::None);
                }
            });
        }
        {
            // The popover is owned by this panel's own button: a strong `this`
            // here (or in the widget handlers below) would keep the panel and
            // its widgets alive after the page is gone.
            let this = Rc::downgrade(&this);
            popover.connect_closed(move |popover| {
                if let Some(this) = this.upgrade() {
                    this.flush_pending();
                    if let Some(block) = &this.block {
                        block.flush_pending();
                    }
                }
                release_focus(popover);
            });
        }
        popover.connect_unmap(|popover| {
            release_focus(popover);
        });
        this
    }

    pub fn popdown(&self) {
        self.popover.popdown();
    }

    pub fn is_open(&self) -> bool {
        self.popover.is_visible()
    }

    pub fn sync(&self) {
        self.updating.set(true);
        let s = self.layer.settings();
        self.enabled.set_active(s.enabled);
        self.opacity.set_value(f64::from(s.opacity_pct));
        self.font.set_value(f64::from(s.font_scale_pct));
        self.scroll.set_value(f64::from(s.scroll_ms) / 1000.0);
        match s.border {
            Border::Outline => self.outline.set_active(true),
            Border::Heavy => self.heavy.set_active(true),
            Border::Shadow => self.shadow.set_active(true),
        }
        self.bold.set_active(s.bold);
        self.area[area_index(s.area) as usize].set_active(true);
        self.cover_letterbox.set_active(s.cover_letterbox);
        self.fps[fps_index(s.fps_cap) as usize].set_active(true);
        if let Some(b) = self.render.get(render_index(s.render) as usize) {
            b.set_active(true);
        }
        self.refresh_labels();
        self.refresh_status();
        self.apply_enabled_state(s.enabled);
        self.updating.set(false);
    }

    fn refresh_status(&self) {
        let gtk = (
            gtk4::major_version(),
            gtk4::minor_version(),
            gtk4::micro_version(),
        );
        self.status
            .set_label(&status_text(self.layer.path_status(), gtk));
        let selected = self.selected_render();
        if let Some((title, _)) = RENDER_OPTIONS.get(render_index(selected) as usize) {
            self.render_value.set_label(title);
        }
        let overridden = self.layer.plan().env != EnvRender::Unset;
        self.render_list.set_sensitive(!overridden);
        let hint = pending_text(selected, self.layer.plan());
        if overridden {
            self.pending_hint
                .set_markup("已被 <tt>BILINUX_DM_RENDER</tt> 覆盖");
        } else {
            self.pending_hint.set_label(hint.unwrap_or_default());
        }
        self.pending_icon.remove_css_class("bilinux-dm-dim");
        self.pending_icon.remove_css_class("bilinux-dm-accent");
        self.pending_icon.add_css_class(if overridden {
            "bilinux-dm-dim"
        } else {
            "bilinux-dm-accent"
        });
        self.pending_row.set_visible(hint.is_some());
        self.fps_value.set_label(
            ["跟随显示器", "144", "120", "60", "不补帧"]
                [fps_index(self.layer.settings().fps_cap) as usize],
        );
        self.refresh_block_count();
    }

    fn refresh_block_count(&self) {
        if let Some(block) = &self.block {
            self.block_count
                .set_label(&format!("{} 条", block.rule_count()));
        }
    }

    fn apply_enabled_state(&self, enabled: bool) {
        self.dm_icon.set_glyph(if enabled {
            StatGlyph::Danmaku
        } else {
            StatGlyph::DanmakuOff
        });
        self.button.set_tooltip_text(Some(if enabled {
            "弹幕设置"
        } else {
            "弹幕已关闭"
        }));
        for row in &self.dim_rows {
            row.add_css_class("bilinux-dm-dimmed");
            row.set_sensitive(enabled);
        }
        self.cover_row.add_css_class("bilinux-dm-dimmed");
        self.cover_row.set_sensitive(enabled);
        self.cover_letterbox
            .set_sensitive(enabled && cover_letterbox_editable(self.layer.render()));
    }

    fn selected_render(&self) -> RenderMode {
        let i = self.render.iter().position(|b| b.is_active()).unwrap_or(0);
        render_from_index(i as u32)
    }

    fn bind(self: &Rc<Self>, reset: gtk4::Button) {
        // All handlers capture weak references: they live on widgets the
        // panel itself owns, so strong captures would be reference cycles.
        let connect_scale = |scale: &gtk4::Scale| {
            let this = Rc::downgrade(self);
            scale.connect_value_changed(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_scale_changed();
                }
            });
            // A raw event controller (not a gesture): the scale's own drag
            // gesture cannot cancel it, so press..release brackets the drag.
            let legacy = gtk4::EventControllerLegacy::new();
            legacy.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let this = Rc::downgrade(self);
            legacy.connect_event(move |_, event| {
                use gtk4::gdk::EventType;
                if let Some(this) = this.upgrade() {
                    match event.event_type() {
                        EventType::ButtonPress | EventType::TouchBegin => this.dragging.set(true),
                        EventType::ButtonRelease | EventType::TouchEnd | EventType::TouchCancel => {
                            this.end_drag();
                        }
                        _ => {}
                    }
                }
                gtk4::glib::Propagation::Proceed
            });
            scale.add_controller(legacy);
        };
        connect_scale(&self.opacity);
        connect_scale(&self.font);
        connect_scale(&self.scroll);

        {
            let this = Rc::downgrade(self);
            self.enabled.connect_active_notify(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_change();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.bold.connect_active_notify(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_change();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            self.cover_letterbox.connect_active_notify(move |_| {
                if let Some(this) = this.upgrade() {
                    this.on_change();
                }
            });
        }
        for btn in [&self.outline, &self.heavy, &self.shadow]
            .into_iter()
            .chain(&self.area)
        {
            let this = Rc::downgrade(self);
            btn.connect_toggled(move |btn| {
                if btn.is_active()
                    && let Some(this) = this.upgrade()
                {
                    this.on_change();
                }
            });
        }
        for check in self.render.iter().chain(&self.fps) {
            let this = Rc::downgrade(self);
            check.connect_toggled(move |check| {
                if check.is_active()
                    && let Some(this) = this.upgrade()
                {
                    this.on_change();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            reset.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    let stored = this.layer.settings().fps_cap;
                    let mut defaults = DanmakuSettings::default();
                    defaults.fps_cap = fps_cap_to_save(this.fps_shown, defaults.fps_cap, stored);
                    // The render mode is not an appearance setting: keep it.
                    defaults.render = this.layer.settings().render;
                    // Block switches and level are not appearance either.
                    let stored = this.layer.settings();
                    defaults.cover_letterbox = cover_letterbox_to_save(
                        cover_letterbox_editable(this.layer.render()),
                        defaults.cover_letterbox,
                        stored.cover_letterbox,
                    );
                    defaults.block_scroll = stored.block_scroll;
                    defaults.block_top = stored.block_top;
                    defaults.block_bottom = stored.block_bottom;
                    defaults.block_color = stored.block_color;
                    defaults.block_level = stored.block_level;
                    this.layer.apply_settings(defaults);
                    this.persist();
                    this.sync();
                }
            });
        }
    }

    /// Slider moved: labels follow live; the (expensive) relayout waits for
    /// release while dragging, and is immediate for keyboard or track clicks.
    fn on_scale_changed(&self) {
        if self.updating.get() {
            return;
        }
        if self.dragging.get() {
            self.refresh_labels();
            self.pending.set(true);
        } else {
            self.on_change();
        }
    }

    fn end_drag(&self) {
        self.dragging.set(false);
        self.flush_pending();
    }

    fn flush_pending(&self) {
        if self.pending.replace(false) {
            self.on_change();
        }
    }

    fn on_change(&self) {
        if self.updating.get() {
            return;
        }
        self.pending.set(false);
        self.refresh_labels();
        // `render` is stored only: `apply_settings` ignores it (it is read
        // when the next page is built), so it never relayouts.
        let settings = self.read_widgets();
        self.apply_enabled_state(settings.enabled);
        self.layer.apply_settings(settings);
        self.persist();
        self.refresh_status();
    }

    fn persist(&self) {
        if let Err(e) =
            danmaku_settings::save(&danmaku_settings::settings_path(), &self.layer.settings())
        {
            tracing::warn!(error = %e, "cannot save danmaku settings");
        }
    }

    fn read_widgets(&self) -> DanmakuSettings {
        DanmakuSettings {
            version: 1,
            enabled: self.enabled.is_active(),
            opacity_pct: self.opacity.value().round() as u32,
            font_scale_pct: self.font.value().round() as u32,
            scroll_ms: (self.scroll.value() * 1000.0).round() as u32,
            border: if self.heavy.is_active() {
                Border::Heavy
            } else if self.shadow.is_active() {
                Border::Shadow
            } else {
                Border::Outline
            },
            bold: self.bold.is_active(),
            area: area_from_index(self.area.iter().position(|b| b.is_active()).unwrap_or(3) as u32),
            cover_letterbox: cover_letterbox_to_save(
                cover_letterbox_editable(self.layer.render()),
                self.cover_letterbox.is_active(),
                self.layer.settings().cover_letterbox,
            ),
            fps_cap: fps_cap_to_save(
                self.fps_shown,
                fps_from_index(self.fps.iter().position(|b| b.is_active()).unwrap_or(0) as u32),
                self.layer.settings().fps_cap,
            ),
            render: self.selected_render(),
            // Block switches live on their own page: keep the stored ones.
            ..self.layer.settings()
        }
    }

    fn refresh_labels(&self) {
        self.opacity_value
            .set_label(&format!("{}%", self.opacity.value().round() as u32));
        self.font_value
            .set_label(&format!("{}%", self.font.value().round() as u32));
        self.scroll_value
            .set_label(&format!("{:.1} 秒", self.scroll.value()));
    }

    pub fn set_icon_size(&self, size: i32) {
        self.dm_icon.set_size(size);
    }
}

/// A closed popover must not keep the window's focus on its entry, or
/// player keys would keep yielding to a hidden text field.
fn release_focus(popover: &gtk4::Popover) {
    crate::controls::release_popover_focus(popover);
}

fn switch() -> gtk4::Switch {
    gtk4::Switch::builder()
        .focusable(false)
        .valign(gtk4::Align::Center)
        .css_classes(["bilinux-dm-switch"])
        .build()
}

fn slider(min: f64, max: f64, step: f64, digits: i32) -> gtk4::Scale {
    let w = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, min, max, step);
    w.set_draw_value(false);
    w.set_digits(digits);
    w.set_increments(step, step);
    w.set_focusable(false);
    w.set_width_request(140);
    w.set_valign(gtk4::Align::Center);
    w.add_css_class("bilinux-dm-scale");
    w
}

pub(crate) fn value_label() -> gtk4::Label {
    gtk4::Label::builder()
        .xalign(1.0)
        .width_request(52)
        .focusable(false)
        .css_classes(["bilinux-dm-val", "bilinux-dm-dim"])
        .build()
}

fn toggle(label: &str) -> gtk4::ToggleButton {
    gtk4::ToggleButton::builder()
        .label(label)
        .focusable(false)
        .valign(gtk4::Align::Center)
        .build()
}

pub(crate) fn segmented(buttons: &[gtk4::ToggleButton], full: bool) -> gtk4::Box {
    let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    content.set_valign(gtk4::Align::Center);
    content.add_css_class("linked");
    content.add_css_class("bilinux-dm-seg");
    if full {
        content.add_css_class("bilinux-dm-seg-full");
    }
    for button in buttons {
        button.set_hexpand(full);
        content.append(button);
    }
    content
}

pub(crate) fn separator() -> gtk4::Separator {
    gtk4::Separator::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .focusable(false)
        .css_classes(["bilinux-dm-sep"])
        .build()
}

pub(crate) fn subpage_header(
    title: &str,
    trailing: Option<&gtk4::Widget>,
) -> (gtk4::Box, gtk4::Button) {
    let header = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
    header.add_css_class("bilinux-dm-header");
    let back = gtk4::Button::builder()
        .icon_name(crate::icons::CHEVRON_LEFT)
        .tooltip_text("返回")
        .focusable(false)
        .css_classes(["flat", "bilinux-dm-icon-btn"])
        .build();
    let label = gtk4::Label::builder()
        .label(title)
        .hexpand(true)
        .focusable(false)
        .css_classes(["bilinux-dm-title"])
        .build();
    header.append(&back);
    header.append(&label);
    if let Some(trailing) = trailing {
        header.append(trailing);
    } else {
        header.append(
            &gtk4::Box::builder()
                .width_request(32)
                .height_request(32)
                .focusable(false)
                .build(),
        );
    }
    (header, back)
}

fn radio_option_row(
    title: &str,
    desc: Option<&str>,
    group: Option<&gtk4::CheckButton>,
) -> (gtk4::Button, gtk4::CheckButton) {
    let check = gtk4::CheckButton::builder()
        .focusable(false)
        .can_target(false)
        .valign(gtk4::Align::Center)
        .build();
    check.set_group(group);
    let text = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.append(&gtk4::Label::builder().label(title).xalign(0.0).build());
    if let Some(desc) = desc {
        let label = note_label();
        label.set_label(desc);
        text.append(&label);
    }
    let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    content.append(&check);
    content.append(&text);
    let button = gtk4::Button::builder()
        .child(&content)
        .focusable(false)
        .css_classes(["flat", "bilinux-dm-opt"])
        .build();
    if desc.is_none() {
        button.add_css_class("bilinux-dm-opt-one");
    }
    let weak = check.downgrade();
    button.connect_clicked(move |_| {
        if let Some(check) = weak.upgrade() {
            check.set_active(true);
        }
    });
    (button, check)
}

fn wire_navigation(button: &gtk4::Button, stack: &gtk4::Stack, name: &'static str) {
    let weak = stack.downgrade();
    button.connect_clicked(move |_| {
        if let Some(stack) = weak.upgrade() {
            stack.set_visible_child_name(name);
        }
    });
}

fn nav_button(title: &str, value: &gtk4::Label) -> gtk4::Button {
    let content = row(title, value);
    content.append(&gtk4::Image::from_icon_name(crate::icons::CHEVRON_RIGHT));
    gtk4::Button::builder()
        .child(&content)
        .focusable(false)
        .css_classes(["flat", "bilinux-dm-nav-row"])
        .build()
}

pub(crate) fn note_label() -> gtk4::Label {
    gtk4::Label::builder()
        .xalign(0.0)
        .wrap(true)
        .max_width_chars(32)
        .hexpand(true)
        .focusable(false)
        .css_classes(["bilinux-dm-dim", "bilinux-dm-note"])
        .build()
}

pub(crate) fn row_slider(title: &str, scale: &gtk4::Scale, value: &gtk4::Label) -> gtk4::Box {
    let controls = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    controls.append(scale);
    controls.append(value);
    row(title, &controls)
}

pub(crate) fn row(title: &str, widget: &impl IsA<gtk4::Widget>) -> gtk4::Box {
    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
    row.add_css_class("bilinux-dm-row");
    row.append(
        &gtk4::Label::builder()
            .label(title)
            .xalign(0.0)
            .hexpand(true)
            .build(),
    );
    row.append(widget);
    row
}

/// Leave the entry and its internal GtkText focus chain untouched.
pub(crate) fn unfocusable_tree(widget: &gtk4::Widget) {
    if widget.is::<gtk4::Entry>() {
        return;
    }
    widget.set_focusable(false);
    let mut child = widget.first_child();
    while let Some(w) = child {
        unfocusable_tree(&w);
        child = w.next_sibling();
    }
}

fn area_index(area: Area) -> u32 {
    match area {
        Area::Quarter => 0,
        Area::Half => 1,
        Area::ThreeQuarters => 2,
        Area::Full => 3,
    }
}

fn area_from_index(i: u32) -> Area {
    match i {
        0 => Area::Quarter,
        1 => Area::Half,
        2 => Area::ThreeQuarters,
        _ => Area::Full,
    }
}

/// `fps_cap` only controls the libass fallback's fps filter; overlay mode
/// hides the row.
fn fps_cap_editable(render: DmRender) -> bool {
    render == DmRender::Ass
}

fn cover_letterbox_editable(render: DmRender) -> bool {
    render == DmRender::Overlay
}

fn cover_letterbox_to_save(editable: bool, ui: bool, stored: bool) -> bool {
    if editable { ui } else { stored }
}

/// The `fps_cap` to write back: the row's value when it is shown, otherwise
/// the stored value, so a hidden row never clobbers it.
fn fps_cap_to_save(shown: bool, from_row: FpsCap, stored: FpsCap) -> FpsCap {
    if shown { from_row } else { stored }
}

fn fps_index(cap: FpsCap) -> u32 {
    match cap {
        FpsCap::Display => 0,
        FpsCap::Hz144 => 1,
        FpsCap::Hz120 => 2,
        FpsCap::Hz60 => 3,
        FpsCap::Off => 4,
    }
}

fn fps_from_index(i: u32) -> FpsCap {
    match i {
        1 => FpsCap::Hz144,
        2 => FpsCap::Hz120,
        3 => FpsCap::Hz60,
        4 => FpsCap::Off,
        _ => FpsCap::Display,
    }
}

fn render_index(mode: RenderMode) -> u32 {
    match mode {
        RenderMode::Auto => 0,
        RenderMode::Compat => 1,
        RenderMode::Ass => 2,
    }
}

fn render_from_index(i: u32) -> RenderMode {
    match i {
        1 => RenderMode::Compat,
        2 => RenderMode::Ass,
        _ => RenderMode::Auto,
    }
}

/// The status line: the path in use, why when the setting did not pick
/// it, and the runtime GTK version.
fn status_text(status: PathStatus, (major, minor, micro): (u32, u32, u32)) -> String {
    let path = match (status.path, status.reason) {
        (ActivePath::Subsurface, StatusReason::LiveNoAss) => "弹幕子 surface（直播不支持 libass）",
        (ActivePath::Subsurface, _) => "弹幕子 surface",
        (ActivePath::Libass, StatusReason::Env) => "libass（BILINUX_DM_RENDER）",
        (ActivePath::Libass, _) => "libass",
        (ActivePath::GtkLayer, StatusReason::Setting) => "GTK 弹幕层（兼容）",
        (ActivePath::GtkLayer, StatusReason::Env) => "GTK 弹幕层（BILINUX_DM_RENDER）",
        (ActivePath::GtkLayer, StatusReason::VideoPathArg) => "GTK 弹幕层（命令行 --video-path）",
        (ActivePath::GtkLayer, StatusReason::Probe | StatusReason::GlArea) => {
            "GTK 弹幕层（合成器不支持子 surface，已自动切换）"
        }
        (ActivePath::GtkLayer, StatusReason::LiveNoAss) => "GTK 弹幕层（直播不支持 libass）",
        (ActivePath::GtkLayer, StatusReason::RuntimeFailed) => {
            "GTK 弹幕层（子 surface 运行中失败，已自动切换）"
        }
    };
    // No space between a full-width paren and the separator.
    let sep = if path.ends_with('）') { "· " } else { " · " };
    format!("当前：{path}{sep}GTK {major}.{minor}.{micro}")
}

/// The second line: whether the selected mode differs from this page's.
fn pending_text(selected: RenderMode, plan: &RenderPlan) -> Option<&'static str> {
    if plan.env != EnvRender::Unset {
        Some("已被 BILINUX_DM_RENDER 覆盖")
    } else {
        (selected != plan.requested).then_some("下次打开视频时生效")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn danmaku_panel_and_block_widget_checks() {
        use crate::pages::settings::tests::{descendants, isolate_widget_test, settle};
        if isolate_widget_test("danmaku_panel::tests::danmaku_panel_and_block_widget_checks") {
            return;
        }
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::pin_c_numeric_locale();
        crate::theme::install();
        crate::theme::apply_appearance(
            crate::appearance::UiStyle::Bilinux,
            crate::appearance::PaletteMode::Design,
        );
        let display = gtk4::gdk::Display::default().unwrap();
        let css = crate::theme::new_provider("s10a-widget-player");
        css.load_from_string(crate::pages::player::CSS);
        gtk4::style_context_add_provider_for_display(
            &display,
            &css,
            crate::theme::APP_STYLE_PRIORITY,
        );
        let player = player::Player::new(&player::PlayerOptions {
            hwdec: "no".into(),
            extra: vec![("vo".into(), "null".into()), ("ao".into(), "null".into())],
            ..Default::default()
        })
        .expect("headless mpv core");
        let layer = DanmakuLayer::new(
            player.clone(),
            std::sync::Arc::new(crate::stats::Stats::default()),
            crate::danmaku_layer::DanmakuSource::File(Vec::new()),
            plan(RenderMode::Auto, EnvRender::Unset),
        );
        // Host the button inside `.osd.bilinux-osd` to verify libadwaita's `.osd`
        // `--accent-bg-color: RGB(255 255 255 / 75%)` override cannot clobber `--osd-accent`.
        let anchor = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .css_classes(["osd", "bilinux-osd"])
            .build();
        let editor = BlockEditor::new(&layer, anchor.upcast_ref());
        let panel = DanmakuPanel::new(layer.clone(), Some(editor.clone()), |_| {});
        anchor.append(&panel.button);
        let window = gtk4::Window::builder()
            .default_width(960)
            .default_height(720)
            .child(&anchor)
            .build();
        crate::app_window::reset_stale_focus_chain(&window);
        window.present();
        settle(150);
        panel.button.popup();
        settle(250);
        assert!(panel.popover.has_css_class("bilinux-dm-popover"));
        assert!(!panel.popover.has_arrow());
        assert_eq!(panel.popover.position(), gtk4::PositionType::Top);
        assert_eq!(panel.popover.width(), 340);
        assert_eq!(
            panel.render[0].measure(gtk4::Orientation::Horizontal, -1).0,
            16
        );
        // Verify `--osd-accent` inside `.osd popover.bilinux-dm-popover` stays design pink `#d0336c`.
        panel.pending_icon.add_css_class("bilinux-dm-accent");
        settle(30);
        let accent = panel.pending_icon.color();
        assert!(
            accent.red() > 0.78 && accent.green() < 0.25 && accent.blue() > 0.38,
            "expected design pink #d0336c for --osd-accent inside .osd, got {accent}"
        );
        assert_eq!(
            panel.dm_icon.measure(gtk4::Orientation::Horizontal, -1).0,
            16
        );
        assert_eq!(
            StatIcon::new(StatGlyph::Danmaku)
                .measure(gtk4::Orientation::Horizontal, -1)
                .0,
            14
        );
        let stack = panel
            .popover
            .child()
            .unwrap()
            .downcast::<gtk4::Stack>()
            .unwrap();
        assert_eq!(stack.transition_duration(), 200);
        assert!(!stack.is_vhomogeneous());
        assert!(stack.is_hhomogeneous());
        for widget in descendants(panel.popover.upcast_ref()) {
            assert!(!widget.is::<gtk4::DropDown>());
        }
        assert!(panel.button.can_focus());
        assert!(panel.popover.can_focus());
        assert!(stack.can_focus());
        let main = stack.child_by_name("main").unwrap();
        assert_eq!(
            descendants(&main)
                .iter()
                .filter(|w| w.has_css_class("bilinux-dm-sep"))
                .count(),
            3
        );
        assert_eq!(panel.area.len(), 4);
        assert!(!panel.fps_shown);
        assert!(panel.cover_row.is_sensitive());
        panel.enabled.set_active(false);
        assert_eq!(panel.dm_icon.glyph(), StatGlyph::DanmakuOff);
        assert!(panel.dim_rows.iter().all(|r| !r.is_sensitive()));
        assert!(!panel.cover_row.is_sensitive());
        let render_nav = descendants(&main)
            .into_iter()
            .filter_map(|w| w.downcast::<gtk4::Button>().ok())
            .find(|b| b.has_css_class("bilinux-dm-nav-row"))
            .unwrap();
        assert!(render_nav.is_sensitive());
        layer.toggle();
        panel.sync();
        assert_eq!(panel.dm_icon.glyph(), StatGlyph::Danmaku);
        assert!(panel.cover_row.is_sensitive());
        render_nav.emit_clicked();
        assert_eq!(stack.visible_child_name().as_deref(), Some("render"));
        panel.render[1].set_active(true);
        assert!(panel.pending_row.is_visible());
        assert_eq!(panel.pending_hint.label(), "下次打开视频时生效");
        stack.set_visible_child_name("fps");
        assert_eq!(stack.visible_child_name().as_deref(), Some("fps"));
        assert_eq!(
            descendants(&stack.visible_child().unwrap())
                .iter()
                .filter(|w| w.has_css_class("bilinux-dm-opt-one"))
                .count(),
            5
        );
        stack.set_visible_child_name("block");
        settle(250);
        let block = panel.block.as_ref().unwrap();
        crate::danmaku_block_page::tests::check_block_widgets(block);
        assert_eq!(panel.block_count.label(), "3 条");
        panel.popdown();
        settle(250);
        assert_eq!(stack.visible_child_name().as_deref(), Some("main"));
        assert!(
            gtk4::prelude::GtkWindowExt::focus(&window).is_none(),
            "closed entry must release focus, got {:?}",
            gtk4::prelude::GtkWindowExt::focus(&window)
        );
        for child in descendants(panel.button.upcast_ref())
            .into_iter()
            .filter(|w| w.is::<gtk4::ToggleButton>() && !w.is_ancestor(&panel.popover))
        {
            assert!(!child.is_focusable());
            assert!(!child.gets_focus_on_click());
        }
        // An environment override disables all render choices, even when selected.
        let ass = DanmakuLayer::new(
            player.clone(),
            std::sync::Arc::new(crate::stats::Stats::default()),
            crate::danmaku_layer::DanmakuSource::File(Vec::new()),
            plan(RenderMode::Ass, EnvRender::Ass),
        );
        let ass_panel = DanmakuPanel::new(ass.clone(), None, |_| {});
        assert!(ass_panel.fps_shown);
        assert!(ass_panel.cover_row.is_sensitive());
        assert!(!ass_panel.cover_letterbox.is_sensitive());
        assert!(!ass_panel.render_list.is_sensitive());
        assert!(ass_panel.pending_row.get_visible());
        assert_eq!(ass_panel.pending_hint.text(), "已被 BILINUX_DM_RENDER 覆盖");
        let weak = Rc::downgrade(&panel);
        editor.teardown();
        layer.teardown();
        ass.teardown();
        window.destroy();
        drop(ass_panel);
        drop(stack);
        drop(main);
        drop(render_nav);
        drop(panel);
        drop(window);
        drop(anchor);
        settle(50);
        assert!(
            weak.upgrade().is_none(),
            "panel callbacks must not retain the panel"
        );
        gtk4::style_context_remove_provider_for_display(&display, &css);
    }

    #[test]
    fn cover_letterbox_is_editable_only_for_overlay() {
        assert!(cover_letterbox_editable(DmRender::Overlay));
        assert!(!cover_letterbox_editable(DmRender::Ass));
    }

    #[test]
    fn cover_letterbox_save_and_reset_preserve_libass_value() {
        let default_cover = DanmakuSettings::default().cover_letterbox;
        assert!(default_cover);
        for stored in [false, true] {
            for ui in [false, true] {
                assert_eq!(cover_letterbox_to_save(false, ui, stored), stored);
                assert_eq!(cover_letterbox_to_save(true, ui, stored), ui);
            }
            assert_eq!(
                cover_letterbox_to_save(true, default_cover, stored),
                default_cover
            );
            assert_eq!(
                cover_letterbox_to_save(false, default_cover, stored),
                stored
            );
        }
    }

    #[test]
    fn fps_row_only_for_libass_fallback() {
        assert!(fps_cap_editable(DmRender::Ass));
        assert!(!fps_cap_editable(DmRender::Overlay));
    }

    #[test]
    fn render_index_round_trips() {
        for mode in [RenderMode::Auto, RenderMode::Compat, RenderMode::Ass] {
            assert_eq!(render_from_index(render_index(mode)), mode);
        }
    }

    fn st(path: ActivePath, reason: StatusReason) -> PathStatus {
        PathStatus { path, reason }
    }

    #[test]
    fn status_text_per_path() {
        use ActivePath::{GtkLayer, Libass, Subsurface};
        use StatusReason::*;
        let v = (4, 18, 2);
        for (status, want) in [
            (st(Subsurface, Setting), "当前：弹幕子 surface · GTK 4.18.2"),
            (st(Subsurface, Env), "当前：弹幕子 surface · GTK 4.18.2"),
            (
                st(GtkLayer, Setting),
                "当前：GTK 弹幕层（兼容）· GTK 4.18.2",
            ),
            (
                st(GtkLayer, Env),
                "当前：GTK 弹幕层（BILINUX_DM_RENDER）· GTK 4.18.2",
            ),
            (
                st(GtkLayer, VideoPathArg),
                "当前：GTK 弹幕层（命令行 --video-path）· GTK 4.18.2",
            ),
            (
                st(GtkLayer, Probe),
                "当前：GTK 弹幕层（合成器不支持子 surface，已自动切换）· GTK 4.18.2",
            ),
            (
                st(GtkLayer, GlArea),
                "当前：GTK 弹幕层（合成器不支持子 surface，已自动切换）· GTK 4.18.2",
            ),
            (
                st(GtkLayer, RuntimeFailed),
                "当前：GTK 弹幕层（子 surface 运行中失败，已自动切换）· GTK 4.18.2",
            ),
            (
                st(Subsurface, LiveNoAss),
                "当前：弹幕子 surface（直播不支持 libass）· GTK 4.18.2",
            ),
            (
                st(GtkLayer, LiveNoAss),
                "当前：GTK 弹幕层（直播不支持 libass）· GTK 4.18.2",
            ),
            (st(Libass, Setting), "当前：libass · GTK 4.18.2"),
            (
                st(Libass, Env),
                "当前：libass（BILINUX_DM_RENDER）· GTK 4.18.2",
            ),
        ] {
            assert_eq!(status_text(status, v), want);
        }
    }

    fn plan(requested: RenderMode, env: EnvRender) -> RenderPlan {
        crate::danmaku_layer::resolve(requested, env, crate::VideoPath::Offload, false, || Ok(()))
    }

    #[test]
    fn pending_text_follows_the_selection() {
        let p = plan(RenderMode::Auto, EnvRender::Unset);
        assert_eq!(pending_text(RenderMode::Auto, &p), None);
        assert_eq!(
            pending_text(RenderMode::Compat, &p),
            Some("下次打开视频时生效")
        );
        assert_eq!(
            pending_text(RenderMode::Ass, &p),
            Some("下次打开视频时生效")
        );
    }

    #[test]
    fn pending_text_reports_the_env_override() {
        let p = plan(RenderMode::Compat, EnvRender::Ass);
        assert_eq!(
            pending_text(RenderMode::Compat, &p),
            Some("已被 BILINUX_DM_RENDER 覆盖")
        );
        assert_eq!(
            pending_text(RenderMode::Auto, &p),
            Some("已被 BILINUX_DM_RENDER 覆盖")
        );
        assert_eq!(
            pending_text(RenderMode::Ass, &p),
            Some("已被 BILINUX_DM_RENDER 覆盖")
        );
    }

    #[test]
    fn hidden_fps_row_keeps_stored_cap() {
        for stored in [
            FpsCap::Display,
            FpsCap::Hz144,
            FpsCap::Hz120,
            FpsCap::Hz60,
            FpsCap::Off,
        ] {
            assert_eq!(fps_cap_to_save(false, FpsCap::Display, stored), stored);
            assert_eq!(fps_cap_to_save(true, FpsCap::Hz60, stored), FpsCap::Hz60);
        }
    }

    #[test]
    fn fps_index_round_trips() {
        for cap in [
            FpsCap::Display,
            FpsCap::Hz144,
            FpsCap::Hz120,
            FpsCap::Hz60,
            FpsCap::Off,
        ] {
            assert_eq!(fps_from_index(fps_index(cap)), cap);
        }
    }
}
