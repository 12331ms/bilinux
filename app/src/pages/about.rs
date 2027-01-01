//! Application identity, project links and local configuration information.

use crate::widgets::page_chrome;
use crate::{icons, theme};
use gtk4::{gio, prelude::*};
use libadwaita as adw;
use libadwaita::prelude::*;
use std::rc::Rc;

pub struct AboutCtx {
    pub toast: Rc<dyn Fn(&str)>,
}

pub fn build_page(ctx: AboutCtx) -> adw::NavigationPage {
    theme::install();
    icons::install();
    let column = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(24)
        .margin_top(24)
        .margin_bottom(24)
        .margin_start(16)
        .margin_end(16)
        .css_classes([theme::SETTINGS_COLUMN])
        .build();
    let hero = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .halign(gtk4::Align::Center)
        .css_classes([theme::ABOUT_HERO])
        .build();
    hero.append(
        &gtk4::Image::builder()
            .icon_name(crate::app_icon::NAME)
            .pixel_size(96)
            .css_classes([theme::ABOUT_ICON])
            .build(),
    );
    hero.append(
        &gtk4::Label::builder()
            .label("bilinux")
            .css_classes([theme::ABOUT_NAME])
            .build(),
    );
    hero.append(
        &gtk4::Label::builder()
            .label("第三方哔哩哔哩 Linux 桌面客户端")
            .wrap(true)
            .justify(gtk4::Justification::Center)
            .css_classes(["dim-label"])
            .build(),
    );
    let version = gtk4::Button::builder()
        .label(format!("v{}", env!("CARGO_PKG_VERSION")))
        .tooltip_text("复制版本号")
        .halign(gtk4::Align::Center)
        .css_classes(["flat", theme::ABOUT_VERSION])
        .build();
    let toast = Rc::clone(&ctx.toast);
    version.connect_clicked(move |button| {
        button
            .clipboard()
            .set_text(&format!("bilinux v{}", env!("CARGO_PKG_VERSION")));
        toast("已复制版本号");
    });
    hero.append(&version);
    column.append(&hero);

    let project = adw::PreferencesGroup::builder().title("项目").build();
    project.add(&link_row(
        "GitHub 主页",
        env!("CARGO_PKG_HOMEPAGE"),
        env!("CARGO_PKG_HOMEPAGE"),
        Rc::clone(&ctx.toast),
    ));
    project.add(&link_row(
        "问题反馈",
        "在 GitHub 提交 Bug 或功能建议",
        concat!(env!("CARGO_PKG_HOMEPAGE"), "/issues"),
        Rc::clone(&ctx.toast),
    ));
    column.append(&project);
    let info = adw::PreferencesGroup::builder().title("信息").build();
    let license = adw::ActionRow::builder().title("开源协议").build();
    license.add_suffix(
        &gtk4::Label::builder()
            .label(env!("CARGO_PKG_LICENSE"))
            .valign(gtk4::Align::Center)
            .css_classes([theme::SETTINGS_ROW_VALUE, "dim-label"])
            .build(),
    );
    info.add(&license);
    let path = crate::config::config_dir().display().to_string();
    let dir = adw::ActionRow::builder()
        .title("配置目录")
        .subtitle(&path)
        .subtitle_lines(2)
        .activatable(true)
        .css_classes([theme::SETTINGS_MONO_ROW])
        .build();
    let copy = gtk4::Button::builder()
        .icon_name(icons::COPY)
        .tooltip_text("复制路径")
        .valign(gtk4::Align::Center)
        .css_classes(["flat", theme::ICON_BTN])
        .build();
    copy.connect_clicked(move |button| {
        button.clipboard().set_text(&path);
        (ctx.toast)("已复制");
    });
    dir.add_suffix(&copy);
    dir.set_activatable_widget(Some(&copy));
    info.add(&dir);
    column.append(&info);
    column.append(
        &gtk4::Label::builder()
            .label("非官方第三方客户端，与哔哩哔哩无官方关联")
            .wrap(true)
            .justify(gtk4::Justification::Center)
            .halign(gtk4::Align::Center)
            .css_classes(["dim-label"])
            .build(),
    );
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
    crate::widgets::smooth_scroll::install(&scroll);
    let header = page_chrome::header_bar();
    let toolbar = page_chrome::page_toolbar(&header, &[], scroll.upcast_ref());
    adw::NavigationPage::with_tag(&toolbar, "关于", "about")
}

