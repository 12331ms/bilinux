//! Settings destination root: appearance, playback, home columns, dynamics
//! alerts, experimental features, and about info.
//!
//! Later settings belong in groups on this page. Experimental features
//! (currently layout editor and restore-default) and the about group live here.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::appearance::{self, AppearanceState, CardStat, ColorScheme, PaletteMode, UiStyle};
use crate::feed_model::{estimate_grid_width, max_columns_for_grid_width};
use crate::layout_config::{LayoutConfig, LayoutStore, LoadSource, RailSide};
use crate::pages::layout_editor::{self, EditorCtx};
use crate::playback_mode::{
    self, CodecPref, PlaybackMode, PlaybackSettings, QualityPref, Speed, SubtitlePref,
    VideoAspectMode,
};
use crate::subtitles::{self, SubtitleChoice};
use crate::theme;

const GROUP_TOP_OFFSET: f64 = 24.0;
const SCROLL_ANIM_MS: u32 = 260;
const GROUP_TITLES: [&str; 10] = [
    "外观",
    "播放",
    "卡片信息",
    "首页",
    "动态",
    "搜索",
    "消息",
    "快捷键",
    "实验功能",
    "关于",
];

/// Shell callbacks. `toast` / `push` must Weak-capture the window;
/// this page never holds a widget-tree Rc.
pub struct SettingsCtx {
    pub layout: Rc<LayoutStore>,
    pub toast: Rc<dyn Fn(&str)>,
    pub push: Rc<dyn Fn(adw::NavigationPage)>,
    pub load_source: LoadSource,
}

pub fn build_page(ctx: SettingsCtx) -> adw::NavigationPage {
    theme::install();
    let SettingsCtx {
        layout,
        toast,
        push,
        load_source,
    } = ctx;

    // Do not use AdwPreferencesPage as ToolbarView content: its inner
    // ScrolledWindow does not fill the page (stays ~58px), so groups
    // either clip away or the body looks empty. Same chrome via Clamp
    // + PreferencesGroup, which gtk::Box::append actually parents.
    let column = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(24)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(16)
        .margin_end(16)
        .css_classes([theme::SETTINGS_COLUMN])
        .build();
    let (home, feed_row, dyn_row) = home_group(Rc::clone(&layout), Rc::clone(&toast));
    let groups = [
        appearance_group(Rc::clone(&toast)),
        playback_group(Rc::clone(&toast)),
        card_stats_group(Rc::clone(&toast)),
        home,
        dynamics_group(Rc::clone(&toast)),
        search_group(Rc::clone(&toast)),
        messages_group(Rc::clone(&toast)),
        shortcuts_group(Rc::clone(&toast), Rc::clone(&push)),
        experimental_group(Rc::clone(&layout), Rc::clone(&toast), push, load_source),
        about_group(toast),
    ];
    for group in &groups {
        column.append(group);
    }

    let clamp = adw::Clamp::builder()
        .maximum_size(600)
        .tightening_threshold(600)
        .child(&column)
        .build();

    let scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .hexpand(true)
        .vexpand(true)
        .child(&clamp)
        .build();

    let chip_bar = build_group_chips(&scroll, &clamp, &groups);
    let header = crate::widgets::page_chrome::header_bar();
    let toolbar = crate::widgets::page_chrome::page_toolbar(
        &header,
        &[chip_bar.upcast_ref()],
        scroll.upcast_ref(),
    );
    let page = adw::NavigationPage::with_tag(&toolbar, "设置", "settings");
    wire_column_subtitles(&page, feed_row, dyn_row, layout);
    page
}

fn scroll_target_for_group(group_y: f64, upper: f64, page_size: f64) -> f64 {
    (group_y - GROUP_TOP_OFFSET).clamp(0.0, (upper - page_size).max(0.0))
}

fn active_section_for_scroll(scroll_y: f64, upper: f64, page_size: f64, group_ys: &[f64]) -> usize {
    if group_ys.is_empty() {
        return 0;
    }
    if upper > page_size && scroll_y + page_size >= upper - 2.0 {
        return group_ys.len() - 1;
    }
    group_ys
        .iter()
        .rposition(|y| *y <= scroll_y + GROUP_TOP_OFFSET + 8.0)
        .unwrap_or(0)
}

/// Only weak widget references; the page owns this state through its scroll widget.
struct ChipSync {
    scroll: glib::WeakRef<gtk4::ScrolledWindow>,
    clamp: glib::WeakRef<adw::Clamp>,
    groups: Vec<glib::WeakRef<adw::PreferencesGroup>>,
    chips: Vec<glib::WeakRef<gtk4::ToggleButton>>,
    chip_scroll: glib::WeakRef<gtk4::ScrolledWindow>,
    syncing_chip: Cell<bool>,
    programmatic_scroll: Cell<bool>,
    animation: RefCell<Option<adw::TimedAnimation>>,
}

impl ChipSync {
    fn cancel(&self) {
        let animation = self.animation.borrow_mut().take();
        if let Some(animation) = animation {
            animation.pause();
        }
        self.programmatic_scroll.set(false);
    }

    fn follow_scroll(&self) {
        if self.programmatic_scroll.get() {
            return;
        }
        let (Some(scroll), Some(clamp)) = (self.scroll.upgrade(), self.clamp.upgrade()) else {
            return;
        };
        let ys: Option<Vec<_>> = self
            .groups
            .iter()
            .map(|g| {
                g.upgrade()?
                    .compute_bounds(&clamp)
                    .map(|b| f64::from(b.y()))
            })
            .collect();
        let Some(ys) = ys else {
            return;
        };
        let adj = scroll.vadjustment();
        let index = active_section_for_scroll(adj.value(), adj.upper(), adj.page_size(), &ys);
        if let Some(chip) = self.chips[index].upgrade() {
            self.syncing_chip.set(true);
            if !chip.is_active() {
                chip.set_active(true);
            }
            self.syncing_chip.set(false);
            self.ensure_visible(&chip);
        }
    }

    fn ensure_visible(&self, chip: &gtk4::ToggleButton) {
        let Some(scroll) = self.chip_scroll.upgrade() else {
            return;
        };
        let Some(row) = chip.parent() else {
            return;
        };
        let Some(bounds) = chip.compute_bounds(&row) else {
            return;
        };
        let adj = scroll.hadjustment();
        let left = f64::from(bounds.x());
        let right = left + f64::from(bounds.width());
        let value = if left < adj.value() {
            left
        } else if right > adj.value() + adj.page_size() {
            right - adj.page_size()
        } else {
            return;
        };
        adj.set_value(value.clamp(
            adj.lower(),
            (adj.upper() - adj.page_size()).max(adj.lower()),
        ));
    }

    fn select(self: &Rc<Self>, index: usize) {
        if self.syncing_chip.get() {
            return;
        }
        let (Some(scroll), Some(clamp), Some(group)) = (
            self.scroll.upgrade(),
            self.clamp.upgrade(),
            self.groups[index].upgrade(),
        ) else {
            return;
        };
        let Some(bounds) = group.compute_bounds(&clamp) else {
            return;
        };
        self.cancel();
        if let Some(chip) = self.chips[index].upgrade() {
            self.ensure_visible(&chip);
        }
        let adj = scroll.vadjustment();
        let from = adj.value();
        let to = scroll_target_for_group(f64::from(bounds.y()), adj.upper(), adj.page_size());
        if (to - from).abs() < 0.5 {
            return;
        }
        self.programmatic_scroll.set(true);
        let adj = adj.downgrade();
        let target = adw::CallbackAnimationTarget::new(move |value| {
            if let Some(adj) = adj.upgrade() {
                adj.set_value(value);
            }
        });
        let animation = adw::TimedAnimation::new(&scroll, from, to, SCROLL_ANIM_MS, target);
        animation.set_easing(adw::Easing::EaseOutCubic);
        let weak = Rc::downgrade(self);
        animation.connect_done(move |_| {
            if let Some(this) = weak.upgrade() {
                this.animation.borrow_mut().take();
                this.programmatic_scroll.set(false);
            }
        });
        *self.animation.borrow_mut() = Some(animation.clone());
        animation.play();
    }
}

