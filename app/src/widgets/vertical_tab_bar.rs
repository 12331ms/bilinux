//! Browser-style collapsible vertical tab bar for the standalone
//! `PlayerWindow`.
//!
//! Layout & performance contracts:
//! - Owns the collapse/expand icon button (exposed via [`VerticalTabBar::collapse_button`]
//!   so `PlayerWindow` packs it into the full-width fused `HeaderBar` at a fixed
//!   top-left coordinate across collapsed (80 px), expanded (272 px), and
//!   intermediate animation frames); no internal header bar, no "标签页" text
//!   heading, and no right border seam (the adjacent `PLAYER_SURFACE` draws the
//!   continuous L-shaped 1 px line).
//! - Expanded (272 px) ↔ collapsed (80 px thumbnail strip) uses a one-shot
//!   `adw::TimedAnimation` (200 ms `EaseInOutCubic`, supporting mid-flight
//!   reversal and obeying `gtk-enable-animations`); zero CSS transitions,
//!   `GtkRevealer`, glib timers, or custom `tick_callback`s (0 idle frames at
//!   rest).
//! - During transition, `on_transition_changed(true/false, width)` and
//!   `on_width_step(width)` notify `PlayerWindow` in frame clock `UPDATE` to
//!   defer active `VideoView` `render.resize`, keep the horizontal sibling
//!   width fixed, and update `FitLimits` + paned positions before `LAYOUT`
//!   (snapping once to the grid on completion).
//! - `Overflow::Hidden` is applied ONLY to `VerticalTabBar::root` (never to
//!   `content_host` or any video ancestor); `ScrolledWindow` uses
//!   `PolicyType::External` horizontally so intermediate widths (80..272 px)
//!   are never clamped by expanded row minimum width.
//! - Fullscreen hides the sidebar completely (0 px), cancels any in-flight
//!   animation, and snaps cleanly without mutating the persisted preference.
//! - Uses only bundled `crate::icons::*`, `theme::PLAYER_TABS*` semantic
//!   classes, and `CoverCache::request_picture` with weak widget liveness.
//! - Context menus use `gtk4::PopoverMenu::from_model` with `has_arrow(false)`
//!   and `unparent()` on close so no dangling references retain `PlayerWindow`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::{gdk, gio, glib, pango, prelude::*};
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::cover_cache::CoverCache;
use crate::icons;
use crate::player_tabs::{TabEntry, TabId};
use crate::theme;
use crate::widgets::cover_picture::CoverPicture;

pub const EXPANDED_WIDTH: i32 = 272;
pub const COLLAPSED_WIDTH: i32 = 80;

const TRANSITION_MS: u32 = 200;
const EXPANDED_THUMB_W: i32 = 80;
const EXPANDED_THUMB_H: i32 = 45;
const EXPANDED_ROW_H: i32 = 58;
// Collapsed card: 8 (left margin) + 4 (pad) + 56 (thumb) + 4 (pad) + 8 (right margin) = 80 px,
// with the 3 px active indicator pill overlaid in the 8 px left gutter so the 56x32 thumb
// sits dead-center at x = 40 px with uniform 4 px padding on all four sides (64x40 card).
const COLLAPSED_THUMB_W: i32 = 56;
const COLLAPSED_THUMB_H: i32 = 32;
const COLLAPSED_ROW_H: i32 = 40;
const COLLAPSED_EPS: f64 = 1e-6;

fn lerp_i32(from: i32, to: i32, t: f64) -> i32 {
    let t = t.clamp(0.0, 1.0);
    (f64::from(from) + f64::from(to - from) * t).round() as i32
}

/// Interpolate sidebar width between `collapsed_w` and `expanded_w`, snapping
/// intermediate frames onto the surface pixel quantum `q` (e.g. even logical px
/// at scale 1.5, multiples of 4 at 1.25) so sibling `VideoView` origins never
/// flip parity across animation frames.
fn snap_width_to_quantum(collapsed_w: i32, expanded_w: i32, t: f64, q: f64) -> i32 {
    let t = if t.is_finite() {
        t.clamp(0.0, 1.0)
    } else {
        0.0
    };
    if t <= COLLAPSED_EPS {
        return collapsed_w;
    }
    if t >= 1.0 - COLLAPSED_EPS {
        return expanded_w;
    }
    let raw = f64::from(collapsed_w) + f64::from(expanded_w - collapsed_w) * t;
    let snapped = crate::layout_fit::snap_to_q(raw, q).round() as i32;
    let lo = collapsed_w.min(expanded_w);
    let hi = collapsed_w.max(expanded_w);
    snapped.clamp(lo, hi)
}

fn content_opacity_for(t: f64) -> f64 {
    ((t.clamp(0.0, 1.0) - 0.2) / 0.8).clamp(0.0, 1.0)
}

fn transition_duration_ms(from: f64, to: f64) -> u32 {
    let span = (to - from).abs().clamp(0.0, 1.0);
    (f64::from(TRANSITION_MS) * span)
        .round()
        .clamp(1.0, f64::from(TRANSITION_MS)) as u32
}

fn collapse_tooltip_with(
    collapsed: bool,
    count: usize,
    chord: Option<crate::shortcuts::KeyChord>,
) -> String {
    let hint = crate::shortcuts::format_hint_parens(chord);
    if collapsed {
        format!("展开标签栏 · {count} 个{hint}")
    } else {
        format!("折叠标签栏 · {count} 个{hint}")
    }
}

#[cfg(test)]
fn collapse_tooltip(collapsed: bool, count: usize) -> String {
    let chord =
        crate::shortcuts::with(|s| s.binding(crate::shortcuts::ShortcutAction::ToggleTabSidebar));
    collapse_tooltip_with(collapsed, count, chord)
}

fn close_tab_tooltip_with(chord: Option<crate::shortcuts::KeyChord>) -> String {
    match chord {
        Some(chord) => format!("关闭标签页（中键 / {}）", chord.display_string()),
        None => "关闭标签页（中键）".to_owned(),
    }
}

fn close_tab_tooltip() -> String {
    let chord = crate::shortcuts::with(|s| s.binding(crate::shortcuts::ShortcutAction::CloseTab));
    close_tab_tooltip_with(chord)
}

pub struct TabBarCallbacks {
    pub on_activate: Rc<dyn Fn(TabId)>,
    pub on_close: Rc<dyn Fn(TabId)>,
    pub on_close_others: Rc<dyn Fn(TabId)>,
    pub on_close_below: Rc<dyn Fn(TabId)>,
    pub on_toggle_collapsed: Rc<dyn Fn(bool)>,
    pub on_transition_changed: Rc<dyn Fn(bool, i32)>,
    pub on_width_step: Rc<dyn Fn(i32)>,
    pub on_focus_main: Rc<dyn Fn()>,
}

struct TabRow {
    id: TabId,
    root: gtk4::Overlay,
    card: gtk4::Box,
    indicator: gtk4::Box,
    thumb: CoverPicture,
    thumb_slot: Rc<RefCell<Option<String>>>,
    cover_url: String,
    live_badge: gtk4::Label,
    live_dot: gtk4::Box,
    text_clip: gtk4::ScrolledWindow,
    text_box: gtk4::Box,
    title_label: gtk4::Label,
    sub_label: gtk4::Label,
    close_btn: gtk4::Button,
    is_live: bool,
    active: bool,
}

impl TabRow {
    fn apply_progress(&self, raw_t: f64) {
        let t = raw_t.clamp(0.0, 1.0);

        let spacing = lerp_i32(0, 8, t);
        if self.card.spacing() != spacing {
            self.card.set_spacing(spacing);
        }
        let row_h = lerp_i32(COLLAPSED_ROW_H, EXPANDED_ROW_H, t);
        if self.card.height_request() != row_h {
            self.card.set_height_request(row_h);
        }
        let thumb_w = lerp_i32(COLLAPSED_THUMB_W, EXPANDED_THUMB_W, t);
        let thumb_h = lerp_i32(COLLAPSED_THUMB_H, EXPANDED_THUMB_H, t);
        self.thumb.set_fixed_size(thumb_w, thumb_h);

        let text_hadj = self.text_clip.hadjustment();
        if text_hadj.value() != 0.0 {
            text_hadj.set_value(0.0);
        }
        let text_vadj = self.text_clip.vadjustment();
        if text_vadj.value() != 0.0 {
            text_vadj.set_value(0.0);
        }

        let opacity = content_opacity_for(t);
        if opacity <= COLLAPSED_EPS {
            self.text_clip.set_visible(false);
            self.close_btn.set_visible(false);
            self.text_box.set_opacity(0.0);
            self.close_btn.set_opacity(0.0);
        } else {
            self.text_clip.set_visible(true);
            self.close_btn.set_visible(true);
            self.text_box.set_opacity(opacity);
            self.close_btn.set_opacity(opacity);
        }

        if self.is_live {
            if t <= COLLAPSED_EPS {
                self.live_badge.set_visible(false);
                self.live_badge.set_opacity(0.0);
                self.live_dot.set_visible(true);
                self.live_dot.set_opacity(1.0);
            } else if t < 0.5 {
                self.live_badge.set_visible(false);
                self.live_badge.set_opacity(0.0);
                self.live_dot.set_visible(true);
                self.live_dot.set_opacity((1.0 - t * 2.0).clamp(0.0, 1.0));
            } else {
                self.live_dot.set_visible(false);
                self.live_dot.set_opacity(0.0);
                self.live_badge.set_visible(true);
                self.live_badge
                    .set_opacity(((t - 0.5) * 2.0).clamp(0.0, 1.0));
            }
        } else {
            self.live_badge.set_visible(false);
            self.live_dot.set_visible(false);
        }
    }

