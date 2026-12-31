//! Playback OSD: control bar, 1 Hz refresh while visible, auto-hide, keys.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk4::gdk;
use gtk4::glib;
use gtk4::prelude::*;
use player::{Player, SeekMode};

use crate::chapters_menu::ChaptersMenu;
use crate::cover_cache::CoverCache;
use crate::danmaku_filter::BlockEditor;
use crate::danmaku_layer::DanmakuLayer;
use crate::danmaku_panel::DanmakuPanel;
use crate::danmaku_send::{DanmakuSender, RightsSource};
use crate::osd::{self, AutoHide, OsdWidthTier, Poll};
use crate::osd_more::{MoreEntry, MoreMenu, icon_button};
use crate::playback_mode::{
    self, HoldSpeed, PlaybackMode, PlaybackSettings, Speed, VideoAspectMode,
};
use crate::quality_menu::{MenuOption, QualityMenu};
use crate::seek_chapters::ChapterTicks;
use crate::seek_heatmap::HeatmapController;
use crate::vod::VodSession;
use crate::volume_menu::VolumeMenu;

/// What the control bar controls. Live has no timeline: no seek bar, no
/// time label, seek keys do nothing.
pub enum ControlsMode {
    /// VOD (with its session) or a CLI local file / URL (`None`).
    Vod(Option<Rc<RefCell<VodSession>>>),
    Live,
}

pub(crate) struct TopBarChrome {
    pub top: gtk4::Box,
    pub back_btn: Option<gtk4::Button>,
    pub owner_name: Option<gtk4::Label>,
    pub status_sep: gtk4::Separator,
    pub status_box: gtk4::Box,
    pub quality_label: gtk4::Label,
    pub watching_label: gtk4::Label,
}

type ExpansionHandler = Rc<dyn Fn(bool)>;

const HOLD_SPEED_DELAY: Duration = Duration::from_millis(280);

enum ForwardPress {
    Pending(glib::SourceId),
    Boosted { original: f64 },
    // Ignore auto-repeat after a pause, tab switch or explicit rate change.
    Cancelled,
}

struct WindowHandlers {
    window: glib::WeakRef<gtk4::Window>,
    ids: Vec<glib::SignalHandlerId>,
}

impl Drop for WindowHandlers {
    fn drop(&mut self) {
        if let Some(window) = self.window.upgrade() {
            for id in self.ids.drain(..) {
                window.disconnect(id);
            }
        }
    }
}

pub struct Controls {
    player: Arc<Player>,
    video: glib::WeakRef<gtk4::Widget>,
    overlay: glib::WeakRef<gtk4::Overlay>,
    chrome: TopBarChrome,
    top: gtk4::Box,
    bar: gtk4::Box,
    main_row: gtk4::Box,
    seek_row: gtk4::Box,
    seek_slot: gtk4::Box,
    seek_group: gtk4::Box,
    g_play: gtk4::Box,
    g_dm: gtk4::Box,
    g_set: gtk4::Box,
    sep_dm: gtk4::Separator,
    sep_set: gtk4::Separator,
    pos_label: gtk4::Label,
    dur_label: gtk4::Label,
    scale: gtk4::Scale,
    chapter_ticks: ChapterTicks,
    pub(crate) heatmap: Rc<HeatmapController>,
    prev_btn: gtk4::Button,
    play_btn: gtk4::Button,
    next_btn: gtk4::Button,
    refresh_btn: gtk4::Button,
    chapters_menu: RefCell<Option<Rc<ChaptersMenu>>>,
    volume_menu: RefCell<Option<Rc<VolumeMenu>>>,
    fullscreen_btn: gtk4::Button,
    window_fill_btn: gtk4::Button,
    shortcut_listener: RefCell<Option<crate::shortcuts::Listener>>,
    more_menu: RefCell<Option<Rc<MoreMenu>>>,
    width_tier: Cell<OsdWidthTier>,
    pending_tier: Cell<OsdWidthTier>,
    resize_idle: RefCell<Option<glib::SourceId>>,
    position_handler: RefCell<Option<glib::SignalHandlerId>>,
    realize_handler: RefCell<Option<glib::SignalHandlerId>>,
    unmap_handler: RefCell<Option<glib::SignalHandlerId>>,
    window_handlers: RefCell<Option<WindowHandlers>>,
    fullscreen: Cell<bool>,
    window_fill: Cell<bool>,
    on_expanded: RefCell<Option<ExpansionHandler>>,
    has_external_header: bool,
    fit_available: Cell<bool>,
    alive: Cell<bool>,
    on_live_refresh: RefCell<Option<Rc<dyn Fn()>>>,
    quality: Rc<RefCell<String>>,
    session: Option<Rc<RefCell<VodSession>>>,
    live: bool,
    auto_hide: RefCell<AutoHide>,
    last_pointer: Cell<Option<(f64, f64)>>,
    picture_pressed: Cell<bool>,
    click_timer: RefCell<Option<glib::SourceId>>,
    last_click_toggle: Cell<Option<Instant>>,
    hovering_bar: Cell<bool>,
    hovering_top: Cell<bool>,
    dragging: Cell<bool>,
    drag_started_unpaused: Cell<bool>,
    drag_paused: Cell<bool>,
    drag_seek: RefCell<osd::DragSeekPreview>,
    pending_seek: Cell<Option<osd::PendingSeek>>,
    paused: Cell<bool>,
    on_user_pause: RefCell<Option<UserPauseHook>>,
    shown_pos: Cell<Option<i64>>,
    shown_duration: Cell<Option<i64>>,
    shown_volume: Cell<Option<(i64, bool)>>,
    refresh_id: RefCell<Option<glib::SourceId>>,
    hide_id: RefCell<Option<glib::SourceId>>,
    danmaku: RefCell<Option<Rc<DanmakuLayer>>>,
    panel: RefCell<Option<Rc<DanmakuPanel>>>,
    /// VOD block rules (danmaku panel 「屏蔽」 page and right-click menu).
    block_editor: RefCell<Option<Rc<BlockEditor>>>,
    /// Unified danmaku compose button & popover (entry + style on VOD, entry
    /// alone on live).
    sender: RefCell<Option<Rc<DanmakuSender>>>,
    /// Secondary click on the picture (the danmaku menu).
    on_context: RefCell<Option<ContextHandler>>,
    quality_menu: RefCell<Option<Rc<QualityMenu>>>,
    /// Playback-mode picker (detail page) and its listener on mode changes.
    mode_menu: RefCell<Option<(Rc<QualityMenu>, playback_mode::Listener)>>,
    /// Speed picker (detail page); also enables `[` / `]`.
    speed_menu: RefCell<Option<SpeedMenu>>,
    /// Subtitle picker (detail page).
    subtitle_menu: RefCell<Option<Rc<QualityMenu>>>,
    /// Video aspect / scaling picker (lives exclusively in the More menu).
    aspect_menu: RefCell<Option<Rc<QualityMenu>>>,
    /// `c`: toggles subtitles; `false` lets the key through.
    on_subtitle_key: RefCell<Option<Rc<dyn Fn() -> bool>>>,
    hold_hint: gtk4::Label,
    hold_speed: Cell<HoldSpeed>,
    hold_listener: RefCell<Option<playback_mode::Listener>>,
    forward_press: RefCell<Option<(gdk::Key, ForwardPress)>>,
    /// Regular preset only. Continuous MPRIS rates and temporary holds are not presets.
    speed: Cell<Option<Speed>>,
    osd_hold: Cell<u32>,
    /// Seek-bar drag state changes (`true` press, `false` release).
    on_drag: RefCell<Option<DragHook>>,
    on_back: RefCell<Option<Rc<dyn Fn()>>>,
    on_fit: RefCell<Option<FitToggle>>,
    on_interact_key: RefCell<Option<InteractKeyHandler>>,
    on_episode_step: RefCell<Option<EpisodeStepHook>>,
    fit_btn: RefCell<Option<gtk4::ToggleButton>>,
    fit_reverting: Rc<Cell<bool>>,
}

type FitToggle = Rc<dyn Fn(bool) -> bool>;

/// The speed picker, its settings listener (kept alive here) and the toast
/// for `[` / `]`.
struct SpeedMenu {
    menu: Rc<QualityMenu>,
    _listener: playback_mode::Listener,
    toast: Rc<dyn Fn(&str)>,
}
/// Seek-bar drag state change delivered to the VOD page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DragEvent {
    /// `true` on press, `false` on release.
    pub dragging: bool,
    /// On release (`!dragging`), `true` when the release just issued a final
    /// seek away from EOF so mpv's `eof-reached` may still read `true` until
    /// that seek completes.
    pub seeked_away: bool,
    /// The gesture was cancelled; drop held EOF instead of committing it.
    pub cancelled: bool,
}

/// Seek-bar drag state hook.
pub type DragHook = Rc<dyn Fn(DragEvent)>;

/// User pause toggle hook (`true` paused, `false` playing).
pub type UserPauseHook = Rc<dyn Fn(bool)>;

/// Previous/next episode step hook (`true` next, `false` previous).
pub type EpisodeStepHook = Rc<dyn Fn(bool)>;

/// UI state pushed to the OSD previous / next episode buttons.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpisodeNavView {
    pub prev_enabled: bool,
    pub prev_tooltip: String,
    pub next_enabled: bool,
    pub next_tooltip: String,
}

/// Detail-page interaction shortcuts (VOD only): `q` like, `w` coin,
/// `e` favourite.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InteractKey {
    Like,
    Coin,
    Fav,
}

/// Handles an [`InteractKey`]; `false` lets the key propagate.
pub type InteractKeyHandler = Rc<dyn Fn(InteractKey) -> bool>;

/// Secondary-button press on the picture at `(x, y)` in the overlay's
/// coordinates; `true` claims the click (a menu opened).
pub type ContextHandler = Rc<dyn Fn(&gtk4::Overlay, f64, f64) -> bool>;

impl Drop for Controls {
    fn drop(&mut self) {
        self.cancel_hold_speed();
        // Lifecycle anchor: a Controls kept alive after page teardown holds
        // the player alive.
        tracing::debug!("osd controls dropped");
    }
}

