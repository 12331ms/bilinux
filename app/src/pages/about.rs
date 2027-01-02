//! Application identity, update checking, project links and local configuration
//! information.

use std::cell::Cell;
use std::future::Future;
use std::pin::Pin;
use std::rc::Rc;

use crate::update_check::{
    self, InstallChannel, ReleaseInfo, UpdateCheckError, UpdateCheckOutcome, UpdateGuidance,
    Version,
};
use crate::widgets::page_chrome;
use crate::{icons, theme};
use gtk4::{gio, glib, prelude::*};
use libadwaita as adw;
use libadwaita::prelude::*;

const CHECK_SUBTITLE_IDLE: &str = "检查 GitHub 最新发布版本";
const UPDATE_DIALOG_WIDTH: i32 = 440;
const UPDATE_DIALOG_CONTENT_WIDTH: i32 = 390;
const UPDATE_NOTES_MAX_HEIGHT: i32 = 220;

type UpdateCheckFuture =
    Pin<Box<dyn Future<Output = Result<UpdateCheckOutcome, UpdateCheckError>>>>;
type UpdateChecker = Rc<dyn Fn() -> UpdateCheckFuture>;

pub struct AboutCtx {
    pub toast: Rc<dyn Fn(&str)>,
}

pub fn build_page(ctx: AboutCtx) -> adw::NavigationPage {
    build_page_with_checker(ctx, Rc::new(|| Box::pin(default_check())))
}

async fn default_check() -> Result<UpdateCheckOutcome, UpdateCheckError> {
    match crate::runtime::handle()
        .spawn(update_check::check_for_updates())
        .await
    {
        Ok(result) => result,
        Err(_) => Err(UpdateCheckError::Network),
    }
}