    fn apply_active(&mut self, active: bool) {
        if self.active == active {
            return;
        }
        self.active = active;
        if active {
            self.card.add_css_class(theme::PLAYER_TABS_ROW_ACTIVE);
            self.indicator.add_css_class(theme::PLAYER_TABS_ROW_ACTIVE);
        } else {
            self.card.remove_css_class(theme::PLAYER_TABS_ROW_ACTIVE);
            self.indicator
                .remove_css_class(theme::PLAYER_TABS_ROW_ACTIVE);
        }
    }

    fn update_content(&mut self, entry: &TabEntry, cache: &Rc<CoverCache>, progress: f64) {
        if self.title_label.label().as_str() != entry.meta.title {
            self.title_label.set_label(&entry.meta.title);
        }
        if self.sub_label.label().as_str() != entry.meta.subtitle {
            self.sub_label.set_label(&entry.meta.subtitle);
        }
        self.sub_label.set_visible(!entry.meta.subtitle.is_empty());

        let tooltip = if entry.meta.subtitle.is_empty() {
            entry.meta.title.clone()
        } else {
            format!("{}\n{}", entry.meta.title, entry.meta.subtitle)
        };
        if self.card.tooltip_text().as_deref() != Some(tooltip.as_str()) {
            self.card.set_tooltip_text(Some(&tooltip));
        }

        if self.is_live != entry.meta.is_live {
            self.is_live = entry.meta.is_live;
            self.apply_progress(progress);
        }

        if self.cover_url != entry.meta.cover_url {
            self.cover_url = entry.meta.cover_url.clone();
            if self.cover_url.is_empty() {
                *self.thumb_slot.borrow_mut() = None;
                self.thumb.set_texture(None);
            } else {
                cache.request_picture(
                    &self.thumb,
                    &self.thumb_slot,
                    &self.cover_url,
                    EXPANDED_THUMB_W,
                );
            }
        }
    }
}

pub struct VerticalTabBar {
    root: gtk4::Box,
    collapse_btn: gtk4::Button,
    collapse_click_id: RefCell<Option<glib::SignalHandlerId>>,
    home_btn: gtk4::Button,
    home_label: gtk4::Label,
    home_label_clip: gtk4::ScrolledWindow,
    home_click_id: RefCell<Option<glib::SignalHandlerId>>,
    scroll: gtk4::ScrolledWindow,
    list: gtk4::Box,
    cache: Rc<CoverCache>,
    /// Logical target collapsed state (updates immediately on toggle).
    collapsed: Cell<bool>,
    /// Current visual expansion progress in `[0.0, 1.0]` (`0.0` = 80 px, `1.0` = 272 px).
    progress: Cell<f64>,
    /// Current number of tabs shown in the collapse button tooltip.
    tab_count: Cell<usize>,
    /// Active one-shot transition animation, cleared on completion/fullscreen/teardown.
    anim: RefCell<Option<adw::TimedAnimation>>,
    /// Monotonic generation bumped on every animation start/cancel so a superseded
    /// animation's `done` signal cannot clear a newer transition.
    anim_gen: Cell<u64>,
    /// Whether `on_transition_changed(true)` is currently active.
    in_transition: Cell<bool>,
    fullscreen_hidden: Cell<bool>,
    callbacks: RefCell<Option<TabBarCallbacks>>,
    shortcut_listener: RefCell<Option<crate::shortcuts::Listener>>,
    rows: RefCell<Vec<TabRow>>,
    active_popover: RefCell<Option<gtk4::PopoverMenu>>,
}

impl VerticalTabBar {
    pub fn new(
        cache: Rc<CoverCache>,
        initial_collapsed: bool,
        callbacks: TabBarCallbacks,
    ) -> Rc<Self> {
        let root = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .hexpand(false)
            .vexpand(true)
            .overflow(gtk4::Overflow::Hidden)
            .css_classes([theme::PLAYER_TABS])
            .build();

        let collapse_btn = gtk4::Button::builder()
            .icon_name(icons::SIDEBAR)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Center)
            .focusable(false)
            .focus_on_click(false)
            .css_classes(["flat", theme::ICON_BTN])
            .build();
        collapse_btn.set_can_focus(false);

        let list = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(6)
            .vexpand(false)
            .valign(gtk4::Align::Start)
            .margin_top(6)
            .margin_bottom(6)
            .margin_start(0)
            .margin_end(0)
            .build();

