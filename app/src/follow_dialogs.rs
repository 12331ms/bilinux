//! Followings-page dialogs: 管理分组 (list groups, create / rename /
//! delete), the group-name prompt, the delete confirm, and 设置分组 for one
//! followed user (special follow is the `-10` entry in the same set).
//!
//! All are `adw::MessageDialog`. State follows the interact-dialog rules:
//! the state `Rc` is owned only by the **last** connected `response`
//! handler (the dialog closes before it emits `response`), submit handlers
//! are connected before `present`, and every other callback holds weak
//! references. Async answers are dropped once the host page is gone or the
//! dialog closed. Logs carry ids and counts only, never group or user
//! names.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use bili_api::{
    Client, FOLLOW_TAG_DEFAULT, FOLLOW_TAG_NAME_MAX, FOLLOW_TAG_SPECIAL, FollowTag,
    is_custom_follow_tag,
};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::runtime;
use crate::theme;

const CANCEL: &str = "cancel";
const CONFIRM: &str = "confirm";

/// Receives every fresh group list while 管理分组 is open.
pub type TagsListener = Box<dyn Fn(&[FollowTag])>;

/// What the dialogs need from the followings page.
pub trait FollowDialogHost: 'static {
    fn client(&self) -> &Client;
    fn parent_window(&self) -> Option<gtk4::Window>;
    /// The page's current group list (`/x/relation/tags` order).
    fn tags(&self) -> Vec<FollowTag>;
    fn toast(&self, message: &str);
    /// A group write succeeded (or a create hit 22106): re-fetch the list.
    fn tags_changed(self: &Rc<Self>);
    /// Called with every fresh group list while the manage dialog is open.
    fn set_tags_listener(&self, listener: Option<TagsListener>);
    /// Write the complete group set of `mid` (设置分组 confirmed with a change).
    fn submit_groups(self: &Rc<Self>, mid: i64, tags: Vec<i64>);
    /// Register "close the open dialog"; `None` when it closed.
    fn set_dialog_closer(&self, closer: Option<Box<dyn Fn()>>);
    fn close_dialog(&self);
}

/// Trimmed name, or the reason it cannot be submitted (shown under the
/// entry). The limit counts characters, not bytes.
pub fn validate_tag_name(raw: &str) -> Result<String, &'static str> {
    let name = raw.trim();
    if name.is_empty() {
        return Err("请输入分组名称");
    }
    if name.chars().count() > FOLLOW_TAG_NAME_MAX {
        return Err("分组名称最多 16 个字符");
    }
    Ok(name.to_owned())
}

/// Readable text for a failed follow-group write or 设置分组.
pub fn follow_write_error_text(e: &bili_api::Error) -> String {
    match e {
        bili_api::Error::Api { code, message, .. } => match code {
            22101 => "分组名称含有不允许的字符".to_owned(),
            22102 => "分组数量已达上限".to_owned(),
            22103 => "分组名称过长".to_owned(),
            22104 => "分组不存在".to_owned(),
            22105 => "未关注该用户".to_owned(),
            22106 => "分组已存在".to_owned(),
            _ if !message.is_empty() => message.clone(),
            _ => e.to_string(),
        },
        bili_api::Error::CsrfInvalid { .. } => "登录已过期，请重新登录".to_owned(),
        bili_api::Error::NotLoggedIn => "请先登录".to_owned(),
        bili_api::Error::RateLimited { .. } => "请求过于频繁，请稍后再试".to_owned(),
        bili_api::Error::RiskVerification { .. } => "触发 B 站风控，请稍后再试".to_owned(),
        e => e.to_string(),
    }
}

/// 设置分组 candidates: every group but the default one, special first,
/// otherwise in server order.
pub fn group_candidates(tags: &[FollowTag]) -> Vec<FollowTag> {
    let mut out: Vec<FollowTag> = tags
        .iter()
        .filter(|t| t.id != FOLLOW_TAG_DEFAULT)
        .cloned()
        .collect();
    out.sort_by_key(|t| t.id != FOLLOW_TAG_SPECIAL);
    out
}