fn build_group_chips(
    scroll: &gtk4::ScrolledWindow,
    clamp: &adw::Clamp,
    groups: &[adw::PreferencesGroup],
) -> gtk4::Box {
    let chips = GROUP_TITLES.map(|title| {
        gtk4::ToggleButton::builder()
            .label(title)
            .css_classes([theme::CHIP_BTN])
            .build()
    });
    let row = gtk4::Box::builder()
        .spacing(8)
        .margin_top(8)
        .margin_bottom(8)
        .build();
    for (i, chip) in chips.iter().enumerate() {
        if i > 0 {
            chip.set_group(Some(&chips[0]));
        }
        row.append(chip);
    }
    chips[0].set_active(true);
    let chip_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Never)
        .hexpand(true)
        .child(&row)
        .css_classes([theme::FOLLOW_CHIP_SCROLL])
        .build();
    let inset = gtk4::Box::builder().margin_start(16).margin_end(16).build();
    inset.append(&chip_scroll);
    let chip_clamp = adw::Clamp::builder()
        .maximum_size(600)
        .tightening_threshold(600)
        .child(&inset)
        .build();
    let bar = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .css_classes([theme::LIBRARY_CHIP_BAR])
        .build();
    bar.append(&chip_clamp);
    let sync = Rc::new(ChipSync {
        scroll: scroll.downgrade(),
        clamp: clamp.downgrade(),
        groups: groups.iter().map(ObjectExt::downgrade).collect(),
        chips: chips.iter().map(ObjectExt::downgrade).collect(),
        chip_scroll: chip_scroll.downgrade(),
        syncing_chip: Cell::new(false),
        programmatic_scroll: Cell::new(false),
        animation: RefCell::new(None),
    });
    for (index, chip) in chips.iter().enumerate() {
        let weak = Rc::downgrade(&sync);
        chip.connect_toggled(move |chip| {
            if chip.is_active()
                && let Some(sync) = weak.upgrade()
            {
                sync.select(index);
            }
        });
    }
    let weak = Rc::downgrade(&sync);
    scroll.vadjustment().connect_value_changed(move |_| {
        if let Some(sync) = weak.upgrade() {
            sync.follow_scroll();
        }
    });
    let observer = gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::BOTH_AXES);
    observer.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let weak = Rc::downgrade(&sync);
    observer.connect_scroll(move |_, _, _| {
        if let Some(sync) = weak.upgrade() {
            sync.cancel();
        }
        glib::Propagation::Proceed
    });
    scroll.add_controller(observer);
    let click = gtk4::GestureClick::new();
    click.set_button(0);
    click.set_propagation_phase(gtk4::PropagationPhase::Capture);
    let weak = Rc::downgrade(&sync);
    click.connect_pressed(move |_, _, _, _| {
        if let Some(sync) = weak.upgrade() {
            sync.cancel();
        }
    });
    scroll.add_controller(click);
    let weak = Rc::downgrade(&sync);
    scroll.connect_unmap(move |_| {
        if let Some(sync) = weak.upgrade() {
            sync.cancel();
        }
    });
    scroll.connect_destroy(move |_| {
        sync.cancel();
    });
    bar
}

/// 「外观」: color scheme (always visible), interface style + 「使用系统主题色」
/// (bilinux style only; its value is kept while hidden). Changes apply at once,
/// then save; a failed save only toasts.
fn appearance_group(toast: Rc<dyn Fn(&str)>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("外观").build();
    let (style, palette) = crate::theme::current_appearance();

    let color_scheme_row = adw::ComboRow::builder()
        .title("颜色模式")
        .model(&gtk4::StringList::new(&["跟随系统", "浅色", "深色"]))
        .selected(color_scheme_index(crate::theme::current_color_scheme()))
        .build();
    theme::style_combo_row(&color_scheme_row);
    let style_row = adw::ComboRow::builder()
        .title("界面风格")
        .model(&gtk4::StringList::new(&["bilinux", "系统主题（gtk.css）"]))
        .selected(style_index(style))
        .build();
    theme::style_combo_row(&style_row);
    let palette_row = adw::SwitchRow::builder()
        .title("使用系统主题色")
        .subtitle("强调色与底色取自桌面主题（如按壁纸生成的配色）")
        .active(palette == PaletteMode::System)
        .visible(style == UiStyle::Bilinux)
        .build();

    {
        let toast = Rc::clone(&toast);
        color_scheme_row.connect_selected_notify(move |row| {
            let scheme = color_scheme_from_index(row.selected());
            apply_and_save_color_scheme(scheme, &toast);
        });
    }
    {
        let toast = Rc::clone(&toast);
        let palette_row = palette_row.downgrade();
        style_row.connect_selected_notify(move |row| {
            let style = style_from_index(row.selected());
            if let Some(palette_row) = palette_row.upgrade() {
                palette_row.set_visible(style == UiStyle::Bilinux);
            }
            let (_, palette) = crate::theme::current_appearance();
            apply_and_save(style, palette, &toast);
        });
    }
    palette_row.connect_active_notify(move |row| {
        let palette = if row.is_active() {
            PaletteMode::System
        } else {
            PaletteMode::Design
        };
        let (style, _) = crate::theme::current_appearance();
        apply_and_save(style, palette, &toast);
    });

    group.add(&color_scheme_row);
    group.add(&style_row);
    group.add(&palette_row);
    group
}

/// 「播放」: what a detail-page video does at its end, its speed, the
/// default quality / codec of in-app opens and the remembered subtitle.
/// Same settings as the control-bar menus; follows changes made there while
/// the page lives.
fn playback_group(toast: Rc<dyn Fn(&str)>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("播放").build();
    let current = playback_mode::settings();
    let combo = |title: &str, subtitle: &str, titles: Vec<String>, selected: u32| {
        let titles: Vec<&str> = titles.iter().map(String::as_str).collect();
        let row = adw::ComboRow::builder()
            .title(title)
            .subtitle(subtitle)
            .model(&gtk4::StringList::new(&titles))
            .selected(selected)
            .build();
        theme::style_combo_row(&row);
        row
    };
    let mode_row = combo(
        "播放方式",
        "视频播完后",
        PlaybackMode::ALL
            .iter()
            .map(|m| m.title().to_owned())
            .collect(),
        current.mode.index(),
    );
    let quality_row = combo(
        "默认画质",
        "打开视频时取不高于这一档的最高画质",
        QualityPref::titles(),
        current.quality.index(),
    );
    let codec_row = combo(
        "编码偏好",
        "自动为 HEVC → AVC → AV1；对之后打开的视频生效",
        CodecPref::ALL
            .iter()
            .map(|c| c.title().to_owned())
            .collect(),
        current.codec.index(),
    );
    let shortcut_state = crate::shortcuts::settings();
    let speed_row = combo(
        "倍速",
        &speed_row_subtitle(&shortcut_state),
        (0..Speed::VALUES.len() as u32)
            .map(|i| Speed::from_index(i).label().to_owned())
            .collect(),
        current.speed.index(),
    );
    let subtitle_row = SubtitleRow::new(&current.subtitle, Rc::clone(&toast));
    subtitle_row
        .row
        .set_subtitle(&subtitle_row_subtitle(&shortcut_state));
    let aspect_row = combo(
        "画面比例",
        "新视频或直播的默认显示比例；播放条「更多」中可临时调整",
        VideoAspectMode::ALL
            .iter()
            .map(|m| m.title().to_owned())
            .collect(),
        current.aspect.index(),
    );
    let fit_row = adw::SwitchRow::builder()
        .title("详情页默认贴紧视频")
        .subtitle("打开详情页或直播页时自动按画面比例贴紧；播放条切换会同步记住")
        .active(current.detail_default_fit)
        .build();
    let rows = [
        mode_row.downgrade(),
        quality_row.downgrade(),
        codec_row.downgrade(),
        speed_row.downgrade(),
        aspect_row.downgrade(),
    ];
    let subtitle_sync = Rc::downgrade(&subtitle_row);
    let fit_sync = fit_row.downgrade();
    let listener: playback_mode::Listener = Rc::new(move |s: &PlaybackSettings| {
        if let Some(row) = subtitle_sync.upgrade() {
            row.sync(&s.subtitle);
        }
        let wanted = [
            s.mode.index(),
            s.quality.index(),
            s.codec.index(),
            s.speed.index(),
            s.aspect.index(),
        ];
        for (row, index) in rows.iter().zip(wanted) {
            if let Some(row) = row.upgrade()
                && row.selected() != index
            {
                row.set_selected(index);
            }
        }
        if let Some(row) = fit_sync.upgrade()
            && row.is_active() != s.detail_default_fit
        {
            row.set_active(s.detail_default_fit);
        }
    });
    playback_mode::subscribe(&listener);
    let speed_sync = speed_row.downgrade();
    let subtitle_row_sync = subtitle_row.row.downgrade();
    let shortcut_listener: crate::shortcuts::Listener = Rc::new(move |s| {
        if let Some(row) = speed_sync.upgrade() {
            let text = speed_row_subtitle(s);
            if row.subtitle().as_deref() != Some(text.as_str()) {
                row.set_subtitle(&text);
            }
        }
        if let Some(row) = subtitle_row_sync.upgrade() {
            let text = subtitle_row_subtitle(s);
            if row.subtitle().as_deref() != Some(text.as_str()) {
                row.set_subtitle(&text);
            }
        }
    });
    crate::shortcuts::subscribe(&shortcut_listener);
    // The listeners and the subtitle row state live as long as the group
    // (owned by its destroy handler).
    let subtitle_keep = Rc::clone(&subtitle_row);
    group.connect_destroy(move |_| {
        let _keep = (&listener, &shortcut_listener, &subtitle_keep);
    });
    let bind = |row: &adw::ComboRow, apply: fn(&mut PlaybackSettings, u32)| {
        let toast = Rc::clone(&toast);
        row.connect_selected_notify(move |row| {
            let index = row.selected();
            if let Err(e) = playback_mode::update(|s| apply(s, index)) {
                toast(&format!("无法保存播放设置：{e}"));
            }
        });
    };
    bind(&mode_row, |s, i| s.mode = PlaybackMode::from_index(i));
    bind(&quality_row, |s, i| s.quality = QualityPref::from_index(i));
    bind(&codec_row, |s, i| s.codec = CodecPref::from_index(i));
    bind(&speed_row, |s, i| s.speed = Speed::from_index(i));
    bind(&aspect_row, |s, i| {
        s.aspect = VideoAspectMode::from_index(i)
    });
    {
        let toast = Rc::clone(&toast);
        fit_row.connect_active_notify(move |row| {
            let active = row.is_active();
            if let Err(e) = playback_mode::update(|s| s.detail_default_fit = active) {
                toast(&format!("无法保存播放设置：{e}"));
            }
        });
    }
    group.add(&mode_row);
    group.add(&quality_row);
    group.add(&codec_row);
    group.add(&speed_row);
    group.add(&subtitle_row.row);
    group.add(&aspect_row);
    group.add(&fit_row);
    group
}