impl Controls {
    pub(crate) fn attach(
        overlay: &gtk4::Overlay,
        video: &gtk4::Widget,
        chrome: TopBarChrome,
        player: Arc<Player>,
        quality: Rc<RefCell<String>>,
        mode: ControlsMode,
        has_external_header: bool,
    ) -> Rc<Self> {
        let (session, live) = match mode {
            ControlsMode::Vod(session) => (session, false),
            ControlsMode::Live => (None, true),
        };
        let pos_label = gtk4::Label::builder()
            .label("0:00")
            .xalign(1.0)
            .width_chars(4)
            .max_width_chars(4)
            .css_classes(["bilinux-osd-time"])
            .build();
        let dur_label = gtk4::Label::builder()
            .label("0:00")
            .xalign(0.0)
            .width_chars(4)
            .max_width_chars(4)
            .css_classes(["bilinux-osd-time", "bilinux-osd-dim"])
            .build();
        let scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, 0.0, 1.0, 1.0);
        scale.set_draw_value(false);
        scale.set_hexpand(true);
        // GtkRange keeps keyboard focus after a click and then consumes
        // arrows / page keys. The window handler owns seek and volume.
        scale.set_can_focus(false);
        scale.set_focusable(false);
        scale.add_css_class("bilinux-osd-seek");
        let chapter_ticks = ChapterTicks::new();
        let scale_overlay = gtk4::Overlay::new();
        scale_overlay.set_hexpand(true);
        let heatmap = HeatmapController::new(&scale, &chapter_ticks);
        scale_overlay.set_child(Some(&heatmap.widget));
        scale_overlay.add_overlay(&scale);
        scale_overlay.set_measure_overlay(&scale, true);
        scale_overlay.add_overlay(&chapter_ticks);
        let seek_group = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        seek_group.set_hexpand(true);
        seek_group.set_height_request(24);
        seek_group.append(&pos_label);
        seek_group.append(&scale_overlay);
        seek_group.append(&dur_label);
        let seek_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        seek_row.set_visible(false);
        let seek_slot = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        seek_slot.set_hexpand(true);
        if !live {
            seek_slot.append(&seek_group);
        }
        let prev_btn = icon_button(crate::icons::SKIP_PREVIOUS, "没有上一集");
        prev_btn.set_visible(false);
        prev_btn.set_sensitive(false);
        let play_btn = icon_button(
            crate::icons::PAUSE,
            if live { "暂停" } else { "暂停（空格）" },
        );
        let next_btn = icon_button(crate::icons::SKIP_NEXT, "没有下一集");
        next_btn.set_visible(false);
        next_btn.set_sensitive(false);
        let refresh_btn = icon_button(crate::icons::REFRESH, "刷新");
        refresh_btn.set_visible(live);
        let g_play = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        g_play.append(&prev_btn);
        g_play.append(&play_btn);
        g_play.append(&next_btn);
        g_play.append(&refresh_btn);
        let g_dm = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        let g_set = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        let sep_dm = osd_separator();
        sep_dm.set_visible(false);
        let sep_set = osd_separator();
        sep_set.set_visible(false);
        let window_fill_btn = icon_button(crate::icons::WINDOW_FILL, "铺满窗口");
        window_fill_btn.set_visible(has_external_header);
        g_set.append(&window_fill_btn);
        let fullscreen_btn = icon_button(crate::icons::FULLSCREEN, "全屏");
        g_set.append(&fullscreen_btn);
        let main_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        main_row.append(&g_play);
        main_row.append(&seek_slot);
        main_row.append(&sep_dm);
        main_row.append(&g_dm);
        main_row.append(&sep_set);
        main_row.append(&g_set);
        let bar = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(2)
            .halign(gtk4::Align::Fill)
            .valign(gtk4::Align::End)
            .css_classes(["osd", "bilinux-osd", "bilinux-osd-bottom"])
            .visible(false)
            .build();
        bar.append(&seek_row);
        bar.append(&main_row);
        overlay.add_overlay(&bar);
        let hold_hint = gtk4::Label::builder()
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Start)
            .margin_top(16)
            .can_target(false)
            .css_classes(["bilinux-osd", "bilinux-osd-hold-speed"])
            .visible(false)
            .build();
        overlay.add_overlay(&hold_hint);

        chrome.top.set_visible(false);
        video.set_cursor_from_name(Some("none"));

        let this = Rc::new(Self {
            player,
            video: video.downgrade(),
            overlay: overlay.downgrade(),
            top: chrome.top.clone(),
            chrome,
            bar,
            main_row: main_row.clone(),
            seek_row,
            seek_slot,
            seek_group,
            g_play,
            g_dm,
            g_set,
            sep_dm,
            sep_set,
            pos_label,
            dur_label,
            scale,
            chapter_ticks,
            heatmap,
            prev_btn,
            play_btn,
            next_btn,
            refresh_btn,
            chapters_menu: RefCell::new(None),
            volume_menu: RefCell::new(None),
            fullscreen_btn,
            window_fill_btn,
            shortcut_listener: RefCell::new(None),
            more_menu: RefCell::new(None),
            width_tier: Cell::new(OsdWidthTier::Wide),
            pending_tier: Cell::new(OsdWidthTier::Wide),
            resize_idle: RefCell::new(None),
            position_handler: RefCell::new(None),
            realize_handler: RefCell::new(None),
            unmap_handler: RefCell::new(None),
            window_handlers: RefCell::new(None),
            fullscreen: Cell::new(false),
            window_fill: Cell::new(false),
            on_expanded: RefCell::new(None),
            has_external_header,
            fit_available: Cell::new(false),
            alive: Cell::new(true),
            on_live_refresh: RefCell::new(None),
            quality,
            session,
            live,
            auto_hide: RefCell::new(AutoHide::new()),
            last_pointer: Cell::new(None),
            picture_pressed: Cell::new(false),
            click_timer: RefCell::new(None),
            last_click_toggle: Cell::new(None),
            hovering_bar: Cell::new(false),
            hovering_top: Cell::new(false),
            dragging: Cell::new(false),
            drag_started_unpaused: Cell::new(false),
            drag_paused: Cell::new(false),
            drag_seek: RefCell::new(osd::DragSeekPreview::default()),
            pending_seek: Cell::new(None),
            paused: Cell::new(false),
            on_user_pause: RefCell::new(None),
            shown_pos: Cell::new(None),
            shown_duration: Cell::new(None),
            shown_volume: Cell::new(None),
            refresh_id: RefCell::new(None),
            hide_id: RefCell::new(None),
            danmaku: RefCell::new(None),
            panel: RefCell::new(None),
            block_editor: RefCell::new(None),
            sender: RefCell::new(None),
            on_context: RefCell::new(None),
            quality_menu: RefCell::new(None),
            mode_menu: RefCell::new(None),
            speed_menu: RefCell::new(None),
            subtitle_menu: RefCell::new(None),
            aspect_menu: RefCell::new(None),
            on_subtitle_key: RefCell::new(None),
            speed: Cell::new(None),
            hold_hint,
            hold_speed: Cell::new(HoldSpeed::Off),
            hold_listener: RefCell::new(None),
            forward_press: RefCell::new(None),
            osd_hold: Cell::new(0),
            on_drag: RefCell::new(None),
            on_back: RefCell::new(None),
            on_fit: RefCell::new(None),
            on_interact_key: RefCell::new(None),
            on_episode_step: RefCell::new(None),
            fit_btn: RefCell::new(None),
            fit_reverting: Rc::new(Cell::new(false)),
        });
        let more = MoreMenu::new(&this);
        this.g_set
            .insert_child_after(&more.button, None::<&gtk4::Widget>);
        *this.more_menu.borrow_mut() = Some(more);
        {
            let weak_set = Rc::downgrade(&this);
            let weak_step = Rc::downgrade(&this);
            let weak_mute = Rc::downgrade(&this);
            let weak_hold = Rc::downgrade(&this);
            let vol = VolumeMenu::new(
                Rc::new(move |value| {
                    if let Some(this) = weak_set.upgrade()
                        && this.alive.get()
                    {
                        this.set_volume_level(value);
                    }
                }),
                Rc::new(move |delta| {
                    if let Some(this) = weak_step.upgrade()
                        && this.alive.get()
                    {
                        this.adjust_volume(delta);
                    }
                }),
                Rc::new(move || {
                    if let Some(this) = weak_mute.upgrade()
                        && this.alive.get()
                    {
                        this.toggle_mute();
                    }
                }),
                move |hold| {
                    if let Some(this) = weak_hold.upgrade() {
                        this.hold_osd(hold);
                    }
                },
            );
            main_row.insert_child_after(&vol.button, Some(&this.seek_slot));
            *this.volume_menu.borrow_mut() = Some(vol);
        }
        if !this.live {
            this.hold_speed.set(playback_mode::settings().hold_speed);
            let weak = Rc::downgrade(&this);
            let listener: playback_mode::Listener = Rc::new(move |s| {
                if let Some(this) = weak.upgrade()
                    && this.hold_speed.replace(s.hold_speed) != s.hold_speed
                {
                    this.cancel_hold_speed();
                }
            });
            playback_mode::subscribe(&listener);
            this.hold_listener.replace(Some(listener));

            let weak_seek = Rc::downgrade(&this);
            let weak_hold = Rc::downgrade(&this);
            let chapters = ChaptersMenu::new(
                Rc::new(move |from_s| {
                    if let Some(this) = weak_seek.upgrade()
                        && this.alive.get()
                    {
                        this.seek_absolute(from_s);
                    }
                }),
                move |hold| {
                    if let Some(this) = weak_hold.upgrade() {
                        this.hold_osd(hold);
                    }
                },
            );
            main_row.insert_child_after(&chapters.button, Some(&this.seek_slot));
            *this.chapters_menu.borrow_mut() = Some(chapters);
        }
        this.bind(overlay);
        this
    }

    /// The top bar only appears with the bottom bar. The hold hint can
    /// independently cover the video without starting either bar timer.
    pub(crate) fn on_osd_visible(self: &Rc<Self>, notify: impl Fn(bool) + 'static) {
        let weak = Rc::downgrade(self);
        let sync = Rc::new(move || {
            if let Some(this) = weak.upgrade() {
                notify(this.bar.get_visible() || this.hold_hint.get_visible());
            }
        });
        sync();
        let bar_sync = sync.clone();
        self.bar.connect_visible_notify(move |_| bar_sync());
        self.hold_hint.connect_visible_notify(move |_| sync());
    }

    pub fn teardown(&self) {
        if !self.alive.replace(false) {
            return;
        }
        self.clear_forward_press();
        self.hold_listener.take();
        self.cancel_picture_click();
        self.stop_refresh_timer();
        self.stop_hide_timer();
        self.cancel_drag_seek();
        if let Some(id) = self.resize_idle.borrow_mut().take() {
            id.remove();
        }
        if let Some(overlay) = self.overlay.upgrade() {
            if let Some(id) = self.position_handler.borrow_mut().take() {
                overlay.disconnect(id);
            }
            if let Some(id) = self.realize_handler.borrow_mut().take() {
                overlay.disconnect(id);
            }
            if let Some(id) = self.unmap_handler.borrow_mut().take() {
                overlay.disconnect(id);
            }
        }
        self.window_handlers.take();
        let more = self.more_menu.borrow_mut().take();
        if let Some(more) = more {
            more.teardown();
        }
        if let Some(chapters) = self.chapters_menu.borrow_mut().take() {
            chapters.teardown();
        }
        if let Some(vol) = self.volume_menu.borrow_mut().take() {
            vol.teardown();
        }
        self.chapter_ticks.set_chapters(&[]);
        self.heatmap.teardown();
        *self.on_live_refresh.borrow_mut() = None;
        if let Some(menu) = self.quality_menu.borrow().as_ref() {
            menu.popdown();
        }
        if let Some((menu, _)) = self.mode_menu.borrow().as_ref() {
            menu.popdown();
        }
        if let Some(menu) = self.speed_menu.borrow().as_ref() {
            menu.menu.popdown();
        }
        if let Some(menu) = self.subtitle_menu.borrow().as_ref() {
            menu.popdown();
        }
        if let Some(menu) = self.aspect_menu.borrow().as_ref() {
            menu.popdown();
        }
        // on_back may hold references back into the page's owner; drop it
        // so a torn-down page does not keep that owner alive.
        self.shortcut_listener.take();
        self.on_expanded.take();
        *self.on_back.borrow_mut() = None;
        *self.on_drag.borrow_mut() = None;
        *self.on_user_pause.borrow_mut() = None;
        *self.on_fit.borrow_mut() = None;
        *self.on_interact_key.borrow_mut() = None;
        *self.on_episode_step.borrow_mut() = None;
        *self.fit_btn.borrow_mut() = None;
        *self.quality_menu.borrow_mut() = None;
        *self.mode_menu.borrow_mut() = None;
        *self.speed_menu.borrow_mut() = None;
        *self.subtitle_menu.borrow_mut() = None;
        *self.aspect_menu.borrow_mut() = None;
        *self.on_subtitle_key.borrow_mut() = None;
        *self.on_context.borrow_mut() = None;
        if let Some(editor) = self.block_editor.borrow().as_ref() {
            editor.teardown();
        }
        if let Some(sender) = self.sender.borrow().as_ref() {
            sender.teardown();
        }
        if let Some(panel) = self.panel.borrow().as_ref() {
            panel.popdown();
        }
    }

    pub fn set_on_back(&self, on_back: Option<Rc<dyn Fn()>>) {
        *self.on_back.borrow_mut() = on_back;
    }

    pub(crate) fn go_back(&self) {
        let callback = self.on_back.borrow().clone();
        if self.alive.get()
            && let Some(callback) = callback
        {
            self.exit_expanded();
            callback();
        }
    }

    pub fn set_on_live_refresh(&self, callback: Option<Rc<dyn Fn()>>) {
        *self.on_live_refresh.borrow_mut() = callback;
    }

    /// Separate from VOD unpause: refresh resumes the live stream before retry.
    pub fn resume_if_paused_for_refresh(&self) {
        if !self.live || !self.paused.get() {
            return;
        }
        match self.player.set_pause(false) {
            Ok(()) => {
                self.paused.set(false);
                if self.auto_hide.borrow().is_visible() {
                    self.apply_state_label();
                }
                if let Some(dm) = self.danmaku.borrow().as_ref() {
                    dm.set_playing(true);
                }
            }
            Err(e) => tracing::warn!(error = %e, "cannot resume live refresh"),
        }
    }

    /// `f(event)` after each seek-bar drag state change (VOD end
    /// handling waits for the release).
    pub fn set_on_drag(&self, f: Option<DragHook>) {
        *self.on_drag.borrow_mut() = f;
    }

    /// `f(paused)` after each user pause toggle (`true` paused, `false` playing).
    pub fn set_on_user_pause(&self, f: Option<UserPauseHook>) {
        *self.on_user_pause.borrow_mut() = f;
    }

    fn notify_user_pause(&self, paused: bool) {
        // Bind before calling (widgets spec RefCell rule).
        let hook = self.on_user_pause.borrow().clone();
        if let Some(f) = hook {
            f(paused);
        }
    }

    pub fn set_on_interact_key(&self, f: Option<InteractKeyHandler>) {
        *self.on_interact_key.borrow_mut() = f;
    }

    pub fn set_on_episode_step(&self, f: Option<EpisodeStepHook>) {
        *self.on_episode_step.borrow_mut() = f;
        self.sync_episode_buttons();
    }

    fn sync_episode_buttons(&self) {
        let tier = self.width_tier.get();
        let show = !self.live
            && self.on_episode_step.borrow().is_some()
            && tier != OsdWidthTier::Portrait
            && !(self.fullscreen.get() && tier.narrow());
        visible(&self.prev_btn, show);
        visible(&self.next_btn, show);
    }

    pub fn set_episode_nav(&self, nav: &EpisodeNavView) {
        if !self.alive.get() || self.live {
            return;
        }
        self.prev_btn.set_sensitive(nav.prev_enabled);
        tooltip(&self.prev_btn, &nav.prev_tooltip);
        self.next_btn.set_sensitive(nav.next_enabled);
        tooltip(&self.next_btn, &nav.next_tooltip);
    }

    pub fn set_chapters_cache(&self, cache: Rc<CoverCache>) {
        if let Some(menu) = self.chapters_menu.borrow().as_ref() {
            menu.set_cache(cache);
        }
    }

    pub fn set_chapters(&self, chapters: Vec<bili_api::VideoChapter>) {
        if !self.alive.get() || self.live {
            return;
        }
        self.chapter_ticks.set_chapters(&chapters);
        let menu = self.chapters_menu.borrow().clone();
        if let Some(menu) = menu {
            menu.set_chapters(chapters);
        }
        if self.auto_hide.borrow().is_visible() {
            let pos = self
                .pending_seek
                .get()
                .and_then(|p| p.active_target(Instant::now()))
                .unwrap_or_else(|| self.player.get::<f64>("time-pos").unwrap_or(0.0));
            let dur = self.player.get::<f64>("duration").ok();
            self.sync_chapter_progress(pos, dur);
        }
        self.sync_width_layout();
    }

    fn sync_chapter_progress(&self, pos: f64, duration: Option<f64>) {
        if self.live {
            return;
        }
        self.chapter_ticks.set_duration(duration);
        self.chapter_ticks.set_pos(pos);
        if let Some(menu) = self.chapters_menu.borrow().as_ref() {
            menu.set_active_pos(pos);
        }
    }

    pub(crate) fn trigger_episode_step(self: &Rc<Self>, next: bool) {
        let hook = self.on_episode_step.borrow().clone();
        if let Some(f) = hook {
            f(next);
            self.notify_activity();
        }
    }

    fn episode_step_action(self: &Rc<Self>, next: bool) -> glib::Propagation {
        if self.live || self.editable_focused() || self.on_episode_step.borrow().is_none() {
            return glib::Propagation::Proceed;
        }
        self.trigger_episode_step(next);
        glib::Propagation::Stop
    }

    /// Secondary click on the picture (not on the OSD bars).
    pub fn set_on_context(&self, f: Option<ContextHandler>) {
        *self.on_context.borrow_mut() = f;
    }

    /// The VOD block-rule editor (after [`Self::set_danmaku`]; `None` for
    /// live).
    pub fn block_editor(&self) -> Option<Rc<BlockEditor>> {
        self.block_editor.borrow().clone()
    }

    /// Interaction action (`Like` / `Coin` / `Fav`) in VOD mode, unless a
    /// text field has focus. Modifier matching is handled by `shortcuts`.
    fn interact_action(&self, key: InteractKey) -> glib::Propagation {
        if self.live || self.editable_focused() {
            return glib::Propagation::Proceed;
        }
        // Bind before calling (widgets spec RefCell rule).
        let handler = self.on_interact_key.borrow().clone();
        match handler {
            Some(f) if f(key) => glib::Propagation::Stop,
            _ => glib::Propagation::Proceed,
        }
    }

    /// Focus is in a text input: a `gtk::Editable` (entries) or a
    /// `gtk::TextView` (the comment composer), which is not an `Editable`.
    pub(crate) fn editable_focused(&self) -> bool {
        self.focus_inside(gtk4::Editable::static_type())
            || self.focus_inside(gtk4::TextView::static_type())
    }

    fn popover_focused(&self) -> bool {
        self.focus_inside(gtk4::Popover::static_type())
    }

    /// Capture-phase playback shortcut: the bound play/pause chord (default
    /// plain `Space`) pauses/resumes unless a text input or popover holds focus.
    pub fn on_capture_key(
        self: &Rc<Self>,
        key: gdk::Key,
        mods: gdk::ModifierType,
    ) -> glib::Propagation {
        if self.forward_key_matches(key, mods)
            && !self.editable_focused()
            && !self.popover_focused()
        {
            return glib::Propagation::Stop;
        }
        let bound =
            crate::shortcuts::with(|s| s.binding(crate::shortcuts::ShortcutAction::PlayPause));
        if is_capture_pause_key(
            bound,
            key,
            mods,
            self.editable_focused(),
            self.popover_focused(),
        ) {
            self.toggle_pause();
            self.notify_activity();
            glib::Propagation::Stop
        } else {
            glib::Propagation::Proceed
        }
    }

    /// The window's focus widget is (inside) a widget of type `ty`.
    fn focus_inside(&self, ty: glib::Type) -> bool {
        self.window()
            .and_then(|w| gtk4::prelude::GtkWindowExt::focus(&w))
            .is_some_and(|focus| focus.ancestor(ty).is_some())
    }

    pub fn set_on_fit(self: &Rc<Self>, on_fit: FitToggle) {
        *self.on_fit.borrow_mut() = Some(on_fit);
        if self.fit_btn.borrow().is_some() {
            return;
        }
        let btn = gtk4::ToggleButton::builder()
            .icon_name(crate::icons::FIT_SCREEN)
            .width_request(32)
            .height_request(32)
            .focusable(false)
            .focus_on_click(false)
            .build();
        btn.set_can_focus(false);
        btn.set_tooltip_text(Some(
            "开启后按画面比例缩放视频，其它板块跟随；再点一次解除（自动记住）",
        ));
        let this = Rc::downgrade(self);
        let reverting = Rc::clone(&self.fit_reverting);
        btn.connect_toggled(move |btn| {
            if reverting.get() {
                return;
            }
            let Some(this) = this.upgrade() else {
                return;
            };
            let on_fit = this.on_fit.borrow().clone();
            let Some(on_fit) = on_fit else {
                return;
            };
            let on = btn.is_active();
            if !on_fit(on) && on {
                reverting.set(true);
                btn.set_active(false);
                reverting.set(false);
            }
        });
        *self.fit_btn.borrow_mut() = Some(btn);
        self.fit_available.set(true);
        self.sync_width_layout();
    }

    /// Set the fit toggle without running the callback (construct / restream
    /// / teardown already applied the matching lock).
    pub fn set_fit_toggle(&self, on: bool) {
        let Some(btn) = self.fit_btn.borrow().clone() else {
            return;
        };
        if btn.is_active() == on {
            return;
        }
        self.fit_reverting.set(true);
        btn.set_active(on);
        self.fit_reverting.set(false);
    }

    /// Turn the fit toggle off without running the callback (restream /
    /// teardown already cleared the lock).
    pub fn clear_fit_toggle(&self) {
        self.set_fit_toggle(false);
    }

    /// Show or hide the fit toggle (expansion hides it). Keeps its state
    /// and runs no callback.
    pub fn set_fit_visible(&self, visible: bool) {
        self.fit_available.set(visible);
        self.sync_width_layout();
    }

    /// Hide the OSD now through the auto-hide path (detail split drag), so
    /// presentation returns to the own subsurface. A pinned OSD stays.
    pub fn hide_now(self: &Rc<Self>) {
        let hid = self.auto_hide.borrow_mut().hide_now();
        if hid {
            self.apply_visibility();
        }
    }

    pub fn set_quality(&self, line: String) {
        *self.quality.borrow_mut() = line;
        if self.auto_hide.borrow().is_visible() {
            self.apply_state_label();
        }
    }

    pub(crate) fn set_video_widget(&self, video: &gtk4::Widget) {
        self.video.set(Some(video));
        self.sync_video_cursor(self.auto_hide.borrow().is_visible());
    }

    fn sync_video_cursor(&self, visible: bool) {
        if let Some(video) = self.video.upgrade() {
            video.set_cursor_from_name((!visible).then_some("none"));
        }
    }

    pub fn set_danmaku(self: &Rc<Self>, layer: Rc<DanmakuLayer>) {
        *self.danmaku.borrow_mut() = Some(Rc::clone(&layer));
        // The page overlay survives video renderer replacement.
        let editor = self
            .overlay
            .upgrade()
            .filter(|_| !layer.is_live())
            .map(|overlay| BlockEditor::new(&layer, overlay.upcast_ref()));
        *self.block_editor.borrow_mut() = editor.clone();
        // The panel's popover signal handlers capture this closure, and the
        // popover is reachable from our own bar: capture weakly or the page
        // subtree would keep Controls (and the player) alive after pop.
        let this = Rc::downgrade(self);
        let panel = DanmakuPanel::new(layer, editor, move |hold| {
            if let Some(this) = this.upgrade() {
                this.hold_osd(hold);
            }
        });
        panel.set_icon_size(if self.fullscreen.get() { 20 } else { 16 });
        self.g_dm
            .insert_child_after(&panel.button, None::<&gtk4::Widget>);
        *self.panel.borrow_mut() = Some(panel);
        self.sync_width_layout();
    }

    /// Add the unified danmaku compose button & popover to the bar, after the
    /// danmaku settings button (network VOD or live danmaku layer, after
    /// [`Self::set_danmaku`]). `toast` reports send results. Then
    /// [`Self::set_danmaku_target`] / [`Self::set_live_danmaku_target`].
    pub fn add_danmaku_sender(self: &Rc<Self>, client: bili_api::Client, toast: Rc<dyn Fn(&str)>) {
        if self.sender.borrow().is_some() {
            return;
        }
        let Some(layer) = self.danmaku.borrow().clone() else {
            return;
        };
        // Weak: the button and popover live in our own bar.
        let this = Rc::downgrade(self);
        let sender = DanmakuSender::new(client, &layer, toast, self.live, move |hold| {
            if let Some(this) = this.upgrade() {
                this.hold_osd(hold);
            }
        });
        self.g_dm.insert_child_after(
            &sender.button,
            self.panel.borrow().as_ref().map(|p| &p.button),
        );
        *self.sender.borrow_mut() = Some(sender);
        self.sync_width_layout();
    }

    /// Drop the capability, not just its visibility: clears focus/OSD hold,
    /// cooldown and late writes/permission replies. A later UGC bind creates
    /// a fresh sender using the same controls and danmaku layer.
    pub fn clear_danmaku_sender(&self) {
        self.close_aux_popovers();
        let sender = self.sender.borrow_mut().take();
        if let Some(sender) = sender {
            sender.detach();
            self.g_dm.remove(&sender.button);
        }
        self.sync_width_layout();
    }

    #[cfg(test)]
    pub(crate) fn test_has_sender(&self) -> bool {
        self.sender.borrow().is_some()
    }

    #[cfg(test)]
    pub(crate) fn test_sender(&self) -> Option<Rc<DanmakuSender>> {
        self.sender.borrow().clone()
    }

    #[cfg(test)]
    pub(crate) fn test_more(&self) -> Rc<MoreMenu> {
        self.more_menu.borrow().as_ref().expect("more").clone()
    }

    #[cfg(test)]
    pub(crate) fn test_has_chapters(&self) -> bool {
        self.chapters_menu
            .borrow()
            .as_ref()
            .is_some_and(|m| m.has_chapters())
    }

    /// The part the danmaku entry posts to and where the viewer's rights
    /// there come from.
    pub fn set_danmaku_target(&self, aid: u64, cid: u64, rights: RightsSource) {
        if let Some(sender) = self.sender.borrow().as_ref() {
            sender.set_target(aid, cid, rights);
        }
    }

    /// Resolve a pending PGC `RightsSource::Pending` using the page's single
    /// 4-param `/x/player/wbi/v2` result.
    pub fn resolve_danmaku_rights(
        &self,
        aid: u64,
        cid: u64,
        rights: Option<crate::danmaku_send::DmRights>,
    ) {
        if let Some(sender) = self.sender.borrow().as_ref() {
            sender.resolve_pending_rights(aid, cid, rights);
        }
    }

    /// The live room (long id) the danmaku entry posts to.
    pub fn set_live_danmaku_target(&self, room_id: u64) {
        if let Some(sender) = self.sender.borrow().as_ref() {
            sender.set_live_target(room_id);
        }
    }

    /// Add a quality picker to the bar. Keeps the OSD shown while open.
    pub fn add_quality_menu(
        self: &Rc<Self>,
        options: Vec<MenuOption>,
        selected: Option<u32>,
        on_select: Rc<dyn Fn(u32)>,
    ) -> Rc<QualityMenu> {
        // Same weak capture as the danmaku panel: the popover is reachable
        // from our own bar.
        let this = Rc::downgrade(self);
        let menu = QualityMenu::new("画质", options, selected, on_select, move |hold| {
            if let Some(this) = this.upgrade() {
                this.hold_osd(hold);
            }
        });
        self.append_setting(&menu.button);
        *self.quality_menu.borrow_mut() = Some(Rc::clone(&menu));
        self.sync_width_layout();
        menu
    }

    /// Add the subtitle picker (detail page; hidden while `options` is
    /// empty) and the `c` toggle. Keeps the OSD shown while open.
    pub fn add_subtitle_menu(
        self: &Rc<Self>,
        options: Vec<MenuOption>,
        selected: Option<u32>,
        on_select: Rc<dyn Fn(u32)>,
        on_key: Rc<dyn Fn() -> bool>,
    ) -> Rc<QualityMenu> {
        let this = Rc::downgrade(self);
        let menu = QualityMenu::new("字幕", options, selected, on_select, move |hold| {
            if let Some(this) = this.upgrade() {
                this.hold_osd(hold);
            }
        });
        self.append_setting(&menu.button);
        *self.subtitle_menu.borrow_mut() = Some(Rc::clone(&menu));
        *self.on_subtitle_key.borrow_mut() = Some(on_key);
        self.sync_width_layout();
        menu
    }

    /// Install the 5-mode video aspect / scaling picker inside the More menu
    /// (all 4 width tiers and fullscreen). Its own button stays off `g_set`.
    pub fn add_aspect_menu(
        self: &Rc<Self>,
        initial: VideoAspectMode,
        on_select: Rc<dyn Fn(VideoAspectMode)>,
    ) {
        if !self.alive.get() || self.aspect_menu.borrow().is_some() {
            return;
        }
        let options = VideoAspectMode::ALL
            .iter()
            .map(|m| MenuOption::enabled(m.index(), m.title()))
            .collect();
        let on_pick: Rc<dyn Fn(u32)> = Rc::new(move |index| {
            on_select(VideoAspectMode::from_index(index));
        });
        let this = Rc::downgrade(self);
        let menu = QualityMenu::new(
            "画面比例",
            options,
            Some(initial.index()),
            on_pick,
            move |hold| {
                if let Some(this) = this.upgrade() {
                    this.hold_osd(hold);
                }
            },
        );
        menu.set_button_text(|id, _| VideoAspectMode::from_index(id).short_title().to_owned());
        menu.set_value_text(|id, _| VideoAspectMode::from_index(id).short_title().to_owned());
        *self.aspect_menu.borrow_mut() = Some(menu);
        self.sync_width_layout();
    }

    /// Sync the selected aspect mode in the More menu without firing callbacks.
    pub fn set_aspect_mode(&self, mode: VideoAspectMode) {
        if let Some(menu) = self.aspect_menu.borrow().as_ref() {
            menu.set_selected(Some(mode.index()));
        }
    }

    /// Pop down every OSD popover before a synchronous layout reparent so no
    /// transient popup stays attached to an unparenting tree.
    pub fn close_all_popovers(&self) {
        let more = self.more_menu.borrow().clone();
        if let Some(more) = more {
            more.popdown();
        }
        let quality = self.quality_menu.borrow().clone();
        if let Some(menu) = quality {
            menu.popdown();
        }
        let mode = self.mode_menu.borrow().as_ref().map(|(m, _)| Rc::clone(m));
        if let Some(menu) = mode {
            menu.popdown();
        }
        let speed = self
            .speed_menu
            .borrow()
            .as_ref()
            .map(|m| Rc::clone(&m.menu));
        if let Some(menu) = speed {
            menu.popdown();
        }
        let subtitle = self.subtitle_menu.borrow().clone();
        if let Some(menu) = subtitle {
            menu.popdown();
        }
        let chapters = self.chapters_menu.borrow().clone();
        if let Some(menu) = chapters {
            menu.popdown();
        }
        let vol = self.volume_menu.borrow().clone();
        if let Some(vol) = vol {
            vol.popdown();
        }
        let aspect = self.aspect_menu.borrow().clone();
        if let Some(menu) = aspect {
            menu.popdown();
        }
        let sender = self.sender.borrow().clone();
        if let Some(sender) = sender {
            sender.popdown();
        }
        let panel = self.panel.borrow().clone();
        if let Some(panel) = panel {
            panel.popdown();
        }
    }

    #[cfg(test)]
    pub(crate) fn test_aspect_menu(&self) -> Option<Rc<QualityMenu>> {
        self.aspect_menu.borrow().clone()
    }

    /// Toggle subtitles off ↔ on while the subtitle picker exists, unless a
    /// text field has focus.
    fn subtitle_action(&self) -> glib::Propagation {
        if self.live || self.editable_focused() {
            return glib::Propagation::Proceed;
        }
        // Bind before calling (widgets spec RefCell rule).
        let handler = self.on_subtitle_key.borrow().clone();
        match handler {
            Some(f) if f() => glib::Propagation::Stop,
            _ => glib::Propagation::Proceed,
        }
    }

    /// Add the playback-mode picker (detail page). It edits the shared
    /// setting (`playback_mode::set`) and follows changes made elsewhere.
    pub fn add_playback_mode_menu(self: &Rc<Self>) {
        if self.mode_menu.borrow().is_some() {
            return;
        }
        let options = PlaybackMode::ALL
            .iter()
            .map(|m| MenuOption::enabled(m.index(), m.title()))
            .collect();
        let this = Rc::downgrade(self);
        let on_select: Rc<dyn Fn(u32)> = Rc::new(move |index| {
            let Some(this) = this.upgrade() else {
                return;
            };
            this.select_playback_mode(index);
        });
        let this = Rc::downgrade(self);
        let menu = QualityMenu::new(
            "播放方式",
            options,
            Some(playback_mode::get().index()),
            on_select,
            move |hold| {
                if let Some(this) = this.upgrade() {
                    this.hold_osd(hold);
                }
            },
        );
        let weak = Rc::downgrade(&menu);
        let listener: playback_mode::Listener = Rc::new(move |s: &PlaybackSettings| {
            if let Some(menu) = weak.upgrade() {
                menu.set_selected(Some(s.mode.index()));
            }
        });
        playback_mode::subscribe(&listener);
        *self.mode_menu.borrow_mut() = Some((menu, listener));
        self.sync_width_layout();
    }

    fn select_playback_mode(&self, index: u32) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| !s.borrow().allows_autoplay())
        {
            return;
        }
        // A failed save is logged by `set`; the mode still applies.
        let _ = playback_mode::set(PlaybackMode::from_index(index));
    }

    /// Sync the playback-mode picker with current session autoplay
    /// capability (`Full` PGC or archive). Disabled states never rewrite
    /// `playback.json`.
    pub fn set_playback_mode_available(&self, available: bool, tooltip: Option<&str>) {
        let menu = self.mode_menu.borrow().as_ref().map(|(m, _)| Rc::clone(m));
        if let Some(menu) = menu {
            if !available {
                menu.popdown();
            }
            menu.button.set_sensitive(available);
            menu.button
                .set_tooltip_text(if available { None } else { tooltip });
        }
    }

    #[cfg(test)]
    pub(crate) fn test_mode_available(&self) -> Option<bool> {
        self.mode_menu
            .borrow()
            .as_ref()
            .map(|(m, _)| m.button.property("sensitive"))
    }

    #[cfg(test)]
    pub(crate) fn test_mode_tooltip(&self) -> Option<String> {
        self.mode_menu
            .borrow()
            .as_ref()
            .and_then(|(m, _)| m.button.tooltip_text().map(|s| s.to_string()))
    }

    #[cfg(test)]
    pub(crate) fn test_select_mode(&self, mode: PlaybackMode) {
        self.select_playback_mode(mode.index());
    }

    /// Add the speed picker (detail page) and apply the saved speed now.
    /// Menu, settings page and `[` / `]` all go through
    /// `playback_mode::update`; the listener here is the only place that
    /// sets mpv's `speed` afterwards. `toast` reports `[` / `]` steps.
    pub fn add_speed_menu(self: &Rc<Self>, toast: Rc<dyn Fn(&str)>) {
        if self.live || self.speed_menu.borrow().is_some() {
            return;
        }
        let current = playback_mode::settings().speed;
        let options = (0..Speed::VALUES.len() as u32)
            .map(|i| MenuOption::enabled(i, Speed::from_index(i).label()))
            .collect();
        let this_sel = Rc::downgrade(self);
        let on_select: Rc<dyn Fn(u32)> = Rc::new(move |index| {
            let speed = Speed::from_index(index);
            // A failed save is logged by `update`; also apply locally in case
            // global `playback.json` already holds `speed` while this tab was
            // restored at a different per-tab speed.
            let _ = playback_mode::update(|s| s.speed = speed);
            if let Some(this) = this_sel.upgrade() {
                this.apply_tab_speed(speed);
            }
        });
        let this = Rc::downgrade(self);
        let menu = QualityMenu::new(
            "倍速",
            options,
            Some(current.index()),
            on_select,
            move |hold| {
                if let Some(this) = this.upgrade() {
                    this.hold_osd(hold);
                }
            },
        );
        menu.set_button_text(|index, label| {
            if Speed::from_index(index).is_normal() {
                "倍速".to_owned()
            } else {
                label.to_owned()
            }
        });
        let weak_menu = Rc::downgrade(&menu);
        let this = Rc::downgrade(self);
        let last_global = Cell::new(current);
        let listener: playback_mode::Listener = Rc::new(move |s: &PlaybackSettings| {
            // Only react when global `speed` itself changed so unrelated
            // settings updates (e.g. fit / aspect / mode) never clobber a
            // restored per-tab speed.
            if last_global.replace(s.speed) == s.speed {
                return;
            }
            if let Some(menu) = weak_menu.upgrade() {
                menu.set_selected(Some(s.speed.index()));
            }
            if let Some(this) = this.upgrade() {
                this.apply_speed(s.speed);
            }
        });
        playback_mode::subscribe(&listener);
        self.append_setting(&menu.button);
        *self.speed_menu.borrow_mut() = Some(SpeedMenu {
            menu,
            _listener: listener,
            toast,
        });
        self.sync_width_layout();
        self.apply_speed(current);
    }

    /// Currently applied playback speed (`None` when never set / live).
    pub fn current_speed(&self) -> Option<Speed> {
        self.speed.get()
    }

    /// Restore a tab's saved speed on mpv and the speed picker without writing
    /// `playback.json` (does not overwrite the global default speed).
    pub fn apply_tab_speed(&self, speed: Speed) {
        if self.live {
            return;
        }
        if let Some(menu) = self.speed_menu.borrow().as_ref() {
            menu.menu.set_selected(Some(speed.index()));
        }
        self.apply_speed(speed);
    }

    /// MPRIS accepts continuous rates. Leave the picker unselected between
    /// presets, and re-anchor danmaku just as for a menu selection.
    pub(crate) fn apply_media_rate(&self, rate: f64) {
        self.cancel_hold_speed();
        if self.live {
            return;
        }
        if let Some(speed) = Speed::from_value(rate) {
            self.apply_tab_speed(speed);
        } else if self.set_player_rate(rate) {
            self.speed.set(None);
            if let Some(menu) = self.speed_menu.borrow().as_ref() {
                menu.menu.set_selected(None);
            }
        }
    }

    /// Sets mpv `speed` (a global option: kept across `loadfile`) and
    /// re-anchors the danmaku clock at once. Same speed → nothing.
    fn apply_speed(&self, speed: Speed) {
        self.cancel_hold_speed();
        if self.live || self.speed.get() == Some(speed) {
            return;
        }
        if self.set_player_rate(speed.value()) {
            self.speed.set(Some(speed));
            tracing::debug!(speed = speed.value(), "playback speed set");
        }
    }

    fn set_player_rate(&self, rate: f64) -> bool {
        if let Err(e) = self.player.set("speed", rate) {
            tracing::warn!(error = %e, "cannot set playback speed");
            return false;
        }
        let dm = self.danmaku.borrow().clone();
        if let Some(dm) = dm {
            dm.on_speed_changed();
        }
        true
    }

    /// Step playback speed down / up while the speed menu exists; a toast
    /// only when the speed changed (not at either end).
    fn speed_action(&self, up: bool) -> glib::Propagation {
        if self.live || self.editable_focused() {
            return glib::Propagation::Proceed;
        }
        // Bound first: the update below runs the menu's listener.
        let Some(toast) = self
            .speed_menu
            .borrow()
            .as_ref()
            .map(|m| Rc::clone(&m.toast))
        else {
            return glib::Propagation::Proceed;
        };
        let old = self
            .speed
            .get()
            .unwrap_or_else(|| playback_mode::settings().speed);
        let new = old.step(up);
        if new != old {
            // A failed save is logged by `update`; also apply locally in case
            // global `playback.json` already equals `new` after a per-tab restore.
            let _ = playback_mode::update(|s| s.speed = new);
            self.apply_tab_speed(new);
            toast(&format!("倍速 {}", new.label()));
        }
        glib::Propagation::Stop
    }

    /// Show the OSD and open/focus the unified danmaku compose popover (VOD or
    /// live with a sender). A blocked sender still shows the OSD.
    fn send_action(self: &Rc<Self>) -> glib::Propagation {
        let Some(sender) = self.sender.borrow().clone() else {
            return glib::Propagation::Proceed;
        };
        // Key inside an open bar menu or panel belongs to it.
        if self.bar_menu_open() {
            return glib::Propagation::Proceed;
        }
        self.notify_activity();
        sender.open_compose();
        glib::Propagation::Stop
    }

    /// A quality / mode / speed / subtitle menu, compose popover, or the
    /// danmaku panel is open.
    fn bar_menu_open(&self) -> bool {
        self.more_menu
            .borrow()
            .as_ref()
            .is_some_and(|m| m.is_open())
            || self.sender.borrow().as_ref().is_some_and(|s| s.is_open())
            || self
                .chapters_menu
                .borrow()
                .as_ref()
                .is_some_and(|m| m.is_open())
            || self
                .volume_menu
                .borrow()
                .as_ref()
                .is_some_and(|m| m.is_open())
            || self
                .quality_menu
                .borrow()
                .as_ref()
                .is_some_and(|m| m.is_open())
            || self
                .mode_menu
                .borrow()
                .as_ref()
                .is_some_and(|(m, _)| m.is_open())
            || self
                .speed_menu
                .borrow()
                .as_ref()
                .is_some_and(|m| m.menu.is_open())
            || self
                .subtitle_menu
                .borrow()
                .as_ref()
                .is_some_and(|m| m.is_open())
            || self.panel.borrow().as_ref().is_some_and(|p| p.is_open())
    }

    /// Replay from 0 and unpause without showing the OSD (single-part
    /// loop at the end of the file).
    pub fn restart_from_zero(&self) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.borrow().is_failed())
        {
            return;
        }
        if self.live {
            return;
        }
        if let Err(e) = self.player.seek(0.0, SeekMode::Absolute) {
            tracing::warn!(error = %e, "cannot seek to start");
            return;
        }
        if let Some(session) = &self.session {
            session.borrow_mut().last_pos = 0.0;
        }
        if let Some(dm) = self.danmaku.borrow().as_ref() {
            dm.seek_target(0.0, true);
        }
        self.unpause("restart");
        if self.auto_hide.borrow().is_visible() && !self.dragging.get() {
            self.pending_seek
                .set(Some(osd::PendingSeek::new(0.0, Instant::now())));
            let dur = self.player.get::<f64>("duration").ok();
            self.apply_timeline_display(0.0, dur);
        }
    }

    /// Unpause without showing the OSD; keeps `paused`, the state label and
    /// the danmaku playing state in sync. `keep-open` leaves `pause=yes` at
    /// the end of a file, and it carries into the next `loadfile`.
    pub fn unpause(&self, why: &'static str) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.borrow().is_failed())
        {
            return;
        }
        if self.live {
            return;
        }
        let previewing = self.drag_paused.get();
        match self.player.set_pause(previewing) {
            Ok(()) => {
                self.paused.set(false);
                if self.dragging.get() {
                    self.drag_started_unpaused.set(true);
                }
                if self.auto_hide.borrow().is_visible() {
                    self.apply_state_label();
                }
                if let Some(dm) = self.danmaku.borrow().as_ref() {
                    dm.set_playing(!previewing);
                }
            }
            Err(e) => tracing::warn!(error = %e, why, "cannot unpause"),
        }
    }

    /// Pause without showing the OSD; keeps `paused`, the state label and the
    /// danmaku playing state in sync (e.g. user paused while a switch was in
    /// flight).
    pub fn ensure_paused(&self, why: &'static str) {
        self.cancel_hold_speed();
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.borrow().is_failed())
        {
            return;
        }
        if self.live {
            return;
        }
        match self.player.set_pause(true) {
            Ok(()) => {
                self.paused.set(true);
                if self.dragging.get() {
                    self.drag_started_unpaused.set(false);
                }
                if self.auto_hide.borrow().is_visible() {
                    self.apply_state_label();
                }
                if let Some(dm) = self.danmaku.borrow().as_ref() {
                    dm.set_playing(false);
                }
            }
            Err(e) => tracing::warn!(error = %e, why, "cannot pause"),
        }
    }

    pub(crate) fn hold_osd(self: &Rc<Self>, hold: bool) {
        if !self.alive.get() {
            return;
        }
        let n = if hold {
            self.osd_hold.get().saturating_add(1)
        } else {
            self.osd_hold.get().saturating_sub(1)
        };
        self.osd_hold.set(n);
        if hold {
            self.cancel_hold_speed();
            self.cancel_picture_click();
            self.notify_activity();
        } else {
            self.sync_pinned();
            if self.auto_hide.borrow().is_visible() {
                self.schedule_hide(AutoHide::TIMEOUT);
            }
        }
        self.sync_pinned();
    }

    /// Whether the user paused playback (not a cache stall).
    pub fn is_paused(&self) -> bool {
        self.paused.get()
    }

    /// Pause without showing the OSD (SIGUSR1 / acceptance E8).
    pub fn toggle_pause(&self) {
        self.cancel_hold_speed();
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.borrow().is_failed())
        {
            return;
        }
        // At VOD EOF, `keep-open=yes` forces mpv's `pause=yes` even though the
        // user never paused (`self.paused == false`). Toggle from the user's
        // intent instead of mpv's keep-open pause so pressing Space during a
        // countdown or in-flight switch reliably records `paused = true`.
        let at_vod_eof = !self.live && self.player.get::<bool>("eof-reached").unwrap_or(false);
        let paused = if at_vod_eof || self.drag_paused.get() {
            !self.paused.get()
        } else {
            match self.player.get::<bool>("pause") {
                Ok(p) => !p,
                Err(e) => {
                    tracing::warn!(error = %e, "cannot read pause state");
                    return;
                }
            }
        };
        match self.player.set_pause(paused || self.drag_paused.get()) {
            Ok(()) => {
                self.paused.set(paused);
                if self.dragging.get() {
                    self.drag_started_unpaused.set(!paused);
                }
                if self.auto_hide.borrow().is_visible() {
                    self.apply_state_label();
                }
                tracing::info!(paused, "pause toggled");
                if let Some(dm) = self.danmaku.borrow().as_ref() {
                    dm.set_playing(!paused && !self.drag_paused.get());
                }
                self.notify_user_pause(paused);
            }
            Err(e) => tracing::warn!(error = %e, "cannot toggle pause"),
        }
    }

    fn can_hold_speed(&self) -> bool {
        self.alive.get()
            && !self.live
            && self.hold_speed.get() != HoldSpeed::Off
            && !self.paused.get()
            && !self.dragging.get()
            && matches!(self.player.get::<bool>("pause"), Ok(false))
    }

    fn forward_key_matches(&self, key: gdk::Key, mods: gdk::ModifierType) -> bool {
        self.forward_press
            .borrow()
            .as_ref()
            .is_some_and(|(held, _)| {
                // Modifiers may be released before the bound key.
                crate::shortcuts::KeyChord::normalize(key, mods)
                    .is_some_and(|chord| chord.key == *held)
            })
    }

    fn arm_hold_speed(self: &Rc<Self>, key: gdk::Key, mods: gdk::ModifierType) {
        let Some(chord) = crate::shortcuts::KeyChord::normalize(key, mods) else {
            return;
        };
        self.clear_forward_press();
        let weak = Rc::downgrade(self);
        let timer = glib::timeout_add_local_once(HOLD_SPEED_DELAY, move || {
            if let Some(this) = weak.upgrade() {
                this.begin_hold_speed();
            }
        });
        self.forward_press
            .replace(Some((chord.key, ForwardPress::Pending(timer))));
    }

    fn begin_hold_speed(&self) {
        // The one-shot has fired. Forget its source before any cancellation.
        let Some((key, ForwardPress::Pending(_))) = self.forward_press.take() else {
            return;
        };
        self.forward_press
            .replace(Some((key, ForwardPress::Cancelled)));
        if !self.can_hold_speed()
            || self.editable_focused()
            || self.bar_menu_open()
            || self.popover_focused()
        {
            return;
        }
        let speed = self.hold_speed.get();
        // mpv also knows continuous MPRIS rates which have no picker entry.
        if let Some(rate) = speed.rate()
            && let Ok(original) = self.player.get::<f64>("speed")
            && self.set_player_rate(rate)
        {
            self.forward_press
                .replace(Some((key, ForwardPress::Boosted { original })));
            self.hold_hint
                .set_label(&format!("{} 倍速播放中", speed.label()));
            self.hold_hint.set_visible(true);
        }
    }

    pub fn on_key_released(self: &Rc<Self>, key: gdk::Key, mods: gdk::ModifierType) {
        if !self.forward_key_matches(key, mods) {
            return;
        }
        let short = matches!(
            *self.forward_press.borrow(),
            Some((_, ForwardPress::Pending(_)))
        );
        self.clear_forward_press();
        if short {
            self.seek_by(5.0);
        }
    }

    /// Keep consuming repeats until key-up, without turning cancellation into a seek.
    pub fn cancel_hold_speed(&self) {
        let Some((key, press)) = self.forward_press.take() else {
            return;
        };
        self.forward_press
            .replace(Some((key, ForwardPress::Cancelled)));
        match press {
            ForwardPress::Pending(timer) => timer.remove(),
            ForwardPress::Boosted { original } => {
                self.set_player_rate(original);
                self.hold_hint.set_visible(false);
            }
            ForwardPress::Cancelled => {}
        }
    }

    /// Cancel any active or pending hold-speed and drop the held-key state
    /// completely (for tab switches, unmap, or focus loss where key-up will
    /// never arrive on this page).
    pub fn clear_hold_speed(&self) {
        self.clear_forward_press();
    }

    fn clear_forward_press(&self) {
        self.cancel_hold_speed();
        self.forward_press.take();
    }

    pub fn on_key(self: &Rc<Self>, key: gdk::Key, mods: gdk::ModifierType) -> glib::Propagation {
        // A text input (the comment composer, an entry such as the danmaku
        // block page's) owns every key it lets through too: Esc / Backspace
        // must not leave the page with a draft, and no player key acts while
        // typing. Esc in the danmaku panel's entry only closes the panel.
        if self.editable_focused() {
            if key == gdk::Key::Escape {
                if self.close_aux_popovers() {
                    return glib::Propagation::Stop;
                }
                let panel = self
                    .panel
                    .borrow()
                    .as_ref()
                    .filter(|p| p.is_open())
                    .map(Rc::clone);
                if let Some(panel) = panel {
                    panel.popdown();
                    return glib::Propagation::Stop;
                }
                // Esc in the danmaku entry: close compose popover and hand
                // focus back to the player, the draft stays.
                let sender = self
                    .sender
                    .borrow()
                    .as_ref()
                    .filter(|s| s.has_focus() || s.is_open())
                    .map(Rc::clone);
                if let Some(sender) = sender {
                    sender.release_focus();
                    sender.popdown();
                    return glib::Propagation::Stop;
                }
            }
            return glib::Propagation::Proceed;
        }
        if self.forward_key_matches(key, mods) {
            return glib::Propagation::Stop;
        }
        let is_bare = crate::shortcuts::ShortcutMods::from_gdk(mods).is_empty();
        if is_bare && key == gdk::Key::Escape {
            if self.close_aux_popovers() {
                return glib::Propagation::Stop;
            }
            let menu_open = self
                .quality_menu
                .borrow()
                .as_ref()
                .is_some_and(|menu| menu.is_open());
            if menu_open {
                if let Some(menu) = self.quality_menu.borrow().as_ref() {
                    menu.popdown();
                }
                return glib::Propagation::Stop;
            }
            let mode_open = self
                .mode_menu
                .borrow()
                .as_ref()
                .is_some_and(|(menu, _)| menu.is_open());
            if mode_open {
                if let Some((menu, _)) = self.mode_menu.borrow().as_ref() {
                    menu.popdown();
                }
                return glib::Propagation::Stop;
            }
            let speed_open = self
                .speed_menu
                .borrow()
                .as_ref()
                .is_some_and(|m| m.menu.is_open());
            if speed_open {
                if let Some(m) = self.speed_menu.borrow().as_ref() {
                    m.menu.popdown();
                }
                return glib::Propagation::Stop;
            }
            let subtitle_menu = self
                .subtitle_menu
                .borrow()
                .as_ref()
                .filter(|m| m.is_open())
                .map(Rc::clone);
            if let Some(menu) = subtitle_menu {
                menu.popdown();
                return glib::Propagation::Stop;
            }
            let chapters_menu = self
                .chapters_menu
                .borrow()
                .as_ref()
                .filter(|m| m.is_open())
                .map(Rc::clone);
            if let Some(menu) = chapters_menu {
                menu.popdown();
                return glib::Propagation::Stop;
            }
            let vol_menu = self
                .volume_menu
                .borrow()
                .as_ref()
                .filter(|m| m.is_open())
                .map(Rc::clone);
            if let Some(vol) = vol_menu {
                vol.popdown();
                return glib::Propagation::Stop;
            }
            let sender = self
                .sender
                .borrow()
                .as_ref()
                .filter(|s| s.is_open())
                .map(Rc::clone);
            if let Some(sender) = sender {
                sender.popdown();
                return glib::Propagation::Stop;
            }
            let panel_open = self
                .panel
                .borrow()
                .as_ref()
                .is_some_and(|panel| panel.is_open());
            return if panel_open {
                if let Some(panel) = self.panel.borrow().as_ref() {
                    panel.popdown();
                }
                glib::Propagation::Stop
            } else if self.exit_expanded() {
                glib::Propagation::Stop
            } else {
                // Bind the clone before calling: `on_back` pops the page
                // and the popped handler's teardown re-borrows
                // `on_back`, so the borrow must not span the call (see
                // the widgets spec's RefCell rule).
                let on_back = self.on_back.borrow().clone();
                match on_back {
                    Some(on_back) => {
                        on_back();
                        glib::Propagation::Stop
                    }
                    None => glib::Propagation::Proceed,
                }
            };
        }
        if is_bare && key == gdk::Key::BackSpace {
            // Same bind-before-call rule as Escape above.
            let on_back = self.on_back.borrow().clone();
            return match on_back {
                Some(on_back) => {
                    on_back();
                    glib::Propagation::Stop
                }
                None => glib::Propagation::Proceed,
            };
        }
        let Some(action) = crate::shortcuts::with(|s| s.match_player_action(key, mods)) else {
            if self.live
                && is_bare
                && key == gdk::Key::F5
                && !self.bar_menu_open()
                && !self.popover_focused()
            {
                let refresh = self.on_live_refresh.borrow().clone();
                if let Some(refresh) = refresh {
                    refresh();
                    return glib::Propagation::Stop;
                }
            }
            return glib::Propagation::Proceed;
        };
        use crate::shortcuts::ShortcutAction;
        match action {
            ShortcutAction::PlayPause => {
                self.toggle_pause();
                self.notify_activity();
                glib::Propagation::Stop
            }
            ShortcutAction::SeekBackShort
            | ShortcutAction::SeekForwardShort
            | ShortcutAction::SeekBackLong
            | ShortcutAction::SeekForwardLong
                if self.live =>
            {
                glib::Propagation::Stop
            }
            ShortcutAction::SeekBackShort => {
                self.seek_by(-5.0);
                glib::Propagation::Stop
            }
            ShortcutAction::SeekForwardShort => {
                if self.can_hold_speed() && !self.bar_menu_open() && !self.popover_focused() {
                    self.arm_hold_speed(key, mods);
                } else {
                    self.seek_by(5.0);
                }
                glib::Propagation::Stop
            }
            ShortcutAction::SeekBackLong => {
                self.seek_by(-60.0);
                glib::Propagation::Stop
            }
            ShortcutAction::SeekForwardLong => {
                self.seek_by(60.0);
                glib::Propagation::Stop
            }
            ShortcutAction::VolumeUp => {
                self.adjust_volume(5.0);
                glib::Propagation::Stop
            }
            ShortcutAction::VolumeDown => {
                self.adjust_volume(-5.0);
                glib::Propagation::Stop
            }
            ShortcutAction::ToggleMute => {
                self.toggle_mute();
                glib::Propagation::Stop
            }
            ShortcutAction::ToggleDanmaku => {
                if let Some(dm) = self.danmaku.borrow().as_ref() {
                    dm.toggle();
                    if let Some(panel) = self.panel.borrow().as_ref() {
                        panel.sync();
                    }
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            }
            ShortcutAction::ToggleWindowFill => {
                if !self.has_external_header {
                    return glib::Propagation::Proceed;
                }
                self.toggle_window_fill();
                glib::Propagation::Stop
            }
            ShortcutAction::ToggleFullscreen => {
                self.toggle_fullscreen();
                glib::Propagation::Stop
            }
            ShortcutAction::Like => self.interact_action(InteractKey::Like),
            ShortcutAction::Coin => self.interact_action(InteractKey::Coin),
            ShortcutAction::Favorite => self.interact_action(InteractKey::Fav),
            ShortcutAction::PrevEpisode => self.episode_step_action(false),
            ShortcutAction::NextEpisode => self.episode_step_action(true),
            ShortcutAction::ToggleSubtitle => self.subtitle_action(),
            ShortcutAction::SpeedDown => self.speed_action(false),
            ShortcutAction::SpeedUp => self.speed_action(true),
            ShortcutAction::FocusDanmakuInput => self.send_action(),
            ShortcutAction::ToggleTabSidebar
            | ShortcutAction::CloseTab
            | ShortcutAction::NextTab
            | ShortcutAction::PrevTab
            | ShortcutAction::QuitApp => glib::Propagation::Proceed,
        }
    }

    fn append_setting(&self, widget: &impl IsA<gtk4::Widget>) {
        let previous = self
            .more_menu
            .borrow()
            .as_ref()
            .and_then(|m| m.button.prev_sibling());
        self.g_set.insert_child_after(widget, previous.as_ref());
    }

    pub(crate) fn more_entries(&self) -> Vec<MoreEntry> {
        let tier = self.width_tier.get();
        let mut entries = Vec::new();
        let push_choice = |entries: &mut Vec<MoreEntry>, menu: Option<Rc<QualityMenu>>| {
            if let Some(menu) = menu
                && !menu.snapshot().options.is_empty()
            {
                entries.push(MoreEntry::Choice(Rc::downgrade(&menu)));
            }
        };
        if tier.compact() {
            if let Some(chapters) = self.chapters_menu.borrow().as_ref()
                && chapters.has_chapters()
            {
                entries.push(MoreEntry::Chapters(Rc::downgrade(chapters)));
            }
            if tier.narrow() {
                push_choice(&mut entries, self.quality_menu.borrow().clone());
            }
            push_choice(&mut entries, self.subtitle_menu.borrow().clone());
            push_choice(
                &mut entries,
                self.speed_menu
                    .borrow()
                    .as_ref()
                    .map(|m| Rc::clone(&m.menu)),
            );
        }
        push_choice(
            &mut entries,
            self.mode_menu.borrow().as_ref().map(|(m, _)| Rc::clone(m)),
        );
        push_choice(&mut entries, self.aspect_menu.borrow().clone());
        if self.has_external_header && tier == OsdWidthTier::Portrait {
            entries.push(MoreEntry::WindowFill(self.window_fill_title()));
        }
        if !self.expanded()
            && self.fit_available.get()
            && let Some(fit) = self.fit_btn.borrow().as_ref()
        {
            entries.push(MoreEntry::Fit(fit.downgrade()));
        }
        entries
    }

    fn close_aux_popovers(&self) -> bool {
        let more = self
            .more_menu
            .borrow()
            .as_ref()
            .filter(|m| m.is_open())
            .cloned();
        if let Some(more) = more {
            more.popdown();
            return true;
        }
        false
    }

    /// Called only before showing or by the coalesced cross-tier idle.
    fn apply_width_tier(&self, tier: OsdWidthTier) {
        if self.width_tier.replace(tier) != tier {
            self.close_aux_popovers();
            self.sync_width_layout();
            self.apply_state_label();
        }
    }

    pub fn set_watching_count(&self, text: Option<&str>) {
        if !self.alive.get() {
            return;
        }
        let text = text.map(str::trim).unwrap_or_default();
        if self.chrome.watching_label.label().as_str() != text {
            self.chrome.watching_label.set_label(text);
        }
        self.sync_watching_visibility();
    }

    fn sync_watching_visibility(&self) {
        visible(
            &self.chrome.watching_label,
            !self.width_tier.get().narrow() && !self.chrome.watching_label.label().is_empty(),
        );
    }

    fn sync_width_layout(&self) {
        if !self.alive.get() {
            return;
        }
        let tier = self.width_tier.get();
        self.sync_watching_visibility();
        let portrait = tier == OsdWidthTier::Portrait;
        self.sync_episode_buttons();
        visible(&self.window_fill_btn, self.has_external_header && !portrait);
        set_css_class(&self.bar, "bilinux-osd-portrait", portrait);
        // Six contiguous 32px targets plus two 4px insets fit a 200px cell.
        // Live has a seventh button, and fullscreen targets stay at 42px.
        let fullscreen = self.fullscreen.get();
        let separate_dm =
            (portrait && (self.live || fullscreen)) || (tier.narrow() && self.live && fullscreen);
        // Five 42px buttons cannot share a 200px row. Keep refresh
        // alongside the other live controls on the second row.
        let move_refresh = portrait && self.live && fullscreen;
        if move_refresh && self.refresh_btn.parent().as_ref() == Some(self.g_play.upcast_ref()) {
            self.g_play.remove(&self.refresh_btn);
            self.g_dm.prepend(&self.refresh_btn);
        } else if !move_refresh
            && self.refresh_btn.parent().as_ref() == Some(self.g_dm.upcast_ref())
        {
            self.g_dm.remove(&self.refresh_btn);
            self.g_play.append(&self.refresh_btn);
        }
        if separate_dm && self.g_dm.parent().as_ref() == Some(self.main_row.upcast_ref()) {
            self.main_row.remove(&self.g_dm);
            self.g_dm.set_halign(gtk4::Align::Center);
            self.bar
                .insert_child_after(&self.g_dm, Some(&self.seek_row));
        } else if !separate_dm && self.g_dm.parent().as_ref() == Some(self.bar.upcast_ref()) {
            self.bar.remove(&self.g_dm);
            self.g_dm.set_halign(gtk4::Align::Fill);
            self.main_row
                .insert_child_after(&self.g_dm, Some(&self.sep_dm));
        }
        for group in [&self.main_row, &self.g_dm, &self.g_set] {
            group.set_spacing(if portrait { 0 } else { 4 });
        }
        self.seek_group.set_spacing(if portrait { 2 } else { 8 });
        let two_row = !self.live && tier != OsdWidthTier::Wide;
        let target = if two_row {
            &self.seek_row
        } else {
            &self.seek_slot
        };
        if !self.live && self.seek_group.parent().as_ref() != Some(target.upcast_ref()) {
            if let Some(parent) = self.seek_group.parent().and_downcast::<gtk4::Box>() {
                parent.remove(&self.seek_group);
            }
            target.append(&self.seek_group);
        }
        let sender = self.sender.borrow().clone();
        visible(&self.seek_row, two_row);
        visible(&self.seek_slot, true);
        if let Some(menu) = self.quality_menu.borrow().as_ref() {
            menu.set_collapsed(tier.narrow());
        }
        if let Some(menu) = self.subtitle_menu.borrow().as_ref() {
            menu.set_collapsed(tier.compact());
        }
        if let Some(menu) = self.chapters_menu.borrow().as_ref() {
            menu.set_collapsed(tier.compact());
            menu.set_label_max_chars(if self.fullscreen.get() {
                18
            } else if tier == OsdWidthTier::TwoRow {
                10
            } else {
                14
            });
        }
        if let Some(menu) = self.speed_menu.borrow().as_ref() {
            menu.menu.set_collapsed(tier.compact());
        }
        if let Some(vol) = self.volume_menu.borrow().as_ref() {
            vol.set_layout(tier.narrow(), self.fullscreen.get());
        }
        if let Some(name) = &self.chrome.owner_name {
            visible(name, !tier.compact());
        }
        let dm_present = self.panel.borrow().is_some() || sender.is_some();
        visible(&self.g_dm, dm_present || move_refresh);
        // At 380px the extra inline target needs the separators' margins.
        let separators = dm_present && !portrait && !(tier.narrow() && self.has_external_header);
        visible(&self.sep_dm, separators);
        visible(&self.sep_set, separators);
        if let Some(more) = self.more_menu.borrow().as_ref() {
            visible(&more.button, !self.more_entries().is_empty());
        }
    }

    fn bind_fullscreen(self: &Rc<Self>) {
        if let Some(window) = self.window() {
            self.bind_window(window);
        }
    }

    /// Connect before the page is mapped, including when replacing a layout
    /// inside an already fullscreen window.
    pub(crate) fn bind_expansion(
        self: &Rc<Self>,
        window: gtk4::Window,
        callback: ExpansionHandler,
    ) {
        self.bind_window(window);
        *self.on_expanded.borrow_mut() = Some(callback.clone());
        callback(self.expanded());
    }

    fn bind_window(self: &Rc<Self>, window: gtk4::Window) {
        if self
            .window_handlers
            .borrow()
            .as_ref()
            .and_then(|handlers| handlers.window.upgrade())
            .as_ref()
            == Some(&window)
        {
            return;
        }
        self.window_handlers.take();
        let weak = Rc::downgrade(self);
        let id = window.connect_fullscreened_notify(move |window| {
            if let Some(this) = weak.upgrade()
                && this.alive.get()
            {
                this.fullscreen_changed(window.is_fullscreen());
            }
        });
        let weak = Rc::downgrade(self);
        let active = window.connect_is_active_notify(move |window| {
            if !window.is_active()
                && let Some(this) = weak.upgrade()
            {
                // The release may go to another window.
                this.clear_forward_press();
            }
        });
        let weak = Rc::downgrade(self);
        let focus = window.connect_focus_widget_notify(move |_| {
            if let Some(this) = weak.upgrade()
                && this.forward_press.borrow().is_some()
                && (this.editable_focused() || this.popover_focused())
            {
                this.cancel_hold_speed();
            }
        });
        *self.window_handlers.borrow_mut() = Some(WindowHandlers {
            window: window.downgrade(),
            ids: vec![id, active, focus],
        });
        self.fullscreen_changed(window.is_fullscreen());
    }

    fn expanded(&self) -> bool {
        self.fullscreen.get() || self.window_fill.get()
    }

    fn fullscreen_changed(&self, fullscreen: bool) {
        // Consume window-fill only once the compositor confirms entry.
        // A rejected fullscreen request thus leaves window-fill intact.
        if self.fullscreen.get() != fullscreen {
            self.update_mode(fullscreen, !fullscreen && self.window_fill.get());
        }
    }

    fn update_mode(&self, fullscreen: bool, window_fill: bool) {
        let was_expanded = self.expanded();
        self.fullscreen.set(fullscreen);
        self.window_fill.set(window_fill);
        if self.expanded() != was_expanded {
            // Restoring may rebuild the orientation and replace this callback.
            let callback = self.on_expanded.borrow().clone();
            if let Some(callback) = callback {
                callback(self.expanded());
            }
        }
        if self.auto_hide.borrow().is_visible() {
            self.sync_fullscreen_chrome();
        }
    }

    pub(crate) fn reset_window_fill(&self) {
        if self.window_fill.get() {
            self.update_mode(self.fullscreen.get(), false);
        }
    }

    fn exit_expanded(&self) -> bool {
        let expanded = self.expanded();
        self.reset_window_fill();
        if self.fullscreen.get()
            && let Some(window) = self.window()
        {
            window.unfullscreen();
        }
        expanded
    }

    pub(crate) fn toggle_window_fill(&self) {
        if !self.has_external_header || !self.alive.get() {
            return;
        }
        if self.fullscreen.get() {
            // Set the destination before requesting the asynchronous OS exit.
            self.window_fill.set(true);
            if let Some(window) = self.window() {
                window.unfullscreen();
            }
        } else {
            self.update_mode(false, !self.window_fill.get());
        }
    }

    fn window_fill_title(&self) -> &'static str {
        if self.window_fill.get() && !self.fullscreen.get() {
            "退出铺满窗口"
        } else {
            "铺满窗口"
        }
    }

    fn sync_mode_tooltips(&self, settings: &crate::shortcuts::ShortcutSettings) {
        use crate::shortcuts::ShortcutAction;
        for (button, action, title) in [
            (
                &self.fullscreen_btn,
                ShortcutAction::ToggleFullscreen,
                if self.fullscreen.get() {
                    "退出全屏"
                } else {
                    "全屏"
                },
            ),
            (
                &self.window_fill_btn,
                ShortcutAction::ToggleWindowFill,
                self.window_fill_title(),
            ),
        ] {
            let mut hint = crate::shortcuts::format_hint_parens(settings.binding(action));
            if settings.is_action_default(action) {
                hint.make_ascii_lowercase();
            }
            tooltip(button, &format!("{title}{hint}"));
        }
    }

    fn sync_fullscreen_chrome(&self) {
        let fullscreen = self.fullscreen.get();
        let icon = if fullscreen {
            crate::icons::FULLSCREEN_EXIT
        } else {
            crate::icons::FULLSCREEN
        };
        if self.fullscreen_btn.icon_name().as_deref() != Some(icon) {
            self.fullscreen_btn.set_icon_name(icon);
        }
        let fill_icon = if self.window_fill.get() && !fullscreen {
            crate::icons::WINDOW_FILL_EXIT
        } else {
            crate::icons::WINDOW_FILL
        };
        if self.window_fill_btn.icon_name().as_deref() != Some(fill_icon) {
            self.window_fill_btn.set_icon_name(fill_icon);
        }
        crate::shortcuts::with(|settings| self.sync_mode_tooltips(settings));
        if let Some(back) = &self.chrome.back_btn {
            tooltip(
                back,
                if fullscreen {
                    "退出全屏并返回"
                } else if self.window_fill.get() {
                    "退出铺满窗口并返回"
                } else {
                    "返回"
                },
            );
        }
        set_css_class(&self.bar, "bilinux-osd-fullscreen", fullscreen);
        set_css_class(&self.top, "bilinux-osd-fullscreen", fullscreen);
        if let Some(panel) = self.panel.borrow().as_ref() {
            panel.set_icon_size(if fullscreen { 20 } else { 16 });
        }
        self.chapter_ticks.set_fullscreen(fullscreen);
        self.heatmap.set_fullscreen(fullscreen);
        self.sync_width_layout();
        self.sync_top_visibility();
    }

    fn sync_top_visibility(&self) {
        let show = osd::top_bar_visible(
            self.auto_hide.borrow().is_visible(),
            self.expanded(),
            self.has_external_header,
        );
        visible(&self.top, show);
        // Keep the pill clear of the title when the top bar shares the overlay.
        self.hold_hint.set_margin_top(if show { 64 } else { 16 });
        if !show && self.hovering_top.replace(false) {
            self.sync_pinned();
        }
    }

    fn bind(self: &Rc<Self>, overlay: &gtk4::Overlay) {
        let weak = Rc::downgrade(self);
        let id = overlay.connect_get_child_position(move |overlay, widget| {
            if let Some(this) = weak.upgrade()
                && this.alive.get()
                && widget == this.bar.upcast_ref::<gtk4::Widget>()
                && this.auto_hide.borrow().is_visible()
            {
                let tier = OsdWidthTier::from_width(overlay.width());
                this.pending_tier.set(tier);
                if tier != this.width_tier.get() && this.resize_idle.borrow().is_none() {
                    let weak = Rc::downgrade(&this);
                    let id = glib::idle_add_local_once(move || {
                        if let Some(this) = weak.upgrade() {
                            this.resize_idle.borrow_mut().take();
                            if this.alive.get() && this.auto_hide.borrow().is_visible() {
                                this.apply_width_tier(this.pending_tier.get());
                            }
                        }
                    });
                    *this.resize_idle.borrow_mut() = Some(id);
                }
            }
            None
        });
        *self.position_handler.borrow_mut() = Some(id);
        let weak = Rc::downgrade(self);
        let id = overlay.connect_realize(move |_| {
            if let Some(this) = weak.upgrade()
                && this.alive.get()
            {
                this.bind_fullscreen();
            }
        });
        *self.realize_handler.borrow_mut() = Some(id);
        let weak = Rc::downgrade(self);
        let id = overlay.connect_unmap(move |_| {
            if let Some(this) = weak.upgrade() {
                this.clear_forward_press();
            }
        });
        *self.unmap_handler.borrow_mut() = Some(id);
        let weak = Rc::downgrade(self);
        self.prev_btn.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade()
                && this.alive.get()
            {
                this.trigger_episode_step(false);
            }
        });
        let weak = Rc::downgrade(self);
        self.play_btn.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade()
                && this.alive.get()
            {
                this.toggle_pause();
                this.notify_activity();
            }
        });
        let weak = Rc::downgrade(self);
        self.next_btn.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade()
                && this.alive.get()
            {
                this.trigger_episode_step(true);
            }
        });
        let weak = Rc::downgrade(self);
        self.refresh_btn.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade()
                && this.alive.get()
            {
                let refresh = this.on_live_refresh.borrow().clone();
                if let Some(refresh) = refresh {
                    refresh();
                }
            }
        });
        let weak = Rc::downgrade(self);
        let listener: crate::shortcuts::Listener = Rc::new(move |settings| {
            if let Some(this) = weak.upgrade()
                && this.auto_hide.borrow().is_visible()
            {
                this.sync_mode_tooltips(settings);
            }
        });
        crate::shortcuts::subscribe(&listener);
        *self.shortcut_listener.borrow_mut() = Some(listener);
        let weak = Rc::downgrade(self);
        self.window_fill_btn.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.toggle_window_fill();
            }
        });
        let weak = Rc::downgrade(self);
        self.fullscreen_btn.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade()
                && this.alive.get()
            {
                this.toggle_fullscreen();
            }
        });
        // Controllers and signal handlers live on widgets that Controls (or
        // the page holding it) also references. A strong `Rc<Self>` or a
        // strong overlay here would form a cycle that keeps the popped page
        // subtree — and through it the player — alive forever, so every
        // closure below captures weak references. These are user-interaction
        // callbacks, never per-frame: the upgrade cost is irrelevant.
        let motion = gtk4::EventControllerMotion::new();
        motion.set_propagation_phase(gtk4::PropagationPhase::Capture);
        {
            let this = Rc::downgrade(self);
            motion.connect_enter(move |_, x, y| {
                if let Some(this) = this.upgrade() {
                    this.last_pointer.set(Some((x, y)));
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            motion.connect_motion(move |_, x, y| {
                if let Some(this) = this.upgrade() {
                    let prev = this.last_pointer.get();
                    this.last_pointer.set(Some((x, y)));
                    if prev != Some((x, y)) {
                        this.notify_activity();
                    }
                }
            });
        }
        overlay.add_controller(motion);

        let click = gtk4::GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |_, n, x, y| {
            let Some(this) = weak.upgrade() else { return };
            let Some(overlay) = this.overlay.upgrade() else {
                return;
            };
            let last = this.last_click_toggle.get();
            let pending = this.cancel_picture_click();
            if !this.alive.get() || this.pointer_on_chrome(&overlay, x, y) {
                return;
            }
            match n {
                1 => {
                    this.picture_pressed.set(this.osd_hold.get() == 0);
                    // Preserve drafts and leave the sequence unclaimed for fullscreen.
                    if !overlay.has_focus() {
                        if overlay.is_focusable() {
                            overlay.grab_focus();
                        } else if let Some(window) = this.window() {
                            gtk4::prelude::GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
                        }
                    }
                }
                2 if this.osd_hold.get() == 0 => {
                    let interval = overlay.settings().gtk_double_click_time();
                    if !pending
                        && last.is_some_and(|t| {
                            t.elapsed() <= Duration::from_millis(interval.max(0) as u64)
                        })
                    {
                        this.toggle_pause();
                    }
                    this.toggle_fullscreen();
                }
                _ => {}
            }
        });
        let weak = Rc::downgrade(self);
        click.connect_released(move |_, n, x, y| {
            let Some(this) = weak.upgrade() else { return };
            let Some(overlay) = this.overlay.upgrade() else {
                return;
            };
            if !this.picture_pressed.replace(false)
                || n != 1
                || this.osd_hold.get() != 0
                || !this.alive.get()
                || !overlay.is_mapped()
                || !(0.0..f64::from(overlay.width())).contains(&x)
                || !(0.0..f64::from(overlay.height())).contains(&y)
                || this.pointer_on_chrome(&overlay, x, y)
            {
                return;
            }
            let delay = single_click_delay(overlay.settings().gtk_double_click_time());
            let weak = Rc::downgrade(&this);
            let id = glib::timeout_add_local_once(delay, move || {
                let Some(this) = weak.upgrade() else { return };
                this.click_timer.borrow_mut().take();
                if this.alive.get()
                    && this.osd_hold.get() == 0
                    && this.overlay.upgrade().is_some_and(|o| o.is_mapped())
                {
                    this.toggle_pause();
                    this.notify_activity();
                    this.last_click_toggle.set(Some(Instant::now()));
                }
            });
            *this.click_timer.borrow_mut() = Some(id);
        });
        overlay.add_controller(click);
        let weak = Rc::downgrade(self);
        overlay.connect_unmap(move |_| {
            if let Some(this) = weak.upgrade() {
                this.clear_forward_press();
                this.cancel_picture_click();
            }
        });

        // Secondary button only, so it never competes with the primary
        // gesture's double-click sequence.
        let context = gtk4::GestureClick::new();
        context.set_button(gdk::BUTTON_SECONDARY);
        {
            let this = Rc::downgrade(self);
            let overlay = overlay.downgrade();
            context.connect_pressed(move |gesture, n_press, x, y| {
                let (Some(this), Some(overlay)) = (this.upgrade(), overlay.upgrade()) else {
                    return;
                };
                this.cancel_picture_click();
                if !this.alive.get() || n_press != 1 {
                    return;
                }
                if this.pointer_on_chrome(&overlay, x, y) {
                    return;
                }
                // Bound before calling (widgets spec RefCell rule).
                let handler = this.on_context.borrow().clone();
                if let Some(f) = handler
                    && f(&overlay, x, y)
                {
                    gesture.set_state(gtk4::EventSequenceState::Claimed);
                }
            });
        }
        overlay.add_controller(context);

        let bar_motion = gtk4::EventControllerMotion::new();
        {
            let this = Rc::downgrade(self);
            bar_motion.connect_enter(move |_, _, _| {
                if let Some(this) = this.upgrade() {
                    this.hovering_bar.set(true);
                    this.sync_pinned();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            bar_motion.connect_leave(move |_| {
                if let Some(this) = this.upgrade() {
                    this.hovering_bar.set(false);
                    this.sync_pinned();
                }
            });
        }
        self.bar.add_controller(bar_motion);

        let top_motion = gtk4::EventControllerMotion::new();
        {
            let this = Rc::downgrade(self);
            top_motion.connect_enter(move |_, _, _| {
                if let Some(this) = this.upgrade()
                    && this.top.is_visible()
                {
                    this.hovering_top.set(true);
                    this.sync_pinned();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            top_motion.connect_leave(move |_| {
                if let Some(this) = this.upgrade() {
                    this.hovering_top.set(false);
                    this.sync_pinned();
                }
            });
        }
        self.top.add_controller(top_motion);

        // GtkRange's own gestures claim the press sequence, so a GestureClick
        // here gets `cancel` instead of `released` and `dragging` never clears.
        // A capture-phase legacy controller sees raw press/release regardless.
        let drag = gtk4::EventControllerLegacy::new();
        drag.set_propagation_phase(gtk4::PropagationPhase::Capture);
        {
            let this = Rc::downgrade(self);
            drag.connect_event(move |_, event| {
                let Some(this) = this.upgrade() else {
                    return glib::Propagation::Proceed;
                };
                if !this.alive.get() {
                    return glib::Propagation::Proceed;
                }
                let dragging = match event.event_type() {
                    gdk::EventType::ButtonPress | gdk::EventType::TouchBegin => true,
                    gdk::EventType::ButtonRelease | gdk::EventType::TouchEnd => false,
                    gdk::EventType::TouchCancel | gdk::EventType::GrabBroken => {
                        this.cancel_drag_seek();
                        false
                    }
                    _ => return glib::Propagation::Proceed,
                };
                this.set_dragging(dragging);
                glib::Propagation::Proceed
            });
        }
        self.scale.add_controller(drag);

        {
            let this = Rc::downgrade(self);
            self.scale.connect_change_value(move |_, _, value| {
                if let Some(this) = this.upgrade()
                    && this.alive.get()
                {
                    this.on_scale_change_value(value);
                }
                glib::Propagation::Proceed
            });
        }
    }

    fn set_dragging(self: &Rc<Self>, dragging: bool) {
        if self.dragging.replace(dragging) == dragging {
            return;
        }
        let cancelled = !dragging && !self.drag_seek.borrow().is_active();
        let seeked_away = if dragging {
            self.cancel_hold_speed();
            self.scale.add_css_class("bilinux-osd-dragging");
            let started_unpaused = !self.live
                && !self.paused.get()
                && (!self.player.get::<bool>("pause").unwrap_or(true)
                    || self.player.get::<bool>("eof-reached").unwrap_or(false));
            self.drag_started_unpaused.set(started_unpaused);
            self.pending_seek.set(None);
            self.drag_seek.borrow_mut().begin();
            false
        } else {
            self.scale.remove_css_class("bilinux-osd-dragging");
            self.finish_drag()
        };
        tracing::debug!(dragging, seeked_away, "seek bar drag state");
        self.chapter_ticks.set_dragging(dragging);
        self.heatmap.set_dragging(dragging);
        self.sync_pinned();
        if !dragging && self.alive.get() {
            if let Some(dm) = self.danmaku.borrow().as_ref() {
                dm.seek_settled();
            }
            // Also restore the native scale after a cancelled drag, even if
            // its last preview happened within the same displayed second.
            self.shown_pos.set(None);
            self.refresh_now();
        }
        // Bound first: the hook may restart or switch videos.
        let hook = self.on_drag.borrow().clone();
        if let Some(f) = hook {
            f(DragEvent {
                dragging,
                seeked_away,
                cancelled,
            });
        }
    }

    fn on_scale_change_value(self: &Rc<Self>, value: f64) {
        if self.dragging.get() {
            self.seek_drag(value);
        } else {
            self.seek_absolute(value);
        }
    }

    fn seek_drag(self: &Rc<Self>, value: f64) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.borrow().is_failed())
            || self.live
        {
            return;
        }
        let duration = self.player.get::<f64>("duration").ok();
        let target = osd::clamp_target(value, duration);
        if !self.drag_seek.borrow_mut().update(target) {
            return;
        }
        self.notify_activity();
        self.apply_timeline_display(target, duration);
        self.try_drag_preview();
    }

    fn try_drag_preview(&self) {
        if !self.alive.get()
            || !self.dragging.get()
            || self.live
            || self
                .session
                .as_ref()
                .is_some_and(|s| s.borrow().is_failed())
            || self.player.get::<bool>("seeking").unwrap_or(true)
        {
            return;
        }
        let Some(target) = self.drag_seek.borrow_mut().next_preview() else {
            return;
        };
        if !self.drag_paused.get() {
            if let Err(e) = self.player.set_pause(true) {
                self.drag_seek.borrow_mut().preview_failed();
                tracing::warn!(error = %e, "cannot pause for drag preview");
                return;
            }
            self.drag_paused.set(true);
            if let Some(dm) = self.danmaku.borrow().as_ref() {
                dm.set_playing(false);
            }
        }
        // PlaybackRestart drives the next preview, after a frame is ready.
        // Pointer motion replaces the pending target instead of interrupting
        // decoding or restarting audio for every move.
        if let Err(e) = self.player.seek(target, SeekMode::AbsoluteKeyframes) {
            self.drag_seek.borrow_mut().preview_failed();
            tracing::warn!(error = %e, "cannot seek (drag preview)");
        }
    }

    fn restore_drag_pause(&self, allow_resume: bool) {
        let resume = self.drag_started_unpaused.replace(false);
        self.drag_paused.set(false);
        if allow_resume
            && resume
            && !self.paused.get()
            && self.alive.get()
            && !self
                .session
                .as_ref()
                .is_some_and(|s| s.borrow().is_failed())
            && matches!(self.player.get::<bool>("pause"), Ok(true))
        {
            match self.player.set_pause(false) {
                Ok(()) => {
                    if let Some(dm) = self.danmaku.borrow().as_ref() {
                        dm.set_playing(true);
                    }
                }
                Err(e) => tracing::warn!(error = %e, "cannot resume after drag preview"),
            }
        }
    }

    /// Discards an uncommitted drag and ignores its remaining moves after a
    /// stream change (`restream`, quality switch, failure, or `teardown`).
    pub(crate) fn cancel_drag_seek(&self) {
        self.pending_seek.set(None);
        self.drag_seek.borrow_mut().reset();
        self.restore_drag_pause(!self.player.get::<bool>("eof-reached").unwrap_or(false));
    }

    /// Ends a seek-bar drag with one exact seek (unless already resting at EOF
    /// and the release target is still at the end), and clears any `keep-open`
    /// ghost pause if the drag started unpaused and returned away from EOF.
    fn finish_drag(self: &Rc<Self>) -> bool {
        let final_target = self.drag_seek.borrow_mut().release();
        if self.live
            || self
                .session
                .as_ref()
                .is_some_and(|s| s.borrow().is_failed())
        {
            self.restore_drag_pause(false);
            return false;
        }
        let duration = self.player.get::<f64>("duration").ok();
        let eof_reached = self.player.get::<bool>("eof-reached").unwrap_or(false);
        let away_from_eof = final_target.is_some_and(|t| osd::is_away_from_eof(t, duration));
        let mut seeked_away = false;
        if let Some(target) = final_target {
            let skip_redundant_eof_seek = eof_reached && !away_from_eof;
            if !skip_redundant_eof_seek {
                match self.player.seek(target, SeekMode::Absolute) {
                    Ok(()) => {
                        self.pending_seek
                            .set(Some(osd::PendingSeek::new(target, Instant::now())));
                        seeked_away = away_from_eof;
                        if let Some(session) = &self.session {
                            session.borrow_mut().last_pos = target;
                        }
                        if let Some(dm) = self.danmaku.borrow().as_ref() {
                            dm.seek_target(target, true);
                        }
                    }
                    Err(e) => {
                        tracing::warn!(error = %e, "cannot seek (drag release)");
                    }
                }
            } else if let Some(session) = &self.session {
                session.borrow_mut().last_pos = target;
            }
        }
        self.restore_drag_pause(seeked_away || !eof_reached);
        seeked_away
    }

    #[cfg(test)]
    pub(crate) fn test_set_dragging(self: &Rc<Self>, dragging: bool) {
        self.set_dragging(dragging);
    }

    #[cfg(test)]
    pub(crate) fn test_drag_to(self: &Rc<Self>, value: f64) {
        self.on_scale_change_value(value);
    }

    #[cfg(test)]
    pub(crate) fn test_show_osd(self: &Rc<Self>) {
        self.notify_activity();
    }

    #[cfg(test)]
    pub(crate) fn test_timeline_state(&self) -> (bool, Option<i64>, String, f64) {
        (
            self.auto_hide.borrow().is_visible(),
            self.shown_pos.get(),
            self.pos_label.label().to_string(),
            self.scale.value(),
        )
    }

    /// Returns whether a pending single click was suppressed.
    fn cancel_picture_click(&self) -> bool {
        self.picture_pressed.set(false);
        self.last_click_toggle.set(None);
        if let Some(id) = self.click_timer.borrow_mut().take() {
            id.remove();
            true
        } else {
            false
        }
    }

    fn pointer_on_chrome(&self, overlay: &gtk4::Overlay, x: f64, y: f64) -> bool {
        pointer_in_widget(overlay, &self.bar, x, y) || pointer_in_widget(overlay, &self.top, x, y)
    }

    fn notify_activity(self: &Rc<Self>) {
        if !self.alive.get() {
            return;
        }
        let became = self.auto_hide.borrow_mut().activity(Instant::now());
        if became {
            self.apply_visibility();
            self.schedule_hide(AutoHide::TIMEOUT);
        }
    }

    fn sync_pinned(&self) {
        let pinned = self.hovering_bar.get()
            || self.hovering_top.get()
            || self.dragging.get()
            || self.osd_hold.get() > 0;
        self.auto_hide
            .borrow_mut()
            .set_pinned(pinned, Instant::now());
    }

    fn apply_visibility(self: &Rc<Self>) {
        let visible = self.auto_hide.borrow().is_visible();
        if visible {
            self.bind_fullscreen();
            if let Some(overlay) = self.overlay.upgrade()
                && overlay.width() > 0
            {
                self.apply_width_tier(OsdWidthTier::from_width(overlay.width()));
            }
            self.sync_fullscreen_chrome();
            self.apply_state_label();
        }
        self.bar.set_visible(visible);
        self.sync_top_visibility();
        self.sync_video_cursor(visible);
        if visible {
            self.refresh_now();
            self.start_refresh_timer();
        } else {
            self.stop_refresh_timer();
            self.stop_hide_timer();
            self.pending_seek.set(None);
            self.shown_pos.set(None);
            self.shown_duration.set(None);
            self.shown_volume.set(None);
        }
    }

    fn apply_state_label(&self) {
        let quality = self.quality.borrow().clone();
        let status_text = osd::playing_text(self.paused.get(), &quality);
        let parts = osd::top_status_parts(
            self.paused.get(),
            &status_text,
            self.width_tier.get().narrow(),
        );
        visible(&self.chrome.quality_label, parts.quality);
        visible(&self.chrome.status_box, parts.group);
        visible(&self.chrome.status_sep, parts.group);
        if self.chrome.quality_label.label().as_str() != status_text {
            self.chrome.quality_label.set_label(&status_text);
        }
        let (icon, tip) = match (self.paused.get(), self.live) {
            (true, true) => (crate::icons::PLAY, "播放"),
            (false, true) => (crate::icons::PAUSE, "暂停"),
            (true, false) => (crate::icons::PLAY, "播放（空格）"),
            (false, false) => (crate::icons::PAUSE, "暂停（空格）"),
        };
        if self.play_btn.icon_name().as_deref() != Some(icon) {
            self.play_btn.set_icon_name(icon);
        }
        tooltip(&self.play_btn, tip);
    }

    fn start_refresh_timer(self: &Rc<Self>) {
        if self.refresh_id.borrow().is_some() {
            return;
        }
        let this = Rc::clone(self);
        let id = glib::timeout_add_local(Duration::from_secs(1), move || {
            this.refresh_now();
            glib::ControlFlow::Continue
        });
        *self.refresh_id.borrow_mut() = Some(id);
    }

    fn stop_refresh_timer(&self) {
        if let Some(id) = self.refresh_id.borrow_mut().take() {
            id.remove();
        }
    }

    fn schedule_hide(self: &Rc<Self>, delay: Duration) {
        self.stop_hide_timer();
        let this = Rc::clone(self);
        let id = glib::timeout_add_local(delay, move || {
            this.hide_id.borrow_mut().take();
            // Drop the RefMut before apply_visibility/schedule_hide: a `match`
            // scrutinee keeps temporaries alive for the whole match, and both
            // arms touch `auto_hide` or would nest another hide timer.
            let poll = this.auto_hide.borrow_mut().poll(Instant::now());
            match poll {
                Poll::Hide => this.apply_visibility(),
                Poll::Recheck(remaining) => this.schedule_hide(remaining),
            }
            glib::ControlFlow::Break
        });
        *self.hide_id.borrow_mut() = Some(id);
    }

    fn stop_hide_timer(&self) {
        if let Some(id) = self.hide_id.borrow_mut().take() {
            id.remove();
        }
    }

    fn refresh_now(&self) {
        if !self.auto_hide.borrow().is_visible() {
            return;
        }
        if !self.live {
            self.refresh_timeline();
        }

        let vol = self.player.get::<f64>("volume").unwrap_or(0.0);
        let mute = self.player.get::<bool>("mute").unwrap_or(false);
        let vol_i = if vol.is_finite() {
            vol.round() as i64
        } else {
            0
        };
        if self.shown_volume.get() != Some((vol_i, mute)) {
            self.shown_volume.set(Some((vol_i, mute)));
            if let Some(vol) = self.volume_menu.borrow().as_ref() {
                vol.sync(vol_i, mute);
            }
        }
    }

    /// Time label and seek bar (VOD / file only).
    fn refresh_timeline(&self) {
        let live_pos = self.player.get::<f64>("time-pos").unwrap_or(0.0);
        let duration = self.player.get::<f64>("duration").ok();
        let pos = if let Some(pending) = self.pending_seek.get() {
            let seeking = self.player.get::<bool>("seeking").unwrap_or(false);
            let (resolved, next) = pending.resolve(live_pos, seeking, Instant::now());
            self.pending_seek.set(next);
            resolved
        } else {
            live_pos
        };
        self.apply_timeline_display(pos, duration);
    }

    /// Write timeline labels, seek scale, and chapter ticks using integer-second
    /// deduplication so unchanged seconds perform zero GTK writes.
    fn apply_timeline_display(&self, pos: f64, duration: Option<f64>) {
        self.heatmap.sync_duration(duration);
        let pos = if self.dragging.get() {
            self.drag_seek.borrow().target().unwrap_or(pos)
        } else {
            pos
        };
        let pos_sec = if pos.is_finite() && pos >= 0.0 {
            pos as i64
        } else {
            0
        };
        let dur_sec = duration
            .filter(|d| d.is_finite() && *d >= 0.0)
            .map(|d| d as i64);

        if self.shown_pos.get() != Some(pos_sec) || self.shown_duration.get() != dur_sec {
            let pos_changed = self.shown_pos.get() != Some(pos_sec);
            let duration_changed = self.shown_duration.get() != dur_sec;
            self.shown_pos.set(Some(pos_sec));
            self.shown_duration.set(dur_sec);
            if pos_changed {
                let text = osd::format_time(pos);
                if self.pos_label.label().as_str() != text {
                    self.pos_label.set_label(&text);
                }
            }
            if duration_changed {
                let text = format_time_or_zero(duration);
                if self.dur_label.label().as_str() != text {
                    self.dur_label.set_label(&text);
                }
                let chars = osd::time_width_chars(duration.unwrap_or(0.0));
                for label in [&self.pos_label, &self.dur_label] {
                    if label.width_chars() != chars {
                        label.set_width_chars(chars);
                        label.set_max_width_chars(chars);
                    }
                }
            }
            if !self.dragging.get() {
                if let Some(d) = duration.filter(|d| d.is_finite() && *d > 0.0) {
                    if duration_changed {
                        self.scale.set_range(0.0, d);
                    }
                    let value = osd::clamp_target(pos, Some(d));
                    if self.scale.value() != value {
                        self.scale.set_value(value);
                    }
                } else if pos == 0.0 && self.scale.value() != 0.0 {
                    self.scale.set_value(0.0);
                }
            }
        }
        let active_pos = if self.dragging.get() {
            self.shown_pos.get().map_or(pos, |s| s as f64)
        } else {
            pos
        };
        self.sync_chapter_progress(active_pos, duration);
    }

    /// Reconcile the timeline immediately when mpv reports `PlaybackRestart`.
    /// Outside an active drag, hidden OSD does no property reads or GTK writes.
    pub(crate) fn on_playback_restart(&self) {
        if !self.alive.get() || self.live {
            return;
        }
        if self.dragging.get() {
            if !self.player.get::<bool>("seeking").unwrap_or(true) {
                self.drag_seek.borrow_mut().preview_ready();
                self.try_drag_preview();
            }
            return;
        }
        if !self.auto_hide.borrow().is_visible() {
            self.pending_seek.set(None);
            return;
        }
        if !self.player.get::<bool>("seeking").unwrap_or(false) {
            self.pending_seek.set(None);
        }
        if !self.dragging.get() {
            self.refresh_timeline();
        }
    }

    pub(crate) fn on_seeking(&self) {
        self.drag_seek.borrow_mut().on_seeking();
    }

    pub(crate) fn is_seek_dragging(&self) -> bool {
        self.dragging.get()
    }

    fn seek_by(self: &Rc<Self>, delta: f64) {
        let pos = match self
            .pending_seek
            .get()
            .and_then(|p| p.active_target(Instant::now()))
        {
            Some(p) => p,
            None => match self.player.get::<f64>("time-pos") {
                Ok(p) => p,
                Err(e) => {
                    tracing::warn!(error = %e, "cannot read time-pos");
                    return;
                }
            },
        };
        let duration = self.player.get::<f64>("duration").ok();
        let target = osd::clamp_target(pos + delta, duration);
        self.seek_absolute(target);
    }

    pub(crate) fn seek_absolute(self: &Rc<Self>, value: f64) {
        if self
            .session
            .as_ref()
            .is_some_and(|s| s.borrow().is_failed())
        {
            return;
        }
        if self.live {
            return;
        }
        let duration = self.player.get::<f64>("duration").ok();
        let was_at_eof = self.player.get::<bool>("eof-reached").unwrap_or(false);
        let target = osd::clamp_target(value, duration);
        if let Err(e) = self.player.seek(target, SeekMode::Absolute) {
            tracing::warn!(error = %e, "cannot seek");
            return;
        }
        self.pending_seek
            .set(Some(osd::PendingSeek::new(target, Instant::now())));
        if let Some(session) = &self.session {
            session.borrow_mut().last_pos = target;
        }
        if was_at_eof
            && !self.paused.get()
            && osd::is_away_from_eof(target, duration)
            && matches!(self.player.get::<bool>("pause"), Ok(true))
        {
            self.unpause("seek-leave-eof");
        }
        // Request the target's danmaku segment alongside mpv's seek rather
        // than after `PlaybackRestart`; debounced while the bar is held.
        if let Some(dm) = self.danmaku.borrow().as_ref() {
            dm.seek_target(target, !self.dragging.get());
        }
        self.notify_activity();
        self.refresh_now();
    }

    fn set_volume_level(self: &Rc<Self>, value: f64) {
        if !value.is_finite() {
            return;
        }
        let target = value.clamp(0.0, 100.0).round();
        let target_i = target as i64;
        let muted = self.player.get::<bool>("mute").unwrap_or(false);
        if self.shown_volume.get() == Some((target_i, muted)) && !(target_i > 0 && muted) {
            return;
        }
        if let Err(e) = self.player.set_volume(target) {
            tracing::warn!(error = %e, "cannot set volume");
            return;
        }
        if target_i > 0
            && muted
            && let Err(e) = self.player.set_mute(false)
        {
            tracing::warn!(error = %e, "cannot unmute");
        }
        self.notify_activity();
        self.refresh_now();
    }

    fn adjust_volume(self: &Rc<Self>, delta: f64) {
        let current = match self.player.get::<f64>("volume") {
            Ok(v) => v,
            Err(e) => {
                tracing::warn!(error = %e, "cannot read volume");
                return;
            }
        };
        let next = osd::step_volume(current, delta);
        if let Err(e) = self.player.set_volume(next) {
            tracing::warn!(error = %e, "cannot set volume");
            return;
        }
        let muted = self.player.get::<bool>("mute").unwrap_or(false);
        if delta > 0.0
            && next > 0.0
            && muted
            && let Err(e) = self.player.set_mute(false)
        {
            tracing::warn!(error = %e, "cannot unmute");
        }
        self.notify_activity();
        self.refresh_now();
    }

    fn toggle_mute(self: &Rc<Self>) {
        let muted = match self.player.get::<bool>("mute") {
            Ok(m) => m,
            Err(e) => {
                tracing::warn!(error = %e, "cannot read mute");
                return;
            }
        };
        if let Err(e) = self.player.set_mute(!muted) {
            tracing::warn!(error = %e, "cannot set mute");
            return;
        }
        self.notify_activity();
        self.refresh_now();
    }

    fn toggle_fullscreen(&self) {
        let Some(window) = self.window() else {
            return;
        };
        #[cfg(test)]
        tests::FULLSCREEN_REQUESTS.with(|n| n.set(n.get() + 1));
        if self.fullscreen.get() {
            self.reset_window_fill();
            window.unfullscreen();
        } else {
            window.fullscreen();
        }
    }

    fn window(&self) -> Option<gtk4::Window> {
        self.overlay
            .upgrade()?
            .root()
            .and_then(|root| root.downcast::<gtk4::Window>().ok())
    }
}

fn single_click_delay(double_click_ms: i32) -> Duration {
    Duration::from_millis(double_click_ms.clamp(150, 220) as u64)
}

fn pointer_in_widget(
    overlay: &gtk4::Overlay,
    widget: &impl IsA<gtk4::Widget>,
    x: f64,
    y: f64,
) -> bool {
    if !widget.is_visible() {
        return false;
    }
    let Some(bounds) = widget.compute_bounds(overlay) else {
        return false;
    };
    let x = x as f32;
    let y = y as f32;
    x >= bounds.x()
        && x <= bounds.x() + bounds.width()
        && y >= bounds.y()
        && y <= bounds.y() + bounds.height()
}

fn format_time_or_zero(duration: Option<f64>) -> String {
    osd::format_time(duration.unwrap_or(0.0))
}

fn set_css_class(w: &impl IsA<gtk4::Widget>, class: &str, on: bool) {
    if w.has_css_class(class) != on {
        if on {
            w.add_css_class(class);
        } else {
            w.remove_css_class(class);
        }
    }
}

fn osd_separator() -> gtk4::Separator {
    gtk4::Separator::builder()
        .orientation(gtk4::Orientation::Vertical)
        .height_request(20)
        .valign(gtk4::Align::Center)
        .css_classes(["bilinux-osd-vsep"])
        .build()
}

/// Wrap a popover's child in a focusable `GtkStack` (no transition) so
/// `GtkPopover::grab_focus` succeeds even when every interactive control inside
/// stays non-focusable. GTK 4.24 `gtk_popover_show` otherwise passes a NULL
/// root focus straight into `gtk_widget_is_ancestor` and emits a
/// `Gtk-CRITICAL` whenever an autohide popover opens with no window focus.
pub(crate) fn popover_focus_host(child: &impl IsA<gtk4::Widget>) -> gtk4::Stack {
    let host = gtk4::Stack::builder()
        .hhomogeneous(false)
        .vhomogeneous(false)
        .focusable(true)
        .transition_type(gtk4::StackTransitionType::None)
        .build();
    host.add_child(child);
    host
}

/// Drop window focus if it still points at or inside a closing/unmapped
/// popover (including the focus host stack or an entry inside it).
pub(crate) fn release_popover_focus(popover: &gtk4::Popover) {
    let Some(window) = popover.root().and_downcast::<gtk4::Window>() else {
        return;
    };
    let inside = gtk4::prelude::GtkWindowExt::focus(&window).is_some_and(|focus| {
        focus == *popover.upcast_ref::<gtk4::Widget>() || focus.is_ancestor(popover)
    });
    if inside {
        gtk4::prelude::GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
    }
}

fn visible(widget: &impl IsA<gtk4::Widget>, value: bool) {
    if widget.get_visible() != value {
        widget.set_visible(value);
    }
}

fn tooltip(widget: &impl IsA<gtk4::Widget>, text: &str) {
    if widget.tooltip_text().as_deref() != Some(text) {
        widget.set_tooltip_text(Some(text));
    }
}

#[cfg(test)]
pub(crate) fn osd_test_controls(live: bool) -> (Rc<Controls>, gtk4::Window, Rc<DanmakuLayer>) {
    osd_test_controls_with_header(live, false)
}

#[cfg(test)]
pub(crate) fn osd_test_controls_with_header(
    live: bool,
    has_external_header: bool,
) -> (Rc<Controls>, gtk4::Window, Rc<DanmakuLayer>) {
    let config = std::path::PathBuf::from(
        std::env::var_os("BILINUX_CONFIG_DIR").expect("isolated config required"),
    );
    assert!(
        config.starts_with(std::env::temp_dir()),
        "tests must not use a real profile"
    );
    crate::pin_c_numeric_locale();
    let player = Player::new(&player::PlayerOptions {
        hwdec: "no".into(),
        extra: vec![
            ("vo".into(), "null".into()),
            ("ao".into(), "null".into()),
            ("config".into(), "no".into()),
            ("load-scripts".into(), "no".into()),
        ],
        ..Default::default()
    })
    .expect("headless player");
    let overlay = gtk4::Overlay::new();
    let video = gtk4::Box::new(gtk4::Orientation::Vertical, 0).upcast::<gtk4::Widget>();
    overlay.set_child(Some(&video));
    let chrome = crate::pages::player::osd_test_chrome();
    overlay.add_overlay(&chrome.top);
    let controls = Controls::attach(
        &overlay,
        &video,
        chrome,
        player.clone(),
        Rc::new(RefCell::new("1080P · AVC".into())),
        if live {
            ControlsMode::Live
        } else {
            ControlsMode::Vod(None)
        },
        has_external_header,
    );
    let plan = crate::danmaku_layer::resolve(
        crate::danmaku_settings::RenderMode::Compat,
        crate::danmaku_layer::EnvRender::Unset,
        crate::VideoPath::GlArea,
        false,
        || Ok(()),
    );
    // Empty file source: no networking, WS worker, video decoding or automatic send.
    let layer = DanmakuLayer::new(
        player,
        Arc::new(crate::stats::Stats::default()),
        crate::danmaku_layer::DanmakuSource::File(Vec::new()),
        plan,
    );
    let window = gtk4::Window::builder()
        .child(&overlay)
        .default_width(1400)
        .default_height(420)
        .build();
    crate::app_window::reset_stale_focus_chain(&window);
    (controls, window, layer)
}

fn is_capture_pause_key(
    bound: Option<crate::shortcuts::KeyChord>,
    key: gdk::Key,
    mods: gdk::ModifierType,
    editable_focused: bool,
    popover_focused: bool,
) -> bool {
    let Some(bound) = bound else {
        return false;
    };
    !editable_focused
        && !popover_focused
        && crate::shortcuts::KeyChord::normalize(key, mods) == Some(bound)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pump() {
        let ctx = glib::MainContext::default();
        while ctx.iteration(false) {}
    }

    // Bare Xvfb does not have a window manager to acknowledge fullscreen.
    thread_local! {
        pub(super) static FULLSCREEN_REQUESTS: Cell<u32> = const {Cell::new(0)};
    }

    #[test]
    #[ignore = "Xvfb with isolated config"]
    fn watching_count_width_tiers_widget_check() {
        if crate::pages::settings::tests::isolate_widget_test(
            "controls::tests::watching_count_width_tiers_widget_check",
        ) {
            return;
        }
        gtk4::test_synced(|| {
            libadwaita::init().unwrap();
            let (c, window, _layer) = osd_test_controls_with_header(false, true);
            window.present();
            pump();
            assert!(!c.chrome.watching_label.get_visible());
            let changes = Rc::new(Cell::new(0));
            let observed = changes.clone();
            c.chrome
                .watching_label
                .connect_label_notify(move |_| observed.set(observed.get() + 1));
            c.set_watching_count(Some("128 人在看"));
            c.set_watching_count(Some("128 人在看"));
            assert_eq!(changes.get(), 1);
            for width in [200, 379, 380, 559, 560, 719, 720, 1279, 1280] {
                c.width_tier.set(OsdWidthTier::from_width(width));
                c.sync_width_layout();
                assert_eq!(
                    c.chrome.watching_label.get_visible(),
                    width >= 560,
                    "width {width}"
                );
            }
            c.width_tier.set(OsdWidthTier::Wide);
            c.sync_width_layout();
            c.notify_activity();
            assert!(
                !c.top.get_visible(),
                "normal detail layout uses the external header"
            );
            assert!(!c.chrome.watching_label.is_visible());
            c.toggle_window_fill();
            assert!(c.top.get_visible());
            assert!(c.chrome.watching_label.is_visible());
            c.fullscreen_changed(true);
            assert!(c.top.get_visible());
            assert!(c.chrome.watching_label.is_visible());
            c.set_watching_count(None);
            assert!(!c.chrome.watching_label.get_visible());
            c.set_watching_count(Some(" "));
            assert!(!c.chrome.watching_label.get_visible());
            c.teardown();
            window.destroy();
            for live in [false, true] {
                let (c, window, _layer) = osd_test_controls(live);
                c.width_tier.set(OsdWidthTier::Wide);
                c.sync_width_layout();
                c.notify_activity();
                assert!(
                    !c.chrome.watching_label.get_visible(),
                    "Live and CLI default to None"
                );
                c.teardown();
                window.destroy();
            }
        });
    }

    fn pending_hold(c: &Controls) -> glib::Source {
        let press = c.forward_press.borrow();
        let Some((_, ForwardPress::Pending(timer))) = press.as_ref() else {
            panic!("expected a pending hold");
        };
        glib::MainContext::default()
            .find_source_by_id(timer)
            .unwrap()
    }

    #[test]
    #[ignore = "Xvfb with isolated config"]
    fn hold_speed_seek_and_repeat() {
        use crate::pages::settings::tests::{isolate_widget_test, settle};
        if isolate_widget_test("controls::tests::hold_speed_seek_and_repeat") {
            return;
        }
        gtk4::init().unwrap();
        libadwaita::init().unwrap();
        let (c, window, layer) = osd_test_controls(false);
        let media = crate::config::config_dir().join("seek.wav");
        crate::vod::page_tests::silent_wav(&media);
        c.player.load(media.to_str().unwrap()).unwrap();
        window.present();
        for _ in 0..100 {
            settle(10);
            if c.player.get::<f64>("time-pos").is_ok() {
                break;
            }
        }
        assert!(c.player.get::<f64>("time-pos").is_ok());
        let mods = gdk::ModifierType::empty();
        let press = || assert_eq!(c.on_key(gdk::Key::Right, mods), glib::Propagation::Stop);
        let release = || c.on_key_released(gdk::Key::Right, mods);
        let target = || c.pending_seek.get().unwrap().target();

        // Start from an exact optimistic position despite the running audio clock.
        c.pending_seek
            .set(Some(osd::PendingSeek::new(1.0, Instant::now())));
        press();
        let timer = pending_hold(&c);
        press();
        c.on_key_released(gdk::Key::Left, mods);
        assert!(!timer.is_destroyed());
        assert_eq!(target(), 1.0);
        release();
        assert!(timer.is_destroyed());
        assert_eq!(target(), 6.0);
        release();
        assert_eq!(target(), 6.0);

        c.toggle_pause();
        press();
        assert_eq!(target(), 11.0);
        assert!(c.forward_press.borrow().is_none());
        release();
        c.toggle_pause();
        playback_mode::update(|s| s.hold_speed = HoldSpeed::Off).unwrap();
        press();
        assert_eq!(target(), 16.0);
        press();
        release();
        assert_eq!(target(), 21.0);
        playback_mode::update(|s| s.hold_speed = HoldSpeed::X2_5).unwrap();
        press();
        let timer = pending_hold(&c);
        c.cancel_hold_speed();
        assert!(timer.is_destroyed());
        press();
        release();
        assert_eq!(target(), 21.0);

        press();
        let timer = pending_hold(&c);
        c.teardown();
        assert!(timer.is_destroyed());
        assert!(c.forward_press.borrow().is_none());
        layer.teardown();
        window.destroy();

        let (live, window, layer) = osd_test_controls(true);
        assert_eq!(live.on_key(gdk::Key::Right, mods), glib::Propagation::Stop);
        assert!(live.forward_press.borrow().is_none());
        live.teardown();
        layer.teardown();
        window.destroy();
    }

    #[test]
    #[ignore = "Xvfb with isolated config"]
    fn hold_speed_rate_cover_and_cancellation() {
        use crate::pages::settings::tests::{isolate_widget_test, settle};
        use crate::shortcuts::{self, KeyChord, ShortcutAction};
        if isolate_widget_test("controls::tests::hold_speed_rate_cover_and_cancellation") {
            return;
        }
        gtk4::init().unwrap();
        libadwaita::init().unwrap();
        crate::theme::install();
        let (c, window, layer) = osd_test_controls(false);
        window.present();
        settle(80);
        c.set_danmaku(layer.clone());
        c.add_speed_menu(Rc::new(|_| {}));
        playback_mode::update(|s| s.speed = Speed::from_value(1.25).unwrap()).unwrap();
        let preset = Speed::from_value(1.5).unwrap();
        c.apply_tab_speed(preset);
        let saved = || std::fs::read(playback_mode::settings_path()).unwrap();
        let before = saved();
        let covered = Rc::new(Cell::new(false));
        let sink = covered.clone();
        c.on_osd_visible(move |visible| sink.set(visible));
        let mods = gdk::ModifierType::empty();
        let rate = || c.player.get::<f64>("speed").unwrap();
        let press = || assert_eq!(c.on_key(gdk::Key::Right, mods), glib::Propagation::Stop);
        let release = || c.on_key_released(gdk::Key::Right, mods);
        let wait = || settle(HOLD_SPEED_DELAY.as_millis() as u64 + 40);
        let boost = || {
            press();
            let timer = pending_hold(&c);
            wait();
            assert!(timer.is_destroyed());
            assert_eq!(rate(), 3.0);
        };

        c.hide_now();
        assert!(!covered.get());
        boost();
        assert_eq!(c.current_speed(), Some(preset));
        assert_eq!(playback_mode::settings().speed.value(), 1.25);
        assert!(covered.get() && c.hold_hint.is_visible());
        assert!(!c.hold_hint.can_target());
        assert_eq!(c.hold_hint.label(), "3.0× 倍速播放中");
        assert!(!c.bar.is_visible() && c.refresh_id.borrow().is_none());
        // The headless video stand-in stays static. The hint must do the same.
        settle(200);
        // Padding from player.rs CSS must survive `.bilinux-osd` cascade
        // (height/width measure the content box; compute_bounds includes padding).
        let hint_bounds = c
            .hold_hint
            .compute_bounds(&c.overlay.upgrade().unwrap())
            .expect("hold_hint bounds");
        assert!(
            hint_bounds.height() >= c.hold_hint.height() as f32 + 12.0
                && hint_bounds.width() >= c.hold_hint.width() as f32 + 28.0,
            "hold_hint border box ({}x{}) should include rounded-rect padding over content ({}x{})",
            hint_bounds.width(),
            hint_bounds.height(),
            c.hold_hint.width(),
            c.hold_hint.height()
        );
        let paints = Rc::new(Cell::new(0));
        let count = paints.clone();
        let clock = window.frame_clock().unwrap();
        let handler = clock.connect_after_paint(move |_| count.set(count.get() + 1));
        settle(250);
        clock.disconnect(handler);
        assert_eq!(paints.get(), 0);
        press();
        assert_eq!(rate(), 3.0);
        release();
        assert_eq!(rate(), 1.5);
        assert!(!covered.get() && !c.hold_hint.is_visible());
        assert_eq!(saved(), before);

        c.apply_media_rate(1.37);
        boost();
        c.notify_activity();
        release();
        assert!(covered.get() && c.bar.is_visible());
        assert_eq!(rate(), 1.37);
        assert_eq!(saved(), before);
        boost();
        c.apply_media_rate(1.61);
        release();
        assert_eq!(rate(), 1.61);
        boost();
        c.apply_tab_speed(preset);
        release();
        assert_eq!(rate(), 1.5);
        boost();
        playback_mode::update(|s| s.speed = Speed::NORMAL).unwrap();
        release();
        assert_eq!(rate(), 1.0);

        boost();
        c.on_capture_key(gdk::Key::space, mods);
        assert_eq!(rate(), 1.0);
        assert!(c.is_paused());
        release();
        c.toggle_pause();
        boost();
        c.hold_osd(true);
        assert_eq!(rate(), 1.0);
        c.hold_osd(false);
        release();
        boost();
        playback_mode::update(|s| s.hold_speed = HoldSpeed::Off).unwrap();
        assert_eq!(rate(), 1.0);
        release();
        playback_mode::update(|s| s.hold_speed = HoldSpeed::X3_0).unwrap();
        boost();
        let entry = gtk4::Entry::new();
        let overlay = c.overlay.upgrade().unwrap();
        overlay.add_overlay(&entry);
        entry.grab_focus();
        assert!(c.editable_focused());
        assert_eq!(rate(), 1.0);
        release();
        assert_eq!(c.on_key(gdk::Key::Right, mods), glib::Propagation::Proceed);
        gtk4::prelude::GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
        overlay.remove_overlay(&entry);
        assert!(!c.editable_focused());
        boost();
        let other = gtk4::Window::new();
        other.present();
        settle(80);
        assert!(!window.is_active());
        window.notify("is-active");
        assert_eq!(rate(), 1.0);
        assert!(c.forward_press.borrow().is_none());
        other.destroy();
        window.present();
        settle(80);
        boost();
        window.set_visible(false);
        assert_eq!(rate(), 1.0);
        assert!(c.forward_press.borrow().is_none());
        window.present();
        settle(80);

        let shifted = gdk::ModifierType::SHIFT_MASK;
        shortcuts::set_binding(
            ShortcutAction::SeekForwardShort,
            KeyChord::normalize(gdk::Key::J, shifted),
        )
        .unwrap();
        playback_mode::update(|s| s.hold_speed = HoldSpeed::X4_0).unwrap();
        let rebound = || {
            assert_eq!(c.on_key(gdk::Key::J, shifted), glib::Propagation::Stop);
            wait();
            assert_eq!(rate(), 4.0);
        };
        rebound();
        c.on_key_released(gdk::Key::Shift_L, mods);
        assert_eq!(rate(), 4.0);
        c.on_key_released(gdk::Key::j, mods);
        assert_eq!(rate(), 1.0);
        rebound();
        c.clear_hold_speed();
        assert_eq!(rate(), 1.0);
        assert!(c.forward_press.borrow().is_none());
        assert_eq!(
            c.on_capture_key(gdk::Key::J, shifted),
            glib::Propagation::Proceed
        );
        rebound();
        c.teardown();
        assert_eq!(rate(), 1.0);
        assert!(!c.hold_hint.is_visible());
        assert!(c.forward_press.borrow().is_none());
        assert!(c.unmap_handler.borrow().is_none());
        layer.teardown();
        window.destroy();
    }

    #[test]
    fn picture_click_delay_is_bounded() {
        for (interval, delay) in [(100, 150), (180, 180), (400, 220)] {
            assert_eq!(single_click_delay(interval), Duration::from_millis(delay));
        }
    }

    #[test]
    #[ignore = "Xvfb with isolated config"]
    fn picture_click_pause_fullscreen_and_cancellation() {
        use crate::pages::settings::tests::settle;
        gtk4::test_synced(|| {
            libadwaita::init().unwrap();
            let (c, window, _layer) = osd_test_controls(false);
            window.present();
            settle(100);
            let overlay = c.overlay.upgrade().unwrap();
            let controllers = overlay.observe_controllers();
            let gesture = |button| {
                let found: Vec<_> = (0..controllers.n_items())
                    .filter_map(|i| controllers.item(i).and_downcast::<gtk4::GestureClick>())
                    .filter(|g| g.button() == button)
                    .collect();
                assert_eq!(found.len(), 1);
                found[0].clone()
            };
            let primary = gesture(gdk::BUTTON_PRIMARY);
            let secondary = gesture(gdk::BUTTON_SECONDARY);
            let press = |n: i32, y: f64| primary.emit_by_name::<()>("pressed", &[&n, &80f64, &y]);
            let release = |y: f64| primary.emit_by_name::<()>("released", &[&1i32, &80f64, &y]);
            let single = || {
                press(1, 180.);
                release(180.);
            };
            let pause = || c.player.get::<bool>("pause").unwrap();
            let initial = pause();
            let toggles = Rc::new(Cell::new(0));
            let count = toggles.clone();
            c.set_on_user_pause(Some(Rc::new(move |_| count.set(count.get() + 1))));
            let requests = || FULLSCREEN_REQUESTS.with(Cell::get);
            let start = requests();
            single();
            assert!(c.click_timer.borrow().is_some());
            press(2, 180.);
            settle(270);
            assert_eq!(requests(), start + 1);
            assert_eq!(toggles.get(), 0);
            assert_eq!(pause(), initial);

            c.hide_now();
            single();
            settle(270);
            assert!(c.bar.is_visible());
            assert_eq!(pause(), !initial);
            press(2, 180.);
            assert_eq!(requests(), start + 2);
            assert_eq!(pause(), initial);
            assert_eq!(toggles.get(), 2);
            settle(60);
            for y in [10., f64::from(overlay.height() - 10)] {
                assert!(c.pointer_on_chrome(&overlay, 80., y));
                press(1, y);
                release(y);
                assert!(c.click_timer.borrow().is_none());
            }
            press(1, 180.);
            release(-1.);
            assert!(c.click_timer.borrow().is_none());
            c.hold_osd(true);
            press(1, 180.);
            c.hold_osd(false);
            release(180.);
            assert!(c.click_timer.borrow().is_none());
            single();
            press(3, 180.);
            assert!(c.click_timer.borrow().is_none());
            single();
            secondary.emit_by_name::<()>("pressed", &[&1i32, &80f64, &180f64]);
            assert!(c.click_timer.borrow().is_none());
            single();
            window.set_visible(false);
            assert!(c.click_timer.borrow().is_none());
            window.present();
            settle(100);
            single();
            assert!(c.click_timer.borrow().is_some());
            c.teardown();
            assert!(c.click_timer.borrow().is_none());
            settle(270);
            assert_eq!(toggles.get(), 2);
            assert_eq!(pause(), initial);
            window.destroy();
        });
    }

    #[test]
    #[ignore = "Xvfb with isolated config"]
    fn window_fill_controls_transitions() {
        if crate::pages::settings::tests::isolate_widget_test(
            "controls::tests::window_fill_controls_transitions",
        ) {
            return;
        }
        gtk4::test_synced(|| {
            use crate::shortcuts::{self, KeyChord, ShortcutAction};
            libadwaita::init().unwrap();
            let (c, window, layer) = osd_test_controls_with_header(false, true);
            let events = Rc::new(RefCell::new(Vec::new()));
            let log = events.clone();
            c.bind_expansion(
                window.clone(),
                Rc::new(move |expanded| log.borrow_mut().push(expanded)),
            );
            c.set_on_fit(Rc::new(|_| true));
            window.present();
            pump();
            let key = |k| {
                assert_eq!(
                    c.on_key(k, gdk::ModifierType::empty()),
                    glib::Propagation::Stop
                )
            };
            let requests = FULLSCREEN_REQUESTS.get();
            key(gdk::Key::t);
            assert!(!c.bar.is_visible());
            assert_eq!(FULLSCREEN_REQUESTS.get(), requests);
            c.notify_activity();
            assert!(c.top.is_visible() && c.window_fill_btn.is_visible());
            assert!(!c.bar.has_css_class("bilinux-osd-fullscreen"));
            assert_eq!(
                c.chrome
                    .back_btn
                    .as_ref()
                    .unwrap()
                    .tooltip_text()
                    .as_deref(),
                Some("退出铺满窗口并返回")
            );
            assert_eq!(
                c.window_fill_btn.icon_name().as_deref(),
                Some(crate::icons::WINDOW_FILL_EXIT)
            );
            assert_eq!(
                c.window_fill_btn.tooltip_text().as_deref(),
                Some("退出铺满窗口（t）")
            );
            assert!(
                !c.more_entries()
                    .iter()
                    .any(|e| matches!(e, MoreEntry::Fit(_)))
            );
            // Simulate compositor acknowledgements independently of the requests.
            key(gdk::Key::f);
            assert_eq!(FULLSCREEN_REQUESTS.get(), requests + 1);
            c.fullscreen_changed(true);
            assert!(c.bar.has_css_class("bilinux-osd-fullscreen"));
            assert_eq!(
                c.chrome
                    .back_btn
                    .as_ref()
                    .unwrap()
                    .tooltip_text()
                    .as_deref(),
                Some("退出全屏并返回")
            );
            c.window_fill_btn.emit_clicked();
            c.fullscreen_changed(false);
            assert!(c.top.is_visible() && !c.top.has_css_class("bilinux-osd-fullscreen"));
            assert_eq!(*events.borrow(), [false, true]);
            key(gdk::Key::Escape);
            assert!(!c.top.is_visible());
            assert!(
                c.more_entries()
                    .iter()
                    .any(|e| matches!(e, MoreEntry::Fit(_)))
            );
            c.window_fill_btn.emit_clicked();
            c.fullscreen_changed(true);
            key(gdk::Key::f);
            c.fullscreen_changed(false);
            assert_eq!(*events.borrow(), [false, true, false, true, false]);
            assert!(!c.expanded());
            shortcuts::set_binding(
                ShortcutAction::ToggleWindowFill,
                KeyChord::normalize(gdk::Key::y, gdk::ModifierType::empty()),
            )
            .unwrap();
            assert_eq!(
                c.window_fill_btn.tooltip_text().as_deref(),
                Some("铺满窗口（Y）")
            );
            key(gdk::Key::y);
            c.apply_width_tier(OsdWidthTier::Portrait);
            let more = c.test_more();
            more.button.popup();
            assert!(more.test_main_row_state("退出铺满窗口").is_some());
            key(gdk::Key::Escape);
            assert!(c.expanded() && !more.is_open());
            key(gdk::Key::y);
            assert!(!c.expanded());
            c.teardown();
            layer.teardown();
            window.destroy();

            let (cli, window, layer) = osd_test_controls(false);
            cli.notify_activity();
            assert!(!cli.window_fill_btn.is_visible());
            cli.apply_width_tier(OsdWidthTier::Portrait);
            assert!(
                !cli.more_entries()
                    .iter()
                    .any(|e| matches!(e, MoreEntry::WindowFill(_)))
            );
            assert_eq!(
                cli.on_key(gdk::Key::y, gdk::ModifierType::empty()),
                glib::Propagation::Proceed
            );
            cli.teardown();
            layer.teardown();
            window.destroy();
        });
    }

    #[test]
    #[ignore = "Xvfb with isolated config"]
    fn osd_portrait_geometry() {
        if crate::pages::settings::tests::isolate_widget_test(
            "controls::tests::osd_portrait_geometry",
        ) {
            return;
        }
        gtk4::test_synced(|| {
            libadwaita::init().unwrap();
            crate::theme::install();
            let (c, window, layer) = osd_test_controls_with_header(false, true);
            c.set_danmaku(layer);
            c.add_danmaku_sender(
                bili_api::Client::new(Default::default()).unwrap(),
                Rc::new(|_| {}),
            );
            c.set_on_episode_step(Some(Rc::new(|_| {})));
            c.add_playback_mode_menu();
            window.present();
            c.toggle_window_fill();
            let overlay = c.overlay.upgrade().unwrap();
            for width in [200, 220, 280, 340, 379, 380, 500, 200] {
                window.set_default_size(width, 420);
                c.notify_activity();
                c.apply_timeline_display(4000.0, Some(7200.0));
                crate::pages::settings::tests::settle(150);
                let more = c.test_more();
                let min = |x: &gtk4::Box| x.measure(gtk4::Orientation::Horizontal, -1).0;
                let edge = |x: &gtk4::Widget| {
                    let b = x.compute_bounds(&overlay).unwrap();
                    b.x() + b.width()
                };
                eprintln!(
                    "osd w={} bar={} min={} top={} seek={} more={} fs={}",
                    overlay.width(),
                    c.bar.width(),
                    min(&c.bar),
                    min(&c.top),
                    min(&c.seek_row),
                    edge(more.button.upcast_ref()),
                    edge(c.fullscreen_btn.upcast_ref())
                );
                assert_eq!(overlay.width(), width);
                assert!(min(&c.bar) <= width && min(&c.top) <= width);
                assert!(min(&c.seek_row) <= c.bar.width());
                assert_eq!(c.window_fill_btn.is_mapped(), width >= 380);
                assert_eq!(
                    c.more_entries()
                        .iter()
                        .any(|e| matches!(e, MoreEntry::WindowFill(_))),
                    width < 380
                );
                assert_eq!(c.prev_btn.is_visible(), width >= 380);
                assert_eq!(c.next_btn.is_visible(), width >= 380);
                for button in [
                    more.button.upcast_ref::<gtk4::Widget>(),
                    c.fullscreen_btn.upcast_ref(),
                ] {
                    assert!(button.is_mapped());
                    let b = button.compute_bounds(&c.bar).unwrap();
                    assert!(b.x() >= 0. && b.x() + b.width() <= c.bar.width() as f32);
                    assert!(edge(button) <= width as f32);
                }
            }
            c.fullscreen_changed(true);
            c.apply_timeline_display(4000.0, Some(7200.0));
            crate::pages::settings::tests::settle(120);
            assert!(c.bar.measure(gtk4::Orientation::Horizontal, -1).0 <= overlay.width());
            assert!(c.top.measure(gtk4::Orientation::Horizontal, -1).0 <= overlay.width());
            c.teardown();
            window.destroy();

            let (live, window, layer) = osd_test_controls_with_header(true, true);
            live.set_danmaku(layer);
            live.add_danmaku_sender(
                bili_api::Client::new(Default::default()).unwrap(),
                Rc::new(|_| {}),
            );
            window.present();
            for (width, fullscreen) in [(200, false), (200, true), (380, true), (380, false)] {
                window.set_default_size(width, 420);
                live.notify_activity();
                live.fullscreen_changed(fullscreen);
                crate::pages::settings::tests::settle(120);
                assert!(live.refresh_btn.is_mapped() && live.fullscreen_btn.is_mapped());
                assert_eq!(live.window_fill_btn.is_mapped(), width >= 380);
                assert!(live.bar.measure(gtk4::Orientation::Horizontal, -1).0 <= width);
            }
            live.teardown();
            window.destroy();
        });
    }
    #[test]
    #[ignore = "Xvfb with isolated config; generated silent video and null outputs only"]
    fn osd_seek_drag_video_preview_coalesces_and_restores_playback() {
        gtk4::test_synced(|| {
            use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

            libadwaita::init().unwrap();
            let (controls, window, layer) = osd_test_controls(false);
            let loaded = Arc::new(AtomicBool::new(false));
            let seeks = Arc::new(AtomicUsize::new(0));
            let seen_load = loaded.clone();
            let seen_seek = seeks.clone();
            let (tx, rx) = std::sync::mpsc::channel();
            controls
                .player
                .subscribe_events(move |event| {
                    match event {
                        player::PlayerEvent::FileLoaded { .. } => {
                            seen_load.store(true, Ordering::Release);
                        }
                        player::PlayerEvent::Seeking => {
                            seen_seek.fetch_add(1, Ordering::AcqRel);
                        }
                        _ => {}
                    }
                    let _ = tx.send(event);
                })
                .unwrap();
            let pump_events = || {
                while let Ok(event) = rx.try_recv() {
                    match event {
                        player::PlayerEvent::Seeking => controls.on_seeking(),
                        player::PlayerEvent::PlaybackRestart => controls.on_playback_restart(),
                        _ => {}
                    }
                }
            };
            let settle = crate::pages::settings::tests::settle;
            let wait = |condition: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    pump_events();
                    if condition() || Instant::now() >= deadline {
                        break;
                    }
                    settle(5);
                }
                assert!(condition(), "bounded native video preview delivery");
            };
            let settle_events = |ms| {
                let deadline = Instant::now() + Duration::from_millis(ms);
                while Instant::now() < deadline {
                    pump_events();
                    settle(5);
                }
                pump_events();
            };
            // Distinct luminance frames prove this is a decoded video timeline,
            // without a network source, external encoder or audio playback.
            let path = std::env::temp_dir()
                .join(format!("bilinux-drag-preview-{}.y4m", std::process::id()));
            let mut frames = b"YUV4MPEG2 W64 H48 F10:1 Ip A1:1 C420jpeg\n".to_vec();
            for index in 0..300 {
                frames.extend_from_slice(b"FRAME\n");
                frames.resize(frames.len() + 64 * 48, 16 + (index % 220) as u8);
                frames.resize(frames.len() + 64 * 48 / 2, 128);
            }
            std::fs::write(&path, frames).unwrap();
            controls.player.set_pause(true).unwrap();
            controls.paused.set(true);
            controls
                .player
                .load_stream(&player::StreamSource {
                    video_url: path.to_string_lossy().into_owned(),
                    audio_url: None,
                    start: None,
                    title: "local video fixture".into(),
                    user_agent: String::new(),
                    referrer: String::new(),
                    extra_opts: None,
                })
                .unwrap();
            wait(&|| loaded.load(Ordering::Acquire));
            controls.seek_absolute(2.0);
            wait(&|| {
                (controls.player.get::<f64>("time-pos").unwrap_or(0.0) - 2.0).abs() < 0.11
                    && !controls.player.get::<bool>("seeking").unwrap_or(true)
            });
            settle_events(50);
            assert_eq!(controls.player.get::<i64>("width").unwrap(), 64);
            seeks.store(0, Ordering::Release);
            let drag_events = Rc::new(RefCell::new(Vec::new()));
            let seen_drags = drag_events.clone();
            controls.set_on_drag(Some(Rc::new(move |event| {
                seen_drags.borrow_mut().push(event)
            })));
            let user_pauses = Rc::new(Cell::new(0));
            let seen = user_pauses.clone();
            controls.set_on_user_pause(Some(Rc::new(move |_| seen.set(seen.get() + 1))));
            let change = |target: f64| {
                controls
                    .scale
                    .emit_by_name::<bool>("change-value", &[&gtk4::ScrollType::Jump, &target]);
            };
            let at = |target: f64| {
                (controls.player.get::<f64>("time-pos").unwrap_or(-1.0) - target).abs() < 0.11
                    && !controls.player.get::<bool>("seeking").unwrap_or(true)
            };

            controls.set_dragging(true);
            // Do not dispatch restart events between moves: only the first and
            // last target may reach mpv, even after the first decode finishes.
            for target in [8.0, 15.0, 5.0, 22.0] {
                change(target);
            }
            wait(&|| seeks.load(Ordering::Acquire) == 2 && at(22.0));
            assert!(controls.player.get::<bool>("pause").unwrap());
            controls.refresh_now();
            assert_eq!(controls.shown_pos.get(), Some(22));
            assert_eq!(controls.pos_label.label(), "0:22");
            assert_eq!(controls.scale.value(), 22.0);
            change(22.0);
            settle_events(180);
            assert_eq!(
                seeks.load(Ordering::Acquire),
                2,
                "idle/same-target preview does no work"
            );
            controls.set_dragging(false);
            wait(&|| seeks.load(Ordering::Acquire) == 3 && at(22.0));
            assert!(controls.player.get::<bool>("pause").unwrap());
            assert_eq!(user_pauses.get(), 0, "temporary pause is not a user action");

            controls.set_dragging(false);
            controls.set_dragging(true);
            controls.set_dragging(false);
            settle_events(100);
            assert_eq!(
                seeks.load(Ordering::Acquire),
                3,
                "no movement or repeated release does not seek"
            );

            // Cancel before the first restart is dispatched. Queued moves and
            // late completions cannot issue a seek for the replaced gesture.
            controls.set_dragging(true);
            change(7.0);
            change(11.0);
            controls.cancel_drag_seek();
            change(13.0);
            controls.set_dragging(false);
            wait(&|| seeks.load(Ordering::Acquire) == 4 && at(7.0));
            settle_events(100);
            assert_eq!(seeks.load(Ordering::Acquire), 4);
            assert!(drag_events.borrow().last().unwrap().cancelled);
            assert!(controls.player.get::<bool>("pause").unwrap());

            controls.unpause("test-playing-preview");
            controls.set_dragging(true);
            change(8.0);
            wait(&|| seeks.load(Ordering::Acquire) == 5 && at(8.0));
            assert!(
                controls.player.get::<bool>("pause").unwrap(),
                "audio/video transport pauses while scrubbing"
            );
            assert!(!controls.is_paused(), "user intent stays playing");
            let preview_pos = controls.player.get::<f64>("time-pos").unwrap();
            settle_events(180);
            assert_eq!(controls.player.get::<f64>("time-pos").unwrap(), preview_pos);
            assert_eq!(user_pauses.get(), 0);
            controls.toggle_pause();
            assert!(controls.is_paused());
            controls.toggle_pause();
            assert!(!controls.is_paused());
            assert!(controls.player.get::<bool>("pause").unwrap());
            controls.set_dragging(false);
            wait(&|| seeks.load(Ordering::Acquire) == 6);
            assert!(
                !controls.player.get::<bool>("pause").unwrap(),
                "release restores playing intent"
            );

            // Explicit pause during a drag must survive the release.
            controls.set_dragging(true);
            change(17.0);
            wait(&|| seeks.load(Ordering::Acquire) == 7 && at(17.0));
            controls.toggle_pause();
            controls.set_dragging(false);
            wait(&|| seeks.load(Ordering::Acquire) == 8 && at(17.0));
            assert!(controls.player.get::<bool>("pause").unwrap());
            assert!(controls.is_paused());

            // Programmatic resume also records intent without restarting audio
            // until the seek bar is released.
            controls.set_dragging(true);
            change(6.0);
            wait(&|| seeks.load(Ordering::Acquire) == 9 && at(6.0));
            controls.unpause("test-resume-during-preview");
            assert!(controls.player.get::<bool>("pause").unwrap());
            controls.set_dragging(false);
            wait(&|| seeks.load(Ordering::Acquire) == 10);
            assert!(!controls.player.get::<bool>("pause").unwrap());

            controls.set_dragging(true);
            change(12.0);
            wait(&|| seeks.load(Ordering::Acquire) == 11 && at(12.0));
            controls.cancel_drag_seek();
            assert!(
                !controls.player.get::<bool>("pause").unwrap(),
                "cancel restores the playing transport"
            );
            change(19.0);
            controls.set_dragging(false);
            settle_events(100);
            assert_eq!(seeks.load(Ordering::Acquire), 11);
            assert_eq!(user_pauses.get(), 3);

            controls.set_dragging(true);
            change(17.0);
            change(23.0);
            controls.teardown();
            controls.set_dragging(false);
            wait(&|| seeks.load(Ordering::Acquire) == 12);
            settle_events(100);
            assert_eq!(
                seeks.load(Ordering::Acquire),
                12,
                "teardown drops the queued preview and release seek"
            );
            controls.player.command("stop", &[]).unwrap();
            layer.teardown();
            window.destroy();
            std::fs::remove_file(path).unwrap();
        });
    }

    #[test]
    #[ignore = "needs Xvfb, isolated BILINUX_CONFIG_DIR and XDG_RUNTIME_DIR"]
    fn osd_controls_four_tiers_refresh_and_lifecycle() {
        gtk4::test_synced(|| {
            libadwaita::init().expect("adw");
            let (controls, window, layer) = osd_test_controls(false);
            controls.set_danmaku(layer.clone());
            controls.add_danmaku_sender(
                bili_api::Client::new(bili_api::ClientConfig::default()).expect("client"),
                Rc::new(|_| {}),
            );
            let selected = Rc::new(Cell::new(0));
            let picked = selected.clone();
            let menu = controls.add_quality_menu(
                vec![
                    MenuOption::enabled(32, "480P"),
                    MenuOption {
                        id: 120,
                        label: "4K".into(),
                        disabled_reason: Some("需要大会员".into()),
                    },
                ],
                Some(32),
                Rc::new(move |id| picked.set(id)),
            );
            controls.add_subtitle_menu(
                vec![MenuOption::enabled(0, "关闭")],
                Some(0),
                Rc::new(|_| {}),
                Rc::new(|| true),
            );
            controls.add_playback_mode_menu();
            controls.add_speed_menu(Rc::new(|_| {}));
            controls.set_on_fit(Rc::new(|_| true));
            window.present();
            pump();
            controls.notify_activity();
            for (width, tier) in [
                (1400, OsdWidthTier::Wide),
                (1000, OsdWidthTier::TwoRow),
                (640, OsdWidthTier::Compact),
                (500, OsdWidthTier::Narrow),
                (720, OsdWidthTier::TwoRow),
                (1280, OsdWidthTier::Wide),
            ] {
                window.set_default_size(width, 420);
                let deadline = Instant::now() + Duration::from_secs(2);
                while controls.width_tier.get() != tier && Instant::now() < deadline {
                    pump();
                    std::thread::sleep(Duration::from_millis(5));
                }
                assert_eq!(
                    controls.width_tier.get(),
                    tier,
                    "requested {width}, window {}, overlay {}",
                    window.width(),
                    controls.overlay.upgrade().expect("overlay").width()
                );
                let two_row = tier != OsdWidthTier::Wide;
                assert_eq!(controls.seek_row.is_visible(), two_row);
                assert_eq!(
                    controls.seek_group.parent().as_ref(),
                    Some(
                        if two_row {
                            &controls.seek_row
                        } else {
                            &controls.seek_slot
                        }
                        .upcast_ref()
                    )
                );
                assert_eq!(menu.button.is_visible(), tier != OsdWidthTier::Narrow);
                let sender = controls.test_sender().expect("sender");
                assert!(
                    sender.button.is_visible(),
                    "unified danmaku compose button stays visible in tier {tier:?}"
                );
                assert!(controls.seek_slot.is_visible());
                assert_eq!(
                    controls
                        .volume_menu
                        .borrow()
                        .as_ref()
                        .expect("volume")
                        .test_label_visible(),
                    tier != OsdWidthTier::Narrow
                );
                assert!(
                    controls
                        .more_menu
                        .borrow()
                        .as_ref()
                        .expect("more")
                        .button
                        .is_visible(),
                    "More button stays visible across all tiers with mode_menu and fit_btn"
                );
                assert!(
                    controls
                        .mode_menu
                        .borrow()
                        .as_ref()
                        .expect("mode")
                        .0
                        .button
                        .parent()
                        .is_none(),
                    "mode_menu stays off g_set"
                );
                assert!(
                    controls
                        .fit_btn
                        .borrow()
                        .as_ref()
                        .expect("fit")
                        .parent()
                        .is_none(),
                    "fit_btn stays off g_set"
                );
                assert!(controls.resize_idle.borrow().is_none());
            }
            // Pause and state setters occur only on a real change; top bar
            // never repeats "已暂停" and hides its status group when empty.
            controls.toggle_pause();
            assert_eq!(
                controls.play_btn.icon_name().as_deref(),
                Some(crate::icons::PLAY)
            );
            assert!(controls.chrome.quality_label.is_visible());
            assert!(controls.chrome.status_box.is_visible());
            assert!(controls.chrome.status_sep.is_visible());
            controls.apply_width_tier(OsdWidthTier::Narrow);
            assert!(!controls.chrome.quality_label.is_visible());
            assert!(!controls.chrome.status_box.is_visible());
            assert!(!controls.chrome.status_sep.is_visible());
            controls.apply_width_tier(OsdWidthTier::Wide);
            controls.set_quality(String::new());
            assert!(!controls.chrome.status_box.is_visible());
            assert!(!controls.chrome.status_sep.is_visible());
            controls.set_quality("1080P".into());
            assert!(controls.chrome.status_box.is_visible());
            assert!(!menu.select(120));
            assert_eq!(selected.get(), 0);
            // Quality menu lives in More only on the Narrow tier.
            controls.apply_width_tier(OsdWidthTier::Narrow);
            controls.test_more().test_choice_page(&menu);
            controls.apply_width_tier(OsdWidthTier::Wide);
            controls.fullscreen.set(true);
            controls.sync_fullscreen_chrome();
            assert!(controls.bar.has_css_class("bilinux-osd-fullscreen"));
            assert!(controls.top.has_css_class("bilinux-osd-fullscreen"));
            assert_eq!(
                controls
                    .volume_menu
                    .borrow()
                    .as_ref()
                    .expect("volume")
                    .button
                    .width_request(),
                92
            );
            assert!(controls.test_sender().expect("sender").button.is_visible());
            assert_eq!(
                controls.fullscreen_btn.icon_name().as_deref(),
                Some(crate::icons::FULLSCREEN_EXIT)
            );
            assert_eq!(
                controls
                    .chrome
                    .back_btn
                    .as_ref()
                    .expect("back")
                    .tooltip_text()
                    .as_deref(),
                Some("退出全屏并返回")
            );
            assert!(
                !controls
                    .more_entries()
                    .iter()
                    .any(|e| matches!(e, MoreEntry::Fit(_))),
                "Fit entry must be omitted from More in fullscreen"
            );
            controls.fullscreen.set(false);
            controls.sync_fullscreen_chrome();
            assert!(!controls.bar.has_css_class("bilinux-osd-fullscreen"));
            assert!(!controls.top.has_css_class("bilinux-osd-fullscreen"));
            assert_eq!(
                controls
                    .volume_menu
                    .borrow()
                    .as_ref()
                    .expect("volume")
                    .button
                    .width_request(),
                76
            );
            assert!(
                controls
                    .more_entries()
                    .iter()
                    .any(|e| matches!(e, MoreEntry::Fit(_))),
                "Fit entry must appear in More while windowed"
            );
            // Newly introduced signal/idle/menu owners must not retain Controls.
            let weak = Rc::downgrade(&controls);
            controls.teardown();
            controls.teardown();
            assert!(controls.position_handler.borrow().is_none());
            assert!(controls.window_handlers.borrow().is_none());
            assert!(controls.refresh_id.borrow().is_none());
            assert!(controls.hide_id.borrow().is_none());
            assert!(controls.drag_seek.borrow().target().is_none());
            assert!(controls.on_user_pause.borrow().is_none());
            assert!(controls.resize_idle.borrow().is_none());
            assert!(controls.more_menu.borrow().is_none());
            assert!(controls.volume_menu.borrow().is_none());
            drop(controls);
            pump();
            assert!(
                weak.upgrade().is_none(),
                "window and menus cannot keep Controls alive"
            );
            layer.teardown();
            window.destroy();
            pump();

            let (controls, window, layer) = osd_test_controls(true);
            let seen = Rc::new(Cell::new(false));
            let weak = Rc::downgrade(&controls);
            let called = seen.clone();
            controls.set_on_live_refresh(Some(Rc::new(move || {
                let controls = weak.upgrade().expect("controls");
                controls.resume_if_paused_for_refresh();
                assert!(!controls.is_paused(), "retry observes an unpaused stream");
                called.set(true);
            })));
            controls.toggle_pause();
            assert!(controls.is_paused());
            controls.refresh_btn.emit_clicked();
            assert!(seen.get());
            seen.set(false);
            assert_eq!(
                controls.on_key(gdk::Key::F5, gdk::ModifierType::SHIFT_MASK),
                glib::Propagation::Proceed
            );
            assert!(!seen.get());
            assert_eq!(
                controls.on_key(gdk::Key::F5, gdk::ModifierType::empty()),
                glib::Propagation::Stop
            );
            assert!(seen.get());
            assert!(!controls.player.get::<bool>("pause").expect("pause"));
            assert!(controls.refresh_btn.get_visible());
            controls.teardown();
            assert!(controls.on_live_refresh.borrow().is_none());
            layer.teardown();
            window.destroy();
        });
    }

    #[test]
    #[ignore = "needs Xvfb, isolated BILINUX_CONFIG_DIR and XDG_RUNTIME_DIR"]
    fn osd_controls_external_header_top_visibility_and_unpin() {
        gtk4::test_synced(|| {
            libadwaita::init().expect("adw");
            // Detail / Live page with external header bar: windowed hides the
            // in-video top OSD bar, fullscreen shows it, leaving fullscreen
            // immediately hides it and clears any top hover pin.
            let (controls, window, layer) = osd_test_controls_with_header(false, true);
            let bar_notified = Rc::new(Cell::new(false));
            {
                let notified = Rc::clone(&bar_notified);
                controls.on_osd_visible(move |visible| notified.set(visible));
            }
            let wait_for = |pred: &dyn Fn() -> bool| {
                let deadline = Instant::now() + Duration::from_secs(2);
                while !pred() && Instant::now() < deadline {
                    pump();
                    std::thread::sleep(Duration::from_millis(5));
                }
            };
            window.present();
            wait_for(&|| controls.overlay.upgrade().is_some_and(|o| o.width() > 0));
            assert!(!controls.bar.is_visible());
            assert!(!controls.top.is_visible());
            assert!(!bar_notified.get());

            controls.notify_activity();
            wait_for(&|| controls.bar.height() > 0);
            assert!(
                controls.bar.is_visible(),
                "bottom bar drives Cover::Osd while windowed"
            );
            assert!(bar_notified.get());
            assert!(
                !controls.top.is_visible(),
                "in-video top bar stays hidden while windowed with external header"
            );
            let overlay = controls.overlay.upgrade().expect("overlay");
            let mid_x = overlay.width() as f64 / 2.0;
            assert!(
                !controls.pointer_on_chrome(&overlay, mid_x, 16.0),
                "hidden top bar must not block double-click/context clicks at the top edge"
            );
            assert!(
                controls.pointer_on_chrome(&overlay, mid_x, (overlay.height() - 16).max(0) as f64),
                "visible bottom bar remains OSD chrome"
            );

            // Enter fullscreen while OSD is visible: top bar appears and becomes chrome.
            controls.fullscreen.set(true);
            controls.sync_fullscreen_chrome();
            wait_for(&|| controls.top.height() > 0);
            assert!(controls.top.is_visible());
            assert!(controls.bar.is_visible());
            assert!(controls.bar.has_css_class("bilinux-osd-fullscreen"));
            assert!(controls.top.has_css_class("bilinux-osd-fullscreen"));
            assert!(controls.pointer_on_chrome(&overlay, mid_x, 16.0));

            // Simulate pointer hovering the top bar in fullscreen, then exit fullscreen.
            controls.hovering_top.set(true);
            controls.sync_pinned();
            assert!(controls.auto_hide.borrow().is_pinned());

            controls.fullscreen.set(false);
            controls.sync_fullscreen_chrome();
            pump();
            assert!(!controls.top.is_visible());
            assert!(controls.bar.is_visible());
            assert!(!controls.bar.has_css_class("bilinux-osd-fullscreen"));
            assert!(!controls.top.has_css_class("bilinux-osd-fullscreen"));
            assert!(!controls.hovering_top.get());
            assert!(
                !controls.auto_hide.borrow().is_pinned(),
                "exiting fullscreen must clear hovering_top so auto-hide is not ghost-pinned"
            );

            // Confirm unpinned hide works and Cover::Osd signal tracks bar visibility.
            controls.hide_now();
            pump();
            assert!(!controls.bar.is_visible());
            assert!(!controls.top.is_visible());
            assert!(!bar_notified.get());

            controls.teardown();
            layer.teardown();
            window.destroy();
            pump();

            // Standalone CLI window (`has_external_header = false`): top bar is
            // shown in both windowed and fullscreen states.
            let (controls, window, layer) = osd_test_controls_with_header(false, false);
            window.present();
            pump();
            controls.notify_activity();
            pump();
            assert!(controls.bar.is_visible());
            assert!(controls.top.is_visible());
            controls.hide_now();
            pump();
            assert!(!controls.bar.is_visible());
            assert!(!controls.top.is_visible());
            controls.teardown();
            layer.teardown();
            window.destroy();
            pump();
        });
    }

    #[test]
    #[ignore = "needs Xvfb, isolated BILINUX_CONFIG_DIR and XDG_RUNTIME_DIR"]
    fn osd_controls_aspect_menu_in_more_across_tiers() {
        gtk4::test_synced(|| {
            libadwaita::init().expect("adw");
            let (controls, window, layer) = osd_test_controls(false);
            let picked = Rc::new(RefCell::new(Vec::<VideoAspectMode>::new()));
            let log = Rc::clone(&picked);
            controls.add_aspect_menu(
                VideoAspectMode::Auto,
                Rc::new(move |mode| log.borrow_mut().push(mode)),
            );
            let aspect = controls.test_aspect_menu().expect("aspect menu");
            assert!(
                aspect.button.parent().is_none(),
                "aspect button stays off g_set and lives only in More"
            );
            window.present();
            pump();
            controls.notify_activity();
            for tier in [
                OsdWidthTier::Wide,
                OsdWidthTier::TwoRow,
                OsdWidthTier::Compact,
                OsdWidthTier::Narrow,
            ] {
                controls.apply_width_tier(tier);
                assert!(
                    controls.test_more().button.is_visible(),
                    "More button must be visible in tier {tier:?}"
                );
                assert!(!controls.more_entries().is_empty());
            }
            controls.fullscreen.set(true);
            controls.sync_fullscreen_chrome();
            assert!(controls.test_more().button.is_visible());

            let snap = aspect.snapshot();
            assert_eq!(snap.title, "画面比例");
            assert_eq!(snap.value, "自动");
            assert_eq!(snap.options.len(), 5);
            assert_eq!(snap.options[0].label, "自动（原比例）");
            assert_eq!(snap.options[3].label, "铺满（裁切）");
            assert_eq!(snap.options[4].label, "拉伸填满");

            controls.test_more().test_choice_page(&aspect);
            assert!(aspect.select(VideoAspectMode::Ratio4x3.index()));
            assert_eq!(*picked.borrow(), vec![VideoAspectMode::Ratio4x3]);
            assert_eq!(aspect.snapshot().value, "4:3");

            controls.set_aspect_mode(VideoAspectMode::Stretch);
            assert_eq!(aspect.snapshot().value, "拉伸");
            assert_eq!(
                picked.borrow().len(),
                1,
                "set_aspect_mode must not fire on_select"
            );

            let weak = Rc::downgrade(&controls);
            controls.teardown();
            assert!(controls.aspect_menu.borrow().is_none());
            drop(aspect);
            drop(controls);
            pump();
            assert!(
                weak.upgrade().is_none(),
                "aspect menu must not leak Controls"
            );
            layer.teardown();
            window.destroy();
            pump();
        });
    }

    #[test]
    fn capture_pause_key_respects_modifiers_editable_and_popover() {
        let empty = gdk::ModifierType::empty();
        let default_pause = Some(crate::shortcuts::ShortcutAction::PlayPause.default_chord());
        assert!(is_capture_pause_key(
            default_pause,
            gdk::Key::space,
            empty,
            false,
            false
        ));
        assert!(is_capture_pause_key(
            default_pause,
            gdk::Key::space,
            gdk::ModifierType::LOCK_MASK,
            false,
            false
        ));
        assert!(is_capture_pause_key(
            default_pause,
            gdk::Key::space,
            gdk::ModifierType::from_bits_truncate(1 << 4),
            false,
            false
        ));
        assert!(is_capture_pause_key(
            default_pause,
            gdk::Key::space,
            gdk::ModifierType::LOCK_MASK | gdk::ModifierType::from_bits_truncate(1 << 4),
            false,
            false
        ));

        for blocked in [
            gdk::ModifierType::CONTROL_MASK,
            gdk::ModifierType::ALT_MASK,
            gdk::ModifierType::SUPER_MASK,
            gdk::ModifierType::META_MASK,
            gdk::ModifierType::SHIFT_MASK,
        ] {
            assert!(
                !is_capture_pause_key(default_pause, gdk::Key::space, blocked, false, false),
                "Space with {blocked:?} must proceed"
            );
        }

        assert!(!is_capture_pause_key(
            default_pause,
            gdk::Key::space,
            empty,
            true,
            false
        ));
        assert!(!is_capture_pause_key(
            default_pause,
            gdk::Key::space,
            empty,
            false,
            true
        ));
        assert!(!is_capture_pause_key(
            default_pause,
            gdk::Key::space,
            empty,
            true,
            true
        ));
        assert!(!is_capture_pause_key(
            default_pause,
            gdk::Key::Return,
            empty,
            false,
            false
        ));
        assert!(!is_capture_pause_key(
            default_pause,
            gdk::Key::Escape,
            empty,
            false,
            false
        ));
        assert!(!is_capture_pause_key(
            default_pause,
            gdk::Key::f,
            empty,
            false,
            false
        ));

        // Custom binding and unbound state.
        let custom = crate::shortcuts::KeyChord::normalize(gdk::Key::k, empty);
        assert!(is_capture_pause_key(
            custom,
            gdk::Key::k,
            empty,
            false,
            false
        ));
        assert!(!is_capture_pause_key(
            custom,
            gdk::Key::space,
            empty,
            false,
            false
        ));
        assert!(!is_capture_pause_key(
            None,
            gdk::Key::space,
            empty,
            false,
            false
        ));
    }

    #[test]
    #[ignore = "needs Xvfb, isolated BILINUX_CONFIG_DIR and XDG_RUNTIME_DIR"]
    fn osd_controls_episode_nav_and_chapters_widget_checks() {
        gtk4::test_synced(|| {
            libadwaita::init().expect("adw");
            let (controls, window, layer) = osd_test_controls(false);
            let steps = Rc::new(RefCell::new(Vec::<bool>::new()));
            let log = Rc::clone(&steps);
            assert!(!controls.prev_btn.get_visible());
            assert!(!controls.next_btn.get_visible());
            controls.set_on_episode_step(Some(Rc::new(move |next| log.borrow_mut().push(next))));
            assert!(controls.prev_btn.get_visible());
            assert!(controls.next_btn.get_visible());
            controls.set_episode_nav(&EpisodeNavView {
                prev_enabled: false,
                prev_tooltip: "没有上一集".into(),
                next_enabled: true,
                next_tooltip: "下一集：P2（Shift+N）".into(),
            });
            assert!(!controls.prev_btn.is_sensitive());
            assert_eq!(
                controls.prev_btn.tooltip_text().as_deref(),
                Some("没有上一集")
            );
            assert!(controls.next_btn.is_sensitive());
            assert_eq!(
                controls.next_btn.tooltip_text().as_deref(),
                Some("下一集：P2（Shift+N）")
            );

            // Shift+P / Shift+N trigger step hook; unshifted or Ctrl+Shift pass through.
            let shift = gdk::ModifierType::SHIFT_MASK;
            assert_eq!(
                controls.on_key(gdk::Key::P, gdk::ModifierType::empty()),
                glib::Propagation::Proceed
            );
            assert_eq!(
                controls.on_key(gdk::Key::N, shift | gdk::ModifierType::CONTROL_MASK),
                glib::Propagation::Proceed
            );
            assert_eq!(controls.on_key(gdk::Key::P, shift), glib::Propagation::Stop);
            assert_eq!(controls.on_key(gdk::Key::N, shift), glib::Propagation::Stop);
            assert_eq!(*steps.borrow(), vec![false, true]);
            controls.next_btn.emit_clicked();
            assert_eq!(*steps.borrow(), vec![false, true, true]);

            // Chapters visibility across width tiers and Escape dismissal.
            let ch = vec![
                bili_api::VideoChapter {
                    from_s: 0,
                    to_s: 30,
                    title: "Intro".into(),
                    img_url: String::new(),
                    kind: 2,
                },
                bili_api::VideoChapter {
                    from_s: 30,
                    to_s: 120,
                    title: "Main".into(),
                    img_url: String::new(),
                    kind: 2,
                },
            ];
            window.present();
            pump();
            controls.notify_activity();
            controls.set_chapters(ch);
            let menu = controls.chapters_menu.borrow().clone().expect("chapters");
            assert!(menu.button.get_visible());
            assert!(!controls.chapter_ticks.can_target());

            menu.button.popup();
            pump();
            assert!(menu.is_open());
            assert_eq!(
                controls.on_key(gdk::Key::Escape, gdk::ModifierType::empty()),
                glib::Propagation::Stop
            );
            pump();
            assert!(!menu.is_open());

            // Without a loaded file, player.seek fails so seek_absolute must not fabricate a pending seek.
            controls.seek_absolute(30.0);
            assert!(controls.pending_seek.get().is_none());

            // An active pending seek updates timeline & active chapter immediately even
            // without mpv advancing `time-pos`, and refresh_now does not snap back.
            controls
                .pending_seek
                .set(Some(osd::PendingSeek::new(30.0, Instant::now())));
            controls.refresh_now();
            let (visible, shown_pos, pos_label, _) = controls.test_timeline_state();
            assert!(visible);
            assert_eq!(shown_pos, Some(30));
            assert_eq!(pos_label, "0:30");
            assert_eq!(menu.summary_text(), "Main");
            controls.refresh_now();
            let (visible, shown_pos, pos_label, _) = controls.test_timeline_state();
            assert!(visible);
            assert_eq!(shown_pos, Some(30));
            assert_eq!(pos_label, "0:30");
            assert_eq!(menu.summary_text(), "Main");

            // While OSD is hidden, on_playback_restart clears pending_seek with no visible updates.
            controls.hide_now();
            controls.on_playback_restart();
            assert!(controls.pending_seek.get().is_none());
            let (visible, shown_pos, _, _) = controls.test_timeline_state();
            assert!(!visible);
            assert_eq!(shown_pos, None);
            controls.notify_activity();

            // Compact / Narrow collapse chapters into MoreMenu.
            controls.apply_width_tier(OsdWidthTier::Compact);
            assert!(!menu.button.get_visible());
            assert!(
                controls
                    .more_entries()
                    .iter()
                    .any(|e| matches!(e, MoreEntry::Chapters(_)))
            );
            controls.apply_width_tier(OsdWidthTier::Wide);
            assert!(menu.button.get_visible());

            // Teardown drops chapters and episode hook cleanly with no cycles.
            let weak_ctrl = Rc::downgrade(&controls);
            let weak_menu = Rc::downgrade(&menu);
            controls.teardown();
            drop(menu);
            drop(controls);
            pump();
            assert!(weak_menu.upgrade().is_none(), "ChaptersMenu leaked");
            assert!(weak_ctrl.upgrade().is_none(), "Controls leaked");
            layer.teardown();
            window.destroy();
            pump();
        });
    }

    #[test]
    #[ignore = "needs Xvfb, isolated BILINUX_CONFIG_DIR and XDG_RUNTIME_DIR"]
    fn osd_volume_popover_and_more_permanent_entries_widget_checks() {
        gtk4::test_synced(|| {
            libadwaita::init().expect("adw");
            let (controls, window, layer) = osd_test_controls(false);
            controls.add_playback_mode_menu();
            controls.set_on_fit(Rc::new(|_| true));
            controls.set_playback_mode_available(false, Some("试看模式不可切换播放方式"));
            window.present();
            pump();
            controls.notify_activity();

            let vol = controls.volume_menu.borrow().clone().expect("volume");
            assert!(vol.test_scale_inverted());
            assert_eq!(vol.test_pop_label(), "100%");

            // Open popover, verify Escape closes it.
            vol.button.popup();
            pump();
            assert!(vol.is_open());
            assert!(controls.bar_menu_open());
            assert_eq!(
                controls.on_key(gdk::Key::Escape, gdk::ModifierType::empty()),
                glib::Propagation::Stop
            );
            pump();
            assert!(!vol.is_open());

            // Mute button inside popover toggles mute without closing popover.
            vol.button.popup();
            pump();
            assert!(vol.is_open());
            vol.test_mute_btn().emit_clicked();
            pump();
            assert!(vol.is_open());
            assert!(controls.player.get::<bool>("mute").expect("mute"));
            assert_eq!(vol.test_pop_label(), "0%");
            assert_eq!(vol.test_scale_value(), 0.0);

            // Setting positive volume via popover scale auto-unmutes and updates mpv.
            vol.test_emit_scale_change(42.0);
            pump();
            assert!(!controls.player.get::<bool>("mute").expect("unmuted"));
            assert_eq!(
                controls
                    .player
                    .get::<f64>("volume")
                    .expect("volume")
                    .round() as i64,
                42
            );
            assert_eq!(vol.test_pop_label(), "42%");
            assert_eq!(vol.test_scale_value(), 42.0);

            // Stepping volume upward from mute auto-unmutes.
            controls.toggle_mute();
            assert!(controls.player.get::<bool>("mute").expect("muted again"));
            controls.adjust_volume(5.0);
            assert!(
                !controls
                    .player
                    .get::<bool>("mute")
                    .expect("unmuted by step")
            );
            assert_eq!(
                controls
                    .player
                    .get::<f64>("volume")
                    .expect("volume")
                    .round() as i64,
                47
            );
            vol.popdown();
            pump();

            // Disabled playback-mode row inside More carries its tooltip.
            let more = controls.test_more();
            more.button.popup();
            pump();
            let (sensitive, tip) = more.test_main_row_state("播放方式").expect("mode row");
            assert!(!sensitive);
            assert_eq!(tip.as_deref(), Some("试看模式不可切换播放方式"));
            more.popdown();
            pump();

            // Teardown drops VolumeMenu and Controls cleanly with zero cycles.
            let weak_ctrl = Rc::downgrade(&controls);
            let weak_vol = Rc::downgrade(&vol);
            controls.teardown();
            drop(vol);
            drop(controls);
            pump();
            assert!(weak_vol.upgrade().is_none(), "VolumeMenu leaked");
            assert!(weak_ctrl.upgrade().is_none(), "Controls leaked");
            layer.teardown();
            window.destroy();
            pump();
        });
    }
}
