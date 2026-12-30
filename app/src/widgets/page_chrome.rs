//! Shared page chrome: header-bar window-control synchronization and the
//! fused / flat toolbar surfaces.
//!
//! Non-video pages use [`page_toolbar`] (inner rounded corner with
//! `Overflow::Hidden`); video pages (`DetailPage` / `LivePage`) use
//! [`player_toolbar`] (`Overflow::Visible`, zero `border-radius`, instant
//! fullscreen collapse) so `GtkGraphicsOffload` and self-managed
//! `wl_subsurface` planes are never clipped. Dialogs do not use either.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::OnceLock;

use gtk4::glib;
use gtk4::glib::subclass::prelude::*;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::layout_config::RailSide;
use crate::theme;

mod imp {
    use super::*;

    pub struct ShellChromeState {
        pub show_page_window_controls: Cell<bool>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ShellChromeState {
        type ParentType = glib::Object;
        type Type = super::ShellChromeState;
        const NAME: &'static str = "BilinuxShellChromeState";

        fn new() -> Self {
            Self {
                show_page_window_controls: Cell::new(true),
            }
        }
    }

    impl ObjectImpl for ShellChromeState {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPS: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPS.get_or_init(|| {
                vec![
                    glib::ParamSpecBoolean::builder("show-page-window-controls")
                        .default_value(true)
                        .read_only()
                        .build(),
                ]
            })
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "show-page-window-controls" => self.show_page_window_controls.get().to_value(),
                name => unreachable!("unknown ShellChromeState property {name}"),
            }
        }
    }
}

glib::wrapper! {
    /// Main-thread broadcast of shell chrome flags that page `HeaderBar`s bind to.
    pub struct ShellChromeState(ObjectSubclass<imp::ShellChromeState>);
}

thread_local! {
    static STATE: RefCell<Option<ShellChromeState>> = const { RefCell::new(None) };
}

impl ShellChromeState {
    pub fn get() -> Self {
        STATE.with(|cell| {
            if let Some(state) = cell.borrow().as_ref() {
                return state.clone();
            }
            let state: Self = glib::Object::new();
            *cell.borrow_mut() = Some(state.clone());
            state
        })
    }

    pub fn show_page_window_controls(&self) -> bool {
        self.imp().show_page_window_controls.get()
    }

    /// Update and notify only on change.
    pub fn set_show_page_window_controls(&self, show: bool) {
        if self.imp().show_page_window_controls.replace(show) != show {
            self.notify("show-page-window-controls");
        }
    }
}

/// Control whether page `HeaderBar`s show window decoration buttons
/// (`false` while the navigation rail is docked at the top and hosts them).
pub fn set_show_page_window_controls(show: bool) {
    ShellChromeState::get().set_show_page_window_controls(show);
}

/// Strip the `icon` token from a GTK `gtk-decoration-layout` string while
/// preserving every window-management button (`minimize`, `maximize`, `close`,
/// etc.) and its start/end placement.
///
/// Desktops such as KDE Plasma export `icon:minimize,maximize,close`, which
/// causes GTK4 `WindowControls` and `adw::HeaderBar` to inject a redundant app
/// icon into the top-left of every header bar once the app icon is installed
/// in the system icon theme.
pub(crate) fn strip_icon_decoration_layout(layout: Option<&str>) -> Option<String> {
    let layout = layout?;
    let filter_side = |side: &str| {
        side.split(',')
            .map(str::trim)
            .filter(|tok| !tok.is_empty() && *tok != "icon")
            .collect::<Vec<_>>()
            .join(",")
    };
    let filtered = match layout.split_once(':') {
        Some((start, end)) => format!("{}:{}", filter_side(start), filter_side(end)),
        None => filter_side(layout),
    };
    Some(filtered)
}