/// 「字幕」 row: off, or a language manual / AI (R6). The choices grow by
/// the remembered language when it is another one, so the model is rebuilt
/// when the choice changes elsewhere (control-bar menu, `C`).
struct SubtitleRow {
    row: adw::ComboRow,
    choices: std::cell::RefCell<Vec<SubtitleChoice>>,
    /// Set while the row is changed programmatically.
    syncing: Cell<bool>,
}

impl SubtitleRow {
    fn new(current: &SubtitlePref, toast: Rc<dyn Fn(&str)>) -> Rc<Self> {
        let row = adw::ComboRow::builder()
            .title("字幕")
            .subtitle("有这种字幕的视频自动显示；播放时也可用 C 开关")
            .build();
        theme::style_combo_row(&row);
        let this = Rc::new(Self {
            row,
            choices: std::cell::RefCell::new(Vec::new()),
            syncing: Cell::new(false),
        });
        this.sync(current);
        let weak = Rc::downgrade(&this);
        this.row.connect_selected_notify(move |row| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.syncing.get() {
                return;
            }
            let Some(key) = this
                .choices
                .borrow()
                .get(row.selected() as usize)
                .map(|(key, _)| key.clone())
            else {
                return;
            };
            let current = playback_mode::settings().subtitle;
            // The same language and kind keeps the exact code picked in a
            // player menu (`zh-CN` stays preferred over `zh-Hans`).
            if current.key() == key {
                return;
            }
            let pref = match key {
                None => SubtitlePref::Off,
                Some((lan, ai)) => SubtitlePref::Lang { lan, ai },
            };
            if let Err(e) = playback_mode::update(|s| s.subtitle = pref) {
                toast(&format!("无法保存播放设置：{e}"));
            }
        });
        this
    }

    fn sync(&self, pref: &SubtitlePref) {
        let choices = subtitles::settings_choices(pref);
        self.syncing.set(true);
        if *self.choices.borrow() != choices {
            let titles: Vec<&str> = choices.iter().map(|(_, t)| t.as_str()).collect();
            self.row.set_model(Some(&gtk4::StringList::new(&titles)));
            *self.choices.borrow_mut() = choices;
        }
        let key = pref.key();
        let index = self
            .choices
            .borrow()
            .iter()
            .position(|(k, _)| *k == key)
            .unwrap_or(0) as u32;
        if self.row.selected() != index {
            self.row.set_selected(index);
        }
        self.syncing.set(false);
    }
}

fn color_scheme_index(scheme: ColorScheme) -> u32 {
    match scheme {
        ColorScheme::System => 0,
        ColorScheme::Light => 1,
        ColorScheme::Dark => 2,
    }
}

fn color_scheme_from_index(index: u32) -> ColorScheme {
    match index {
        1 => ColorScheme::Light,
        2 => ColorScheme::Dark,
        _ => ColorScheme::System,
    }
}

fn apply_and_save_color_scheme(scheme: ColorScheme, toast: &Rc<dyn Fn(&str)>) {
    if crate::theme::current_color_scheme() == scheme {
        return;
    }
    crate::theme::apply_color_scheme(scheme);
    if let Err(e) = appearance::save_color_scheme(&appearance::settings_path(), scheme) {
        tracing::warn!(error = %e, "cannot save appearance settings");
        toast(&format!("无法保存外观设置：{e}"));
    }
}

fn style_index(style: UiStyle) -> u32 {
    match style {
        UiStyle::Bilinux => 0,
        UiStyle::System => 1,
    }
}

fn style_from_index(index: u32) -> UiStyle {
    if index == 1 {
        UiStyle::System
    } else {
        UiStyle::Bilinux
    }
}

fn apply_and_save(style: UiStyle, palette: PaletteMode, toast: &Rc<dyn Fn(&str)>) {
    if crate::theme::current_appearance() == (style, palette) {
        return;
    }
    crate::theme::apply_appearance(style, palette);
    // Re-read so fields this page does not own survive the write.
    let path = appearance::settings_path();
    let mut settings = appearance::load(&path);
    settings.style = style;
    settings.palette = palette;
    if let Err(e) = appearance::save(&path, &settings) {
        tracing::warn!(error = %e, "cannot save appearance settings");
        toast(&format!("无法保存外观设置：{e}"));
    }
}

/// One 「卡片信息」 row; weak refs only, so handlers on these widgets do
/// not keep the rows alive.
struct CardStatRow {
    stat: CardStat,
    row: glib::WeakRef<adw::ActionRow>,
    check: glib::WeakRef<gtk4::CheckButton>,
    up: glib::WeakRef<gtk4::Button>,
    down: glib::WeakRef<gtk4::Button>,
}

struct CardStatsUi {
    group: glib::WeakRef<adw::PreferencesGroup>,
    preview: glib::WeakRef<adw::ActionRow>,
    rows: Vec<CardStatRow>,
    toast: Rc<dyn Fn(&str)>,
}

impl CardStatsUi {
    /// Apply a new enabled list: broadcast, save (read-modify-write; a
    /// failed save only toasts), then reorder the rows.
    fn commit(&self, next: Vec<CardStat>) {
        let state = AppearanceState::get();
        if state.card_stats() == next {
            return;
        }
        state.set_card_stats(&next);
        if let Err(e) = appearance::save_card_stats(&appearance::settings_path(), &next) {
            tracing::warn!(error = %e, "cannot save card stats");
            (self.toast)(&format!("无法保存外观设置：{e}"));
        }
        self.layout(&next);
    }

    /// Row order = display order (disabled after enabled); up / down are
    /// sensitive only where an enabled item can move.
    fn layout(&self, enabled: &[CardStat]) {
        let Some(group) = self.group.upgrade() else {
            return;
        };
        let order = appearance::card_stat_rows(enabled);
        let focused = self.rows.iter().find_map(|r| {
            if r.up.upgrade().is_some_and(|b| b.has_focus()) {
                Some((r.stat, true))
            } else if r.down.upgrade().is_some_and(|b| b.has_focus()) {
                Some((r.stat, false))
            } else {
                None
            }
        });
        if let Some(preview) = self.preview.upgrade() {
            let text = card_stats_preview_text(enabled);
            if preview.subtitle().as_deref() != Some(text.as_str()) {
                preview.set_subtitle(&text);
            }
        }
        let rows: Vec<_> = self.rows.iter().filter_map(|r| r.row.upgrade()).collect();
        for row in &rows {
            group.remove(row);
        }
        for (pos, (stat, on)) in order.iter().enumerate() {
            let Some(r) = self.rows.iter().find(|r| r.stat == *stat) else {
                continue;
            };
            let (Some(row), Some(check), Some(up), Some(down)) = (
                r.row.upgrade(),
                r.check.upgrade(),
                r.up.upgrade(),
                r.down.upgrade(),
            ) else {
                continue;
            };
            group.add(&row);
            if check.is_active() != *on {
                check.set_active(*on);
            }
            up.set_sensitive(*on && pos > 0);
            down.set_sensitive(*on && pos + 1 < enabled.len());
        }
        if let Some((stat, was_up)) = focused
            && let Some(r) = self.rows.iter().find(|r| r.stat == stat)
            && let (Some(up), Some(down)) = (r.up.upgrade(), r.down.upgrade())
            && let Some(use_up) = focus_after_move(was_up, up.is_sensitive(), down.is_sensitive())
        {
            if use_up {
                up.grab_focus();
            } else {
                down.grab_focus();
            }
        }
    }
}

