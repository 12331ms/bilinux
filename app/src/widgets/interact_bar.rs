//! Interaction button row in the intro panel: like / coin / favourite,
//! each a 48 px transparent button (28 px glyph + 16 px count, highlighted
//! with `--accent-color` and a filled glyph when done). Long-pressing
//! like (1 s) runs the one-tap triple; a 36 px linear progress ring around
//! the 28 px thumb icon runs only while held via a one-shot
//! `adw::TimedAnimation` (zero frames at rest, preserved under reduced
//! motion). All state and requests live in [`Interactions`]; this widget
//! only renders and forwards clicks.

use std::cell::{Cell, OnceCell, RefCell};
use std::rc::{Rc, Weak};

use gtk4::glib;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{graphene, gsk};
use libadwaita as adw;
use libadwaita::prelude::AnimationExt;

use crate::feed_model::format_views;
use crate::interact::{InteractModel, Interactions, Op, Status, Subscriber};
use crate::theme;
use crate::widgets::stat_icon::{StatGlyph, StatIcon};
use crate::widgets::wrap_box::WrapBox;

/// Hold time for the triple (1 s).
const TRIPLE_HOLD_MS: f64 = 1000.0;
const TRIPLE_CHARGE_DELAY_MS: u64 = 280;
const TRIPLE_CHARGE_MS: u32 = TRIPLE_HOLD_MS as u32 - TRIPLE_CHARGE_DELAY_MS as u32;
/// Detail interaction glyph box (logical px).
const DETAIL_ICON_SIZE: i32 = 28;
/// Default glyph box for [`Item::new`].
const ICON_SIZE: i32 = 16;
/// Leave 4 px around the thumb, matching the first button's CSS offset.
const CHARGE_BOX_SIZE: i32 = DETAIL_ICON_SIZE + 8;
/// Triple-charge ring stroke width (logical px).
const RING_STROKE: f32 = 2.5;

/// Build the clockwise progress ring path starting at 12 o'clock for
/// `progress` in `(0, 1]`. Returns `None` when `progress <= 0`.
fn charge_ring_path(w: f32, h: f32, progress: f64) -> Option<gsk::Path> {
    if progress <= 0.0 || w <= RING_STROKE || h <= RING_STROKE {
        return None;
    }
    let p = progress.clamp(0.0, 1.0) as f32;
    let cx = w / 2.0;
    let cy = h / 2.0;
    let r = (w.min(h) - RING_STROKE) / 2.0;
    let builder = gsk::PathBuilder::new();
    if p >= 0.999 {
        builder.add_circle(&graphene::Point::new(cx, cy), r);
    } else {
        let theta = p * std::f32::consts::TAU;
        let end_angle = -std::f32::consts::FRAC_PI_2 + theta;
        let ex = cx + r * end_angle.cos();
        let ey = cy + r * end_angle.sin();
        builder.move_to(cx, cy - r);
        builder.svg_arc_to(r, r, 0.0, p > 0.5, true, ex, ey);
    }
    Some(builder.to_path())
}

mod charge_imp {
    use super::*;

    #[derive(Default)]
    pub struct ChargeRing {
        pub(super) progress: Cell<f64>,
        pub(super) delay_source: RefCell<Option<glib::SourceId>>,
        pub(super) anim: RefCell<Option<adw::TimedAnimation>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ChargeRing {
        const NAME: &'static str = "BilinuxChargeRing";
        type Type = super::ChargeRing;
        type ParentType = gtk4::Widget;
    }

    impl ObjectImpl for ChargeRing {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_halign(gtk4::Align::Center);
            obj.set_valign(gtk4::Align::Center);
            obj.set_accessible_role(gtk4::AccessibleRole::Presentation);
            obj.add_css_class(theme::DETAIL_CHARGE_RING);
        }

        fn dispose(&self) {
            self.obj().stop();
            self.anim.borrow_mut().take();
        }
    }

    impl WidgetImpl for ChargeRing {
        fn unmap(&self) {
            self.obj().stop();
            self.parent_unmap();
        }