fn link_row(
    title: &str,
    subtitle: &str,
    url: &'static str,
    toast: Rc<dyn Fn(&str)>,
) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title(title)
        .subtitle(subtitle)
        .activatable(true)
        .build();
    let chevron = gtk4::Image::from_icon_name(icons::CHEVRON_RIGHT);
    chevron.add_css_class("dim-label");
    row.add_suffix(&chevron);
    row.connect_activated(move |row| {
        let window = row.root().and_downcast::<gtk4::Window>();
        let toast = Rc::clone(&toast);
        gtk4::UriLauncher::new(url).launch(
            window.as_ref(),
            gio::Cancellable::NONE,
            move |result| {
                if result.is_err() {
                    toast("无法打开链接");
                }
            },
        );
    });
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::settings::tests::{descendants, isolate_widget_test, settle};
    use std::cell::{Cell, RefCell};

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn about_page_widget_checks() {
        if isolate_widget_test("pages::about::tests::about_page_widget_checks") {
            return;
        }
        adw::init().expect("display");
        let messages: Rc<RefCell<Vec<String>>> = Rc::default();
        let sink = Rc::clone(&messages);
        let page = build_page(AboutCtx {
            toast: Rc::new(move |msg| sink.borrow_mut().push(msg.to_owned())),
        });
        let window = gtk4::Window::builder()
            .default_width(960)
            .default_height(800)
            .child(&page)
            .build();
        window.present();
        settle(500);
        let widgets = descendants(page.upcast_ref());
        let icon = widgets
            .iter()
            .find_map(|w| {
                w.downcast_ref::<gtk4::Image>()
                    .filter(|i| i.has_css_class(theme::ABOUT_ICON))
            })
            .unwrap();
        assert_eq!(icon.icon_name().as_deref(), Some(crate::app_icon::NAME));
        assert_eq!(icon.pixel_size(), 96);
        assert!(gtk4::IconTheme::for_display(&icon.display()).has_icon(crate::app_icon::NAME));
        assert!(
            gio::resources_lookup_data(
                "/io/github/_12331ms/Bilinux/app-icon/scalable/apps/io.github._12331ms.Bilinux.svg",
                gio::ResourceLookupFlags::NONE
            )
            .is_ok()
        );
        let rows: Vec<_> = widgets
            .iter()
            .filter_map(|w| w.downcast_ref::<adw::ActionRow>())
            .collect();
        let github = rows.iter().find(|r| r.title() == "GitHub 主页").unwrap();
        assert!(github.is_activatable());
        assert_eq!(
            github.subtitle().as_deref(),
            Some(env!("CARGO_PKG_HOMEPAGE"))
        );
        assert!(
            rows.iter()
                .any(|r| r.title() == "问题反馈" && r.is_activatable())
        );
        let version = widgets
            .iter()
            .find_map(|w| {
                w.downcast_ref::<gtk4::Button>()
                    .filter(|b| b.has_css_class(theme::ABOUT_VERSION))
            })
            .unwrap();
        version.emit_clicked();
        assert_eq!(
            messages.borrow().last().map(String::as_str),
            Some("已复制版本号")
        );
        let copied = gtk4::glib::MainContext::default()
            .block_on(window.clipboard().read_text_future())
            .expect("clipboard")
            .unwrap();
        assert_eq!(copied, format!("bilinux v{}", env!("CARGO_PKG_VERSION")));
        let copy = widgets
            .iter()
            .find_map(|w| {
                w.downcast_ref::<gtk4::Button>()
                    .filter(|b| b.tooltip_text().as_deref() == Some("复制路径"))
            })
            .unwrap();
        copy.emit_clicked();
        assert_eq!(messages.borrow().last().map(String::as_str), Some("已复制"));
        let copied = gtk4::glib::MainContext::default()
            .block_on(window.clipboard().read_text_future())
            .expect("clipboard")
            .unwrap();
        assert_eq!(copied, crate::config::config_dir().display().to_string());
        settle(500);
        let paints = Rc::new(Cell::new(0));
        let counter = Rc::clone(&paints);
        window
            .frame_clock()
            .unwrap()
            .connect_after_paint(move |_| counter.set(counter.get() + 1));
        settle(500);
        assert_eq!(paints.get(), 0);
        window.destroy();
    }
}