/// 「卡片信息」: four fixed rows (switch + move up / down). Every change
/// saves at once and is broadcast via [`AppearanceState`].
fn card_stats_group(toast: Rc<dyn Fn(&str)>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("卡片信息")
        .description("首页推荐、搜索与 UP 主投稿卡片的统计项；列表不带的项不显示")
        .build();
    let preview = adw::ActionRow::builder()
        .title("预览")
        .activatable(false)
        .build();
    group.add(&preview);
    let mut rows = Vec::new();
    let mut widgets = Vec::new();
    for stat in CardStat::ALL {
        let check = gtk4::CheckButton::builder()
            .valign(gtk4::Align::Center)
            .build();
        let up = move_button(crate::icons::ARROW_UP, "上移");
        let down = move_button(crate::icons::ARROW_DOWN, "下移");
        let row = adw::ActionRow::builder()
            .title(stat.title())
            .activatable_widget(&check)
            .build();
        row.add_prefix(&check);
        row.add_suffix(&up);
        row.add_suffix(&down);
        rows.push(CardStatRow {
            stat,
            row: row.downgrade(),
            check: check.downgrade(),
            up: up.downgrade(),
            down: down.downgrade(),
        });
        widgets.push((stat, row, check, up, down));
    }
    let ui = Rc::new(CardStatsUi {
        group: group.downgrade(),
        preview: preview.downgrade(),
        rows,
        toast,
    });
    let enabled = AppearanceState::get().card_stats();
    for (stat, row, check, up, down) in &widgets {
        group.add(row);
        check.set_active(enabled.contains(stat));
        let stat = *stat;
        {
            let ui = Rc::clone(&ui);
            check.connect_toggled(move |check| {
                let cur = AppearanceState::get().card_stats();
                ui.commit(appearance::toggle_card_stat(&cur, stat, check.is_active()));
            });
        }
        for (button, is_up) in [(up, true), (down, false)] {
            let ui = Rc::clone(&ui);
            button.connect_clicked(move |_| {
                let cur = AppearanceState::get().card_stats();
                ui.commit(appearance::move_card_stat(&cur, stat, is_up));
            });
        }
    }
    ui.layout(&enabled);
    group
}

fn focus_after_move(was_up: bool, up_sensitive: bool, down_sensitive: bool) -> Option<bool> {
    match (was_up, up_sensitive, down_sensitive) {
        (true, true, _) | (false, true, false) => Some(true),
        (false, _, true) | (true, false, true) => Some(false),
        _ => None,
    }
}

fn card_stats_preview_text(enabled: &[CardStat]) -> String {
    if enabled.is_empty() {
        return "不显示统计项".to_owned();
    }
    enabled
        .iter()
        .map(|stat| match stat {
            CardStat::View => "12.3万播放",
            CardStat::Danmaku => "4521弹幕",
            CardStat::Like => "8806点赞",
            CardStat::Pubdate => "3天前",
        })
        .collect::<Vec<_>>()
        .join(" · ")
}

/// 「动态」: the two new-dynamics alerts and the left live-following sidebar
/// toggle. Each switch applies at once (via [`AppearanceState`]), then saves
/// only its own field; a failed save only toasts.
fn dynamics_group(toast: Rc<dyn Fn(&str)>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("动态").build();
    let state = AppearanceState::get();
    let badge = adw::SwitchRow::builder()
        .title("轨上显示新动态数")
        .active(state.dyn_rail_badge())
        .build();
    let hint = adw::SwitchRow::builder()
        .title("动态页提示新动态")
        .active(state.dyn_page_hint())
        .build();
    let live_sidebar = adw::SwitchRow::builder()
        .title("动态页显示直播中栏")
        .subtitle("在动态页左侧显示正在直播的关注 UP（窗口较窄时自动隐藏）")
        .active(state.dyn_live_sidebar())
        .build();
    {
        let toast = Rc::clone(&toast);
        badge.connect_active_notify(move |row| {
            let on = row.is_active();
            AppearanceState::get().set_dyn_rail_badge(on);
            if let Err(e) = appearance::save_dyn_rail_badge(&appearance::settings_path(), on) {
                tracing::warn!(error = %e, "cannot save dynamics badge switch");
                toast(&format!("无法保存外观设置：{e}"));
            }
        });
    }
    {
        let toast = Rc::clone(&toast);
        hint.connect_active_notify(move |row| {
            let on = row.is_active();
            AppearanceState::get().set_dyn_page_hint(on);
            if let Err(e) = appearance::save_dyn_page_hint(&appearance::settings_path(), on) {
                tracing::warn!(error = %e, "cannot save dynamics hint switch");
                toast(&format!("无法保存外观设置：{e}"));
            }
        });
    }
    live_sidebar.connect_active_notify(move |row| {
        let on = row.is_active();
        AppearanceState::get().set_dyn_live_sidebar(on);
        if let Err(e) = appearance::save_dyn_live_sidebar(&appearance::settings_path(), on) {
            tracing::warn!(error = %e, "cannot save dynamics live sidebar switch");
            toast(&format!("无法保存外观设置：{e}"));
        }
    });
    group.add(&badge);
    group.add(&hint);
    group.add(&live_sidebar);
    group
}

/// 「搜索」: auto-focus the search entry when entering or re-selecting Search.
/// Applies at once (via [`AppearanceState`]), then saves only its own field;
/// a failed save only toasts.
fn search_group(toast: Rc<dyn Fn(&str)>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("搜索").build();
    let auto_focus = adw::SwitchRow::builder()
        .title("进入搜索页时自动聚焦搜索栏")
        .subtitle("点击导航栏「搜索」切入搜索页时自动激活输入框")
        .active(AppearanceState::get().search_auto_focus())
        .build();
    auto_focus.connect_active_notify(move |row| {
        let on = row.is_active();
        AppearanceState::get().set_search_auto_focus(on);
        if let Err(e) = appearance::save_search_auto_focus(&appearance::settings_path(), on) {
            tracing::warn!(error = %e, "cannot save search auto-focus switch");
            toast(&format!("无法保存外观设置：{e}"));
        }
    });
    group.add(&auto_focus);
    group
}

/// 「消息」: the rail unread-message badge. Applies at once (the state
/// broadcast hides / shows the badge; unread checks continue either way),
/// then saves only its own field; a failed save only toasts.
fn messages_group(toast: Rc<dyn Fn(&str)>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("消息").build();
    let badge = adw::SwitchRow::builder()
        .title("轨上显示未读消息数")
        .active(AppearanceState::get().msg_rail_badge())
        .build();
    badge.connect_active_notify(move |row| {
        let on = row.is_active();
        AppearanceState::get().set_msg_rail_badge(on);
        if let Err(e) = appearance::save_msg_rail_badge(&appearance::settings_path(), on) {
            tracing::warn!(error = %e, "cannot save message badge switch");
            toast(&format!("无法保存外观设置：{e}"));
        }
    });
    group.add(&badge);
    group
}

fn move_button(icon: &str, tooltip: &str) -> gtk4::Button {
    gtk4::Button::builder()
        .icon_name(icon)
        .tooltip_text(tooltip)
        .valign(gtk4::Align::Center)
        .css_classes(["flat", theme::ICON_BTN, theme::SETTINGS_SORT_BTN])
        .build()
}

fn home_group(
    layout: Rc<LayoutStore>,
    toast: Rc<dyn Fn(&str)>,
) -> (adw::PreferencesGroup, adw::SpinRow, adw::SpinRow) {
    let group = adw::PreferencesGroup::builder().title("首页").build();
    let current = layout.current().home;
    let feed = column_spin("推荐列数", 1, 6, current.feed_columns);
    let dynamics = column_spin("动态列数", 1, 3, current.dynamics_columns);
    bind_column_spin(
        &feed,
        Rc::clone(&layout),
        Rc::clone(&toast),
        1,
        6,
        save_feed_columns,
    );
    bind_column_spin(
        &dynamics,
        Rc::clone(&layout),
        Rc::clone(&toast),
        1,
        3,
        LayoutStore::set_dynamics_columns,
    );
    sync_spins_from_store(&feed, &dynamics, &layout);
    group.add(&feed);
    group.add(&dynamics);
    (group, feed, dynamics)
}

