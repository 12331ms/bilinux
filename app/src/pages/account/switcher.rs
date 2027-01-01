//! Account picker shared by the profile card and the signed-out QR page.

use super::*;
use bili_api::StoredAccount;

#[derive(Clone)]
pub(super) struct Switcher {
    pub(super) button: gtk4::MenuButton,
    pub(super) rows: gtk4::Box,
    pub(super) actions: gtk4::Box,
}

impl Switcher {
    pub(super) fn new(actions: gtk4::Box) -> Self {
        let rows = crate::widgets::popup_menu::section();
        let list = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .propagate_natural_height(true)
            .vexpand(false)
            .valign(gtk4::Align::Start)
            .max_content_height(256)
            .child(&rows)
            .build();
        crate::widgets::smooth_scroll::install(&list);
        let content = crate::widgets::popup_menu::body();
        content.set_width_request(240);
        content.append(&list);
        content.append(&actions);
        let popover = crate::widgets::popup_menu::popover(&content);
        let button = gtk4::MenuButton::builder()
            .label("切换账号")
            .has_frame(false)
            .always_show_arrow(true)
            .valign(gtk4::Align::Center)
            .visible(false)
            .popover(&popover)
            .build();
        Self {
            button,
            rows,
            actions,
        }
    }
}

impl AccountInner {
    pub(super) fn sync_picker(&self) {
        let child = self.widgets.stack.visible_child_name();
        let child = child.as_deref();
        let mid = self.mid.get();
        let show_profile = child == Some("profile") && mid > 0;
        let show_qr = child == Some("qr") && mid == 0 && self.has_saved_accounts.get();
        let visible = show_profile || show_qr;
        self.widgets.picker.actions.set_visible(show_profile);
        if !visible {
            self.widgets.picker.button.popdown();
        }
        self.widgets.picker.button.set_visible(visible);
    }

    pub(super) fn update_switchers(self: &Rc<Self>) {
        let ticket = self.generation.get();
        let switches = guest_mode::switches();
        let this = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let _guard = login::LOGIN_LOCK.lock().await;
            if this.strong_count() == 0
                || switches != guest_mode::switches()
                || guest_mode::current().enabled
            {
                return;
            }
            let result = runtime::spawn(SessionStore::accounts()).await;
            let Some(this) = this.upgrade() else { return };
            if this.generation.get() != ticket {
                return;
            }
            match result {
                Ok(Ok(accounts)) => this.apply_accounts(&accounts),
                _ => {
                    this.has_saved_accounts.set(false);
                    clear_children(&this.widgets.picker.rows);
                    if this.mid.get() > 0 {
                        this.widgets
                            .picker
                            .rows
                            .append(&gtk4::Label::new(Some("无法读取已保存的账号")));
                    }
                    this.sync_picker();
                }
            }
        });
    }

    pub(super) fn apply_accounts(self: &Rc<Self>, accounts: &[StoredAccount]) {
        self.has_saved_accounts.set(!accounts.is_empty());
        clear_children(&self.widgets.picker.rows);
        for account in accounts {
            let mid = account.mid;
            let active = mid == self.mid.get();
            let row = self.account_row(account, active);
            let this = Rc::downgrade(self);
            row.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.widgets.picker.button.popdown();
                    if mid != this.mid.get() {
                        this.begin_login(LoginAttempt::Saved(mid));
                    }
                }
            });
            self.widgets.picker.rows.append(&row);
        }
        self.sync_picker();
    }

    fn account_row(&self, account: &StoredAccount, active: bool) -> gtk4::Button {
        let name = if account.uname.is_empty() {
            "已保存账号"
        } else {
            &account.uname
        };
        let avatar = adw::Avatar::builder()
            .size(32)
            .show_initials(true)
            .text(name)
            .build();
        if !account.face.is_empty() {
            let url = crate::cover_cache::avatar_url(&account.face);
            let target = avatar.downgrade();
            self.hooks.cache.request_once(&url, move |texture| {
                if let (Some(avatar), Some(texture)) = (target.upgrade(), texture) {
                    crate::cover_cache::set_avatar_image(&avatar, texture);
                }
            });
        }
        let label = gtk4::Label::builder()
            .label(name)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .max_width_chars(16)
            .xalign(0.0)
            .hexpand(true)
            .build();
        let check = gtk4::Image::builder()
            .pixel_size(16)
            .width_request(16)
            .build();
        if active {
            check.set_icon_name(Some(crate::icons::CHECK));
            check.add_css_class("accent");
        }
        let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
        content.append(&avatar);
        content.append(&label);
        content.append(&check);
        let row = crate::widgets::popup_menu::avatar_button(&content);
        let text = if active {
            format!("{name}，当前账号")
        } else {
            format!("切换到 {name}")
        };
        row.update_property(&[gtk4::accessible::Property::Label(&text)]);
        row.set_tooltip_text(Some(&text));
        row
    }
}