/// The set to submit: checked candidates plus initial ids the dialog did
/// not list (a group missing from a stale list must not be dropped).
pub fn chosen_set(initial: &[i64], rows: &[(i64, bool)]) -> Vec<i64> {
    let mut out: Vec<i64> = rows
        .iter()
        .filter(|(_, on)| *on)
        .map(|(id, _)| *id)
        .collect();
    for id in initial {
        if !rows.iter().any(|(rid, _)| rid == id) && !out.contains(id) {
            out.push(*id);
        }
    }
    out
}

/// Order-insensitive set comparison.
pub fn groups_changed(initial: &[i64], chosen: &[i64]) -> bool {
    let mut a = initial.to_vec();
    let mut b = chosen.to_vec();
    a.sort_unstable();
    a.dedup();
    b.sort_unstable();
    b.dedup();
    a != b
}

fn tag_label(tag: &FollowTag) -> &str {
    if tag.name.is_empty() {
        "未命名"
    } else {
        tag.name.as_str()
    }
}

/// Hand `state` to the last `response` handler, track close, register the
/// closer and present. Any dialog already open is closed first.
fn present_owned<H: FollowDialogHost, T: 'static>(
    host: &Rc<H>,
    dialog: &adw::MessageDialog,
    state: Rc<T>,
    on_close: impl Fn() + 'static,
) {
    host.close_dialog();
    let owner = RefCell::new(Some(state));
    dialog.connect_response(None, move |_, _| {
        owner.borrow_mut().take();
    });
    let weak_host = Rc::downgrade(host);
    dialog.connect_close_request(move |_| {
        if let Some(host) = weak_host.upgrade() {
            host.set_dialog_closer(None);
        }
        on_close();
        glib::Propagation::Proceed
    });
    let weak_dialog = dialog.downgrade();
    host.set_dialog_closer(Some(Box::new(move || {
        if let Some(dialog) = weak_dialog.upgrade() {
            dialog.close();
        }
    })));
    dialog.present();
}

// ------------------------------------------------------------ name prompt

/// Group-name prompt over `parent`. 确认 is disabled for empty or
/// over-long names; `on_ok` gets the trimmed name.
fn error_line() -> (gtk4::Box, gtk4::Label) {
    let icon = gtk4::Image::builder()
        .icon_name(crate::icons::WARNING)
        .pixel_size(12)
        .css_classes([theme::FOLLOW_DIALOG_ERROR])
        .valign(gtk4::Align::Center)
        .build();
    let label = gtk4::Label::builder()
        .wrap(true)
        .xalign(0.0)
        .css_classes([theme::FOLLOW_DIALOG_ERROR])
        .build();
    let row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .visible(false)
        .build();
    row.append(&icon);
    row.append(&label);
    (row, label)
}

fn prompt_name(
    parent: Option<&gtk4::Window>,
    heading: &str,
    initial: &str,
    ok_label: &str,
    on_ok: impl Fn(String) + 'static,
) {
    theme::install();
    let entry = adw::EntryRow::builder()
        .title("分组名称")
        .text(initial)
        .activates_default(true)
        .build();
    let list = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    list.append(&entry);
    let (hint_row, hint_label) = error_line();
    let form = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(8)
        .width_request(324)
        .build();
    form.append(&list);
    form.append(&hint_row);

    let dialog = adw::MessageDialog::new(parent, Some(heading), None);
    dialog.set_default_size(372, -1);
    dialog.set_modal(true);
    // Goes away with the 管理分组 dialog it was opened from.
    dialog.set_destroy_with_parent(true);
    dialog.add_response(CANCEL, "取消");
    dialog.add_response(CONFIRM, ok_label);
    dialog.set_response_appearance(CONFIRM, adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some(CONFIRM));
    dialog.set_close_response(CANCEL);
    dialog.set_extra_child(Some(&form));
    let check = {
        let dialog = dialog.downgrade();
        let hint_row = hint_row.downgrade();
        let hint_label = hint_label.downgrade();
        move |text: &str| {
            let result = validate_tag_name(text);
            if let Some(dialog) = dialog.upgrade() {
                dialog.set_response_enabled(CONFIRM, result.is_ok());
            }
            if let (Some(hint_row), Some(hint_label)) = (hint_row.upgrade(), hint_label.upgrade()) {
                // Empty is obvious from the disabled button; only explain
                // the length limit.
                let msg = match result {
                    Err(reason) if !text.trim().is_empty() => reason,
                    _ => "",
                };
                hint_label.set_label(msg);
                hint_row.set_visible(!msg.is_empty());
            }
        }
    };
    check(initial);
    entry.connect_changed(move |entry| check(&entry.text()));
    dialog.connect_response(None, move |_, response| {
        if response != CONFIRM {
            return;
        }
        if let Ok(name) = validate_tag_name(&entry.text()) {
            on_ok(name);
        }
    });
    dialog.present();
}