fn column_spin(title: &str, min: u8, max: u8, value: u8) -> adw::SpinRow {
    let row = adw::SpinRow::with_range(f64::from(min), f64::from(max), 1.0);
    row.set_title(title);
    row.set_digits(0);
    row.set_numeric(true);
    row.set_value(f64::from(value.clamp(min, max)));
    row
}

fn bind_column_spin(
    row: &adw::SpinRow,
    layout: Rc<LayoutStore>,
    toast: Rc<dyn Fn(&str)>,
    min: u8,
    max: u8,
    save: fn(&LayoutStore, u8) -> std::io::Result<()>,
) {
    let weak = row.downgrade();
    row.connect_notify_local(Some("value"), move |_, _| {
        let Some(row) = weak.upgrade() else {
            return;
        };
        let n = (row.value().round() as u8).clamp(min, max);
        // `save` is a no-op for an unchanged value (the store echo path).
        if let Err(e) = save(&layout, n) {
            tracing::warn!(error = %e, "cannot save home columns");
            toast(&format!("无法保存布局：{e}"));
        }
    });
}

/// Feed columns have one writer (this page); dynamics columns go through
/// [`LayoutStore::set_dynamics_columns`], shared with the dynamics header.
fn save_feed_columns(layout: &LayoutStore, n: u8) -> std::io::Result<()> {
    let mut next = layout.current();
    if next.home.feed_columns == n {
        return Ok(());
    }
    next.home.feed_columns = n;
    layout.replace_and_save(next)
}

fn sync_spins_from_store(feed: &adw::SpinRow, dynamics: &adw::SpinRow, layout: &Rc<LayoutStore>) {
    let feed_weak = feed.downgrade();
    let dyn_weak = dynamics.downgrade();
    layout.subscribe_while(Box::new(move |cfg| {
        let Some(feed) = feed_weak.upgrade() else {
            return false;
        };
        let Some(dynamics) = dyn_weak.upgrade() else {
            return false;
        };
        if (feed.value().round() as u8) != cfg.home.feed_columns {
            feed.set_value(f64::from(cfg.home.feed_columns));
        }
        if (dynamics.value().round() as u8) != cfg.home.dynamics_columns {
            dynamics.set_value(f64::from(cfg.home.dynamics_columns));
        }
        true
    }));
}

fn wire_column_subtitles(
    page: &adw::NavigationPage,
    feed: adw::SpinRow,
    dynamics: adw::SpinRow,
    layout: Rc<LayoutStore>,
) {
    let wired = Rc::new(Cell::new(false));
    let refresh = Rc::new({
        let feed = feed.downgrade();
        let dynamics = dynamics.downgrade();
        let layout = Rc::downgrade(&layout);
        move |window: &gtk4::Window| {
            let Some(layout) = layout.upgrade() else {
                return;
            };
            let Some(feed) = feed.upgrade() else {
                return;
            };
            let Some(dynamics) = dynamics.upgrade() else {
                return;
            };
            refresh_column_subtitles(&feed, &dynamics, window, &layout);
        }
    });
    {
        let page = page.downgrade();
        let refresh = Rc::clone(&refresh);
        layout.subscribe_while(Box::new(move |_| {
            let Some(page) = page.upgrade() else {
                return false;
            };
            // Hidden dest: wait for map. Subtitle is settings-only; updating
            // an unmapped row must not invalidate the visible dest.
            if !page.is_mapped() {
                return true;
            }
            let Some(window) = page.root().and_downcast::<gtk4::Window>() else {
                return true;
            };
            refresh(&window);
            true
        }));
    }
    let refresh_on_map = Rc::clone(&refresh);
    page.connect_map(move |page| {
        let Some(window) = page.root().and_downcast::<gtk4::Window>() else {
            return;
        };
        refresh_on_map(&window);
        if wired.replace(true) {
            return;
        }
        for prop in ["default-width", "maximized", "fullscreened"] {
            let refresh = Rc::clone(&refresh_on_map);
            let page = page.downgrade();
            window.connect_notify_local(Some(prop), move |w, _| {
                let Some(page) = page.upgrade() else {
                    return;
                };
                if !page.is_mapped() {
                    return;
                }
                refresh(w);
            });
        }
    });
}

fn refresh_column_subtitles(
    feed: &adw::SpinRow,
    dynamics: &adw::SpinRow,
    window: &gtk4::Window,
    layout: &LayoutStore,
) {
    let width = if window.width() > 1 {
        window.width()
    } else {
        window.default_width()
    };
    let cfg = layout.current();
    let side_rail = matches!(cfg.nav.position, RailSide::Left | RailSide::Right);
    let x = max_columns_for_grid_width(estimate_grid_width(width, side_rail));
    let feed_text = column_subtitle(x.min(6) as u8, cfg.home.feed_columns);
    let dyn_text = column_subtitle(x.min(3) as u8, cfg.home.dynamics_columns);
    if feed.subtitle().as_deref() != Some(feed_text.as_str()) {
        feed.set_subtitle(&feed_text);
    }
    if dynamics.subtitle().as_deref() != Some(dyn_text.as_str()) {
        dynamics.set_subtitle(&dyn_text);
    }
}

fn column_subtitle(max_shown: u8, configured: u8) -> String {
    let text = format!("当前窗口宽度下最多显示 {max_shown} 列");
    if configured > max_shown {
        format!("{text}，放宽窗口后显示 {configured} 列")
    } else {
        text
    }
}

fn speed_row_subtitle(s: &crate::shortcuts::ShortcutSettings) -> String {
    use crate::shortcuts::ShortcutAction;
    match (
        s.binding(ShortcutAction::SpeedDown),
        s.binding(ShortcutAction::SpeedUp),
    ) {
        (Some(down), Some(up)) => {
            format!(
                "播放时也可用 {} / {} 调整",
                down.display_string(),
                up.display_string()
            )
        }
        (Some(down), None) => format!("播放时也可用 {} 降低", down.display_string()),
        (None, Some(up)) => format!("播放时也可用 {} 提高", up.display_string()),
        (None, None) => "默认播放倍速".to_owned(),
    }
}

fn subtitle_row_subtitle(s: &crate::shortcuts::ShortcutSettings) -> String {
    match s.binding(crate::shortcuts::ShortcutAction::ToggleSubtitle) {
        Some(chord) => format!(
            "有这种字幕的视频自动显示；播放时也可用 {} 开关",
            chord.display_string()
        ),
        None => "有这种字幕的视频自动显示".to_owned(),
    }
}

fn shortcuts_summary_subtitle(s: &crate::shortcuts::ShortcutSettings) -> String {
    let total = crate::shortcuts::ShortcutAction::COUNT;
    let customized = s.customized_count();
    if customized == 0 {
        format!("共 {total} 项可自定义快捷键（均为默认）")
    } else {
        format!("共 {total} 项可自定义快捷键（已自定义 {customized} 项）")
    }
}

/// 「快捷键」: entry to the dedicated keyboard shortcuts sub-page synced live
/// to `shortcuts.json`. Reset-all lives inside the sub-page header.
fn shortcuts_group(
    toast: Rc<dyn Fn(&str)>,
    push: Rc<dyn Fn(adw::NavigationPage)>,
) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("快捷键").build();
    let current = crate::shortcuts::settings();

    let entry = adw::ActionRow::builder()
        .title("键盘快捷键")
        .subtitle(shortcuts_summary_subtitle(&current))
        .activatable(true)
        .build();
    entry.add_suffix(&chevron());
    entry.connect_activated(move |_| {
        push(crate::pages::shortcuts::build_page(
            crate::pages::shortcuts::ShortcutsCtx {
                toast: Rc::clone(&toast),
            },
        ));
    });

    let entry_weak = entry.downgrade();
    let listener: crate::shortcuts::Listener = Rc::new(move |s| {
        if let Some(row) = entry_weak.upgrade() {
            let text = shortcuts_summary_subtitle(s);
            if row.subtitle().as_deref() != Some(text.as_str()) {
                row.set_subtitle(&text);
            }
        }
    });
    crate::shortcuts::subscribe(&listener);
    group.connect_destroy(move |_| {
        let _keep = &listener;
    });

    group.add(&entry);
    group
}