/// Bind `GtkSettings::gtk-decoration-layout` to a widget's `decoration-layout`
/// property (`adw::HeaderBar` or `gtk4::WindowControls`) with the `icon` token
/// stripped. Automatically disconnects when `target` is disposed and keeps
/// tracking live desktop button-layout changes without mutating `GtkSettings`.
pub(crate) fn bind_decoration_layout(target: &impl IsA<glib::Object>) {
    let Some(settings) = gtk4::Settings::default() else {
        return;
    };
    settings
        .bind_property("gtk-decoration-layout", target, "decoration-layout")
        .transform_to(|_, layout: Option<String>| {
            Some(strip_icon_decoration_layout(layout.as_deref()))
        })
        .sync_create()
        .build();
}

/// Style and bind an existing `adw::HeaderBar` to [`ShellChromeState`].
/// Bindings are automatically released by GObject when the header bar dies.
pub fn bind_header_bar(header: &adw::HeaderBar) {
    header.add_css_class(theme::PAGE_HEADER);
    bind_decoration_layout(header);
    let state = ShellChromeState::get();
    state
        .bind_property(
            "show-page-window-controls",
            header,
            "show-start-title-buttons",
        )
        .sync_create()
        .build();
    state
        .bind_property(
            "show-page-window-controls",
            header,
            "show-end-title-buttons",
        )
        .sync_create()
        .build();
}

/// Create a page `adw::HeaderBar` bound to [`ShellChromeState`].
pub fn header_bar() -> adw::HeaderBar {
    let header = adw::HeaderBar::new();
    bind_header_bar(&header);
    header
}

/// Create a standalone `adw::HeaderBar` for top-level player windows.
///
/// Styled with [`theme::PAGE_HEADER`] and keeps `show-start/end-title-buttons`
/// permanently enabled without binding to the main window's [`ShellChromeState`],
/// so docking the main window's navigation rail at `RailSide::Top` never hides
/// the player window's window controls.
pub fn player_header_bar() -> adw::HeaderBar {
    let header = adw::HeaderBar::new();
    header.add_css_class(theme::PAGE_HEADER);
    bind_decoration_layout(&header);
    header.set_show_start_title_buttons(true);
    header.set_show_end_title_buttons(true);
    header
}

/// Flat icon button placed on the start of an independent player window's
/// header bar to raise (or recreate) the main browsing window.
pub fn focus_main_button(on_click: Rc<dyn Fn()>) -> gtk4::Button {
    let btn = gtk4::Button::builder()
        .icon_name(crate::icons::HOME)
        .tooltip_text("返回主窗口")
        .focus_on_click(false)
        .css_classes(["flat", theme::ICON_BTN])
        .build();
    btn.connect_clicked(move |_| on_click());
    btn
}

/// Build a unified non-video page `adw::ToolbarView`.
///
/// Only `header` lives in `ToolbarView`'s top bar (`ToolbarStyle::Flat`).
/// Optional secondary bars (`sub_bars`, such as search bars, filter bars, chip
/// bars or banners) and `content` live inside `.bilinux-page-surface`
/// (`Overflow::Hidden`), so left/right docked shells draw a continuous L-shaped
/// 1 px border with an inner rounded corner that clips scrolling content cleanly
/// without altering `content`'s internal widget hierarchy.
pub fn page_toolbar(
    header: &adw::HeaderBar,
    sub_bars: &[&gtk4::Widget],
    content: &gtk4::Widget,
) -> adw::ToolbarView {
    theme::install();
    header.add_css_class(theme::PAGE_HEADER);

    let surface = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(0)
        .css_classes([theme::PAGE_SURFACE])
        .overflow(gtk4::Overflow::Hidden)
        .hexpand(true)
        .vexpand(true)
        .build();
    for bar in sub_bars {
        surface.append(*bar);
    }
    let body = adw::Bin::builder()
        .hexpand(true)
        .vexpand(true)
        .child(content)
        .build();
    surface.append(&body);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_css_class(theme::PAGE_TOOLBAR);
    toolbar.set_top_bar_style(adw::ToolbarStyle::Flat);
    toolbar.add_top_bar(header);
    toolbar.set_content(Some(&surface));
    toolbar
}