fn build_page_with_checker(ctx: AboutCtx, checker: UpdateChecker) -> adw::NavigationPage {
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
    project.add(&build_update_row(Rc::clone(&ctx.toast), checker));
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

fn build_update_row(toast: Rc<dyn Fn(&str)>, checker: UpdateChecker) -> adw::ActionRow {
    let row = adw::ActionRow::builder()
        .title("检查更新")
        .subtitle(CHECK_SUBTITLE_IDLE)
        .activatable(true)
        .build();
    let refresh_icon = gtk4::Image::from_icon_name(icons::REFRESH);
    refresh_icon.add_css_class("dim-label");
    let spinner = gtk4::Spinner::builder()
        .spinning(false)
        .visible(false)
        .valign(gtk4::Align::Center)
        .build();
    row.add_suffix(&refresh_icon);
    row.add_suffix(&spinner);

    let checking = Rc::new(Cell::new(false));
    let check_gen = Rc::new(Cell::new(0u32));

    {
        let checking = Rc::clone(&checking);
        let check_gen = Rc::clone(&check_gen);
        let refresh_icon = refresh_icon.downgrade();
        let spinner = spinner.downgrade();
        row.connect_unmap(move |row| {
            check_gen.set(check_gen.get().wrapping_add(1));
            if checking.replace(false) {
                row.set_subtitle(CHECK_SUBTITLE_IDLE);
            }
            if let Some(spinner) = spinner.upgrade() {
                spinner.stop();
                spinner.set_visible(false);
            }
            if let Some(icon) = refresh_icon.upgrade() {
                icon.set_visible(true);
            }
        });
    }

    {
        let checking = Rc::clone(&checking);
        let check_gen = Rc::clone(&check_gen);
        let refresh_icon = refresh_icon.downgrade();
        let spinner = spinner.downgrade();
        row.connect_activated(move |row| {
            if checking.get() {
                return;
            }
            checking.set(true);
            let generation = check_gen.get().wrapping_add(1);
            check_gen.set(generation);
            refresh_icon.upgrade().inspect(|i| i.set_visible(false));
            if let Some(spinner) = spinner.upgrade() {
                spinner.set_visible(true);
                spinner.start();
            }
            row.set_subtitle("正在检查更新…");

            let fut = checker();
            let row_weak = row.downgrade();
            let checking = Rc::clone(&checking);
            let check_gen = Rc::clone(&check_gen);
            let refresh_icon = refresh_icon.clone();
            let spinner = spinner.clone();
            let toast = Rc::clone(&toast);
            glib::spawn_future_local(async move {
                let result = fut.await;
                if check_gen.get() != generation {
                    return;
                }
                let Some(row) = row_weak.upgrade() else {
                    return;
                };
                if let Some(spinner) = spinner.upgrade() {
                    spinner.stop();
                    spinner.set_visible(false);
                }
                if let Some(icon) = refresh_icon.upgrade() {
                    icon.set_visible(true);
                }
                checking.set(false);
                if !row.is_mapped() {
                    return;
                }
                match result {
                    Ok(UpdateCheckOutcome::UpToDate { current, .. }) => {
                        row.set_subtitle("当前已是最新版本");
                        toast(&format!("当前已是最新版本 v{current}"));
                    }
                    Ok(UpdateCheckOutcome::Available { current, release }) => {
                        row.set_subtitle(&format!("发现新版本 v{}", release.version));
                        let guidance = update_check::build_guidance(
                            InstallChannel::current(),
                            &update_check::detect_distro(),
                            update_check::detect_configured_repos(),
                            std::env::consts::ARCH,
                            &release,
                        );
                        let parent = row.root().and_downcast::<gtk4::Window>();
                        let _ = present_update_dialog(
                            parent.as_ref(),
                            &current,
                            &release,
                            &guidance,
                            Rc::clone(&toast),
                        );
                    }
                    Err(err) => {
                        row.set_subtitle(CHECK_SUBTITLE_IDLE);
                        toast(&err.user_message());
                    }
                }
            });
        });
    }

    row
}

fn present_update_dialog(
    parent: Option<&gtk4::Window>,
    current: &Version,
    release: &ReleaseInfo,
    guidance: &UpdateGuidance,
    toast: Rc<dyn Fn(&str)>,
) -> adw::MessageDialog {
    theme::install();
    icons::install();
    let heading = format!("发现新版本 v{}", release.version);
    let body = format!("当前版本 v{current}，已有新版本可供更新。");
    let dialog = adw::MessageDialog::new(parent, Some(&heading), Some(&body));
    dialog.set_default_size(UPDATE_DIALOG_WIDTH, -1);
    dialog.set_modal(true);
    dialog.set_destroy_with_parent(true);
    dialog.set_body_use_markup(false);

    let content = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .width_request(UPDATE_DIALOG_CONTENT_WIDTH)
        .build();

    let notes_inner = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(6)
        .margin_top(10)
        .margin_bottom(10)
        .margin_start(12)
        .margin_end(12)
        .build();
    notes_inner.append(
        &gtk4::Label::builder()
            .label("更新内容")
            .xalign(0.0)
            .css_classes(["caption", "dim-label"])
            .build(),
    );
    let notes_label = gtk4::Label::builder()
        .label(&release.notes)
        .wrap(true)
        .wrap_mode(gtk4::pango::WrapMode::WordChar)
        .xalign(0.0)
        .selectable(false)
        .use_markup(false)
        .build();
    let notes_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .propagate_natural_height(true)
        .max_content_height(UPDATE_NOTES_MAX_HEIGHT)
        .child(&notes_label)
        .build();
    crate::widgets::smooth_scroll::install(&notes_scroll);
    notes_inner.append(&notes_scroll);

    let notes_row = adw::PreferencesRow::builder()
        .activatable(false)
        .focusable(false)
        .child(&notes_inner)
        .build();
    let notes_list = gtk4::ListBox::builder()
        .css_classes(["boxed-list"])
        .selection_mode(gtk4::SelectionMode::None)
        .build();
    notes_list.append(&notes_row);
    content.append(&notes_list);

    content.append(
        &gtk4::Label::builder()
            .label(&guidance.hint)
            .wrap(true)
            .xalign(0.0)
            .css_classes(["caption", "dim-label"])
            .build(),
    );

    if let Some(cmd) = &guidance.command {
        let cmd_text = cmd.clone();
        let cmd_row = adw::ActionRow::builder()
            .title("更新命令")
            .subtitle(cmd)
            .subtitle_lines(2)
            .activatable(true)
            .css_classes([theme::SETTINGS_MONO_ROW])
            .build();
        let copy = gtk4::Button::builder()
            .icon_name(icons::COPY)
            .tooltip_text("复制命令")
            .valign(gtk4::Align::Center)
            .css_classes(["flat", theme::ICON_BTN])
            .build();
        let copy_toast = Rc::clone(&toast);
        copy.connect_clicked(move |button| {
            button.clipboard().set_text(&cmd_text);
            copy_toast("已复制更新命令");
        });
        cmd_row.add_suffix(&copy);
        cmd_row.set_activatable_widget(Some(&copy));
        let cmd_list = gtk4::ListBox::builder()
            .css_classes(["boxed-list"])
            .selection_mode(gtk4::SelectionMode::None)
            .build();
        cmd_list.append(&cmd_row);
        content.append(&cmd_list);
    }

    dialog.set_extra_child(Some(&content));
    dialog.add_response("close", "稍后");
    if guidance.release_page_url.is_some() {
        dialog.add_response("release", "发布页");
    }
    dialog.add_response("primary", &guidance.primary_label);
    dialog.set_response_appearance("primary", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("primary"));
    dialog.set_close_response("close");

    let primary_url = guidance.primary_url.clone();
    let release_page_url = guidance.release_page_url.clone();
    dialog.connect_response(None, move |dialog, response| match response {
        "primary" => open_url(Some(dialog.upcast_ref()), &primary_url, Rc::clone(&toast)),
        "release" => {
            if let Some(url) = &release_page_url {
                open_url(Some(dialog.upcast_ref()), url, Rc::clone(&toast));
            }
        }
        _ => {}
    });

    dialog.present();
    dialog
}

fn open_url(window: Option<&gtk4::Window>, url: &str, toast: Rc<dyn Fn(&str)>) {
    gtk4::UriLauncher::new(url).launch(window, gio::Cancellable::NONE, move |result| {
        if result.is_err() {
            toast("无法打开链接");
        }
    });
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
        open_url(window.as_ref(), url, Rc::clone(&toast));
    });
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::settings::tests::{descendants, isolate_widget_test, settle};
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};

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
        let check = rows.iter().find(|r| r.title() == "检查更新").unwrap();
        assert!(check.is_activatable());
        let spinner = descendants(check.upcast_ref())
            .into_iter()
            .find_map(|w| w.downcast::<gtk4::Spinner>().ok())
            .unwrap();
        assert!(!spinner.is_visible());
        assert!(!spinner.is_spinning());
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

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn about_update_check_widget_checks() {
        if isolate_widget_test("pages::about::tests::about_update_check_widget_checks") {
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
        adw::init().expect("display");

        let current = Version::current();
        let newer = Version::parse("99.0.0").unwrap();
        let release = ReleaseInfo {
            version: newer.clone(),
            tag: "v99.0.0".to_owned(),
            html_url: format!("{}/tag/v99.0.0", update_check::RELEASES_PAGE_URL),
            notes: "新增功能\n• 支持手动检查更新\n• 修复已知问题".to_owned(),
            assets: Vec::new(),
        };

        let queue = Rc::new(RefCell::new(VecDeque::from([
            Ok(UpdateCheckOutcome::UpToDate {
                current: current.clone(),
                latest: current.clone(),
            }),
            Err(UpdateCheckError::Timeout),
            Ok(UpdateCheckOutcome::Available {
                current: current.clone(),
                release: release.clone(),
            }),
        ])));
        let checker: UpdateChecker = {
            let queue = Rc::clone(&queue);
            Rc::new(move || {
                let next = queue
                    .borrow_mut()
                    .pop_front()
                    .expect("queued mock update check result");
                Box::pin(async move { next })
            })
        };

        let messages: Rc<RefCell<Vec<String>>> = Rc::default();
        let toast: Rc<dyn Fn(&str)> = {
            let sink = Rc::clone(&messages);
            Rc::new(move |msg| sink.borrow_mut().push(msg.to_owned()))
        };

        let page = build_page_with_checker(
            AboutCtx {
                toast: Rc::clone(&toast),
            },
            checker,
        );
        let window = gtk4::Window::builder()
            .default_width(960)
            .default_height(800)
            .child(&page)
            .build();
        window.present();
        settle(200);

        let check_row = descendants(page.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<adw::ActionRow>().ok())
            .find(|r| r.title() == "检查更新")
            .unwrap();
        let spinner = descendants(check_row.upcast_ref())
            .into_iter()
            .find_map(|w| w.downcast::<gtk4::Spinner>().ok())
            .unwrap();

        // 1. UpToDate path.
        check_row.emit_by_name::<()>("activated", &[]);
        settle(100);
        assert_eq!(
            messages.borrow().last().map(String::as_str),
            Some(format!("当前已是最新版本 v{current}").as_str())
        );
        assert!(!spinner.is_visible());
        assert!(!spinner.is_spinning());

        // 2. Error path.
        check_row.emit_by_name::<()>("activated", &[]);
        settle(100);
        assert_eq!(
            messages.borrow().last().map(String::as_str),
            Some("检查更新超时，请检查网络连接")
        );
        assert!(!spinner.is_visible());
        assert!(!spinner.is_spinning());

        // 3. Available path opens dialog with heading and release notes.
        check_row.emit_by_name::<()>("activated", &[]);
        settle(200);
        assert!(!spinner.is_visible());
        assert!(!spinner.is_spinning());
        let dialog = gtk4::Window::list_toplevels()
            .into_iter()
            .filter_map(|w| w.downcast::<adw::MessageDialog>().ok())
            .next()
            .expect("update dialog presented");
        assert_eq!(dialog.heading().as_deref(), Some("发现新版本 v99.0.0"));
        assert!(
            descendants(dialog.upcast_ref())
                .into_iter()
                .filter_map(|w| w.downcast::<gtk4::Label>().ok())
                .any(|l| l.label().contains("支持手动检查更新"))
        );
        dialog.response("close");
        settle(100);

        // 4. Command copy & 0 idle paints over 500ms (distro-independent AUR guidance).
        let aur_guidance = update_check::build_guidance(
            InstallChannel::Aur,
            &update_check::DistroInfo::default(),
            update_check::ConfiguredRepos::default(),
            "x86_64",
            &release,
        );
        let cmd_dialog = present_update_dialog(
            Some(&window),
            &current,
            &release,
            &aur_guidance,
            Rc::clone(&toast),
        );
        settle(300);
        let copy_cmd = descendants(cmd_dialog.upcast_ref())
            .into_iter()
            .filter_map(|w| w.downcast::<gtk4::Button>().ok())
            .find(|b| b.tooltip_text().as_deref() == Some("复制命令"))
            .expect("copy command button");
        copy_cmd.emit_clicked();
        assert_eq!(
            messages.borrow().last().map(String::as_str),
            Some("已复制更新命令")
        );
        let copied = glib::MainContext::default()
            .block_on(window.clipboard().read_text_future())
            .expect("clipboard")
            .unwrap();
        assert_eq!(copied, "yay -Syu bilinux");

        let paints = Rc::new(Cell::new(0u32));
        if let Some(clock) = cmd_dialog.frame_clock() {
            let paints = Rc::clone(&paints);
            clock.connect_after_paint(move |_| paints.set(paints.get() + 1));
        }
        settle(500);
        assert_eq!(
            paints.get(),
            0,
            "static update dialog must paint 0 idle frames"
        );
        cmd_dialog.response("close");
        settle(50);

        window.destroy();
        assert_eq!(criticals.load(Ordering::Relaxed), 0, "0 Gtk-CRITICAL");
    }
}