fn experimental_group(
    layout: Rc<LayoutStore>,
    toast: Rc<dyn Fn(&str)>,
    push: Rc<dyn Fn(adw::NavigationPage)>,
    load_source: LoadSource,
) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder()
        .title("实验性功能")
        .description("以下功能不保证稳定性与可用性，可能存在缺陷或在后续版本中变更或移除")
        .build();
    let enabled = AppearanceState::get().experimental_features();

    let toggle = adw::SwitchRow::builder()
        .title("显示实验性功能")
        .subtitle("开启后显示实验性功能入口")
        .active(enabled)
        .build();

    let editor = adw::ActionRow::builder()
        .title("布局编辑器")
        .subtitle("自定义导航栏和视频详情页")
        .activatable(true)
        .visible(enabled)
        .build();
    editor.add_suffix(&chevron());
    {
        let layout = Rc::clone(&layout);
        let toast = Rc::clone(&toast);
        editor.connect_activated(move |_| {
            push(layout_editor::build_page(EditorCtx {
                layout: Rc::clone(&layout),
                toast: Rc::clone(&toast),
                load_source,
            }));
        });
    }

    let restore = adw::ActionRow::builder()
        .title("恢复默认布局")
        .activatable(false)
        .visible(enabled)
        .build();
    let restore_button = gtk4::Button::builder()
        .label("恢复")
        .valign(gtk4::Align::Center)
        .css_classes([theme::SETTINGS_PILL_BTN])
        .build();
    restore.add_suffix(&restore_button);
    {
        let toast = Rc::clone(&toast);
        restore_button.connect_clicked(move |button| {
            let layout = Rc::clone(&layout);
            let toast = Rc::clone(&toast);
            let window = button.root().and_downcast::<gtk4::Window>();
            present_restore_default_confirm(window.as_ref(), move || {
                match layout.replace_and_save(LayoutConfig::default()) {
                    Ok(()) => toast("已恢复默认布局"),
                    Err(e) => {
                        tracing::warn!(error = %e, "cannot save default layout");
                        toast(&format!("无法保存布局：{e}"));
                    }
                }
            });
        });
    }

    {
        let editor_weak = editor.downgrade();
        let restore_weak = restore.downgrade();
        toggle.connect_active_notify(move |row| {
            let on = row.is_active();
            if let Some(editor) = editor_weak.upgrade() {
                editor.set_visible(on);
            }
            if let Some(restore) = restore_weak.upgrade() {
                restore.set_visible(on);
            }
            AppearanceState::get().set_experimental_features(on);
            if let Err(e) = appearance::save_experimental_features(&appearance::settings_path(), on)
            {
                tracing::warn!(error = %e, "cannot save experimental features switch");
                toast(&format!("无法保存外观设置：{e}"));
            }
        });
    }

    group.add(&toggle);
    group.add(&editor);
    group.add(&restore);

    group
}

fn about_group(toast: Rc<dyn Fn(&str)>) -> adw::PreferencesGroup {
    let group = adw::PreferencesGroup::builder().title("关于").build();

    let version = adw::ActionRow::builder().title("版本").build();
    version.add_suffix(
        &gtk4::Label::builder()
            .label(env!("CARGO_PKG_VERSION"))
            .valign(gtk4::Align::Center)
            .css_classes(["dim-label", theme::SETTINGS_ROW_VALUE])
            .build(),
    );
    group.add(&version);

    let path = crate::config::config_dir().display().to_string();
    let dir = adw::ActionRow::builder()
        .title("配置目录")
        .subtitle(&path)
        .subtitle_lines(2)
        .activatable(true)
        .css_classes([theme::SETTINGS_MONO_ROW])
        .build();
    let copy = gtk4::Button::builder()
        .icon_name(crate::icons::COPY)
        .valign(gtk4::Align::Center)
        .css_classes(["flat", theme::ICON_BTN])
        .tooltip_text("复制路径")
        .build();
    copy.connect_clicked(move |btn| {
        btn.clipboard().set_text(&path);
        toast("已复制");
    });
    dir.add_suffix(&copy);
    dir.set_activatable_widget(Some(&copy));
    group.add(&dir);

    group
}

fn chevron() -> gtk4::Image {
    let image = gtk4::Image::from_icon_name(crate::icons::CHEVRON_RIGHT);
    image.add_css_class("dim-label");
    image
}