/// Unclipped video-page chrome handle returned by [`player_toolbar`].
pub struct PlayerChrome {
    pub toolbar: adw::ToolbarView,
    pub header: adw::HeaderBar,
    pub surface: gtk4::Box,
}

impl PlayerChrome {
    /// Immediately hide/show the top bar and clear/restore the 1 px surface
    /// border for expanded playback (zero transition, zero extra frames).
    pub fn set_expanded(&self, expanded: bool) {
        self.header.set_visible(!expanded);
        if expanded {
            self.surface.add_css_class(theme::PLAYER_SURFACE_FULLSCREEN);
        } else {
            self.surface
                .remove_css_class(theme::PLAYER_SURFACE_FULLSCREEN);
        }
    }

    /// Weak-reference callback for `VideoLayoutOpen::on_expanded`.
    pub fn expansion_callback(&self) -> Box<dyn Fn(bool)> {
        let toolbar = self.toolbar.downgrade();
        let header = self.header.downgrade();
        let surface = self.surface.downgrade();
        Box::new(move |expanded| {
            if let (Some(toolbar), Some(header), Some(surface)) =
                (toolbar.upgrade(), header.upgrade(), surface.upgrade())
            {
                PlayerChrome {
                    toolbar,
                    header,
                    surface,
                }
                .set_expanded(expanded);
            }
        })
    }
}

/// Build an unclipped video-page `adw::ToolbarView` (`DetailPage` / `LivePage`).
///
/// Shares the flat fused top bar with [`page_toolbar`], while keeping the
/// content surface (`PLAYER_SURFACE`) strictly `Overflow::Visible` with zero
/// `border-radius` so `GtkGraphicsOffload` and self-managed `wl_subsurface`
/// video planes are never clipped.
pub fn player_toolbar(header: &adw::HeaderBar, content: &gtk4::Widget) -> PlayerChrome {
    theme::install();
    header.add_css_class(theme::PAGE_HEADER);

    let surface = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(0)
        .css_classes([theme::PLAYER_SURFACE])
        .overflow(gtk4::Overflow::Visible)
        .hexpand(true)
        .vexpand(true)
        .build();
    surface.append(content);

    let toolbar = adw::ToolbarView::new();
    toolbar.add_css_class(theme::PAGE_TOOLBAR);
    toolbar.set_top_bar_style(adw::ToolbarStyle::Flat);
    toolbar.add_top_bar(header);
    toolbar.set_content(Some(&surface));
    // `adw::ToolbarView` defaults to `Overflow::Hidden` for animated bar
    // reveals; `player_toolbar` toggles `header` visibility instantaneously,
    // so keep `Overflow::Visible` to avoid adding a clip node above the video.
    toolbar.set_overflow(gtk4::Overflow::Visible);
    PlayerChrome {
        toolbar,
        header: header.clone(),
        surface,
    }
}