/// Delete confirm over `parent`: members stay followed.
fn confirm_delete(parent: Option<&gtk4::Window>, name: &str, on_delete: impl Fn() + 'static) {
    crate::confirm_dialog::present_confirm(
        parent,
        crate::confirm_dialog::ConfirmSpec {
            heading: "删除分组",
            body: &format!("确定删除「{name}」？分组里的用户仍保持关注，只是不再属于这个分组。"),
            warning: None,
            confirm_id: "delete",
            confirm_label: "删除",
            tone: crate::confirm_dialog::ConfirmTone::DestructiveText,
        },
        on_delete,
    );
}

// ---------------------------------------------------------------- manage

struct ManageDialog<H: FollowDialogHost> {
    host: Weak<H>,
    dialog: glib::WeakRef<adw::MessageDialog>,
    list: gtk4::ListBox,
    add_row: RefCell<Option<gtk4::ListBoxRow>>,
    /// Last write failure, shown inside the dialog: a toast would land on
    /// the page behind this modal window.
    error_row: gtk4::Box,
    error_label: gtk4::Label,
    busy: Cell<bool>,
}

impl<H: FollowDialogHost> ManageDialog<H> {
    fn window(&self) -> Option<gtk4::Window> {
        self.dialog.upgrade().map(|d| d.upcast())
    }

    fn show_error(&self, text: &str) {
        self.error_label.set_label(text);
        self.error_row.set_visible(!text.is_empty());
    }

