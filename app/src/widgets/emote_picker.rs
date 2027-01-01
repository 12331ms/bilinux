//! Emote picker of the comment composer: a popover above the input with a
//! scrollable grid of the selected package and a horizontal package tab
//! strip under it. Picking an emote hands its text to the composer and
//! keeps the popover open; Esc, a click outside or the button close it.
//! The panel loads the data ([`EmotePicker::set_on_load`]); a package page
//! is built the first time its tab is selected and kept afterwards.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use bili_api::{EmotePackage, EmotePanel, PackageKind};
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib};

use crate::cover_cache::CoverCache;
use crate::gif_decode::DecodedImage;
use crate::theme;
use crate::widgets::gif_player::GifPlayer;
use crate::widgets::image_fade::ImageFade;
use crate::widgets::reply_text::{aspect_fit_snapped_rect, emote_fetch_px, emote_url};

/// Popover content size (px).
pub const WIDTH: i32 = 360;
pub const HEIGHT: i32 = 260;
/// Package tab icon (px).
const TAB_ICON: i32 = 22;

/// Cell and image size (px) of a package's grid; `None` for kaomoji
/// (text buttons sized by their text).
pub fn cell_size(package: &EmotePackage) -> Option<(i32, i32)> {
    match (package.kind, package.large) {
        (PackageKind::Kaomoji, _) => None,
        (_, true) => Some((64, 48)),
        (_, false) => Some((36, 24)),
    }
}

/// Supersampled image URL for `size` logical px on a surface of `scale`.
fn image_url(base: &str, size: i32, scale: f64) -> String {
    emote_url(base, emote_fetch_px(size, scale))
}

struct EmotePictureCfg {
    cache: Rc<CoverCache>,
    picker: Weak<EmotePicker>,
    generation: u32,
    base_url: String,
    anim_url: Option<String>,
    logical_size: i32,
}

mod pic_imp {
    use super::*;

    pub(super) struct EmotePicture {
        pub(super) cfg: RefCell<Option<EmotePictureCfg>>,
        pub(super) logical_size: Cell<i32>,
        pub(super) requested: RefCell<Option<String>>,
        pub(super) fade: ImageFade,
        pub(super) texture: RefCell<Option<gdk::Texture>>,
        pub(super) gif: GifPlayer,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for EmotePicture {
        type ParentType = gtk4::Widget;
        type Type = super::EmotePicture;
        const NAME: &'static str = "BilinuxEmotePicture";

        fn new() -> Self {
            Self {
                cfg: RefCell::new(None),
                logical_size: Cell::new(24),
                requested: RefCell::new(None),
                fade: ImageFade::default(),
                texture: RefCell::new(None),
                gif: GifPlayer::new(true),
            }
        }
    }

    impl ObjectImpl for EmotePicture {
        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            obj.set_can_target(false);
            obj.set_halign(gtk4::Align::Center);
            obj.set_valign(gtk4::Align::Center);
        }

        fn dispose(&self) {
            self.gif.dispose();
            self.requested.borrow_mut().take();
            self.texture.borrow_mut().take();
            self.cfg.borrow_mut().take();
        }
    }

    impl WidgetImpl for EmotePicture {
        fn map(&self) {
            self.parent_map();
            self.request_for_current_scale();
            self.gif.on_map(&*self.obj());
        }

        fn unmap(&self) {
            self.gif.on_unmap();
            self.parent_unmap();
        }