        fn measure(&self, _orientation: gtk4::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            (CHARGE_BOX_SIZE, CHARGE_BOX_SIZE, -1, -1)
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let progress = self.progress.get();
            if progress <= 0.0 {
                return;
            }
            let obj = self.obj();
            let (w, h) = (obj.width() as f32, obj.height() as f32);
            if let Some(path) = charge_ring_path(w, h, progress) {
                let stroke = gsk::Stroke::new(RING_STROKE);
                stroke.set_line_cap(gsk::LineCap::Round);
                snapshot.append_stroke(&path, &stroke, &obj.color());
            }
        }
    }
}

glib::wrapper! {
    /// 36 × 36 overlay widget that draws only the 2.5 px clockwise triple-charge
    /// ring in `--accent-color` while held (`progress > 0`). Sits over a plain
    /// 28 × 28 `StatIcon` so the thumb inherits the button's CSS `color` and
    /// redraws automatically when `bilinux-interact-done` toggles.
    pub struct ChargeRing(ObjectSubclass<charge_imp::ChargeRing>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl ChargeRing {
    pub(crate) fn new() -> Self {
        glib::Object::new()
    }

    pub(crate) fn start(&self) {
        self.stop();
        let weak = self.downgrade();
        let source = glib::timeout_add_local_once(
            std::time::Duration::from_millis(TRIPLE_CHARGE_DELAY_MS),
            move || {
                if let Some(ring) = weak.upgrade() {
                    ring.imp().delay_source.borrow_mut().take();
                    if ring.is_mapped() {
                        ring.play();
                    }
                }
            },
        );
        self.imp().delay_source.replace(Some(source));
    }

    fn play(&self) {
        let imp = self.imp();
        let anim = imp
            .anim
            .borrow_mut()
            .get_or_insert_with(|| {
                let weak = self.downgrade();
                let target = adw::CallbackAnimationTarget::new(move |value| {
                    if let Some(ring) = weak.upgrade()
                        && (ring.imp().progress.get() - value).abs() > f64::EPSILON
                    {
                        ring.imp().progress.set(value);
                        ring.queue_draw();
                    }
                });
                let anim = adw::TimedAnimation::new(self, 0.0, 1.0, TRIPLE_CHARGE_MS, target);
                anim.set_easing(adw::Easing::Linear);
                // Keep the triple-hold progress ring visible under reduced motion.
                anim.set_follow_enable_animations_setting(false);
                anim
            })
            .clone();
        anim.play();
    }

    pub(crate) fn stop(&self) {
        let imp = self.imp();
        if let Some(source) = imp.delay_source.borrow_mut().take() {
            source.remove();
        }
        if let Some(anim) = imp.anim.borrow().as_ref() {
            anim.pause();
            anim.reset();
        }
        if imp.progress.replace(0.0) != 0.0 {
            self.queue_draw();
        }
    }

    #[cfg(test)]
    pub(crate) fn progress(&self) -> f64 {
        self.imp().progress.get()
    }

    #[cfg(test)]
    pub(crate) fn anim_state(&self) -> Option<adw::AnimationState> {
        self.imp().anim.borrow().as_ref().map(|a| a.state())
    }
}

/// Build the like button's 36 × 36 icon slot: a 28 × 28 `StatIcon` centered
/// as the base child (inherits the button's CSS `color` directly, just like
/// coin and fav) overlaid with a non-targeting [`ChargeRing`].
fn build_like_icon_slot() -> (gtk4::Overlay, StatIcon, ChargeRing) {
    let icon = StatIcon::new(StatGlyph::Like);
    icon.set_size_request(DETAIL_ICON_SIZE, DETAIL_ICON_SIZE);
    icon.set_halign(gtk4::Align::Center);
    icon.set_valign(gtk4::Align::Center);

    let ring = ChargeRing::new();

    let overlay = gtk4::Overlay::builder()
        .width_request(CHARGE_BOX_SIZE)
        .height_request(CHARGE_BOX_SIZE)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .child(&icon)
        .build();
    overlay.add_overlay(&ring);
    overlay.set_measure_overlay(&ring, true);
    (overlay, icon, ring)
}

/// One icon + count button (also the article reader's bar,
/// `article_bar.rs`).
pub(crate) struct Item {
    pub(crate) button: gtk4::Button,
    icon: Option<StatIcon>,
    count: gtk4::Label,
}

impl Item {
    #[allow(dead_code)]
    pub(crate) fn new(glyph: StatGlyph, name: &str) -> Self {
        Self::new_with_icon_size(glyph, name, ICON_SIZE, None)
    }

    pub(crate) fn new_with_icon_size(
        glyph: StatGlyph,
        name: &str,
        icon_size: i32,
        extra_class: Option<&str>,
    ) -> Self {
        let icon = StatIcon::new(glyph);
        icon.set_size_request(icon_size, icon_size);
        let spacing = if extra_class.is_some() { 8 } else { 6 };
        Self::from_icon_widget(icon.clone(), Some(icon), name, spacing, extra_class)
    }

    fn new_detail(glyph: StatGlyph, name: &str) -> Self {
        let icon = StatIcon::new(glyph);
        icon.set_size_request(DETAIL_ICON_SIZE, DETAIL_ICON_SIZE);
        Self::from_icon_widget(
            icon.clone(),
            Some(icon),
            name,
            8,
            Some(theme::DETAIL_INTERACT_BTN),
        )
    }

    fn new_detail_widget(
        icon_widget: impl IsA<gtk4::Widget>,
        icon: Option<StatIcon>,
        name: &str,
        spacing: i32,
    ) -> Self {
        Self::from_icon_widget(
            icon_widget,
            icon,
            name,
            spacing,
            Some(theme::DETAIL_INTERACT_BTN),
        )
    }

    fn from_icon_widget(
        icon_widget: impl IsA<gtk4::Widget>,
        icon: Option<StatIcon>,
        name: &str,
        spacing: i32,
        extra_class: Option<&str>,
    ) -> Self {
        let count = gtk4::Label::new(None);
        let content = gtk4::Box::new(gtk4::Orientation::Horizontal, spacing);
        content.set_valign(gtk4::Align::Center);
        content.append(&icon_widget);
        content.append(&count);
        let button = gtk4::Button::builder()
            .child(&content)
            .css_classes(["flat", theme::INTERACT_BTN])
            .build();
        if let Some(class) = extra_class {
            button.add_css_class(class);
        }
        button.update_property(&[gtk4::accessible::Property::Label(name)]);
        Self {
            button,
            icon,
            count,
        }
    }

    pub(crate) fn render(&self, count: u64, done: bool, sensitive: bool, tooltip: Option<&str>) {
        self.count.set_label(&format_views(count));
        if done {
            self.button.add_css_class(theme::INTERACT_DONE);
        } else {
            self.button.remove_css_class(theme::INTERACT_DONE);
        }
        if let Some(icon) = &self.icon {
            icon.set_filled(done);
        }
        self.button.set_sensitive(sensitive);
        self.button.set_tooltip_text(tooltip);
    }
}

pub struct InteractBar {
    widget: WrapBox,
    /// Trailing slot after a flexible gap; the owner places its own extra
    /// buttons here (the intro panel's watch-later and share). The bar
    /// itself does not know them.
    end: gtk4::Box,
    like: Item,
    charge: ChargeRing,
    coin: Item,
    fav: Item,
    /// A long press fired: the click that may follow on release is not a
    /// like toggle. Cleared at the next press and after the release.
    swallow_click: Cell<bool>,
    /// Strong half of the subscription in [`Interactions`] (weak there).
    render: OnceCell<Rc<Subscriber>>,
}

impl InteractBar {
    pub fn new(interactions: &Rc<Interactions>) -> Rc<Self> {
        let (like_slot, like_icon, charge) = build_like_icon_slot();
        // The like icon overlay is 36 px wide around the 28 px glyph (4 px
        // inset on each side), so spacing 4 yields the same 8 px glyph-to-count
        // gap as coin and fav.
        let like = Item::new_detail_widget(like_slot, Some(like_icon), "点赞", 4);
        let coin = Item::new_detail(StatGlyph::Coin, "投币");
        let fav = Item::new_detail(StatGlyph::Star, "收藏");
        // Keep the primary actions together when long counts push the
        // trailing pair onto a second line. Only wrap them at smaller widths.
        let primary = WrapBox::new(4, 24);
        primary.append(&like.button);
        primary.append(&coin.button);
        primary.append(&fav.button);
        let widget = WrapBox::new(4, 8);
        widget.set_justify_between(true);
        widget.append(&primary);
        let end = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(4)
            .halign(gtk4::Align::End)
            .build();
        widget.append(&end);
        let this = Rc::new(Self {
            widget,
            end,
            like,
            charge,
            coin,
            fav,
            swallow_click: Cell::new(false),
            render: OnceCell::new(),
        });
        this.connect(interactions);
        let weak = Rc::downgrade(&this);
        let render: Rc<Subscriber> = Rc::new(move |model| {
            if let Some(this) = weak.upgrade() {
                this.render(model);
            }
        });
        interactions.subscribe(&render);
        let _ = this.render.set(render);
        this
    }

    pub fn widget(&self) -> &WrapBox {
        &self.widget
    }

    /// Right-aligned slot for owner-provided buttons.
    pub fn end(&self) -> &gtk4::Box {
        &self.end
    }

    fn connect(self: &Rc<Self>, interactions: &Rc<Interactions>) {
        {
            let bar = Rc::downgrade(self);
            let ix = Rc::downgrade(interactions);
            self.like.button.connect_clicked(move |_| {
                let (Some(bar), Some(ix)) = (bar.upgrade(), ix.upgrade()) else {
                    return;
                };
                if bar.swallow_click.replace(false) {
                    return;
                }
                ix.like(false);
            });
        }
        {
            let ix = Rc::downgrade(interactions);
            self.coin.button.connect_clicked(move |_| {
                if let Some(ix) = ix.upgrade() {
                    ix.open_coin();
                }
            });
        }
        {
            let ix = Rc::downgrade(interactions);
            self.fav.button.connect_clicked(move |_| {
                if let Some(ix) = ix.upgrade() {
                    ix.open_fav();
                }
            });
        }
        self.connect_long_press(interactions);
    }

    fn connect_long_press(self: &Rc<Self>, interactions: &Rc<Interactions>) {
        let long = gtk4::GestureLongPress::new();
        let press_ms = gtk4::Settings::default()
            .map(|s| s.gtk_long_press_time())
            .filter(|&ms| ms > 0)
            .unwrap_or(500);
        long.set_delay_factor((TRIPLE_HOLD_MS / f64::from(press_ms)).clamp(0.5, 4.0));
        {
            let bar = Rc::downgrade(self);
            long.connect_begin(move |_, _| {
                let Some(bar) = bar.upgrade() else {
                    return;
                };
                bar.swallow_click.set(false);
                if bar.like.button.is_sensitive() {
                    bar.charge.start();
                }
            });
        }
        {
            let bar = Rc::downgrade(self);
            let ix = Rc::downgrade(interactions);
            long.connect_pressed(move |gesture, _, _| {
                // Claiming cancels the button's own click gesture, so the
                // release does not also toggle the like.
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                let (Some(bar), Some(ix)) = (bar.upgrade(), ix.upgrade()) else {
                    return;
                };
                bar.charge.stop();
                bar.swallow_click.set(true);
                ix.triple();
            });
        }
        {
            let bar = Rc::downgrade(self);
            long.connect_cancelled(move |_| {
                if let Some(bar) = bar.upgrade() {
                    bar.charge.stop();
                }
            });
        }
        {
            let bar = Rc::downgrade(self);
            long.connect_end(move |_, _| {
                if let Some(bar) = bar.upgrade() {
                    bar.charge.stop();
                }
                // Whatever click this release produces is dispatched before
                // the idle runs; after it, a keyboard activation must work.
                let bar: Weak<Self> = bar.clone();
                glib::idle_add_local_once(move || {
                    if let Some(bar) = bar.upgrade() {
                        bar.swallow_click.set(false);
                    }
                });
            });
        }
        self.like.button.add_controller(long);
    }

    fn render(&self, m: &InteractModel) {
        let logged_out = m.status() == Status::LoggedOut;
        let login_tip = logged_out.then_some("登录后可用");
        if !m.can(Op::Like) {
            self.charge.stop();
        }
        self.like.render(
            m.like_count(),
            m.liked(),
            m.can(Op::Like),
            login_tip.or(Some("点赞 · 长按 1 秒一键三连")),
        );
        let coin_tip = if logged_out {
            login_tip
        } else if m.status() == Status::Ready && m.coins_left() == 0 {
            Some("已投满")
        } else {
            Some("投币")
        };
        self.coin.render(
            m.coin_count(),
            m.coins() > 0,
            m.can_press(Op::Coin),
            coin_tip,
        );
        self.fav.render(
            m.fav_count(),
            m.faved(),
            m.can(Op::Fav),
            login_tip.or(Some("收藏")),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn charge_ring_path_covers_zero_partial_and_full_progress() {
        let size = CHARGE_BOX_SIZE as f32;
        assert_eq!(CHARGE_BOX_SIZE - DETAIL_ICON_SIZE, 8);
        assert_eq!(RING_STROKE, 2.5);
        assert!(charge_ring_path(size, size, 0.0).is_none());
        assert!(charge_ring_path(size, size, -0.5).is_none());
        assert!(charge_ring_path(1.0, 1.0, 0.5).is_none());
        // Allow for float rounding when GSK computes partial arc bounds.
        let inset = RING_STROKE / 2.0 - 0.001;
        for p in [0.05, 0.25, 0.5, 0.75, 1.0] {
            let path = charge_ring_path(size, size, p).expect("ring path");
            assert!(!path.is_empty(), "progress={p}");
            let bounds = path.bounds().expect("bounds");
            assert!(
                bounds.x() >= inset && bounds.y() >= inset,
                "progress={p} bounds={bounds:?}"
            );
            assert!(
                bounds.x() + bounds.width() <= size - inset
                    && bounds.y() + bounds.height() <= size - inset,
                "progress={p} bounds={bounds:?}"
            );
        }
    }

    // env -u WAYLAND_DISPLAY GDK_BACKEND=x11 xvfb-run -a -s "-screen 0 1920x1080x24" \
    //   cargo test -p bilinux widgets::interact_bar::tests::charge_icon_idle_zero_frames_and_stops_cleanly -- --ignored --exact --test-threads=1 --nocapture
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn charge_icon_idle_zero_frames_and_stops_cleanly() {
        use crate::appearance::{PaletteMode, UiStyle};

        gtk4::init().expect("display");
        adw::init().expect("adw");
        adw::StyleManager::default().set_color_scheme(adw::ColorScheme::ForceDark);
        theme::apply_appearance(UiStyle::Bilinux, PaletteMode::Design);
        theme::install();

        // Reduced motion must still animate the triple-hold ring.
        if let Some(settings) = gtk4::Settings::default() {
            settings.set_gtk_enable_animations(false);
        }

        let (like_slot, thumb_icon, ring) = build_like_icon_slot();
        let like_item = Item::new_detail_widget(like_slot, Some(thumb_icon.clone()), "点赞", 4);
        let accent_probe = gtk4::Label::builder()
            .css_classes([theme::DETAIL_CHARGE_RING])
            .build();
        let root = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        root.append(&like_item.button);
        root.append(&accent_probe);

        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let interactions = Interactions::new(client, adw::ToastOverlay::new());
        let bar = InteractBar::new(&interactions);
        root.append(bar.widget());

        let window = gtk4::Window::builder()
            .default_width(480)
            .default_height(120)
            .child(&root)
            .build();
        window.present();

        let pump_ms = |ms: u64| {
            let ctx = glib::MainContext::default();
            let deadline = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < deadline {
                while ctx.iteration(false) {}
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        };

        // Initial settle.
        pump_ms(150);
        assert_eq!(ring.progress(), 0.0);
        assert!(ring.anim_state().is_none());
        assert!(!ring.can_target());
        assert_eq!((ring.width(), ring.height()), (36, 36));
        let thumb = thumb_icon.compute_bounds(&ring).unwrap();
        assert_eq!((thumb.x(), thumb.y()), (4.0, 4.0));
        assert_eq!((thumb.width(), thumb.height()), (28.0, 28.0));

        let accent = accent_probe.color();
        let unliked_color = thumb_icon.color();
        assert_ne!(
            unliked_color, accent,
            "unliked thumb icon must inherit normal foreground, not accent"
        );
        assert_eq!(
            ring.color(),
            accent,
            "ChargeRing itself must resolve --accent-color"
        );

        // Toggling `bilinux-interact-done` must propagate `--accent-color` and
        // filled state to the thumb `StatIcon` and revert cleanly when removed.
        assert!(
            !thumb_icon.filled(),
            "unliked thumb icon must start outline"
        );
        like_item.render(42, true, true, Some("点赞 · 长按 1 秒一键三连"));
        pump_ms(80);
        assert!(
            thumb_icon.filled(),
            "liked thumb icon must switch to filled"
        );
        assert_eq!(
            thumb_icon.color(),
            accent,
            "liked thumb icon must change to --accent-color"
        );

        like_item.render(41, false, true, Some("点赞 · 长按 1 秒一键三连"));
        pump_ms(80);
        assert!(
            !thumb_icon.filled(),
            "unliking must revert thumb icon to outline"
        );
        assert_eq!(
            thumb_icon.color(),
            unliked_color,
            "unliking must revert thumb icon to normal foreground"
        );

        // Coin / star items created via `Item::new_detail` and
        // `Item::new_with_icon_size` (ArticleBar) also toggle filled state.
        let coin_item = Item::new_detail(StatGlyph::Coin, "投币");
        let fav_item = Item::new_with_icon_size(StatGlyph::Star, "收藏", 18, None);
        assert!(!coin_item.icon.as_ref().expect("coin icon").filled());
        assert!(!fav_item.icon.as_ref().expect("fav icon").filled());
        coin_item.render(2, true, true, Some("投币"));
        fav_item.render(3, true, true, Some("收藏"));
        assert!(coin_item.icon.as_ref().expect("coin icon").filled());
        assert!(fav_item.icon.as_ref().expect("fav icon").filled());
        coin_item.render(0, false, true, Some("投币"));
        fav_item.render(0, false, true, Some("收藏"));
        assert!(!coin_item.icon.as_ref().expect("coin icon").filled());
        assert!(!fav_item.icon.as_ref().expect("fav icon").filled());

        // Exercise the actual bar render path for original, repost, PGC and
        // triple completion; a full coin must stay pressable at full accent.
        let stat = bili_api::VideoStat::default();
        let mut models = vec![
            InteractModel::new(&stat, 1, true),
            InteractModel::new(&stat, 2, true),
            InteractModel::new_pgc(&stat, true),
        ];
        for model in &mut models {
            model.ready(None);
            model.apply_coin(model.coins_left(), false);
        }
        let mut triple = InteractModel::new(&stat, 1, true);
        triple.ready(None);
        triple.apply_triple(&bili_api::TripleResult {
            like: true,
            coin: true,
            fav: true,
            multiply: 2,
        });
        models.push(triple);
        for model in &models {
            assert_eq!(model.coins_left(), 0);
            assert!(!model.can(Op::Coin));
            bar.render(model);
            pump_ms(80);
            assert!(bar.coin.button.is_sensitive());
            assert!(bar.coin.button.has_css_class(theme::INTERACT_DONE));
            assert_eq!(bar.coin.button.tooltip_text().as_deref(), Some("已投满"));
            let icon = bar.coin.icon.as_ref().expect("coin icon");
            assert!(icon.filled());
            assert_eq!(icon.color(), accent);
            assert_eq!(bar.coin.count.color(), accent);
            assert_eq!(bar.coin.button.opacity(), 1.0);
            assert_eq!(icon.opacity(), 1.0);
            assert_eq!(bar.coin.count.opacity(), 1.0);
        }
        for item in [&bar.like, &bar.coin, &bar.fav] {
            assert!(item.button.measure(gtk4::Orientation::Vertical, -1).0 >= 48);
            assert!(item.button.compute_bounds(bar.widget()).unwrap().height() >= 48.0);
            let icon = item
                .icon
                .as_ref()
                .unwrap()
                .compute_bounds(bar.widget())
                .unwrap();
            let count = item.count.compute_bounds(bar.widget()).unwrap();
            assert_eq!((icon.width(), icon.height()), (28.0, 28.0));
            assert_eq!(count.x() - icon.x() - icon.width(), 8.0);
            let font = item.count.pango_context().font_description().unwrap();
            assert_eq!(font.size(), 16 * gtk4::pango::SCALE);
            assert_eq!(font.weight(), gtk4::pango::Weight::Medium);
        }

        for (left, right) in [(&bar.like, &bar.coin), (&bar.coin, &bar.fav)] {
            let left = left.button.compute_bounds(bar.widget()).unwrap();
            let right = right.button.compute_bounds(bar.widget()).unwrap();
            assert_eq!(right.x() - left.x() - left.width(), 24.0);
        }

        let paints = Rc::new(Cell::new(0u32));
        let clock = window
            .surface()
            .map(|s| s.frame_clock())
            .expect("frame clock");
        {
            let paints = Rc::clone(&paints);
            clock.connect_paint(move |_| {
                paints.set(paints.get() + 1);
            });
        }

        // Idle: zero paints.
        paints.set(0);
        pump_ms(250);
        assert_eq!(paints.get(), 0, "idle ChargeRing must produce zero paints");

        ring.start();
        for delay in [0, 120] {
            pump_ms(delay);
            assert_eq!(ring.progress(), 0.0);
            assert_ne!(ring.anim_state(), Some(adw::AnimationState::Playing));
            assert_eq!(paints.get(), 0);
        }
        ring.stop();
        pump_ms(super::TRIPLE_CHARGE_DELAY_MS + 60);
        assert_eq!(paints.get(), 0);
        assert_eq!(ring.progress(), 0.0);
        assert_ne!(ring.anim_state(), Some(adw::AnimationState::Playing));

        // Start: plays even with gtk-enable-animations=false, progress advances.
        ring.start();
        pump_ms(super::TRIPLE_CHARGE_DELAY_MS + 80);
        assert_eq!(ring.anim_state(), Some(adw::AnimationState::Playing));
        pump_ms(180);
        assert!(
            ring.progress() > 0.0,
            "ring progress should advance while held"
        );

        // Stop: resets progress immediately and leaves zero frames at rest.
        ring.stop();
        assert_eq!(ring.progress(), 0.0);
        assert_ne!(ring.anim_state(), Some(adw::AnimationState::Playing));
        pump_ms(120);
        paints.set(0);
        pump_ms(250);
        assert_eq!(
            paints.get(),
            0,
            "stopped ChargeRing must return to zero paints"
        );

        // Unmap while charging must also stop cleanly and reset to 0.
        ring.start();
        pump_ms(super::TRIPLE_CHARGE_DELAY_MS + 100);
        assert!(ring.progress() > 0.0);
        like_item.button.set_visible(false);
        pump_ms(80);
        assert_eq!(ring.progress(), 0.0, "unmap must reset ring progress to 0");
        assert_ne!(
            ring.anim_state(),
            Some(adw::AnimationState::Playing),
            "unmap must stop ring animation"
        );
        paints.set(0);
        pump_ms(200);
        assert_eq!(paints.get(), 0, "unmapped ChargeRing must run zero frames");

        window.close();
        pump_ms(50);
    }
}