    fn set_busy(&self, busy: bool) {
        self.busy.set(busy);
        self.list.set_sensitive(!busy);
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.set_response_enabled(CANCEL, !busy);
        }
    }

    fn fill(self: &Rc<Self>, tags: &[FollowTag]) {
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        for tag in tags {
            self.list.append(&self.row(tag));
        }
        let add_content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .halign(gtk4::Align::Center)
            .valign(gtk4::Align::Center)
            .build();
        add_content.append(&gtk4::Image::from_icon_name(crate::icons::ADD));
        add_content.append(&gtk4::Label::new(Some("新建分组")));
        let add_row = gtk4::ListBoxRow::builder()
            .activatable(true)
            .css_classes([theme::FOLLOW_DIALOG_ADD_ROW])
            .child(&add_content)
            .build();
        self.list.append(&add_row);
        *self.add_row.borrow_mut() = Some(add_row);
    }

    fn row(self: &Rc<Self>, tag: &FollowTag) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(tag_label(tag))
            .subtitle(format!("{} 人", tag.count.max(0)))
            .activatable(false)
            .build();
        if is_custom_follow_tag(tag.id) {
            let rename = gtk4::Button::builder()
                .icon_name(crate::icons::EDIT)
                .tooltip_text("重命名分组")
                .css_classes(["flat", theme::ICON_BTN])
                .valign(gtk4::Align::Center)
                .build();
            let id = tag.id;
            let current = tag.name.clone();
            {
                let this = Rc::downgrade(self);
                rename.connect_clicked(move |_| {
                    if let Some(this) = this.upgrade() {
                        this.prompt_rename(id, &current);
                    }
                });
            }
            let delete = gtk4::Button::builder()
                .icon_name(crate::icons::DELETE)
                .tooltip_text("删除分组")
                .css_classes(["flat", theme::ICON_BTN, theme::FOLLOW_DIALOG_TRASH])
                .valign(gtk4::Align::Center)
                .build();
            let current = tag.name.clone();
            {
                let this = Rc::downgrade(self);
                delete.connect_clicked(move |_| {
                    if let Some(this) = this.upgrade() {
                        this.prompt_delete(id, &current);
                    }
                });
            }
            let suffix = gtk4::Box::builder()
                .orientation(gtk4::Orientation::Horizontal)
                .spacing(4)
                .valign(gtk4::Align::Center)
                .build();
            suffix.append(&rename);
            suffix.append(&delete);
            row.add_suffix(&suffix);
        }
        row
    }

    fn prompt_create(self: &Rc<Self>) {
        if self.busy.get() {
            return;
        }
        let this = Rc::downgrade(self);
        prompt_name(
            self.window().as_ref(),
            "新建分组",
            "",
            "创建",
            move |name| {
                if let Some(this) = this.upgrade() {
                    this.write(Write::Create(name));
                }
            },
        );
    }

    fn prompt_rename(self: &Rc<Self>, id: i64, current: &str) {
        if self.busy.get() {
            return;
        }
        let this = Rc::downgrade(self);
        prompt_name(
            self.window().as_ref(),
            "重命名分组",
            current,
            "保存",
            move |name| {
                if let Some(this) = this.upgrade() {
                    this.write(Write::Rename(id, name));
                }
            },
        );
    }

    fn prompt_delete(self: &Rc<Self>, id: i64, name: &str) {
        if self.busy.get() {
            return;
        }
        let this = Rc::downgrade(self);
        confirm_delete(self.window().as_ref(), name, move || {
            if let Some(this) = this.upgrade() {
                this.write(Write::Delete(id));
            }
        });
    }

    fn write(self: &Rc<Self>, write: Write) {
        if self.busy.get() {
            return;
        }
        let Some(host) = self.host.upgrade() else {
            return;
        };
        self.set_busy(true);
        self.show_error("");
        let client = host.client().clone();
        let op = write.op();
        let this = Rc::downgrade(self);
        let weak_host = self.host.clone();
        crate::runtime::spawn_for_identity(async move {
            let joined = runtime::spawn(async move {
                match write {
                    Write::Create(name) => client.follow_tag_create(&name).await.map(|_| ()),
                    Write::Rename(id, name) => client.follow_tag_rename(id, &name).await,
                    Write::Delete(id) => client.follow_tag_delete(id).await,
                }
            })
            .await;
            // Still open: errors go inside the dialog; closed meanwhile
            // (its state is gone): toast on the page.
            let open = this.upgrade();
            if let Some(this) = &open {
                this.set_busy(false);
            }
            let report = |host: &H, text: &str| match &open {
                Some(this) => this.show_error(text),
                None => host.toast(text),
            };
            let Some(host) = weak_host.upgrade() else {
                tracing::debug!(op, "follow group write: page gone, result dropped");
                return;
            };
            match joined {
                Ok(Ok(())) => {
                    tracing::debug!(op, "follow group write ok");
                    host.tags_changed();
                }
                Ok(Err(e)) => {
                    tracing::debug!(op, error = %e, "follow group write failed");
                    report(&host, &follow_write_error_text(&e));
                    if matches!(e, bili_api::Error::Api { code: 22106, .. }) {
                        host.tags_changed();
                    }
                }
                Err(e) => {
                    tracing::warn!(op, error = %e, "follow group write join failed");
                    report(&host, "后台任务失败");
                }
            }
        });
    }
}

enum Write {
    Create(String),
    Rename(i64, String),
    Delete(i64),
}

impl Write {
    fn op(&self) -> &'static str {
        match self {
            Write::Create(_) => "create",
            Write::Rename(..) => "rename",
            Write::Delete(_) => "delete",
        }
    }
}