        fn measure(&self, _orientation: gtk4::Orientation, _for_size: i32) -> (i32, i32, i32, i32) {
            let size = self.logical_size.get();
            (size, size, -1, -1)
        }

        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            self.request_for_current_scale();
            self.gif.on_allocated(&*self.obj());
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let tex = self
                .gif
                .current_frame()
                .or_else(|| self.texture.borrow().clone());
            let Some(tex) = tex else {
                return;
            };
            let scale = obj
                .native()
                .and_then(|n| n.surface())
                .map_or_else(|| obj.scale_factor() as f32, |s| s.scale() as f32)
                .max(1.0);
            let rect = aspect_fit_snapped_rect(
                tex.width(),
                tex.height(),
                0.0,
                0.0,
                obj.width() as f32,
                obj.height() as f32,
                scale,
            );
            self.fade
                .append_texture(self.obj().upcast_ref(), snapshot, &tex, &rect);
        }
    }

    impl EmotePicture {
        pub(super) fn request_for_current_scale(&self) {
            let (cache, picker, generation, base_url, anim_url, size) = {
                let cfg = self.cfg.borrow();
                let Some(c) = cfg.as_ref() else {
                    return;
                };
                (
                    Rc::clone(&c.cache),
                    c.picker.clone(),
                    c.generation,
                    c.base_url.clone(),
                    c.anim_url.clone(),
                    c.logical_size,
                )
            };
            let obj = self.obj();
            let scale = obj
                .native()
                .and_then(|n| n.surface())
                .map_or_else(|| f64::from(obj.scale_factor()), |s| s.scale())
                .max(1.0);

            if let Some(anim_url) = anim_url {
                let req = bili_api::image_url_width(&anim_url, 0);
                let static_guard =
                    (!base_url.is_empty()).then(|| image_url(&base_url, size, scale));
                let already = self.requested.borrow().clone();
                if already.as_deref() == Some(req.as_str())
                    || (static_guard.is_some() && already == static_guard)
                {
                    return;
                }
                *self.requested.borrow_mut() = Some(req.clone());

                let alive_pic = obj.downgrade();
                let alive_picker = picker.clone();
                let alive_guard = req.clone();
                let is_alive = move || {
                    alive_pic.upgrade().is_some_and(|p| {
                        p.imp().requested.borrow().as_deref() == Some(alive_guard.as_str())
                    }) && alive_picker
                        .upgrade()
                        .is_some_and(|pk| pk.generation.get() == generation)
                };
                let weak = obj.downgrade();
                let guard = req.clone();
                let fb_cache = Rc::clone(&cache);
                let fb_picker = picker;
                let fb_base = base_url;
                let fb_anim = anim_url;
                cache.request_animated_emote_while(&req, is_alive, move |image| {
                    let Some(pic) = weak.upgrade() else {
                        return;
                    };
                    let imp = pic.imp();
                    if imp.requested.borrow().as_deref() != Some(guard.as_str()) {
                        return;
                    }
                    let current = fb_picker
                        .upgrade()
                        .is_some_and(|pk| pk.generation.get() == generation);
                    if !current {
                        return;
                    }
                    match image {
                        Some(DecodedImage::Animated(anim)) if anim.is_animated() => {
                            imp.texture.borrow_mut().take();
                            imp.gif.set_animation(&pic, Some(anim));
                            pic.queue_draw();
                        }
                        Some(DecodedImage::Animated(anim)) => {
                            let tex = anim.frame(0).texture.clone();
                            imp.gif.set_animation(&pic, None);
                            *imp.texture.borrow_mut() = Some(tex);
                            pic.queue_draw();
                        }
                        Some(DecodedImage::Static(tex)) => {
                            imp.gif.set_animation(&pic, None);
                            *imp.texture.borrow_mut() = Some(tex);
                            pic.queue_draw();
                        }
                        None => {
                            if !fb_base.is_empty() && fb_base != fb_anim {
                                imp.request_static(
                                    &fb_cache, &fb_picker, generation, &fb_base, size, scale,
                                );
                            }
                        }
                    }
                });
            } else {
                self.request_static(&cache, &picker, generation, &base_url, size, scale);
            }
        }

        fn request_static(
            &self,
            cache: &Rc<CoverCache>,
            picker: &Weak<EmotePicker>,
            generation: u32,
            base_url: &str,
            size: i32,
            scale: f64,
        ) {
            if base_url.is_empty() {
                return;
            }
            let url = image_url(base_url, size, scale);
            if self.requested.borrow().as_deref() == Some(url.as_str()) {
                return;
            }
            *self.requested.borrow_mut() = Some(url.clone());

            let obj = self.obj();
            let alive_pic = obj.downgrade();
            let alive_picker = picker.clone();
            let alive_guard = url.clone();
            let is_alive = move || {
                alive_pic.upgrade().is_some_and(|p| {
                    p.imp().requested.borrow().as_deref() == Some(alive_guard.as_str())
                }) && alive_picker
                    .upgrade()
                    .is_some_and(|pk| pk.generation.get() == generation)
            };
            let weak = obj.downgrade();
            let picker_cb = picker.clone();
            let guard = url.clone();
            cache.request_while(&url, is_alive, move |texture| {
                let Some(pic) = weak.upgrade() else {
                    return;
                };
                let imp = pic.imp();
                if imp.requested.borrow().as_deref() != Some(guard.as_str()) {
                    return;
                }
                let current = picker_cb
                    .upgrade()
                    .is_some_and(|pk| pk.generation.get() == generation);
                if current && let Some(texture) = texture {
                    imp.gif.set_animation(&pic, None);
                    *imp.texture.borrow_mut() = Some(texture.clone());
                    pic.queue_draw();
                }
            });
        }
    }
}