/// Keep exactly one `SHELL_*` side class on a shell container (`AppWindow` or
/// `LayoutEditor` preview).
pub fn apply_shell_side(shell: &impl IsA<gtk4::Widget>, side: RailSide) {
    let shell = shell.as_ref();
    for class in [
        theme::SHELL_LEFT,
        theme::SHELL_RIGHT,
        theme::SHELL_TOP,
        theme::SHELL_BOTTOM,
    ] {
        shell.remove_css_class(class);
    }
    shell.add_css_class(match side {
        RailSide::Left => theme::SHELL_LEFT,
        RailSide::Right => theme::SHELL_RIGHT,
        RailSide::Top => theme::SHELL_TOP,
        RailSide::Bottom => theme::SHELL_BOTTOM,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout_config::NavId;
    use crate::widgets::rail::Rail;
    use libadwaita::prelude::{BinExt, NavigationPageExt};

    fn pump_for(duration: std::time::Duration) {
        let context = glib::MainContext::default();
        let start = std::time::Instant::now();
        while start.elapsed() < duration {
            while context.pending() {
                context.iteration(false);
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
    }

    #[test]
    fn strip_icon_decoration_layout_removes_icon_only() {
        assert_eq!(strip_icon_decoration_layout(None), None);
        assert_eq!(
            strip_icon_decoration_layout(Some("icon:minimize,maximize,close")).as_deref(),
            Some(":minimize,maximize,close")
        );
        assert_eq!(
            strip_icon_decoration_layout(Some("close,icon:minimize,maximize")).as_deref(),
            Some("close:minimize,maximize")
        );
        assert_eq!(
            strip_icon_decoration_layout(Some(" icon , close : minimize , icon , maximize "))
                .as_deref(),
            Some("close:minimize,maximize")
        );
        assert_eq!(
            strip_icon_decoration_layout(Some(":minimize,maximize,close")).as_deref(),
            Some(":minimize,maximize,close")
        );
        assert_eq!(
            strip_icon_decoration_layout(Some("icon:")).as_deref(),
            Some(":")
        );
        assert_eq!(
            strip_icon_decoration_layout(Some("icon")).as_deref(),
            Some("")
        );
        assert_eq!(
            strip_icon_decoration_layout(Some("icon,close")).as_deref(),
            Some("close")
        );
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn page_chrome_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        theme::install();
        theme::apply_appearance(
            crate::appearance::UiStyle::Bilinux,
            crate::appearance::PaletteMode::Design,
        );
        let settings = gtk4::Settings::default().unwrap();
        settings.set_gtk_enable_animations(false);
        settings.set_gtk_decoration_layout(Some("icon:minimize,maximize,close"));

        set_show_page_window_controls(true);
        let header = header_bar();
        let independent_header = player_header_bar();
        assert_eq!(
            header.decoration_layout().as_deref(),
            Some(":minimize,maximize,close")
        );
        assert_eq!(
            independent_header.decoration_layout().as_deref(),
            Some(":minimize,maximize,close")
        );
        // Live desktop layout updates stay synchronized while still stripping `icon`.
        settings.set_gtk_decoration_layout(Some("close,icon:minimize,maximize"));
        assert_eq!(
            header.decoration_layout().as_deref(),
            Some("close:minimize,maximize")
        );
        assert_eq!(
            independent_header.decoration_layout().as_deref(),
            Some("close:minimize,maximize")
        );
        settings.set_gtk_decoration_layout(Some(":minimize,maximize,close"));
        assert!(header.has_css_class(theme::PAGE_HEADER));
        assert!(header.shows_start_title_buttons());
        assert!(header.shows_end_title_buttons());
        assert!(header.shows_back_button());
        assert!(independent_header.has_css_class(theme::PAGE_HEADER));
        assert!(independent_header.shows_start_title_buttons());
        assert!(independent_header.shows_end_title_buttons());

        // Switching to Top hides page window controls without affecting back
        // buttons or independent player-window header bars.
        set_show_page_window_controls(false);
        assert!(!header.shows_start_title_buttons());
        assert!(!header.shows_end_title_buttons());
        assert!(header.shows_back_button());
        assert!(
            independent_header.shows_start_title_buttons(),
            "independent player_header_bar must keep start title buttons when main rail is Top"
        );
        assert!(
            independent_header.shows_end_title_buttons(),
            "independent player_header_bar must keep end title buttons when main rail is Top"
        );

        // Headers built while hidden immediately pick up `false` via SYNC_CREATE,
        // whereas late independent player headers stay enabled.
        let late_header = header_bar();
        let late_independent = player_header_bar();
        assert!(!late_header.shows_start_title_buttons());
        assert!(!late_header.shows_end_title_buttons());
        assert!(late_independent.shows_start_title_buttons());
        assert!(late_independent.shows_end_title_buttons());

        // Restoring shows window controls on both existing and late headers.
        set_show_page_window_controls(true);
        assert!(header.shows_start_title_buttons());
        assert!(header.shows_end_title_buttons());
        assert!(late_header.shows_start_title_buttons());
        assert!(late_header.shows_end_title_buttons());
        assert!(independent_header.shows_start_title_buttons());
        assert!(independent_header.shows_end_title_buttons());
        assert!(late_independent.shows_start_title_buttons());
        assert!(late_independent.shows_end_title_buttons());

        // Toolbar structure: Flat style, PAGE_TOOLBAR, PAGE_SURFACE with Overflow::Hidden,
        // sub_bars before adw::Bin(content), and inner shell fusion isolates preview shells.
        let sub_bar = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        sub_bar.set_height_request(28);
        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let toolbar = page_toolbar(&header, &[sub_bar.upcast_ref()], content.upcast_ref());
        assert_eq!(toolbar.top_bar_style(), adw::ToolbarStyle::Flat);
        assert!(toolbar.has_css_class(theme::PAGE_TOOLBAR));
        let surface = toolbar.content().expect("surface");
        assert!(surface.has_css_class(theme::PAGE_SURFACE));
        assert_eq!(surface.overflow(), gtk4::Overflow::Hidden);
        assert_eq!(surface.first_child().as_ref(), Some(sub_bar.upcast_ref()));
        let bin = surface
            .last_child()
            .expect("content bin")
            .downcast::<adw::Bin>()
            .expect("content wrapped in adw::Bin");
        assert!(bin.hexpands());
        assert!(bin.vexpands());
        assert_eq!(bin.child().as_ref(), Some(content.upcast_ref()));

        // Both page_toolbar and player_toolbar start content at x = 81 px.
        let rail = Rail::new(&NavId::CONFIGURABLE, RailSide::Left);
        let stack = gtk4::Stack::new();
        stack.set_transition_type(gtk4::StackTransitionType::None);
        stack.set_hexpand(true);
        stack.set_vexpand(true);
        stack.add_named(&toolbar, Some("page"));

        let player_header = header_bar();
        let player_content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        player_content.set_hexpand(true);
        player_content.set_vexpand(true);
        let player_chrome = player_toolbar(&player_header, player_content.upcast_ref());
        assert_eq!(
            player_chrome.toolbar.top_bar_style(),
            adw::ToolbarStyle::Flat
        );
        assert!(player_chrome.toolbar.has_css_class(theme::PAGE_TOOLBAR));
        assert_eq!(player_chrome.toolbar.overflow(), gtk4::Overflow::Visible);
        assert!(player_chrome.header.has_css_class(theme::PAGE_HEADER));
        assert!(player_chrome.surface.has_css_class(theme::PLAYER_SURFACE));
        assert_eq!(player_chrome.surface.overflow(), gtk4::Overflow::Visible);
        assert_eq!(
            player_chrome.surface.first_child().as_ref(),
            Some(player_content.upcast_ref())
        );

        let long_title = "超长视频标题测试".repeat(30);
        let player_nav = adw::NavigationView::new();
        player_nav.set_animate_transitions(false);
        let player_page =
            adw::NavigationPage::with_tag(&player_chrome.toolbar, &long_title, "detail");
        player_nav.add(&player_page);
        stack.add_named(&player_nav, Some("player"));
        stack.set_visible_child_name("page");

        let shell = gtk4::Box::new(RailSide::Left.shell_orientation(), 0);
        apply_shell_side(&shell, RailSide::Left);
        shell.append(&rail);
        shell.append(&stack);

        // Nested preview shell inside a Left live shell: verify direct-child rail isolation
        // and preview side switching with player_toolbar.
        let preview_rail = Rail::new_preview(&NavId::CONFIGURABLE, RailSide::Left);
        let preview_header = adw::HeaderBar::builder()
            .show_start_title_buttons(false)
            .show_end_title_buttons(false)
            .show_back_button(false)
            .can_target(false)
            .title_widget(&gtk4::Label::new(Some("视频详情")))
            .build();
        let preview_content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let preview_chrome = player_toolbar(&preview_header, preview_content.upcast_ref());
        let preview_shell = gtk4::Box::new(RailSide::Left.shell_orientation(), 0);
        apply_shell_side(&preview_shell, RailSide::Left);
        preview_shell.append(&preview_rail);
        preview_shell.append(&preview_chrome.toolbar);
        content.append(&preview_shell);

        let window = gtk4::Window::builder()
            .default_width(1000)
            .default_height(600)
            .child(&shell)
            .build();
        window.present();
        pump_for(std::time::Duration::from_millis(150));

        // Outer Left shell on page_toolbar: rail has no right border -> 80 px outer width;
        // surface starts at x = 80 and draws its own 1 px left + 1 px top L-border (content x = 81).
        assert_eq!(rail.width(), 80);
        assert_eq!(rail.compute_bounds(&shell).unwrap().width(), 80.0);
        assert_eq!(surface.compute_bounds(&shell).unwrap().x(), 80.0);
        let surface_bounds = surface.compute_bounds(&shell).unwrap();
        assert_eq!(surface.width() as f32, surface_bounds.width() - 1.0);
        assert_eq!(surface.height() as f32, surface_bounds.height() - 1.0);
        let page_content_x = bin.compute_bounds(&shell).unwrap().x();
        assert_eq!(page_content_x, 81.0);
        let header_bounds = header.compute_bounds(&shell).unwrap();
        assert_eq!(header_bounds.x(), 80.0);
        assert_eq!(
            header_bounds.y() + header_bounds.height(),
            surface_bounds.y()
        );

        // Nested Left preview shell also fuses its own 80 px rail and 1 px left surface border.
        assert_eq!(preview_rail.width(), 80);
        assert_eq!(
            preview_rail.compute_bounds(&preview_shell).unwrap().width(),
            80.0
        );
        let preview_left_bounds = preview_chrome
            .surface
            .compute_bounds(&preview_shell)
            .unwrap();
        assert_eq!(
            preview_chrome.surface.width() as f32,
            preview_left_bounds.width() - 1.0
        );
        assert_eq!(
            preview_chrome.surface.height() as f32,
            preview_left_bounds.height() - 1.0
        );

        // Switch preview shell to Top inside the outer Left shell: preview surface must NOT
        // inherit the outer shell's 1 px left border, while preview rail keeps its 1 px bottom edge.
        preview_rail.set_side(RailSide::Top);
        apply_shell_side(&preview_shell, RailSide::Top);
        preview_shell.set_orientation(RailSide::Top.shell_orientation());
        pump_for(std::time::Duration::from_millis(80));
        let preview_top_bounds = preview_chrome
            .surface
            .compute_bounds(&preview_shell)
            .unwrap();
        assert_eq!(
            preview_chrome.surface.width() as f32,
            preview_top_bounds.width()
        );
        assert_eq!(
            preview_chrome.surface.height() as f32,
            preview_top_bounds.height() - 1.0
        );
        assert_eq!(
            preview_rail
                .compute_bounds(&preview_shell)
                .unwrap()
                .height(),
            49.0
        );

        // Switch visible page to player_toolbar: rail stays 80 px, content starts at x = 81 px
        // (zero horizontal jump), and a 200-char title ellipsizes without inflating width.
        stack.set_visible_child_name("player");
        pump_for(std::time::Duration::from_millis(120));
        assert_eq!(rail.width(), 80);
        assert_eq!(rail.compute_bounds(&shell).unwrap().width(), 80.0);
        let player_surface_bounds = player_chrome.surface.compute_bounds(&shell).unwrap();
        assert_eq!(player_surface_bounds.x(), 80.0);
        let header_bounds = player_chrome.header.compute_bounds(&shell).unwrap();
        assert_eq!(
            header_bounds.y() + header_bounds.height(),
            player_surface_bounds.y()
        );
        assert_eq!(
            player_chrome.surface.width() as f32,
            player_surface_bounds.width() - 1.0
        );
        assert_eq!(
            player_chrome.surface.height() as f32,
            player_surface_bounds.height() - 1.0
        );
        assert_eq!(
            player_content.compute_bounds(&shell).unwrap().x(),
            page_content_x
        );
        let (min_header_w, _, _, _) = player_chrome
            .header
            .measure(gtk4::Orientation::Horizontal, -1);
        assert!(
            min_header_w < 400,
            "long title inflated header min width: {min_header_w}"
        );
        assert_eq!(window.width(), 1000);

        // Fullscreen immediately hides HeaderBar and removes all surface borders (0 px).
        let fs_cb = player_chrome.expansion_callback();
        fs_cb(true);
        assert!(!player_chrome.header.is_visible());
        assert!(
            player_chrome
                .surface
                .has_css_class(theme::PLAYER_SURFACE_FULLSCREEN)
        );
        assert_eq!(player_chrome.surface.overflow(), gtk4::Overflow::Visible);
        pump_for(std::time::Duration::from_millis(80));
        let fs_bounds = player_chrome
            .surface
            .compute_bounds(&player_chrome.toolbar)
            .unwrap();
        assert_eq!(fs_bounds.y(), 0.0);
        assert_eq!(player_chrome.surface.width() as f32, fs_bounds.width());
        assert_eq!(player_chrome.surface.height() as f32, fs_bounds.height());

        // Exiting fullscreen immediately restores HeaderBar and 1 px L-border.
        fs_cb(false);
        assert!(player_chrome.header.is_visible());
        assert!(
            !player_chrome
                .surface
                .has_css_class(theme::PLAYER_SURFACE_FULLSCREEN)
        );
        assert_eq!(player_chrome.surface.overflow(), gtk4::Overflow::Visible);
        pump_for(std::time::Duration::from_millis(80));
        let restored_bounds = player_chrome.surface.compute_bounds(&shell).unwrap();
        assert_eq!(
            player_chrome.surface.width() as f32,
            restored_bounds.width() - 1.0
        );
        assert_eq!(
            player_chrome.surface.height() as f32,
            restored_bounds.height() - 1.0
        );
        assert!(
            player_chrome
                .surface
                .compute_bounds(&player_chrome.toolbar)
                .unwrap()
                .y()
                > 0.0
        );

        // Switch outer shell to Right: rail drops left border (80 px), player_toolbar surface
        // draws 1 px right + 1 px top border, matching page_toolbar.
        rail.set_side(RailSide::Right);
        apply_shell_side(&shell, RailSide::Right);
        shell.reorder_child_after(&rail, Some(&stack));
        pump_for(std::time::Duration::from_millis(80));
        assert_eq!(rail.width(), 80);
        assert_eq!(rail.compute_bounds(&shell).unwrap().width(), 80.0);
        let right_player_bounds = player_chrome.surface.compute_bounds(&shell).unwrap();
        assert_eq!(
            player_chrome.surface.width() as f32,
            right_player_bounds.width() - 1.0
        );
        assert_eq!(
            player_chrome.surface.height() as f32,
            right_player_bounds.height() - 1.0
        );

        stack.set_visible_child_name("page");
        pump_for(std::time::Duration::from_millis(80));
        let right_surface_bounds = surface.compute_bounds(&shell).unwrap();
        assert_eq!(surface.width() as f32, right_surface_bounds.width() - 1.0);
        assert_eq!(surface.height() as f32, right_surface_bounds.height() - 1.0);

        // Standalone PlayerWindow fused full-width chrome:
        // SHELL_LEFT + PAGE_TOOLBAR vertical shell -> full-width `player_header_bar`
        // above horizontal body [sidebar, `PLAYER_SURFACE`
        // (`Overflow::Visible`, zero radius) ->
        // external-header `NavigationPage`]. Keeps title buttons even while main
        // shell hides them (RailSide::Top), and propagates title changes.
        set_show_page_window_controls(false);
        let standalone_header = player_header_bar();
        standalone_header.set_show_back_button(false);
        let focus_clicks = std::rc::Rc::new(Cell::new(0u32));
        let focus_btn = focus_main_button({
            let focus_clicks = std::rc::Rc::clone(&focus_clicks);
            Rc::new(move || focus_clicks.set(focus_clicks.get() + 1))
        });
        assert!(focus_btn.has_css_class("flat"));
        assert!(focus_btn.has_css_class(theme::ICON_BTN));
        // The standalone header has no sidebar actions.
        let standalone_content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        standalone_content.set_hexpand(true);
        standalone_content.set_vexpand(true);
        let standalone_page =
            adw::NavigationPage::with_tag(&standalone_content, "独立播放窗标题", "detail");
        let content_host = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .hexpand(true)
            .vexpand(true)
            .overflow(gtk4::Overflow::Visible)
            .css_classes([theme::PLAYER_SURFACE])
            .build();
        content_host.append(&standalone_page);
        let sidebar_stub = gtk4::Box::builder()
            .width_request(272)
            .vexpand(true)
            .css_classes([theme::PLAYER_TABS])
            .build();
        let player_body = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(0)
            .hexpand(true)
            .vexpand(true)
            .overflow(gtk4::Overflow::Visible)
            .build();
        player_body.append(&sidebar_stub);
        player_body.append(&content_host);
        let player_shell = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(0)
            .hexpand(true)
            .vexpand(true)
            .overflow(gtk4::Overflow::Visible)
            .css_classes([theme::SHELL_LEFT, theme::PAGE_TOOLBAR])
            .build();
        player_shell.append(&standalone_header);
        player_shell.append(&player_body);
        let player_toasts = adw::ToastOverlay::new();
        player_toasts.set_child(Some(&player_shell));
        let player_win = adw::ApplicationWindow::builder()
            .default_width(800)
            .default_height(480)
            .content(&player_toasts)
            .build();
        let _title_binding = standalone_page
            .bind_property("title", &player_win, "title")
            .sync_create()
            .build();
        player_win.present();
        pump_for(std::time::Duration::from_millis(80));
        assert_eq!(standalone_page.overflow(), gtk4::Overflow::Visible);
        assert_eq!(content_host.overflow(), gtk4::Overflow::Visible);
        assert_eq!(player_body.overflow(), gtk4::Overflow::Visible);
        assert_eq!(player_shell.overflow(), gtk4::Overflow::Visible);
        assert!(standalone_header.shows_start_title_buttons());
        assert!(standalone_header.shows_end_title_buttons());
        assert!(!standalone_header.shows_back_button());
        let host_bounds = content_host.compute_bounds(&player_shell).unwrap();
        let header_bounds = standalone_header.compute_bounds(&player_shell).unwrap();
        assert_eq!(header_bounds.width(), player_shell.width() as f32);
        assert_eq!(header_bounds.y() + header_bounds.height(), host_bounds.y());
        assert_eq!(content_host.width() as f32, host_bounds.width() - 1.0);
        assert_eq!(content_host.height() as f32, host_bounds.height() - 1.0);
        assert_eq!(player_win.title().as_deref(), Some("独立播放窗标题"));
        standalone_page.set_title("切换后的标题");
        assert_eq!(player_win.title().as_deref(), Some("切换后的标题"));
        focus_btn.emit_clicked();
        assert_eq!(focus_clicks.get(), 1);
        player_win.destroy();

        window.destroy();
        set_show_page_window_controls(true);
    }
}