        // `PolicyType::External` keeps horizontal minimum width at 0 px (so
        // intermediate widths 80..272 px are never clamped by expanded rows)
        // without displaying a horizontal scrollbar. Pin `hadjustment` to 0 so
        // horizontal touchpad / Shift+wheel input can never pan rows sideways.
        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::External)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .vexpand(true)
            .hexpand(true)
            .child(&list)
            .build();
        scroll.hadjustment().connect_value_changed(|adj| {
            if adj.value() != 0.0 {
                adj.set_value(0.0);
            }
        });

        let home_icon = gtk4::Image::builder()
            .icon_name(icons::HOME)
            .pixel_size(20)
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Center)
            .build();
        let home_label = gtk4::Label::builder()
            .label("返回主窗口")
            .single_line_mode(true)
            .xalign(0.0)
            .valign(gtk4::Align::Center)
            .margin_start(8)
            .build();
        // Zero-min-width clip viewport keeps `home_label` permanently visible
        // with fixed height so the icon never jumps horizontally or vertically
        // and intermediate sidebar widths are never clamped.
        let home_label_clip = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::External)
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_width(false)
            .propagate_natural_height(true)
            .kinetic_scrolling(false)
            .hexpand(true)
            .can_target(false)
            .can_focus(false)
            .focusable(false)
            .child(&home_label)
            .build();
        home_label_clip.hadjustment().connect_value_changed(|adj| {
            if adj.value() != 0.0 {
                adj.set_value(0.0);
            }
        });
        let home_content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(0)
            .halign(gtk4::Align::Fill)
            .valign(gtk4::Align::Center)
            .build();
        home_content.append(&home_icon);
        home_content.append(&home_label_clip);
        let home_btn = gtk4::Button::builder()
            .child(&home_content)
            .hexpand(true)
            .tooltip_text("返回主窗口")
            .focusable(false)
            .focus_on_click(false)
            .css_classes(["flat", theme::PLAYER_TABS_HOME])
            .build();
        home_btn.set_can_focus(false);
        let bottom_bar = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(0)
            .hexpand(true)
            .css_classes([theme::PLAYER_TABS_BOTTOM])
            .build();
        bottom_bar.append(&home_btn);

        root.append(&scroll);
        root.append(&bottom_bar);

        let initial_progress = if initial_collapsed { 0.0 } else { 1.0 };
        let this = Rc::new(Self {
            root,
            collapse_btn,
            collapse_click_id: RefCell::new(None),
            home_btn,
            home_label,
            home_label_clip,
            home_click_id: RefCell::new(None),
            scroll,
            list,
            cache,
            collapsed: Cell::new(initial_collapsed),
            progress: Cell::new(initial_progress),
            tab_count: Cell::new(0),
            anim: RefCell::new(None),
            anim_gen: Cell::new(0),
            in_transition: Cell::new(false),
            fullscreen_hidden: Cell::new(false),
            callbacks: RefCell::new(Some(callbacks)),
            shortcut_listener: RefCell::new(None),
            rows: RefCell::new(Vec::new()),
            active_popover: RefCell::new(None),
        });

        // Initial preference snaps directly without an entrance animation.
        this.apply_progress(initial_progress);
        this.update_collapse_tooltip();

        {
            let weak = Rc::downgrade(&this);
            let listener: crate::shortcuts::Listener = Rc::new(move |s| {
                if let Some(this) = weak.upgrade() {
                    this.refresh_shortcut_tooltips(s);
                }
            });
            crate::shortcuts::subscribe(&listener);
            *this.shortcut_listener.borrow_mut() = Some(listener);
        }

        let weak = Rc::downgrade(&this);
        let click_id = this.collapse_btn.connect_clicked(move |_| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let next = !this.collapsed.get();
            this.set_collapsed(next);
            let cb = this
                .callbacks
                .borrow()
                .as_ref()
                .map(|c| Rc::clone(&c.on_toggle_collapsed));
            if let Some(cb) = cb {
                cb(next);
            }
        });
        *this.collapse_click_id.borrow_mut() = Some(click_id);

        let weak_home = Rc::downgrade(&this);
        let home_click_id = this.home_btn.connect_clicked(move |_| {
            let Some(this) = weak_home.upgrade() else {
                return;
            };
            let cb = this
                .callbacks
                .borrow()
                .as_ref()
                .map(|c| Rc::clone(&c.on_focus_main));
            if let Some(cb) = cb {
                cb();
            }
        });
        *this.home_click_id.borrow_mut() = Some(home_click_id);

        this
    }

    pub fn widget(&self) -> &gtk4::Box {
        &self.root
    }

    /// Collapse/expand icon button to be packed at the start of `PlayerWindow`'s
    /// full-width fused `HeaderBar`.
    pub fn collapse_button(&self) -> &gtk4::Button {
        &self.collapse_btn
    }

    pub fn is_collapsed(&self) -> bool {
        self.collapsed.get()
    }

    pub fn is_transitioning(&self) -> bool {
        self.in_transition.get()
    }

    pub fn current_width_request(&self) -> i32 {
        self.root.width_request()
    }

    fn update_collapse_tooltip(&self) {
        let chord = crate::shortcuts::with(|s| {
            s.binding(crate::shortcuts::ShortcutAction::ToggleTabSidebar)
        });
        let tip = collapse_tooltip_with(self.collapsed.get(), self.tab_count.get(), chord);
        if self.collapse_btn.tooltip_text().as_deref() != Some(tip.as_str()) {
            self.collapse_btn.set_tooltip_text(Some(&tip));
        }
    }

    fn refresh_shortcut_tooltips(&self, settings: &crate::shortcuts::ShortcutSettings) {
        let collapse_tip = collapse_tooltip_with(
            self.collapsed.get(),
            self.tab_count.get(),
            settings.binding(crate::shortcuts::ShortcutAction::ToggleTabSidebar),
        );
        if self.collapse_btn.tooltip_text().as_deref() != Some(collapse_tip.as_str()) {
            self.collapse_btn.set_tooltip_text(Some(&collapse_tip));
        }
        let close_tip =
            close_tab_tooltip_with(settings.binding(crate::shortcuts::ShortcutAction::CloseTab));
        for row in self.rows.borrow().iter() {
            if row.close_btn.tooltip_text().as_deref() != Some(close_tip.as_str()) {
                row.close_btn.set_tooltip_text(Some(&close_tip));
            }
        }
    }

    fn set_in_transition(&self, active: bool) {
        if self.in_transition.replace(active) == active {
            return;
        }
        let width = self.root.width_request();
        let cb = self
            .callbacks
            .borrow()
            .as_ref()
            .map(|c| Rc::clone(&c.on_transition_changed));
        if let Some(cb) = cb {
            cb(active, width);
        }
    }

    fn surface_quantum(&self) -> f64 {
        self.root
            .native()
            .and_then(|n| n.surface())
            .map(|s| crate::layout_fit::snap_quantum(s.scale()))
            .unwrap_or(1.0)
    }

    fn apply_progress(&self, raw_t: f64) {
        let t = raw_t.clamp(0.0, 1.0);
        self.progress.set(t);
        let q = self.surface_quantum();
        let width = snap_width_to_quantum(COLLAPSED_WIDTH, EXPANDED_WIDTH, t, q);
        let width_changed = self.root.width_request() != width;
        if width_changed {
            self.root.set_width_request(width);
        }
        let at_collapsed = t <= COLLAPSED_EPS;
        if at_collapsed {
            if !self.root.has_css_class(theme::PLAYER_TABS_COLLAPSED) {
                self.root.add_css_class(theme::PLAYER_TABS_COLLAPSED);
            }
        } else if self.root.has_css_class(theme::PLAYER_TABS_COLLAPSED) {
            self.root.remove_css_class(theme::PLAYER_TABS_COLLAPSED);
        }
        let hadj = self.scroll.hadjustment();
        if hadj.value() != 0.0 {
            hadj.set_value(0.0);
        }
        let home_hadj = self.home_label_clip.hadjustment();
        if home_hadj.value() != 0.0 {
            home_hadj.set_value(0.0);
        }
        self.home_label.set_opacity(if at_collapsed {
            0.0
        } else {
            content_opacity_for(t)
        });
        for row in self.rows.borrow().iter() {
            row.apply_progress(t);
        }
        if width_changed && self.in_transition.get() {
            let cb = self
                .callbacks
                .borrow()
                .as_ref()
                .map(|c| Rc::clone(&c.on_width_step));
            if let Some(cb) = cb {
                cb(width);
            }
        }
    }

    fn stop_animation_only(&self) {
        self.anim_gen.set(self.anim_gen.get().wrapping_add(1));
        if let Some(anim) = self.anim.borrow_mut().take() {
            anim.pause();
        }
    }

    fn stop_animation_and_snap(&self, target: f64) {
        self.stop_animation_only();
        self.apply_progress(target);
        self.set_in_transition(false);
    }

    /// Toggle between 272 px expanded and 80 px collapsed with a one-shot
    /// `adw::TimedAnimation` (200 ms `EaseInOutCubic`). Supports mid-flight
    /// reversal without jumping; snaps immediately if hidden or unmapped.
    pub fn set_collapsed(self: &Rc<Self>, collapsed: bool) {
        if self.collapsed.replace(collapsed) == collapsed {
            return;
        }
        self.update_collapse_tooltip();
        let target = if collapsed { 0.0 } else { 1.0 };

        if self.fullscreen_hidden.get() || !self.root.is_mapped() {
            self.stop_animation_and_snap(target);
            return;
        }

        let generation = self.anim_gen.get().wrapping_add(1);
        self.anim_gen.set(generation);
        if let Some(old) = self.anim.borrow_mut().take() {
            old.pause();
        }

        let from = self.progress.get();
        if (from - target).abs() <= COLLAPSED_EPS {
            self.apply_progress(target);
            self.set_in_transition(false);
            return;
        }

        // Notify downstream (defer VideoView resize) before starting the
        // animation so frame 0 already sees transition active.
        self.set_in_transition(true);

        let weak_target = Rc::downgrade(self);
        let cb_target = adw::CallbackAnimationTarget::new(move |value| {
            if let Some(this) = weak_target.upgrade()
                && this.anim_gen.get() == generation
            {
                this.apply_progress(value);
            }
        });

        let duration = transition_duration_ms(from, target);
        let anim = adw::TimedAnimation::new(&self.root, from, target, duration, cb_target);
        anim.set_easing(adw::Easing::EaseInOutCubic);
        let weak_done = Rc::downgrade(self);
        anim.connect_done(move |_| {
            if let Some(this) = weak_done.upgrade()
                && this.anim_gen.get() == generation
            {
                *this.anim.borrow_mut() = None;
                this.apply_progress(target);
                this.set_in_transition(false);
            }
        });

        *self.anim.borrow_mut() = Some(anim.clone());
        // No RefCell borrow held across `play()` because libadwaita completes
        // synchronously when `gtk-enable-animations = false`.
        anim.play();
    }

    /// Hide the tab bar completely (0 px) in fullscreen and restore on exit
    /// without touching the collapsed preference. Cancels any active animation.
    pub fn set_fullscreen_hidden(&self, hidden: bool) {
        if self.fullscreen_hidden.replace(hidden) == hidden {
            return;
        }
        if hidden {
            self.dismiss_popover();
            let target = if self.collapsed.get() { 0.0 } else { 1.0 };
            self.stop_animation_and_snap(target);
        }
        self.root.set_visible(!hidden);
    }

    /// Reconcile displayed rows with `TabStore::tabs()` and `active`.
    pub fn sync_tabs(self: &Rc<Self>, entries: &[TabEntry], active: Option<TabId>) {
        if self.tab_count.replace(entries.len()) != entries.len() {
            self.update_collapse_tooltip();
        }

        let progress = self.progress.get();
        let mut old_rows: Vec<TabRow> = std::mem::take(&mut *self.rows.borrow_mut());
        let mut next_rows: Vec<TabRow> = Vec::with_capacity(entries.len());

        // Detach removed rows from `self.list`, unparenting any popover
        // anchored to a removed row before GTK finalizes that row.
        for row in &old_rows {
            if !entries.iter().any(|e| e.id == row.id) {
                let owns_popover = self
                    .active_popover
                    .borrow()
                    .as_ref()
                    .and_then(|p| p.parent())
                    .is_some_and(|p| p == row.card.clone().upcast::<gtk4::Widget>());
                if owns_popover {
                    self.dismiss_popover();
                }
                self.list.remove(&row.root);
            }
        }
        old_rows.retain(|row| entries.iter().any(|e| e.id == row.id));

        let mut prev_widget: Option<gtk4::Widget> = None;
        for entry in entries {
            let mut row = if let Some(pos) = old_rows.iter().position(|r| r.id == entry.id) {
                old_rows.remove(pos)
            } else {
                let row = self.build_row(entry, progress);
                self.list.append(&row.root);
                row
            };
            row.update_content(entry, &self.cache, progress);
            row.apply_active(active == Some(entry.id));

            // Keep DOM order aligned with `entries`.
            if row.root.prev_sibling().as_ref() != prev_widget.as_ref() {
                self.list
                    .reorder_child_after(&row.root, prev_widget.as_ref());
            }
            prev_widget = Some(row.root.clone().upcast());
            next_rows.push(row);
        }

        *self.rows.borrow_mut() = next_rows;
    }

    fn build_row(self: &Rc<Self>, entry: &TabEntry, progress: f64) -> TabRow {
        let tab_id = entry.id;
        let card = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(8)
            .margin_start(8)
            .margin_end(8)
            .vexpand(false)
            .valign(gtk4::Align::Center)
            .css_classes([theme::PLAYER_TABS_ROW])
            .build();

        let indicator = gtk4::Box::builder()
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Center)
            .margin_start(2)
            .can_target(false)
            .css_classes([theme::PLAYER_TABS_INDICATOR])
            .build();

        let root = gtk4::Overlay::new();
        root.set_vexpand(false);
        root.set_child(Some(&card));
        root.add_overlay(&indicator);
        root.set_measure_overlay(&indicator, false);

        let thumb = CoverPicture::new();
        thumb.set_radius(6.0);
        thumb.add_css_class(theme::PLAYER_TABS_THUMB);
        thumb.set_fixed_size(
            lerp_i32(COLLAPSED_THUMB_W, EXPANDED_THUMB_W, progress),
            lerp_i32(COLLAPSED_THUMB_H, EXPANDED_THUMB_H, progress),
        );

        let live_badge = gtk4::Label::builder()
            .label("LIVE")
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Start)
            .can_target(false)
            .css_classes([theme::PLAYER_TABS_LIVE_BADGE])
            .build();

        let live_dot = gtk4::Box::builder()
            .halign(gtk4::Align::End)
            .valign(gtk4::Align::Start)
            .can_target(false)
            .css_classes([theme::PLAYER_TABS_LIVE_DOT])
            .build();

        let thumb_overlay = gtk4::Overlay::new();
        thumb_overlay.set_valign(gtk4::Align::Center);
        thumb_overlay.set_child(Some(&thumb));
        thumb_overlay.add_overlay(&live_badge);
        thumb_overlay.add_overlay(&live_dot);

        let title_label = gtk4::Label::builder()
            .label(&entry.meta.title)
            .xalign(0.0)
            .wrap(true)
            .wrap_mode(pango::WrapMode::WordChar)
            .lines(2)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes([theme::PLAYER_TABS_ROW_TITLE])
            .build();

        let sub_label = gtk4::Label::builder()
            .label(&entry.meta.subtitle)
            .xalign(0.0)
            .single_line_mode(true)
            .ellipsize(pango::EllipsizeMode::End)
            .css_classes([theme::PLAYER_TABS_ROW_SUB])
            .build();
        sub_label.set_visible(!entry.meta.subtitle.is_empty());

        let text_box = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(2)
            .hexpand(true)
            .valign(gtk4::Align::Center)
            .build();
        text_box.append(&title_label);
        text_box.append(&sub_label);

        // Zero-min-size clip viewport lets row height interpolate smoothly
        // between collapsed (40 px) and expanded (58 px) with no last-frame
        // snap, while `can_target(false)` lets pointer and wheel events reach
        // the row card and outer ScrolledWindow.
        let text_clip = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::External)
            .vscrollbar_policy(gtk4::PolicyType::External)
            .propagate_natural_width(false)
            .propagate_natural_height(false)
            .kinetic_scrolling(false)
            .hexpand(true)
            // Fill the card content height without making the row expand.
            .vexpand(false)
            .valign(gtk4::Align::Fill)
            .can_target(false)
            .can_focus(false)
            .focusable(false)
            .child(&text_box)
            .build();
        text_clip.hadjustment().connect_value_changed(|adj| {
            if adj.value() != 0.0 {
                adj.set_value(0.0);
            }
        });
        text_clip.vadjustment().connect_value_changed(|adj| {
            if adj.value() != 0.0 {
                adj.set_value(0.0);
            }
        });

        let close_btn = gtk4::Button::builder()
            .icon_name(icons::CLOSE)
            .valign(gtk4::Align::Center)
            .focusable(false)
            .focus_on_click(false)
            .tooltip_text(close_tab_tooltip())
            .css_classes(["flat", theme::PLAYER_TABS_CLOSE])
            .build();
        close_btn.set_can_focus(false);
        {
            let weak = Rc::downgrade(self);
            close_btn.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.emit_close(tab_id);
                }
            });
        }

        card.append(&thumb_overlay);
        card.append(&text_clip);
        card.append(&close_btn);

        // Primary click: activate tab (ignore pointer drag-off releases).
        let primary = gtk4::GestureClick::new();
        primary.set_button(gdk::BUTTON_PRIMARY);
        {
            let weak = Rc::downgrade(self);
            primary.connect_released(move |gesture, n_press, x, y| {
                if n_press >= 1
                    && gesture.widget().is_some_and(|w| w.contains(x, y))
                    && let Some(this) = weak.upgrade()
                {
                    this.emit_activate(tab_id);
                }
            });
        }
        card.add_controller(primary);

        // Middle click: close tab immediately (both expanded and collapsed).
        let middle = gtk4::GestureClick::new();
        middle.set_button(gdk::BUTTON_MIDDLE);
        {
            let weak = Rc::downgrade(self);
            middle.connect_pressed(move |gesture, n_press, _, _| {
                if n_press == 1
                    && let Some(this) = weak.upgrade()
                {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    this.emit_close(tab_id);
                }
            });
        }
        card.add_controller(middle);

        // Secondary click: arrowless PopoverMenu (Close / Close Others / Close Below).
        let secondary = gtk4::GestureClick::new();
        secondary.set_button(gdk::BUTTON_SECONDARY);
        {
            let weak = Rc::downgrade(self);
            let card_weak = card.downgrade();
            secondary.connect_pressed(move |gesture, n_press, x, y| {
                if n_press == 1
                    && let (Some(this), Some(card_widget)) = (weak.upgrade(), card_weak.upgrade())
                {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                    this.show_context_menu(&card_widget, tab_id, x, y);
                }
            });
        }
        card.add_controller(secondary);

        let thumb_slot = Rc::new(RefCell::new(None));
        if !entry.meta.cover_url.is_empty() {
            self.cache.request_picture(
                &thumb,
                &thumb_slot,
                &entry.meta.cover_url,
                EXPANDED_THUMB_W,
            );
        }

        let mut row = TabRow {
            id: tab_id,
            root,
            card,
            indicator,
            thumb,
            thumb_slot,
            cover_url: entry.meta.cover_url.clone(),
            live_badge,
            live_dot,
            text_clip,
            text_box,
            title_label,
            sub_label,
            close_btn,
            is_live: entry.meta.is_live,
            active: false,
        };
        row.apply_progress(progress);
        row.update_content(entry, &self.cache, progress);
        row
    }

    fn show_context_menu(self: &Rc<Self>, anchor_row: &gtk4::Box, tab_id: TabId, x: f64, y: f64) {
        self.dismiss_popover();

        let (idx, total) = {
            let rows = self.rows.borrow();
            let Some(idx) = rows.iter().position(|r| r.id == tab_id) else {
                return;
            };
            (idx, rows.len())
        };

        let actions = gio::SimpleActionGroup::new();

        let close_act = gio::SimpleAction::new("close", None);
        {
            let weak = Rc::downgrade(self);
            close_act.connect_activate(move |_, _| {
                if let Some(this) = weak.upgrade() {
                    this.dismiss_popover();
                    this.emit_close(tab_id);
                }
            });
        }
        actions.add_action(&close_act);

        let others_act = gio::SimpleAction::new("close-others", None);
        others_act.set_enabled(total > 1);
        {
            let weak = Rc::downgrade(self);
            others_act.connect_activate(move |_, _| {
                if let Some(this) = weak.upgrade() {
                    this.dismiss_popover();
                    this.emit_close_others(tab_id);
                }
            });
        }
        actions.add_action(&others_act);

        let below_act = gio::SimpleAction::new("close-below", None);
        below_act.set_enabled(idx + 1 < total);
        {
            let weak = Rc::downgrade(self);
            below_act.connect_activate(move |_, _| {
                if let Some(this) = weak.upgrade() {
                    this.dismiss_popover();
                    this.emit_close_below(tab_id);
                }
            });
        }
        actions.add_action(&below_act);

        let menu = gio::Menu::new();
        menu.append(Some("关闭标签页"), Some("tab.close"));
        menu.append(Some("关闭其他标签页"), Some("tab.close-others"));
        menu.append(Some("关闭下方标签页"), Some("tab.close-below"));

        let popover = gtk4::PopoverMenu::from_model(Some(&menu));
        popover.set_has_arrow(false);
        popover.set_autohide(true);
        popover.insert_action_group("tab", Some(&actions));
        popover.set_parent(anchor_row);
        popover.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));

        {
            let weak = Rc::downgrade(self);
            let pop_weak = popover.downgrade();
            popover.connect_closed(move |_| {
                if let Some(pop) = pop_weak.upgrade() {
                    if let Some(this) = weak.upgrade() {
                        let is_current = this
                            .active_popover
                            .borrow()
                            .as_ref()
                            .is_some_and(|p| p == &pop);
                        if is_current {
                            *this.active_popover.borrow_mut() = None;
                        }
                    }
                    if pop.parent().is_some() {
                        pop.unparent();
                    }
                }
            });
        }

        *self.active_popover.borrow_mut() = Some(popover.clone());
        popover.popup();
    }

    fn dismiss_popover(&self) {
        if let Some(pop) = self.active_popover.borrow_mut().take() {
            pop.popdown();
            if pop.parent().is_some() {
                pop.unparent();
            }
        }
    }

    fn emit_activate(&self, id: TabId) {
        let cb = self
            .callbacks
            .borrow()
            .as_ref()
            .map(|c| Rc::clone(&c.on_activate));
        if let Some(cb) = cb {
            cb(id);
        }
    }

    fn emit_close(&self, id: TabId) {
        let cb = self
            .callbacks
            .borrow()
            .as_ref()
            .map(|c| Rc::clone(&c.on_close));
        if let Some(cb) = cb {
            cb(id);
        }
    }

    fn emit_close_others(&self, id: TabId) {
        let cb = self
            .callbacks
            .borrow()
            .as_ref()
            .map(|c| Rc::clone(&c.on_close_others));
        if let Some(cb) = cb {
            cb(id);
        }
    }

    fn emit_close_below(&self, id: TabId) {
        let cb = self
            .callbacks
            .borrow()
            .as_ref()
            .map(|c| Rc::clone(&c.on_close_below));
        if let Some(cb) = cb {
            cb(id);
        }
    }

    /// Stop active animations, notify transition end if needed, disconnect the
    /// external collapse button handler, break callback references, and
    /// unparent any open menu on window close.
    pub fn teardown(&self) {
        self.stop_animation_only();
        self.set_in_transition(false);
        self.dismiss_popover();
        if let Some(id) = self.collapse_click_id.borrow_mut().take() {
            self.collapse_btn.disconnect(id);
        }
        if let Some(id) = self.home_click_id.borrow_mut().take() {
            self.home_btn.disconnect(id);
        }
        *self.callbacks.borrow_mut() = None;
        *self.shortcut_listener.borrow_mut() = None;
        let rows: Vec<TabRow> = self.rows.borrow_mut().drain(..).collect();
        for row in rows {
            self.list.remove(&row.root);
        }
    }

    #[cfg(test)]
    pub(crate) fn test_row_count(&self) -> usize {
        self.rows.borrow().len()
    }

    #[cfg(test)]
    pub(crate) fn test_click_collapse(&self) {
        self.collapse_btn.emit_clicked();
    }

    #[cfg(test)]
    pub(crate) fn test_collapse_btn(&self) -> &gtk4::Button {
        &self.collapse_btn
    }

    #[cfg(test)]
    pub(crate) fn test_home_btn(&self) -> &gtk4::Button {
        &self.home_btn
    }

    #[cfg(test)]
    pub(crate) fn test_home_icon(&self) -> gtk4::Image {
        self.home_btn
            .child()
            .and_then(|c| c.first_child())
            .and_downcast::<gtk4::Image>()
            .expect("home icon")
    }

    #[cfg(test)]
    pub(crate) fn test_home_label(&self) -> &gtk4::Label {
        &self.home_label
    }

    #[cfg(test)]
    pub(crate) fn test_home_label_clip(&self) -> &gtk4::ScrolledWindow {
        &self.home_label_clip
    }

    #[cfg(test)]
    pub(crate) fn test_scroll(&self) -> &gtk4::ScrolledWindow {
        &self.scroll
    }

    #[cfg(test)]
    pub(crate) fn test_apply_progress(&self, t: f64) {
        self.apply_progress(t);
    }

    #[cfg(test)]
    pub(crate) fn test_has_active_anim(&self) -> bool {
        self.anim.borrow().is_some()
    }

    #[cfg(test)]
    pub(crate) fn test_row_geometry(&self) -> Vec<(gtk4::graphene::Rect, gtk4::graphene::Rect)> {
        self.rows
            .borrow()
            .iter()
            .map(|row| {
                let card_in_bar = row
                    .card
                    .compute_bounds(&self.root)
                    .expect("card bounds inside bar");
                let thumb_in_bar = row
                    .thumb
                    .compute_bounds(&self.root)
                    .expect("thumb bounds inside bar");
                (card_in_bar, thumb_in_bar)
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::player_tabs::{TabKey, TabMeta, TabSpec, TabStore, TabTarget};
    use bili_api::{Client, ClientConfig};
    use gtk4::{glib, graphene};
    use std::time::{Duration, Instant};

    #[test]
    fn interpolation_and_tooltip_helpers() {
        assert_eq!(lerp_i32(COLLAPSED_WIDTH, EXPANDED_WIDTH, 0.0), 80);
        assert_eq!(lerp_i32(COLLAPSED_WIDTH, EXPANDED_WIDTH, 0.5), 176);
        assert_eq!(lerp_i32(COLLAPSED_WIDTH, EXPANDED_WIDTH, 1.0), 272);
        assert_eq!(lerp_i32(COLLAPSED_WIDTH, EXPANDED_WIDTH, -0.5), 80);
        assert_eq!(lerp_i32(COLLAPSED_WIDTH, EXPANDED_WIDTH, 1.5), 272);

        assert_eq!(content_opacity_for(0.0), 0.0);
        assert_eq!(content_opacity_for(0.2), 0.0);
        assert!((content_opacity_for(0.6) - 0.5).abs() < 1e-9);
        assert_eq!(content_opacity_for(1.0), 1.0);

        assert_eq!(transition_duration_ms(0.0, 1.0), TRANSITION_MS);
        assert_eq!(transition_duration_ms(1.0, 0.0), TRANSITION_MS);
        assert_eq!(transition_duration_ms(0.5, 1.0), TRANSITION_MS / 2);
        assert!(transition_duration_ms(0.999, 1.0) >= 1);

        assert_eq!(collapse_tooltip(false, 3), "折叠标签栏 · 3 个（Ctrl+B）");
        assert_eq!(collapse_tooltip(true, 3), "展开标签栏 · 3 个（Ctrl+B）");
        assert_eq!(collapse_tooltip(false, 0), "折叠标签栏 · 0 个（Ctrl+B）");
        assert_eq!(collapse_tooltip_with(false, 2, None), "折叠标签栏 · 2 个");
        assert_eq!(
            close_tab_tooltip_with(Some(
                crate::shortcuts::ShortcutAction::CloseTab.default_chord()
            )),
            "关闭标签页（中键 / Ctrl+W）"
        );
        assert_eq!(close_tab_tooltip_with(None), "关闭标签页（中键）");
    }

    #[test]
    fn snap_width_to_quantum_keeps_pixel_grid_alignment() {
        use crate::layout_fit::snap_quantum;

        // Endpoints must always hit exact 80 / 272 regardless of scale.
        for scale in [1.0, 1.25, 1.5, 1.75, 2.0] {
            let q = snap_quantum(scale);
            assert_eq!(
                snap_width_to_quantum(COLLAPSED_WIDTH, EXPANDED_WIDTH, 0.0, q),
                COLLAPSED_WIDTH
            );
            assert_eq!(
                snap_width_to_quantum(COLLAPSED_WIDTH, EXPANDED_WIDTH, 1.0, q),
                EXPANDED_WIDTH
            );
            assert_eq!(
                snap_width_to_quantum(COLLAPSED_WIDTH, EXPANDED_WIDTH, -0.25, q),
                COLLAPSED_WIDTH
            );
            assert_eq!(
                snap_width_to_quantum(COLLAPSED_WIDTH, EXPANDED_WIDTH, 1.25, q),
                EXPANDED_WIDTH
            );
        }

        // Scale 1.5 (q = 2): every single intermediate step must be strictly even
        // and non-decreasing in [80, 272].
        let q15 = snap_quantum(1.5);
        assert_eq!(q15, 2.0);
        let mut prev = COLLAPSED_WIDTH;
        for step in 0..=200 {
            let t = f64::from(step) / 200.0;
            let w = snap_width_to_quantum(COLLAPSED_WIDTH, EXPANDED_WIDTH, t, q15);
            assert_eq!(w % 2, 0, "width {w} at t={t} must be even for scale=1.5");
            assert!((COLLAPSED_WIDTH..=EXPANDED_WIDTH).contains(&w));
            assert!(w >= prev, "width regressed from {prev} to {w} at t={t}");
            prev = w;
        }
        assert_eq!(prev, EXPANDED_WIDTH);

        // Scale 1.25 (q = 4): every single intermediate step must be a multiple of 4.
        let q125 = snap_quantum(1.25);
        assert_eq!(q125, 4.0);
        let mut prev = COLLAPSED_WIDTH;
        for step in 0..=200 {
            let t = f64::from(step) / 200.0;
            let w = snap_width_to_quantum(COLLAPSED_WIDTH, EXPANDED_WIDTH, t, q125);
            assert_eq!(
                w % 4,
                0,
                "width {w} at t={t} must be a multiple of 4 for scale=1.25"
            );
            assert!((COLLAPSED_WIDTH..=EXPANDED_WIDTH).contains(&w));
            assert!(w >= prev, "width regressed from {prev} to {w} at t={t}");
            prev = w;
        }
        assert_eq!(prev, EXPANDED_WIDTH);

        // Non-finite t / degenerate q fall back safely without panicking.
        assert_eq!(
            snap_width_to_quantum(COLLAPSED_WIDTH, EXPANDED_WIDTH, f64::NAN, 2.0),
            COLLAPSED_WIDTH
        );
        assert_eq!(
            snap_width_to_quantum(COLLAPSED_WIDTH, EXPANDED_WIDTH, 0.5, 0.0),
            176
        );
    }

    fn sample_spec(bvid: &str, title: &str, is_live: bool) -> TabSpec {
        TabSpec {
            key: if is_live {
                TabKey::Live { room_id: 777 }
            } else {
                TabKey::Archive {
                    bvid: bvid.to_owned(),
                    aid: 1,
                }
            },
            target: if is_live {
                TabTarget::Live { room_id: 777 }
            } else {
                TabTarget::Archive {
                    bvid: bvid.to_owned(),
                    aid: 1,
                    cid: None,
                }
            },
            meta: TabMeta {
                title: title.to_owned(),
                subtitle: "测试UP主名称".to_owned(),
                cover_url: String::new(),
                is_live,
            },
        }
    }

    fn contains_label_text(widget: &gtk4::Widget, needle: &str) -> bool {
        if let Some(label) = widget.downcast_ref::<gtk4::Label>()
            && label.label().contains(needle)
        {
            return true;
        }
        let mut child = widget.first_child();
        while let Some(c) = child {
            if contains_label_text(&c, needle) {
                return true;
            }
            child = c.next_sibling();
        }
        false
    }

    fn pump_for(ms: u64) {
        let ctx = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < deadline {
            while ctx.pending() {
                ctx.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn wait_transition_idle(bar: &VerticalTabBar, max_ms: u64) {
        let ctx = glib::MainContext::default();
        let deadline = Instant::now() + Duration::from_millis(max_ms);
        while Instant::now() < deadline {
            while ctx.pending() {
                ctx.iteration(false);
            }
            if !bar.is_transitioning() && !bar.test_has_active_anim() {
                // One extra pump so GTK allocates the settled target width.
                pump_for(30);
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("VerticalTabBar transition did not settle within {max_ms} ms");
    }

    fn widget_origin_in(
        widget: &impl IsA<gtk4::Widget>,
        root: &impl IsA<gtk4::Widget>,
    ) -> (f32, f32) {
        let pt = widget
            .compute_point(root, &graphene::Point::new(0.0, 0.0))
            .expect("widget must have valid coordinates inside root");
        (pt.x(), pt.y())
    }

    fn assert_rows_top_aligned(bar: &VerticalTabBar, t: f64) {
        let mut expected_y = 6.0;
        for (i, row) in bar.rows.borrow().iter().enumerate() {
            let card = row.card.compute_bounds(bar.widget()).expect("card bounds");
            assert!(
                (card.y() - expected_y).abs() <= 0.5,
                "row {i} at t={t} must stay packed at y={expected_y}: {card:?}"
            );
            expected_y = card.y() + card.height() + 6.0;
            assert_eq!(
                card.height(),
                lerp_i32(COLLAPSED_ROW_H, EXPANDED_ROW_H, t) as f32,
                "row {i} height must follow interpolation at t={t}"
            );
            let indicator = row
                .indicator
                .compute_bounds(bar.widget())
                .expect("indicator bounds");
            assert_eq!(indicator.x(), 2.0);
            assert_eq!(indicator.width(), 3.0);
            assert!(
                (indicator.y() + indicator.height() * 0.5 - card.y() - card.height() * 0.5).abs()
                    <= 0.5,
                "row {i} indicator must center vertically at t={t}"
            );
            assert!(!row.root.compute_expand(gtk4::Orientation::Vertical));
            if t == 0.0 {
                let thumb = row
                    .thumb
                    .compute_bounds(bar.widget())
                    .expect("thumb bounds");
                assert_eq!((card.x(), card.width(), card.height()), (8.0, 64.0, 40.0));
                assert_eq!((thumb.width(), thumb.height()), (56.0, 32.0));
                assert_eq!((thumb.x() - card.x(), thumb.y() - card.y()), (4.0, 4.0));
            }
            if t == 1.0 {
                let clip = row
                    .text_clip
                    .compute_bounds(bar.widget())
                    .expect("text clip bounds");
                assert_eq!(clip.y(), card.y() + 4.0);
                assert_eq!(clip.height(), 50.0);
                let text = row
                    .text_box
                    .compute_bounds(bar.widget())
                    .expect("text bounds");
                assert!(text.height() > 0.0);
                assert!(
                    (text.y() + text.height() * 0.5 - card.y() - card.height() * 0.5).abs() <= 0.5,
                    "row {i} text must center in card: text={text:?}, card={card:?}, clip={clip:?}"
                );
                for label in [&row.title_label, &row.sub_label] {
                    let bounds = label.compute_bounds(bar.widget()).expect("label bounds");
                    assert!(bounds.height() > 0.0, "row {i} label must have height");
                    assert!(
                        bounds.y() >= card.y() + 4.0
                            && bounds.y() + bounds.height() <= card.y() + card.height() - 4.0,
                        "row {i} label must fit the card content: {bounds:?}"
                    );
                }
            }
        }
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 1280x720x24' cargo test -p bilinux vertical_tab_bar -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn vertical_tab_bar_collapse_fullscreen_and_zero_cycles() {
        libadwaita::init().expect("display");
        crate::icons::install();
        crate::theme::install();

        if let Some(settings) = gtk4::Settings::default() {
            settings.set_gtk_enable_animations(true);
        }

        let client = Client::new(ClientConfig {
            persist_session: false,
            ..ClientConfig::default()
        })
        .expect("client");
        let cache = CoverCache::new(client);

        let toggled: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(Vec::new()));
        let transitions: Rc<RefCell<Vec<bool>>> = Rc::new(RefCell::new(Vec::new()));
        let focus_main_clicks: Rc<Cell<u32>> = Rc::new(Cell::new(0));
        let bar = VerticalTabBar::new(
            cache,
            false,
            TabBarCallbacks {
                on_activate: Rc::new(|_| {}),
                on_close: Rc::new(|_| {}),
                on_close_others: Rc::new(|_| {}),
                on_close_below: Rc::new(|_| {}),
                on_toggle_collapsed: {
                    let toggled = Rc::clone(&toggled);
                    Rc::new(move |c| toggled.borrow_mut().push(c))
                },
                on_transition_changed: {
                    let transitions = Rc::clone(&transitions);
                    Rc::new(move |active, _| transitions.borrow_mut().push(active))
                },
                on_width_step: Rc::new(|_| {}),
                on_focus_main: {
                    let clicks = Rc::clone(&focus_main_clicks);
                    Rc::new(move || clicks.set(clicks.get() + 1))
                },
            },
        );
        let weak_bar = Rc::downgrade(&bar);

        // Initial preference snaps directly without starting any animation.
        assert!(!bar.is_transitioning());
        assert!(!bar.test_has_active_anim());
        assert!(transitions.borrow().is_empty());

        let mut store = TabStore::new();
        store.open_foreground(sample_spec(
            "BV1a",
            "这是一个非常非常非常长的视频标题用来测试水平省略号裁剪与无横向滚动条",
            false,
        ));
        store.open_background(sample_spec("", "直播 B", true));
        bar.sync_tabs(store.tabs(), store.active_id());
        assert_eq!(bar.test_row_count(), 2);
        assert_eq!(bar.widget().width_request(), EXPANDED_WIDTH);
        assert!(!bar.widget().has_css_class(theme::PLAYER_TABS_COLLAPSED));
        assert!(
            !contains_label_text(bar.widget().upcast_ref(), "标签页"),
            "tab bar must not contain a '标签页' title label"
        );
        assert_eq!(
            bar.test_collapse_btn().tooltip_text().as_deref(),
            Some("折叠标签栏 · 2 个（Ctrl+B）")
        );

        let header = crate::widgets::page_chrome::player_header_bar();
        header.set_show_back_button(false);
        let collapse_btn = bar.collapse_button();
        collapse_btn.set_margin_start(18);
        header.pack_start(collapse_btn);

        let body = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(0)
            .hexpand(true)
            .vexpand(true)
            .overflow(gtk4::Overflow::Visible)
            .build();
        let placeholder = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .hexpand(true)
            .vexpand(true)
            .overflow(gtk4::Overflow::Visible)
            .css_classes([theme::PLAYER_SURFACE])
            .build();
        body.append(bar.widget());
        body.append(&placeholder);

        let shell = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .hexpand(true)
            .vexpand(true)
            .overflow(gtk4::Overflow::Visible)
            .css_classes([theme::SHELL_LEFT, theme::PAGE_TOOLBAR])
            .build();
        shell.append(&header);
        shell.append(&body);

        let win = gtk4::Window::builder()
            .title("独立播放窗口测试标题")
            .default_width(960)
            .default_height(600)
            .child(&shell)
            .build();
        win.present();
        pump_for(50);

        let bar_outer_width = || {
            bar.widget()
                .compute_bounds(&body)
                .expect("bar bounds in body")
                .width()
                .round() as i32
        };

        let expanded_btn_pos = widget_origin_in(bar.collapse_button(), &shell);
        let expanded_home_icon_pos = widget_origin_in(&bar.test_home_icon(), &shell);
        let assert_collapse_centered = |ctx_label: &str| {
            let b = bar
                .collapse_button()
                .compute_bounds(&shell)
                .expect("collapse bounds");
            let center_x = b.x() + b.width() * 0.5;
            assert!(
                (center_x - 40.0).abs() <= 2.0,
                "{ctx_label}: collapse_btn center_x={center_x} should center over 80px"
            );
            assert!(
                b.x() + b.width() < 80.0,
                "{ctx_label}: collapse_btn right edge {} must not cross x=80",
                b.x() + b.width()
            );
        };
        let assert_home_inside_bar = |ctx_label: &str| {
            let bar_w = bar_outer_width() as f32;
            let hb = bar
                .test_home_btn()
                .compute_bounds(bar.widget())
                .expect("home bounds inside bar");
            assert!(
                hb.x() >= 0.0 && hb.x() + hb.width() <= bar_w + 0.5,
                "{ctx_label}: home_btn {hb:?} must stay within bar width {bar_w}"
            );
            assert!(
                hb.height() >= 40.0,
                "{ctx_label}: home_btn height {} must be >= 40",
                hb.height()
            );
            assert_eq!(hb.width(), bar_w - 16.0, "{ctx_label}: home button width");
            let icon = bar.test_home_icon();
            assert_eq!(icon.pixel_size(), 20);
            let icon_bounds = icon.compute_bounds(bar.widget()).expect("home icon bounds");
            assert_eq!(
                icon_bounds.x() + icon_bounds.width() * 0.5,
                40.0,
                "{ctx_label}: home icon must center over the 80px collapsed bar"
            );
        };
        assert_eq!(bar_outer_width(), EXPANDED_WIDTH);
        assert_collapse_centered("expanded");
        assert_home_inside_bar("expanded");
        assert_eq!(bar.test_home_label().opacity(), 1.0);
        assert!(bar.test_home_label_clip().width() > 60);
        assert!(
            bar.test_scroll().hadjustment().upper()
                <= bar.test_scroll().hadjustment().page_size() + 1.0,
            "expanded list must fit within {EXPANDED_WIDTH}px without horizontal overflow"
        );

        // Exercise both one-row and two-row lists in both directions, including
        // text visibility changes and the final interpolation step.
        for count in [1, 2] {
            bar.sync_tabs(&store.tabs()[..count], store.active_id());
            assert_eq!(bar.test_row_count(), count);
            for samples in [
                vec![1.0, 0.99, 0.75, 0.5, 0.26, 0.21, 0.2, 0.05, 0.01, 0.0],
                vec![0.0, 0.01, 0.05, 0.2, 0.21, 0.26, 0.5, 0.75, 0.99, 1.0],
            ] {
                for t in samples {
                    bar.test_apply_progress(t);
                    pump_for(30);
                    assert_rows_top_aligned(&bar, t);
                    assert_collapse_centered("row packing");
                    assert_home_inside_bar("row packing");
                }
            }
        }

        // Top alignment must retain the natural list height and vertical scrolling.
        let mut many_tabs = TabStore::new();
        for i in 0..20 {
            many_tabs.open_background(sample_spec(&format!("BVscroll{i}"), "滚动测试", false));
        }
        bar.sync_tabs(many_tabs.tabs(), many_tabs.active_id());
        for t in [0.0, 1.0] {
            bar.test_apply_progress(t);
            pump_for(30);
            let adj = bar.test_scroll().vadjustment();
            assert!(adj.upper() > adj.page_size());
            adj.set_value(adj.upper() - adj.page_size());
            pump_for(30);
            assert!(
                adj.value() > 0.0,
                "long lists must remain scrollable at t={t}"
            );
            adj.set_value(0.0);
        }
        bar.sync_tabs(store.tabs(), store.active_id());
        pump_for(30);
        assert_rows_top_aligned(&bar, 1.0);

        let expanded_geom = bar.test_row_geometry();
        assert_eq!(expanded_geom.len(), 2);
        for (i, (card, _)) in expanded_geom.iter().enumerate() {
            assert!(
                (card.height() - EXPANDED_ROW_H as f32).abs() <= 1.0,
                "expanded row {i} height {} expected {EXPANDED_ROW_H}",
                card.height()
            );
        }

        // Intermediate progress widths must NOT be clamped by GTK min-width,
        // horizontal scroll attempts must stay pinned at 0, header/home icons
        // must stay fixed at 0 px offset, and row height must decrease smoothly
        // and monotonically from EXPANDED_ROW_H (58 px) to COLLAPSED_ROW_H (40 px)
        // with no last-frame snap.
        let mut prev_heights: Vec<f32> = expanded_geom.iter().map(|(c, _)| c.height()).collect();
        for sample_t in [0.5, 0.38, 0.26, 0.25, 0.2, 0.05] {
            bar.test_apply_progress(sample_t);
            pump_for(30);
            assert_eq!(
                widget_origin_in(bar.collapse_button(), &shell),
                expanded_btn_pos,
                "collapse button shifted at t={sample_t}"
            );
            assert_eq!(
                widget_origin_in(&bar.test_home_icon(), &shell),
                expanded_home_icon_pos,
                "home icon shifted at t={sample_t}"
            );
            assert_home_inside_bar(&format!("t={sample_t}"));
            let want_h = lerp_i32(COLLAPSED_ROW_H, EXPANDED_ROW_H, sample_t) as f32;
            let sample_geom = bar.test_row_geometry();
            for (i, (card, _)) in sample_geom.iter().enumerate() {
                assert!(
                    (card.height() - want_h).abs() <= 1.0,
                    "row {i} height {} at t={sample_t} expected ~{want_h}",
                    card.height()
                );
                assert!(
                    card.height() <= prev_heights[i] + 0.5,
                    "row {i} height increased while collapsing at t={sample_t}: {} > {}",
                    card.height(),
                    prev_heights[i]
                );
                prev_heights[i] = card.height();
            }
        }

        for target_w in [110, 140, 180] {
            let mid_t = (f64::from(target_w) - f64::from(COLLAPSED_WIDTH))
                / f64::from(EXPANDED_WIDTH - COLLAPSED_WIDTH);
            bar.test_apply_progress(mid_t);
            pump_for(30);
            assert_eq!(bar.widget().width_request(), target_w);
            assert_eq!(
                bar_outer_width(),
                target_w,
                "intermediate transition width {target_w} must not be clamped"
            );
            assert_eq!(
                widget_origin_in(bar.collapse_button(), &shell),
                expanded_btn_pos,
                "collapse button must not shift at width {target_w}"
            );
            assert_eq!(
                widget_origin_in(&bar.test_home_icon(), &shell),
                expanded_home_icon_pos,
                "home icon must not shift at width {target_w}"
            );
            assert_home_inside_bar(&format!("{target_w}px"));
        }
        bar.test_scroll().hadjustment().set_value(20.0);
        assert_eq!(
            bar.test_scroll().hadjustment().value(),
            0.0,
            "PolicyType::External hadjustment must stay pinned at 0"
        );
        bar.test_apply_progress(1.0);
        pump_for(30);

        // Toggle collapse via header button: 272 -> 80 (animated).
        bar.test_click_collapse();
        assert!(bar.is_collapsed());
        assert_eq!(
            bar.test_collapse_btn().tooltip_text().as_deref(),
            Some("展开标签栏 · 2 个（Ctrl+B）")
        );
        wait_transition_idle(&bar, 1000);
        assert_eq!(bar.widget().width_request(), COLLAPSED_WIDTH);
        assert_eq!(bar_outer_width(), COLLAPSED_WIDTH);
        assert!(
            bar.widget().preferred_size().0.width() <= COLLAPSED_WIDTH,
            "collapsed minimum width must fit within {COLLAPSED_WIDTH}px"
        );
        assert!(bar.widget().has_css_class(theme::PLAYER_TABS_COLLAPSED));
        assert_eq!(
            widget_origin_in(bar.collapse_button(), &shell),
            expanded_btn_pos,
            "collapse button (x, y) must be identical in collapsed and expanded states"
        );
        assert_collapse_centered("collapsed");
        assert_home_inside_bar("collapsed");
        assert_eq!(
            widget_origin_in(&bar.test_home_icon(), &shell),
            expanded_home_icon_pos,
            "home icon must stay stationary when collapsed"
        );
        assert_eq!(bar.test_home_label().opacity(), 0.0);
        assert_eq!(bar.test_home_label_clip().width(), 0);
        bar.test_home_btn().emit_clicked();
        assert_eq!(focus_main_clicks.get(), 1);
        assert_rows_top_aligned(&bar, 0.0);
        let collapsed_geom = bar.test_row_geometry();
        for (i, (card, thumb_in_bar)) in collapsed_geom.iter().enumerate() {
            assert_eq!(
                (card.x(), card.width(), card.height()),
                (8.0, 64.0, COLLAPSED_ROW_H as f32),
                "collapsed row {i} card must be a centered 64x40 box: {card:?}"
            );
            assert_eq!(
                thumb_in_bar.x() + thumb_in_bar.width() * 0.5,
                40.0,
                "collapsed row {i} thumb must center at x=40 in 80px bar: {thumb_in_bar:?}"
            );
            let pad_left = thumb_in_bar.x() - card.x();
            let pad_right = (card.x() + card.width()) - (thumb_in_bar.x() + thumb_in_bar.width());
            let pad_top = thumb_in_bar.y() - card.y();
            let pad_bottom =
                (card.y() + card.height()) - (thumb_in_bar.y() + thumb_in_bar.height());
            assert_eq!(
                (
                    pad_left,
                    pad_right,
                    pad_top,
                    pad_bottom,
                    thumb_in_bar.width(),
                    thumb_in_bar.height(),
                ),
                (
                    4.0,
                    4.0,
                    4.0,
                    4.0,
                    COLLAPSED_THUMB_W as f32,
                    COLLAPSED_THUMB_H as f32,
                ),
                "collapsed row {i} thumb must have uniform 4px padding on all sides: card={card:?} thumb={thumb_in_bar:?}"
            );
        }
        assert!(
            bar.test_scroll().hadjustment().upper()
                <= bar.test_scroll().hadjustment().page_size() + 1.0,
            "collapsed list must fit within {COLLAPSED_WIDTH}px without horizontal overflow"
        );
        assert_eq!(*toggled.borrow(), [true]);
        assert_eq!(*transitions.borrow(), [true, false]);

        // Mid-flight reversal: start expanding, reverse halfway back to collapsed.
        transitions.borrow_mut().clear();
        bar.set_collapsed(false);
        pump_for(40);
        bar.set_collapsed(true);
        wait_transition_idle(&bar, 1000);
        assert!(bar.is_collapsed());
        assert_eq!(bar_outer_width(), COLLAPSED_WIDTH);
        assert_eq!(
            *transitions.borrow(),
            [true, false],
            "mid-flight reversal must emit a single paired transition start/end"
        );

        // Same-frame double toggle (before frame 1 ticks) cancels cleanly with paired callbacks.
        transitions.borrow_mut().clear();
        bar.set_collapsed(false);
        bar.set_collapsed(true);
        assert!(bar.is_collapsed());
        assert!(!bar.is_transitioning());
        assert!(!bar.test_has_active_anim());
        assert_eq!(*transitions.borrow(), [true, false]);

        // Reduced motion (`gtk-enable-animations = false`) completes synchronously
        // without RefCell conflicts and emits paired transition callbacks.
        if let Some(settings) = gtk4::Settings::default() {
            settings.set_gtk_enable_animations(false);
            transitions.borrow_mut().clear();
            bar.set_collapsed(false);
            assert!(!bar.is_collapsed());
            assert!(!bar.is_transitioning());
            assert!(!bar.test_has_active_anim());
            assert_eq!(bar.widget().width_request(), EXPANDED_WIDTH);
            assert_eq!(*transitions.borrow(), [true, false]);
            pump_for(30);
            assert_eq!(bar_outer_width(), EXPANDED_WIDTH);
            assert_eq!(
                widget_origin_in(bar.collapse_button(), &shell),
                expanded_btn_pos
            );
            assert_eq!(
                widget_origin_in(&bar.test_home_icon(), &shell),
                expanded_home_icon_pos
            );
            assert_home_inside_bar("reduced-motion expanded");

            transitions.borrow_mut().clear();
            bar.set_collapsed(true);
            assert!(bar.is_collapsed());
            assert!(!bar.is_transitioning());
            assert!(!bar.test_has_active_anim());
            assert_eq!(bar.widget().width_request(), COLLAPSED_WIDTH);
            assert_eq!(*transitions.borrow(), [true, false]);
            pump_for(30);
            assert_eq!(bar_outer_width(), COLLAPSED_WIDTH);
            assert_eq!(
                widget_origin_in(bar.collapse_button(), &shell),
                expanded_btn_pos
            );
            assert_eq!(
                widget_origin_in(&bar.test_home_icon(), &shell),
                expanded_home_icon_pos
            );
            assert_home_inside_bar("reduced-motion collapsed");
            settings.set_gtk_enable_animations(true);
        }

        // Fullscreen entered mid-animation cancels animation, snaps cleanly, and notifies end.
        transitions.borrow_mut().clear();
        bar.set_collapsed(false);
        pump_for(20);
        bar.set_fullscreen_hidden(true);
        assert!(!bar.widget().is_visible());
        assert!(!bar.is_collapsed());
        assert!(!bar.is_transitioning());
        assert!(!bar.test_has_active_anim());
        assert_eq!(bar.widget().width_request(), EXPANDED_WIDTH);
        assert_eq!(*transitions.borrow(), [true, false]);

        bar.set_fullscreen_hidden(false);
        assert!(bar.widget().is_visible());
        assert!(!bar.is_collapsed());
        pump_for(30);
        assert_eq!(bar_outer_width(), EXPANDED_WIDTH);
        assert_eq!(
            widget_origin_in(bar.collapse_button(), &shell),
            expanded_btn_pos
        );
        assert_eq!(
            widget_origin_in(&bar.test_home_icon(), &shell),
            expanded_home_icon_pos
        );
        assert_home_inside_bar("post-fullscreen");

        // Teardown mid-animation cleanly notifies transition end and drops with zero Rc cycles.
        transitions.borrow_mut().clear();
        bar.set_collapsed(true);
        pump_for(20);
        bar.teardown();
        assert!(!bar.is_transitioning());
        assert!(!bar.test_has_active_anim());
        assert_eq!(*transitions.borrow(), [true, false]);

        win.close();
        drop(bar);
        pump_for(40);
        assert!(
            weak_bar.upgrade().is_none(),
            "VerticalTabBar must drop cleanly without Rc cycles"
        );
    }
}