/// 管理分组: every group with its member count; custom groups get 重命名 /
/// 删除 icon buttons; 新建分组 is the centered last row. The list refreshes
/// from the host's tag reloads while the dialog is open.
pub fn present_manage<H: FollowDialogHost>(host: &Rc<H>) {
    theme::install();
    // Close any open dialog before registering the tags listener: closing
    // an older 管理分组 would clear it.
    host.close_dialog();
    let list = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(360)
        .child(&list)
        .build();
    let (error_row, error_label) = error_line();
    let form = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(8)
        .width_request(392)
        .build();
    form.append(&scroll);
    form.append(&error_row);

    let dialog = adw::MessageDialog::new(host.parent_window().as_ref(), Some("管理分组"), None);
    dialog.set_default_size(440, -1);
    dialog.add_response(CANCEL, "完成");
    dialog.set_default_response(Some(CANCEL));
    dialog.set_close_response(CANCEL);
    dialog.set_extra_child(Some(&form));

    let state = Rc::new(ManageDialog {
        host: Rc::downgrade(host),
        dialog: dialog.downgrade(),
        list: list.clone(),
        add_row: RefCell::new(None),
        error_row,
        error_label,
        busy: Cell::new(false),
    });
    state.fill(&host.tags());
    {
        let this = Rc::downgrade(&state);
        list.connect_row_activated(move |_, row| {
            let Some(this) = this.upgrade() else {
                return;
            };
            if this.add_row.borrow().as_ref() == Some(row) {
                this.prompt_create();
            }
        });
    }
    {
        let this = Rc::downgrade(&state);
        host.set_tags_listener(Some(Box::new(move |tags| {
            if let Some(this) = this.upgrade() {
                this.fill(tags);
            }
        })));
    }
    let weak_host = Rc::downgrade(host);
    present_owned(host, &dialog, state, move || {
        if let Some(host) = weak_host.upgrade() {
            host.set_tags_listener(None);
        }
    });
}

// ------------------------------------------------------------- set groups

struct GroupRow {
    id: i64,
    check: gtk4::CheckButton,
}

struct GroupsDialog<H: FollowDialogHost> {
    host: Weak<H>,
    mid: i64,
    dialog: glib::WeakRef<adw::MessageDialog>,
    stack: gtk4::Stack,
    spinner: gtk4::Spinner,
    error: gtk4::Label,
    list: gtk4::ListBox,
    rows: RefCell<Vec<GroupRow>>,
    /// Group set from `/x/relation` (`None` until loaded).
    initial: RefCell<Option<Vec<i64>>>,
}

impl<H: FollowDialogHost> GroupsDialog<H> {
    fn set_confirm(&self, enabled: bool) {
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.set_response_enabled(CONFIRM, enabled);
        }
    }

    fn show_loading(&self) {
        self.spinner.set_spinning(true);
        self.stack.set_visible_child_name("loading");
        self.set_confirm(false);
    }

    fn show_error(&self, text: &str) {
        self.spinner.set_spinning(false);
        self.error.set_label(text);
        self.stack.set_visible_child_name("error");
        self.set_confirm(false);
    }

    fn show_list(&self, initial: Vec<i64>, candidates: &[FollowTag]) {
        self.spinner.set_spinning(false);
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let mut rows = Vec::with_capacity(candidates.len());
        for tag in candidates {
            let check = gtk4::CheckButton::builder()
                .active(initial.contains(&tag.id))
                .valign(gtk4::Align::Center)
                .build();
            let row = adw::ActionRow::builder()
                .title(tag_label(tag))
                .subtitle(format!("{} 人", tag.count.max(0)))
                .activatable_widget(&check)
                .build();
            row.add_prefix(&check);
            self.list.append(&row);
            rows.push(GroupRow { id: tag.id, check });
        }
        if candidates.is_empty() {
            let empty_row = adw::ActionRow::builder()
                .title("还没有分组，可在「管理分组」里新建")
                .activatable(false)
                .build();
            self.list.append(&empty_row);
        }
        *self.rows.borrow_mut() = rows;
        *self.initial.borrow_mut() = Some(initial);
        self.stack.set_visible_child_name("list");
        self.set_confirm(true);
    }

    fn load(self: &Rc<Self>) {
        let Some(host) = self.host.upgrade() else {
            return;
        };
        self.show_loading();
        let client = host.client().clone();
        let mid = self.mid;
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let joined = runtime::spawn(async move { client.relation(mid).await }).await;
            let Some(this) = weak.upgrade() else {
                tracing::debug!("groups dialog: closed, relation dropped");
                return;
            };
            let Some(host) = this.host.upgrade() else {
                return;
            };
            match joined {
                Ok(Ok(state)) => {
                    tracing::debug!(n = state.tags.len(), "groups dialog: relation loaded");
                    this.show_list(state.tags, &group_candidates(&host.tags()));
                }
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "groups dialog: relation failed");
                    this.show_error(&format!("读取分组失败：{}", follow_write_error_text(&e)));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "groups dialog: relation join failed");
                    this.show_error("读取分组失败");
                }
            }
        });
    }

    /// `(initial, chosen)` once loaded.
    fn result(&self) -> Option<(Vec<i64>, Vec<i64>)> {
        let initial = self.initial.borrow().clone()?;
        let rows: Vec<(i64, bool)> = self
            .rows
            .borrow()
            .iter()
            .map(|r| (r.id, r.check.is_active()))
            .collect();
        let chosen = chosen_set(&initial, &rows);
        Some((initial, chosen))
    }
}