glib::wrapper! {
    struct EmotePicture(ObjectSubclass<pic_imp::EmotePicture>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl EmotePicture {
    fn new(
        cache: Rc<CoverCache>,
        picker: Weak<EmotePicker>,
        generation: u32,
        base_url: String,
        anim_url: Option<String>,
        logical_size: i32,
    ) -> Self {
        let obj: Self = glib::Object::new();
        let imp = obj.imp();
        imp.logical_size.set(logical_size);
        *imp.cfg.borrow_mut() = Some(EmotePictureCfg {
            cache,
            picker,
            generation,
            base_url,
            anim_url,
            logical_size,
        });
        obj
    }

    #[cfg(test)]
    fn is_playing(&self) -> bool {
        self.imp().gif.is_playing()
    }

    #[cfg(test)]
    fn frame_ticks(&self) -> u64 {
        self.imp().gif.frame_ticks()
    }
}

/// Keys left to `GtkPopover`'s own handlers (Esc closes; Tab and plain /
/// Ctrl arrows move focus, which it binds for exactly those modifiers).
/// Everything else that reaches the popover unhandled is stopped, so the
/// window's player keys (space, m, f, Shift+arrows, Ctrl+letters — the
/// player ignores modifiers) never fire while the popover is open.
/// Activation (space / Enter on a focused button) and the grid's cursor
/// keys run on the focused widget, before this.
fn passes_through(key: gdk::Key, mods: gdk::ModifierType) -> bool {
    use gdk::Key;
    match key {
        Key::Escape | Key::Tab | Key::ISO_Left_Tab | Key::KP_Tab => true,
        Key::Up
        | Key::Down
        | Key::Left
        | Key::Right
        | Key::KP_Up
        | Key::KP_Down
        | Key::KP_Left
        | Key::KP_Right => !mods.intersects(
            gdk::ModifierType::SHIFT_MASK
                | gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK
                | gdk::ModifierType::META_MASK,
        ),
        _ => false,
    }
}

/// Plain backspace (Ctrl / Alt word deletion is not forwarded).
fn is_backspace(key: gdk::Key, mods: gdk::ModifierType) -> bool {
    key == gdk::Key::BackSpace
        && !mods.intersects(
            gdk::ModifierType::CONTROL_MASK
                | gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK
                | gdk::ModifierType::META_MASK,
        )
}

type PickFn = Rc<dyn Fn(&str)>;

pub struct EmotePicker {
    popover: gtk4::Popover,
    /// "loading" / "failed" / "empty" / "panel".
    state: gtk4::Stack,
    spinner: gtk4::Spinner,
    /// One page per built package, named by its index.
    pages: gtk4::Stack,
    tabs: gtk4::Box,
    cache: Rc<CoverCache>,
    panel: RefCell<Option<Rc<EmotePanel>>>,
    built: RefCell<Vec<bool>>,
    /// Bumped whenever the shown panel changes; late images drop.
    generation: Cell<u32>,
    on_pick: RefCell<Option<PickFn>>,
    on_load: RefCell<Option<Rc<dyn Fn()>>>,
    on_backspace: RefCell<Option<Rc<dyn Fn()>>>,
    slf: RefCell<Weak<Self>>,
}

impl EmotePicker {
    pub fn new(cache: Rc<CoverCache>) -> Rc<Self> {
        let spinner = gtk4::Spinner::builder()
            .spinning(false)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .width_request(24)
            .height_request(24)
            .build();
        let failed_label = gtk4::Label::builder()
            .label("表情加载失败")
            .css_classes(["dim-label"])
            .build();
        let retry = gtk4::Button::builder()
            .label("重试")
            .halign(gtk4::Align::Center)
            .css_classes([theme::NEUTRAL_PILL])
            .build();
        let failed = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(8)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .build();
        failed.append(&failed_label);
        failed.append(&retry);
        let empty = gtk4::Label::builder()
            .label("暂无可用表情")
            .css_classes(["dim-label"])
            .build();

        let pages = gtk4::Stack::builder()
            .transition_type(gtk4::StackTransitionType::None)
            .vexpand(true)
            .build();
        let tabs = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(4)
            .css_classes([theme::EMOTE_TABS])
            .build();
        let tab_scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Automatic)
            .vscrollbar_policy(gtk4::PolicyType::Never)
            .propagate_natural_height(true)
            .child(&tabs)
            .build();
        let separator = gtk4::Separator::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .css_classes([theme::EMOTE_SEP])
            .build();
        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        content.append(&pages);
        content.append(&separator);
        content.append(&tab_scroll);

        let state = gtk4::Stack::builder()
            .transition_type(gtk4::StackTransitionType::None)
            .width_request(WIDTH)
            .height_request(HEIGHT)
            .hhomogeneous(true)
            .vhomogeneous(true)
            .build();
        state.add_named(&spinner, Some("loading"));
        state.add_named(&failed, Some("failed"));
        state.add_named(&empty, Some("empty"));
        state.add_named(&content, Some("panel"));
        state.set_visible_child_name("loading");

        let popover = gtk4::Popover::builder()
            .position(gtk4::PositionType::Top)
            .autohide(true)
            .child(&state)
            .css_classes([theme::EMOTE_PICKER])
            .build();

        let this = Rc::new(Self {
            popover,
            state,
            spinner,
            pages,
            tabs,
            cache,
            panel: RefCell::new(None),
            built: RefCell::new(Vec::new()),
            generation: Cell::new(0),
            on_pick: RefCell::new(None),
            on_load: RefCell::new(None),
            on_backspace: RefCell::new(None),
            slf: RefCell::new(Weak::new()),
        });
        *this.slf.borrow_mut() = Rc::downgrade(&this);
        {
            // On the popover itself, bubble: the focused button (space /
            // Enter) and the grid had the key first. With nothing
            // focusable inside (spinner, empty label) the autohide grab
            // makes the popover the key target, so a controller on its
            // child would never run. A widget runs its newest controller
            // first, so this one runs before the popover's own Esc / focus
            // handlers and lets their keys through. Backspace edits the
            // input (the popover holds the keyboard while open).
            let keys = gtk4::EventControllerKey::new();
            let weak = Rc::downgrade(&this);
            keys.connect_key_pressed(move |_, key, _, mods| {
                if passes_through(key, mods) {
                    return glib::Propagation::Proceed;
                }
                if is_backspace(key, mods) {
                    // Bind before calling: the handler edits the composer.
                    let handler = weak.upgrade().and_then(|p| p.on_backspace.borrow().clone());
                    if let Some(f) = handler {
                        f();
                    }
                }
                glib::Propagation::Stop
            });
            this.popover.add_controller(keys);
        }
        {
            let weak = Rc::downgrade(&this);
            this.popover.connect_show(move |_| {
                if let Some(this) = weak.upgrade() {
                    if this.state.visible_child_name().as_deref() == Some("loading") {
                        this.spinner.set_spinning(true);
                    }
                    this.request_load();
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            this.popover.connect_closed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.spinner.set_spinning(false);
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            retry.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.request_load();
                }
            });
        }
        this
    }

    pub fn popover(&self) -> &gtk4::Popover {
        &self.popover
    }

    /// Called with the emote's text (`[名字]` / the kaomoji) on a click.
    pub fn set_on_pick(&self, f: impl Fn(&str) + 'static) {
        *self.on_pick.borrow_mut() = Some(Rc::new(f));
    }

    /// Called when the popover opens and on「重试」; the handler decides
    /// whether a request is needed.
    pub fn set_on_load(&self, f: impl Fn() + 'static) {
        *self.on_load.borrow_mut() = Some(Rc::new(f));
    }

    /// Called on a plain BackSpace while the popover has the keyboard.
    pub fn set_on_backspace(&self, f: impl Fn() + 'static) {
        *self.on_backspace.borrow_mut() = Some(Rc::new(f));
    }

    fn request_load(&self) {
        let handler = self.on_load.borrow().clone();
        if let Some(f) = handler {
            f();
        }
    }

    pub fn show_loading(&self) {
        self.state.set_visible_child_name("loading");
        self.spinner.set_spinning(self.popover.is_visible());
    }

    pub fn show_failed(&self) {
        self.spinner.set_spinning(false);
        self.state.set_visible_child_name("failed");
    }

    /// Drop the shown panel and its pages (the account changed).
    pub fn reset(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.panel.replace(None);
        self.built.borrow_mut().clear();
        while let Some(child) = self.pages.first_child() {
            self.pages.remove(&child);
        }
        while let Some(child) = self.tabs.first_child() {
            self.tabs.remove(&child);
        }
        self.show_loading();
    }

    /// Show `panel`; the first package is selected (no recents).
    pub fn set_panel(&self, panel: Rc<EmotePanel>) {
        self.reset();
        self.spinner.set_spinning(false);
        if panel.packages.is_empty() {
            self.state.set_visible_child_name("empty");
            return;
        }
        *self.built.borrow_mut() = vec![false; panel.packages.len()];
        self.panel.replace(Some(Rc::clone(&panel)));
        let mut first: Option<gtk4::ToggleButton> = None;
        for (index, package) in panel.packages.iter().enumerate() {
            let tab = self.build_tab(package);
            if let Some(first) = &first {
                tab.set_group(Some(first));
            }
            let weak = self.slf.borrow().clone();
            tab.connect_toggled(move |tab| {
                if tab.is_active()
                    && let Some(this) = weak.upgrade()
                {
                    this.select(index);
                }
            });
            self.tabs.append(&tab);
            if first.is_none() {
                first = Some(tab);
            }
        }
        self.state.set_visible_child_name("panel");
        if let Some(first) = first {
            // A new tab is inactive: this toggles and selects package 0.
            first.set_active(true);
        }
    }

    fn build_tab(&self, package: &EmotePackage) -> gtk4::ToggleButton {
        let tab = gtk4::ToggleButton::builder()
            .tooltip_text(package.name.as_str())
            .focus_on_click(false)
            .css_classes(["flat", theme::EMOTE_TAB])
            .build();
        tab.update_property(&[gtk4::accessible::Property::Label(&package.name)]);
        if package.kind == PackageKind::Kaomoji || package.icon.is_empty() {
            tab.add_css_class(theme::EMOTE_TAB_TEXT);
            tab.set_label(&package.name);
        } else {
            let pic = EmotePicture::new(
                Rc::clone(&self.cache),
                self.slf.borrow().clone(),
                self.generation.get(),
                package.icon.clone(),
                None,
                TAB_ICON,
            );
            tab.set_child(Some(&pic));
        }
        tab
    }

    fn select(&self, index: usize) {
        let name = index.to_string();
        let built = self.built.borrow().get(index).copied();
        if built == Some(false) {
            let panel = self.panel.borrow().clone();
            let Some(package) = panel.as_ref().and_then(|p| p.packages.get(index)) else {
                return;
            };
            let page = self.build_page(package);
            self.pages.add_named(&page, Some(&name));
            if let Some(slot) = self.built.borrow_mut().get_mut(index) {
                *slot = true;
            }
        }
        if built.is_some() {
            self.pages.set_visible_child_name(&name);
        }
    }

    fn build_page(&self, package: &EmotePackage) -> gtk4::ScrolledWindow {
        let cell = cell_size(package);
        let grid = gtk4::FlowBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .homogeneous(cell.is_some())
            .min_children_per_line(1)
            .max_children_per_line(64)
            .row_spacing(4)
            .column_spacing(4)
            .valign(gtk4::Align::Start)
            .css_classes([theme::EMOTE_GRID])
            .build();
        for emote in &package.emotes {
            let button = gtk4::Button::builder()
                .tooltip_text(emote.text.as_str())
                .focus_on_click(false)
                .css_classes(["flat"])
                .build();
            button.update_property(&[gtk4::accessible::Property::Label(&emote.text)]);
            match cell {
                Some((cell, image_size)) => {
                    button.add_css_class(theme::EMOTE_CELL);
                    button.set_size_request(cell, cell);
                    let pic = EmotePicture::new(
                        Rc::clone(&self.cache),
                        self.slf.borrow().clone(),
                        self.generation.get(),
                        emote.url.clone(),
                        emote.anim_url.clone(),
                        image_size,
                    );
                    button.set_child(Some(&pic));
                }
                None => {
                    button.add_css_class(theme::EMOTE_TEXT);
                    button.set_label(&emote.text);
                }
            }
            let weak = self.slf.borrow().clone();
            let text = emote.text.clone();
            button.connect_clicked(move |_| {
                let Some(this) = weak.upgrade() else {
                    return;
                };
                // Bind before calling: the handler touches the composer.
                let handler = this.on_pick.borrow().clone();
                if let Some(f) = handler {
                    f(&text);
                }
            });
            grid.append(&button);
            // The button is the focus stop, not the flow box child.
            if let Some(child) = button.parent() {
                child.set_focusable(false);
            }
        }
        gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vexpand(true)
            .child(&grid)
            .build()
    }

    /// Number of package pages built so far (tests).
    #[cfg(test)]
    fn built_pages(&self) -> usize {
        self.built.borrow().iter().filter(|b| **b).count()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::Emote;

    fn package(kind: PackageKind, large: bool, n: usize) -> EmotePackage {
        EmotePackage {
            id: 1,
            name: "测试包".into(),
            icon: String::new(),
            kind,
            large,
            emotes: (0..n)
                .map(|i| Emote {
                    text: format!("[测试{i}]"),
                    url: if kind == PackageKind::Kaomoji {
                        String::new()
                    } else {
                        format!("http://127.0.0.1:9/fixture-{i}.png")
                    },
                    anim_url: None,
                })
                .collect(),
        }
    }

    #[test]
    fn cell_sizes_per_package() {
        assert_eq!(
            cell_size(&package(PackageKind::Normal, false, 1)),
            Some((36, 24))
        );
        assert_eq!(
            cell_size(&package(PackageKind::Vip, true, 1)),
            Some((64, 48))
        );
        assert_eq!(
            cell_size(&package(PackageKind::Bought, true, 1)),
            Some((64, 48))
        );
        assert_eq!(cell_size(&package(PackageKind::Kaomoji, false, 1)), None);
    }

    #[test]
    fn image_url_scales_to_device_px() {
        let base = "https://i0.hdslb.com/bfs/emote/a.png";
        assert_eq!(image_url(base, 24, 1.0), format!("{base}@96w_96h.png"));
        assert_eq!(image_url(base, 24, 1.5), format!("{base}@96w_96h.png"));
        assert_eq!(image_url(base, 24, 2.5), format!("{base}@128w_128h.png"));
        assert_eq!(image_url(base, 48, 2.0), format!("{base}@192w_192h.png"));
        assert_eq!(image_url(base, 22, 0.0), format!("{base}@96w_96h.png"));
    }

    #[test]
    fn keys_stopped_in_popover() {
        let none = gdk::ModifierType::empty();
        assert!(passes_through(gdk::Key::Escape, none));
        assert!(passes_through(gdk::Key::Tab, none));
        assert!(passes_through(gdk::Key::Left, none));
        assert!(!passes_through(gdk::Key::m, none));
        assert!(!passes_through(gdk::Key::space, none));
        assert!(!passes_through(gdk::Key::BackSpace, none));
        assert!(!passes_through(gdk::Key::Home, none));
        let ctrl = gdk::ModifierType::CONTROL_MASK;
        let shift = gdk::ModifierType::SHIFT_MASK;
        assert!(passes_through(gdk::Key::Left, ctrl), "popover binds Ctrl");
        assert!(!passes_through(gdk::Key::Left, shift), "player seeks 60 s");
        assert!(passes_through(gdk::Key::ISO_Left_Tab, shift));
        assert!(!passes_through(gdk::Key::m, ctrl), "player ignores mods");
        assert!(is_backspace(gdk::Key::BackSpace, none));
        assert!(is_backspace(gdk::Key::BackSpace, shift));
        assert!(!is_backspace(gdk::Key::BackSpace, ctrl));
        assert!(!is_backspace(gdk::Key::Delete, none));
    }

    /// Diagnostic (not acceptance): the first package's page is built on
    /// `set_panel`, others only when selected; cells have the R5 sizes.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn picker_builds_pages_lazily() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let picker = EmotePicker::new(CoverCache::new(client));
        let panel = Rc::new(EmotePanel {
            packages: vec![
                package(PackageKind::Normal, false, 12),
                package(PackageKind::Bought, true, 3),
                package(PackageKind::Kaomoji, false, 4),
            ],
        });
        picker.set_panel(Rc::clone(&panel));
        assert_eq!(picker.state.visible_child_name().as_deref(), Some("panel"));
        assert_eq!(picker.built_pages(), 1);
        let tab = |i: usize| {
            let mut child = picker.tabs.first_child();
            for _ in 0..i {
                child = child.and_then(|c| c.next_sibling());
            }
            child.and_downcast::<gtk4::ToggleButton>().expect("tab")
        };
        tab(1).set_active(true);
        assert_eq!(picker.built_pages(), 2);
        assert_eq!(picker.pages.visible_child_name().as_deref(), Some("1"));
        tab(0).set_active(true);
        assert_eq!(picker.built_pages(), 2, "page 0 kept");

        let first_button = |page: &str| {
            let scroll = picker
                .pages
                .child_by_name(page)
                .and_downcast::<gtk4::ScrolledWindow>()
                .expect("page");
            let grid = scroll
                .child()
                .and_then(|c| c.downcast::<gtk4::Viewport>().ok())
                .and_then(|v| v.child())
                .and_downcast::<gtk4::FlowBox>()
                .expect("grid");
            grid.child_at_index(0)
                .and_then(|c| c.child())
                .and_downcast::<gtk4::Button>()
                .expect("button")
        };
        assert_eq!(first_button("0").size_request(), (36, 36));
        assert_eq!(first_button("1").size_request(), (64, 64));
        tab(2).set_active(true);
        let kao = first_button("2");
        assert_eq!(kao.label().as_deref(), Some("[测试0]"));
        assert_eq!(kao.tooltip_text().as_deref(), Some("[测试0]"));

        let picked = Rc::new(RefCell::new(Vec::new()));
        {
            let picked = Rc::clone(&picked);
            picker.set_on_pick(move |t| picked.borrow_mut().push(t.to_owned()));
        }
        kao.emit_clicked();
        assert_eq!(picked.borrow().as_slice(), ["[测试0]"]);

        picker.set_panel(Rc::new(EmotePanel::default()));
        assert_eq!(picker.state.visible_child_name().as_deref(), Some("empty"));
        assert!(!picker.spinner.is_spinning());
        picker.show_failed();
        assert_eq!(picker.state.visible_child_name().as_deref(), Some("failed"));
        assert!(!picker.spinner.is_spinning());
        assert_eq!(picker.state.size_request(), (WIDTH, HEIGHT));
        assert_eq!(HEIGHT, 260);

        // Animated emote viewport playback & stop gates inside the popover.
        use crate::gif_decode::AnimatedFrame;
        use crate::gif_decode::AnimatedImage;
        use std::time::{Duration, Instant};

        let make_solid = |r: u8, g: u8, b: u8| -> gdk::Texture {
            let bytes: Vec<u8> = [r, g, b, 255]
                .into_iter()
                .cycle()
                .take(16 * 16 * 4)
                .collect();
            gdk::MemoryTexture::new(
                16,
                16,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned(bytes),
                16 * 4,
            )
            .upcast()
        };
        let anim_url = "https://i0.hdslb.com/bfs/emote/picker_anim.webp";
        let static_url = "https://i0.hdslb.com/bfs/emote/picker_static.png";
        let anim = AnimatedImage::from_frames(
            vec![
                AnimatedFrame {
                    texture: make_solid(255, 0, 0),
                    delay_ms: 50,
                },
                AnimatedFrame {
                    texture: make_solid(0, 255, 0),
                    delay_ms: 50,
                },
            ],
            48,
            48,
            16 * 16 * 4 * 2,
        );
        picker
            .cache
            .insert_test_emote_anim(anim_url, DecodedImage::Animated(anim));
        picker
            .cache
            .insert_test_texture(&image_url(static_url, 24, 1.0), make_solid(80, 80, 80));

        let btn = gtk4::MenuButton::new();
        btn.set_popover(Some(picker.popover()));
        let win = gtk4::Window::builder()
            .default_width(500)
            .default_height(400)
            .child(&btn)
            .build();
        win.present();
        let ctx = glib::MainContext::default();
        let run = |ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                glib::timeout_add_local_once(Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };
        let count_paints = |w: &gtk4::Window, ms: u64| -> u32 {
            let clock = w.frame_clock().expect("frame clock");
            let paints = Rc::new(Cell::new(0u32));
            let paints_c = Rc::clone(&paints);
            let id = clock.connect_after_paint(move |_| paints_c.set(paints_c.get() + 1));
            run(ms);
            clock.disconnect(id);
            paints.get()
        };

        picker.set_panel(Rc::new(EmotePanel {
            packages: vec![
                EmotePackage {
                    id: 10,
                    name: "动图包".into(),
                    icon: String::new(),
                    kind: PackageKind::Normal,
                    large: false,
                    emotes: vec![Emote {
                        text: "[动图]".into(),
                        url: static_url.into(),
                        anim_url: Some(anim_url.into()),
                    }],
                },
                EmotePackage {
                    id: 11,
                    name: "静态包".into(),
                    icon: String::new(),
                    kind: PackageKind::Normal,
                    large: false,
                    emotes: vec![Emote {
                        text: "[静态]".into(),
                        url: static_url.into(),
                        anim_url: None,
                    }],
                },
            ],
        }));
        btn.popup();
        run(240);

        let anim_pic = first_button("0")
            .child()
            .and_downcast::<EmotePicture>()
            .expect("EmotePicture");
        assert!(anim_pic.is_playing(), "visible animated emote must play");
        let t0 = anim_pic.frame_ticks();
        run(200);
        assert!(anim_pic.frame_ticks() > t0, "animated emote must advance");

        // Switch to static package tab -> previous page unmaps and stops.
        tab(1).set_active(true);
        // Wait past Adwaita's 200ms ToggleButton:checked CSS transition.
        run(350);
        let static_tab_ticks = anim_pic.frame_ticks();
        assert!(
            !anim_pic.is_playing(),
            "switching tab must stop previous page animation"
        );
        assert_eq!(count_paints(&win, 1200), 0, "static tab must paint 0");
        assert_eq!(
            anim_pic.frame_ticks(),
            static_tab_ticks,
            "hidden tab animation must not advance ticks"
        );

        // Switch back -> resumes; popdown -> stops immediately.
        tab(0).set_active(true);
        run(180);
        assert!(anim_pic.is_playing());
        btn.popdown();
        run(350);
        assert!(
            !anim_pic.is_playing(),
            "closing popover must stop animation"
        );
        assert_eq!(count_paints(&win, 1200), 0, "closed popover must paint 0");

        // Reopen then reset -> stops animation; closing spinner -> paints 0.
        btn.popup();
        run(180);
        assert!(anim_pic.is_playing());
        picker.reset();
        let reset_ticks = anim_pic.frame_ticks();
        run(180);
        assert!(!anim_pic.is_playing(), "reset must stop animation");
        assert_eq!(
            anim_pic.frame_ticks(),
            reset_ticks,
            "reset animation must not advance ticks"
        );
        btn.popdown();
        run(350);
        assert_eq!(
            count_paints(&win, 1200),
            0,
            "reset+closed popover must paint 0"
        );

        win.close();
        run(40);
    }
}