fn present_restore_default_confirm(
    parent: Option<&impl glib::object::IsA<gtk4::Window>>,
    on_restore: impl Fn() + 'static,
) {
    crate::confirm_dialog::present_confirm(
        parent,
        crate::confirm_dialog::ConfirmSpec {
            heading: "恢复默认布局？",
            body: "当前自定义将丢失。",
            warning: None,
            confirm_id: "restore",
            confirm_label: "恢复",
            tone: crate::confirm_dialog::ConfirmTone::DestructiveFill,
        },
        on_restore,
    );
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn color_scheme_indices_round_trip() {
        for (scheme, idx) in [
            (ColorScheme::System, 0),
            (ColorScheme::Light, 1),
            (ColorScheme::Dark, 2),
        ] {
            assert_eq!(color_scheme_index(scheme), idx);
            assert_eq!(color_scheme_from_index(idx), scheme);
        }
        assert_eq!(color_scheme_from_index(3), ColorScheme::System);
        assert_eq!(color_scheme_from_index(u32::MAX), ColorScheme::System);
    }

    #[test]
    fn scroll_targets_clamp_to_the_viewport() {
        assert_eq!(scroll_target_for_group(10.0, 1000.0, 300.0), 0.0);
        assert_eq!(scroll_target_for_group(224.0, 1000.0, 300.0), 200.0);
        assert_eq!(scroll_target_for_group(999.0, 1000.0, 300.0), 700.0);
        assert_eq!(scroll_target_for_group(224.0, 100.0, 300.0), 0.0);
    }

    #[test]
    fn active_sections_follow_top_middle_and_bottom() {
        let ys = [24.0, 200.0, 500.0, 800.0];
        assert_eq!(active_section_for_scroll(0.0, 1000.0, 300.0, &[]), 0);
        assert_eq!(active_section_for_scroll(0.0, 1000.0, 300.0, &ys), 0);
        assert_eq!(active_section_for_scroll(168.0, 1000.0, 300.0, &ys), 1);
        assert_eq!(active_section_for_scroll(468.0, 1000.0, 300.0, &ys), 2);
        assert_eq!(active_section_for_scroll(699.0, 1000.0, 300.0, &ys), 3);
        assert_eq!(active_section_for_scroll(0.0, 100.0, 300.0, &ys), 0);
    }

    #[test]
    fn previews_follow_enabled_order() {
        assert_eq!(card_stats_preview_text(&[]), "不显示统计项");
        assert_eq!(card_stats_preview_text(&[CardStat::Like]), "8806点赞");
        assert_eq!(
            card_stats_preview_text(&[CardStat::Pubdate, CardStat::View, CardStat::Danmaku]),
            "3天前 · 12.3万播放 · 4521弹幕"
        );
    }

    #[test]
    fn column_subtitles_only_explain_excess_columns() {
        for n in [2, 4] {
            assert_eq!(column_subtitle(4, n), "当前窗口宽度下最多显示 4 列");
        }
        assert_eq!(
            column_subtitle(4, 6),
            "当前窗口宽度下最多显示 4 列，放宽窗口后显示 6 列"
        );
    }

    #[test]
    fn move_focus_stays_on_the_row_at_either_end() {
        assert_eq!(focus_after_move(true, true, true), Some(true));
        assert_eq!(focus_after_move(false, true, true), Some(false));
        assert_eq!(focus_after_move(true, false, true), Some(false));
        assert_eq!(focus_after_move(false, true, false), Some(true));
        assert_eq!(focus_after_move(true, false, false), None);
    }

    /// Spawn before GTK/mpv start threads, without process-global environment mutation.
    pub(crate) fn isolate_widget_test(name: &str) -> bool {
        if std::env::var("BILINUX_S10A_WIDGET_CHILD").as_deref() == Ok(name) {
            return false;
        }
        let dir = std::env::temp_dir().join(format!(
            "bilinux-s10a-{}-{}",
            name.rsplit("::").next().unwrap(),
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("isolated config");
        let result = std::process::Command::new(std::env::current_exe().expect("test executable"))
            .args([
                "--exact",
                name,
                "--ignored",
                "--test-threads=1",
                "--nocapture",
            ])
            .env("BILINUX_S10A_WIDGET_CHILD", name)
            .env("BILINUX_CONFIG_DIR", &dir)
            .status()
            .expect("isolated widget test");
        std::fs::remove_dir_all(&dir).expect("remove isolated config");
        assert!(result.success(), "{name}: {result}");
        true
    }

    pub(crate) fn settle(ms: u64) {
        let context = glib::MainContext::default();
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    pub(crate) fn descendants(widget: &gtk4::Widget) -> Vec<gtk4::Widget> {
        let mut result = vec![widget.clone()];
        let mut child = widget.first_child();
        while let Some(w) = child {
            result.extend(descendants(&w));
            child = w.next_sibling();
        }
        result
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn settings_page_widget_checks() {
        if isolate_widget_test("pages::settings::tests::settings_page_widget_checks") {
            return;
        }
        gtk4::init().expect("display");
        adw::init().expect("adw");
        AppearanceState::get().set_card_stats(&CardStat::ALL);
        let layout = Rc::new(LayoutStore::new(
            crate::config::config_dir().join("layout.json"),
            LayoutConfig::default(),
        ));
        let layout_weak = Rc::downgrade(&layout);
        let messages = Rc::new(RefCell::new(Vec::<String>::new()));
        let message_sink = Rc::clone(&messages);
        let pushed_tags = Rc::new(RefCell::new(Vec::<String>::new()));
        let tags_sink = Rc::clone(&pushed_tags);
        let page = build_page(SettingsCtx {
            layout: Rc::clone(&layout),
            toast: Rc::new(move |text| message_sink.borrow_mut().push(text.to_owned())),
            push: Rc::new(move |p| {
                if let Some(tag) = p.tag() {
                    tags_sink.borrow_mut().push(tag.to_string());
                }
            }),
            load_source: LoadSource::Default,
        });
        let window = gtk4::Window::builder()
            .default_width(960)
            .default_height(720)
            .child(&page)
            .build();
        crate::app_window::reset_stale_focus_chain(&window);
        window.present();
        settle(350);
        let widgets = descendants(page.upcast_ref());
        let chips: Vec<_> = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<gtk4::ToggleButton>().ok())
            .filter(|b| b.has_css_class(theme::CHIP_BTN))
            .collect();
        assert_eq!(chips.len(), 10);
        assert_eq!(
            chips
                .iter()
                .map(|b| b.label().unwrap().to_string())
                .collect::<Vec<_>>(),
            GROUP_TITLES
        );
        let groups: Vec<_> = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<adw::PreferencesGroup>().ok())
            .collect();
        assert_eq!(groups.len(), 10);
        assert_eq!(groups[7].title(), "快捷键");
        assert_eq!(groups[8].title(), "实验性功能");
        let combo_rows: Vec<_> = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<adw::ComboRow>().ok())
            .collect();
        assert_eq!(combo_rows.len(), 8);
        for row in &combo_rows {
            let pop = descendants(row.upcast_ref())
                .into_iter()
                .find_map(|w| w.downcast::<gtk4::Popover>().ok())
                .expect("ComboRow popover");
            assert!(
                !pop.has_arrow(),
                "{} must disable popover arrow",
                row.title()
            );
            assert_eq!(
                pop.halign(),
                gtk4::Align::End,
                "{} popover must align to end",
                row.title()
            );
            let sw = descendants(pop.upcast_ref())
                .into_iter()
                .find_map(|w| w.downcast::<gtk4::ScrolledWindow>().ok())
                .expect("ComboRow scrolled window");
            assert_eq!(
                sw.policy(),
                (gtk4::PolicyType::Never, gtk4::PolicyType::External),
                "{} popover must hide scrollbar via External policy",
                row.title()
            );
        }
        let color_row = combo_rows.iter().find(|r| r.title() == "颜色模式").unwrap();
        let color_popover = descendants(color_row.upcast_ref())
            .into_iter()
            .find_map(|w| w.downcast::<gtk4::Popover>().ok())
            .expect("color_scheme popover");
        color_popover.popup();
        settle(150);
        assert!(
            color_popover.is_mapped(),
            "color_scheme popover must be mapped onscreen"
        );
        for sb in descendants(color_popover.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk4::Scrollbar>().ok())
        {
            assert!(
                !sb.is_mapped(),
                "ComboRow popover scrollbar must stay hidden"
            );
        }
        assert!(color_row.height() >= 50);
        let option_rows: Vec<_> = descendants(color_popover.upcast_ref())
            .into_iter()
            .filter(|w| w.css_name() == "row")
            .collect();
        assert!(option_rows.len() >= 3);
        for opt in &option_rows {
            assert_eq!(opt.height(), 34, "ComboRow option rows should stay compact");
        }
        drop(option_rows);
        color_popover.popdown();
        settle(100);
        drop(color_popover);
        drop(combo_rows);
        assert!(
            (groups[0].compute_bounds(&page).unwrap().x()
                - chips[0].compute_bounds(&page).unwrap().x())
            .abs()
                < 1.0,
            "chips align with group titles"
        );
        let scroll = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<gtk4::ScrolledWindow>().ok())
            .find(|w| w.hscrollbar_policy() == gtk4::PolicyType::Never)
            .unwrap();
        let adj = scroll.vadjustment();
        chips[2].set_active(true);
        settle(350);
        let clamp = descendants(scroll.upcast_ref())
            .into_iter()
            .find(|w| w.is::<adw::Clamp>())
            .unwrap();
        let target = groups[2].compute_bounds(&clamp).unwrap().y() as f64;
        assert!(
            (adj.value() - scroll_target_for_group(target, adj.upper(), adj.page_size())).abs()
                < 1.0
        );
        adj.set_value(adj.upper() - adj.page_size());
        assert!(chips[9].is_active());
        adj.set_value(0.0);
        assert!(chips[0].is_active());
        let settings = gtk4::Settings::default().unwrap();
        let animations = settings.property::<bool>("gtk-enable-animations");
        settings.set_property("gtk-enable-animations", false);
        chips[3].set_active(true);
        let y = groups[3].compute_bounds(&clamp).unwrap().y() as f64;
        assert!(
            (adj.value() - scroll_target_for_group(y, adj.upper(), adj.page_size())).abs() < 1.0
        );
        settings.set_property("gtk-enable-animations", animations);
        let rows: Vec<_> = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<adw::ActionRow>().ok())
            .collect();
        let preview = rows.iter().find(|r| r.title() == "预览").unwrap();
        assert_eq!(
            preview.subtitle().unwrap(),
            card_stats_preview_text(&CardStat::ALL)
        );
        let stat_rows: Vec<_> = rows
            .iter()
            .filter(|r| CardStat::ALL.iter().any(|s| s.title() == r.title()))
            .collect();
        for row in &stat_rows {
            let check = descendants(row.upcast_ref())
                .into_iter()
                .find_map(|w| w.downcast::<gtk4::CheckButton>().ok())
                .unwrap();
            assert!(check.is_active());
            assert_eq!(row.activatable_widget(), Some(check.upcast()));
        }
        let find_move = |stat: CardStat, icon: &str| -> gtk4::Button {
            let row = stat_rows
                .iter()
                .find(|r| r.title() == stat.title())
                .unwrap();
            descendants(row.upcast_ref())
                .into_iter()
                .filter_map(|w| w.downcast::<gtk4::Button>().ok())
                .find(|b| b.icon_name().as_deref() == Some(icon))
                .unwrap()
        };
        adj.set_value(scroll_target_for_group(
            target,
            adj.upper(),
            adj.page_size(),
        ));
        let up = find_move(CardStat::Danmaku, crate::icons::ARROW_UP);
        let down = find_move(CardStat::Danmaku, crate::icons::ARROW_DOWN);
        assert!(up.grab_focus());
        up.emit_clicked();
        assert!(!up.is_sensitive());
        assert!(
            down.has_focus(),
            "focus falls back to the same row's down button"
        );
        assert!(
            preview
                .subtitle()
                .unwrap()
                .starts_with("4521弹幕 · 12.3万播放")
        );
        let last_up = find_move(CardStat::Like, crate::icons::ARROW_UP);
        let last_down = find_move(CardStat::Like, crate::icons::ARROW_DOWN);
        assert!(last_down.grab_focus());
        last_down.emit_clicked();
        assert!(!last_down.is_sensitive());
        assert!(last_up.has_focus());
        for row in stat_rows {
            descendants(row.upcast_ref())
                .into_iter()
                .find_map(|w| w.downcast::<gtk4::CheckButton>().ok())
                .unwrap()
                .set_active(false);
        }
        assert_eq!(preview.subtitle().as_deref(), Some("不显示统计项"));
        let version = rows.iter().find(|r| r.title() == "版本").unwrap();
        assert!(version.subtitle().is_none_or(|s| s.is_empty()));
        assert!(
            descendants(version.upcast_ref())
                .iter()
                .any(|w| w.has_css_class(theme::SETTINGS_ROW_VALUE))
        );
        assert!(
            rows.iter()
                .any(|r| r.title() == "配置目录" && r.has_css_class(theme::SETTINGS_MONO_ROW))
        );
        let copy = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<gtk4::Button>().ok())
            .find(|b| b.tooltip_text().as_deref() == Some("复制路径"))
            .unwrap();
        copy.emit_clicked();
        assert_eq!(messages.borrow().last().map(String::as_str), Some("已复制"));
        let mut cfg = layout.current();
        cfg.home.feed_columns = 6;
        layout.replace_in_memory(cfg);
        let feed = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<adw::SpinRow>().ok())
            .find(|r| r.title() == "推荐列数")
            .unwrap();
        assert!(feed.subtitle().unwrap().contains("放宽窗口后显示 6 列"));
        let color_scheme_row = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<adw::ComboRow>().ok())
            .find(|r| r.title() == "颜色模式")
            .unwrap();
        let style_manager = adw::StyleManager::default();
        assert_eq!(color_scheme_row.selected(), 0);
        assert_eq!(theme::current_color_scheme(), ColorScheme::System);
        color_scheme_row.set_selected(1);
        assert_eq!(style_manager.color_scheme(), adw::ColorScheme::ForceLight);
        assert!(!style_manager.is_dark());
        assert_eq!(theme::current_color_scheme(), ColorScheme::Light);
        assert_eq!(
            appearance::load(&appearance::settings_path()).color_scheme,
            ColorScheme::Light
        );
        color_scheme_row.set_selected(2);
        assert_eq!(style_manager.color_scheme(), adw::ColorScheme::ForceDark);
        assert!(style_manager.is_dark());
        assert_eq!(theme::current_color_scheme(), ColorScheme::Dark);
        assert_eq!(
            appearance::load(&appearance::settings_path()).color_scheme,
            ColorScheme::Dark
        );
        color_scheme_row.set_selected(0);
        assert_eq!(style_manager.color_scheme(), adw::ColorScheme::Default);
        assert_eq!(theme::current_color_scheme(), ColorScheme::System);
        assert_eq!(
            appearance::load(&appearance::settings_path()).color_scheme,
            ColorScheme::System
        );
        drop(color_scheme_row);

        let aspect_row = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<adw::ComboRow>().ok())
            .find(|r| r.title() == "画面比例")
            .unwrap();
        assert_eq!(aspect_row.selected(), VideoAspectMode::Auto.index());
        aspect_row.set_selected(VideoAspectMode::Ratio4x3.index());
        assert_eq!(playback_mode::settings().aspect, VideoAspectMode::Ratio4x3);
        playback_mode::update(|s| s.aspect = VideoAspectMode::FillCrop).expect("update aspect");
        assert_eq!(aspect_row.selected(), VideoAspectMode::FillCrop.index());

        let fit_row = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<adw::SwitchRow>().ok())
            .find(|r| r.title() == "详情页默认贴紧视频")
            .unwrap();
        assert!(fit_row.is_active());
        fit_row.set_active(false);
        assert!(!playback_mode::settings().detail_default_fit);
        playback_mode::update(|s| s.detail_default_fit = true).expect("update fit");
        assert!(fit_row.is_active());
        drop(aspect_row);
        drop(fit_row);

        let live_sidebar_row = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<adw::SwitchRow>().ok())
            .find(|r| r.title() == "动态页显示直播中栏")
            .unwrap();
        assert!(live_sidebar_row.is_active());
        assert!(AppearanceState::get().dyn_live_sidebar());
        live_sidebar_row.set_active(false);
        assert!(!AppearanceState::get().dyn_live_sidebar());
        assert!(!appearance::load(&appearance::settings_path()).dyn_live_sidebar);
        live_sidebar_row.set_active(true);
        assert!(AppearanceState::get().dyn_live_sidebar());
        assert!(appearance::load(&appearance::settings_path()).dyn_live_sidebar);
        drop(live_sidebar_row);

        let search_focus_row = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<adw::SwitchRow>().ok())
            .find(|r| r.title() == "进入搜索页时自动聚焦搜索栏")
            .unwrap();
        assert!(search_focus_row.is_active());
        assert!(AppearanceState::get().search_auto_focus());
        search_focus_row.set_active(false);
        assert!(!AppearanceState::get().search_auto_focus());
        assert!(!appearance::load(&appearance::settings_path()).search_auto_focus);
        search_focus_row.set_active(true);
        assert!(AppearanceState::get().search_auto_focus());
        assert!(appearance::load(&appearance::settings_path()).search_auto_focus);
        drop(search_focus_row);

        let shortcuts_entry = rows.iter().find(|r| r.title() == "键盘快捷键").unwrap();
        assert_eq!(
            shortcuts_entry.subtitle().as_deref(),
            Some("共 24 项可自定义快捷键（均为默认）")
        );
        assert!(
            !rows.iter().any(|r| r.title() == "恢复默认快捷键"),
            "reset-all shortcuts row belongs only on the shortcuts sub-page"
        );
        shortcuts_entry.emit_by_name::<()>("activated", &[]);
        assert_eq!(
            pushed_tags.borrow().last().map(String::as_str),
            Some("shortcuts")
        );
        crate::shortcuts::set_binding(
            crate::shortcuts::ShortcutAction::PlayPause,
            crate::shortcuts::KeyChord::normalize(
                gtk4::gdk::Key::k,
                gtk4::gdk::ModifierType::empty(),
            ),
        )
        .expect("set test binding");
        assert_eq!(
            shortcuts_entry.subtitle().as_deref(),
            Some("共 24 项可自定义快捷键（已自定义 1 项）")
        );
        crate::shortcuts::reset_all().expect("reset test shortcuts");
        assert_eq!(
            shortcuts_entry.subtitle().as_deref(),
            Some("共 24 项可自定义快捷键（均为默认）")
        );

        let exp_toggle = widgets
            .iter()
            .filter_map(|w| w.clone().downcast::<adw::SwitchRow>().ok())
            .find(|r| r.title() == "显示实验性功能")
            .unwrap();
        let editor_row = rows.iter().find(|r| r.title() == "布局编辑器").unwrap();
        let restore_row = rows.iter().find(|r| r.title() == "恢复默认布局").unwrap();
        assert!(!exp_toggle.is_active());
        assert!(!AppearanceState::get().experimental_features());
        assert!(!editor_row.is_visible());
        assert!(!restore_row.is_visible());
        exp_toggle.set_active(true);
        assert!(AppearanceState::get().experimental_features());
        assert!(appearance::load(&appearance::settings_path()).experimental_features);
        assert!(editor_row.is_visible());
        assert!(restore_row.is_visible());

        let restore = descendants(restore_row.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk4::Button>().ok())
            .find(|b| b.has_css_class(theme::SETTINGS_PILL_BTN))
            .unwrap();
        restore.emit_clicked();
        settle(100);
        let dialog = gtk4::Window::list_toplevels()
            .into_iter()
            .find_map(|w| w.downcast::<adw::MessageDialog>().ok())
            .unwrap();
        assert_eq!(dialog.heading().as_deref(), Some("恢复默认布局？"));
        assert_eq!(dialog.body(), "当前自定义将丢失。");
        assert_eq!(dialog.default_width(), 372);
        assert_eq!(dialog.default_response().as_deref(), Some("cancel"));
        assert!(dialog.has_css_class("fav-delete-dialog"));
        dialog.response("restore");
        assert_eq!(layout.current(), LayoutConfig::default());
        assert_eq!(
            messages.borrow().last().map(String::as_str),
            Some("已恢复默认布局")
        );
        drop(dialog);

        exp_toggle.set_active(false);
        assert!(!AppearanceState::get().experimental_features());
        assert!(!appearance::load(&appearance::settings_path()).experimental_features);
        assert!(!editor_row.is_visible());
        assert!(!restore_row.is_visible());
        drop(exp_toggle);
        let _ = (editor_row, restore_row);
        drop(feed);
        drop(copy);
        drop(restore);
        // Count only actual paints, never request continuous frame-clock updates.
        gtk4::prelude::GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
        // The user's gtk.css can cascade palette/row transitions for several seconds.
        settle(8500);
        let paints = Rc::new(Cell::new(0));
        let counter = Rc::clone(&paints);
        window
            .frame_clock()
            .unwrap()
            .connect_after_paint(move |_| counter.set(counter.get() + 1));
        settle(250);
        assert_eq!(paints.get(), 0, "idle settings page must not redraw");
        window.destroy();
        drop(widgets);
        drop(rows);
        drop(groups);
        drop(chips);
        drop(scroll);
        drop(clamp);
        drop(page);
        drop(window);
        drop(layout);
        settle(30);
        assert!(
            layout_weak.upgrade().is_none(),
            "settings listeners must not retain their store"
        );
    }
}