/// 设置分组 for followed user `mid`: initial ticks come from
/// `/x/relation` (not the row cache); 确认 stays disabled until loaded and
/// sends nothing when the set is unchanged.
pub fn present_set_groups<H: FollowDialogHost>(host: &Rc<H>, mid: i64, uname: &str) {
    theme::install();
    host.close_dialog();
    let spinner = gtk4::Spinner::builder()
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .width_request(32)
        .height_request(32)
        .build();
    let error = gtk4::Label::builder()
        .wrap(true)
        .css_classes([theme::FOLLOW_DIALOG_ERROR])
        .build();
    let retry = gtk4::Button::builder()
        .label("重试")
        .css_classes([theme::STATUS_PILL])
        .halign(gtk4::Align::Center)
        .build();
    let error_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(8)
        .valign(gtk4::Align::Center)
        .build();
    error_box.append(&error);
    error_box.append(&retry);
    let list = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(320)
        .child(&list)
        .build();
    let stack = gtk4::Stack::builder()
        .vhomogeneous(false)
        .hhomogeneous(false)
        .width_request(392)
        .build();
    stack.add_named(&spinner, Some("loading"));
    stack.add_named(&error_box, Some("error"));
    stack.add_named(&scroll, Some("list"));

    let body = if uname.is_empty() {
        "请为该用户设置分组".to_owned()
    } else {
        format!("请为 {uname} 设置分组")
    };
    let dialog =
        adw::MessageDialog::new(host.parent_window().as_ref(), Some("设置分组"), Some(&body));
    dialog.set_default_size(440, -1);
    dialog.add_response(CANCEL, "取消");
    dialog.add_response(CONFIRM, "确定");
    dialog.set_response_appearance(CONFIRM, adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some(CONFIRM));
    dialog.set_close_response(CANCEL);
    dialog.set_response_enabled(CONFIRM, false);
    dialog.set_extra_child(Some(&stack));

    let state = Rc::new(GroupsDialog {
        host: Rc::downgrade(host),
        mid,
        dialog: dialog.downgrade(),
        stack,
        spinner,
        error,
        list,
        rows: RefCell::new(Vec::new()),
        initial: RefCell::new(None),
    });
    {
        let this = Rc::downgrade(&state);
        retry.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.load();
            }
        });
    }
    {
        let this = Rc::downgrade(&state);
        let weak_host = Rc::downgrade(host);
        dialog.connect_response(None, move |_, response| {
            if response != CONFIRM {
                return;
            }
            let (Some(this), Some(host)) = (this.upgrade(), weak_host.upgrade()) else {
                return;
            };
            let Some((initial, chosen)) = this.result() else {
                return;
            };
            if !groups_changed(&initial, &chosen) {
                tracing::debug!("follow groups unchanged, no request");
                return;
            }
            host.submit_groups(this.mid, chosen);
        });
    }
    state.load();
    present_owned(host, &dialog, state, || {});
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tag(id: i64) -> FollowTag {
        FollowTag {
            id,
            name: format!("t{id}"),
            count: 0,
        }
    }

    #[test]
    fn name_validation_trims_and_counts_chars() {
        assert_eq!(validate_tag_name("  测试A "), Ok("测试A".to_owned()));
        assert!(validate_tag_name("   ").is_err());
        let sixteen = "一".repeat(16);
        assert_eq!(validate_tag_name(&sixteen), Ok(sixteen.clone()));
        assert!(validate_tag_name(&"一".repeat(17)).is_err());
        assert!(
            validate_tag_name(&format!(" {sixteen} ")).is_ok(),
            "trim first"
        );
    }

    #[test]
    fn candidates_drop_default_and_put_special_first() {
        let tags = [tag(7), tag(0), tag(-10), tag(8)];
        let ids: Vec<i64> = group_candidates(&tags).iter().map(|t| t.id).collect();
        assert_eq!(ids, [-10, 7, 8]);
    }

    #[test]
    fn chosen_set_keeps_unlisted_initial_ids() {
        let rows = [(-10, false), (7, true), (8, true)];
        assert_eq!(chosen_set(&[-10, 7, 99], &rows), [7, 8, 99]);
        assert!(chosen_set(&[], &[(7, false)]).is_empty());
    }

    #[test]
    fn groups_changed_ignores_order() {
        assert!(!groups_changed(&[7, -10], &[-10, 7]));
        assert!(!groups_changed(&[], &[]));
        assert!(groups_changed(&[-10, 7], &[7]));
        assert!(groups_changed(&[], &[7]));
    }

    #[test]
    fn write_errors_map_to_readable_text() {
        let api = |code| bili_api::Error::Api {
            op: "t",
            code,
            message: "服务端".to_owned(),
        };
        assert_eq!(follow_write_error_text(&api(22106)), "分组已存在");
        assert_eq!(follow_write_error_text(&api(22103)), "分组名称过长");
        assert_eq!(follow_write_error_text(&api(22105)), "未关注该用户");
        assert_eq!(follow_write_error_text(&api(12345)), "服务端");
        assert_eq!(
            follow_write_error_text(&bili_api::Error::NotLoggedIn),
            "请先登录"
        );
    }

    struct DummyHost {
        client: Client,
        tags: Vec<FollowTag>,
        closer: RefCell<Option<Box<dyn Fn()>>>,
        listener: RefCell<Option<TagsListener>>,
    }

    impl FollowDialogHost for DummyHost {
        fn client(&self) -> &Client {
            &self.client
        }

        fn parent_window(&self) -> Option<gtk4::Window> {
            None
        }

        fn tags(&self) -> Vec<FollowTag> {
            self.tags.clone()
        }

        fn toast(&self, _message: &str) {}

        fn tags_changed(self: &Rc<Self>) {}

        fn set_tags_listener(&self, listener: Option<TagsListener>) {
            *self.listener.borrow_mut() = listener;
        }

        fn submit_groups(self: &Rc<Self>, _mid: i64, _tags: Vec<i64>) {}

        fn set_dialog_closer(&self, closer: Option<Box<dyn Fn()>>) {
            *self.closer.borrow_mut() = closer;
        }

        fn close_dialog(&self) {
            let closer = self.closer.borrow_mut().take();
            if let Some(closer) = closer {
                closer();
            }
        }
    }

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24' cargo test -p bilinux follow_dialogs_widget_checks -- --ignored --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn follow_dialogs_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        theme::install();

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let host = Rc::new(DummyHost {
            client,
            tags: vec![
                FollowTag {
                    id: -10,
                    name: "特别关注".into(),
                    count: 2,
                },
                FollowTag {
                    id: 7,
                    name: "游戏区".into(),
                    count: 5,
                },
            ],
            closer: RefCell::new(None),
            listener: RefCell::new(None),
        });

        present_manage(&host);
        assert!(host.closer.borrow().is_some());
        host.close_dialog();

        present_set_groups(&host, 1001, "测试UP");
        assert!(host.closer.borrow().is_some());
        host.close_dialog();

        prompt_name(None, "新建分组", "", "创建", |_| {});
        confirm_delete(None, "游戏区", || {});
    }
}
