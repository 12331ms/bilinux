//! Dialogs for the favourite-folder pages: the folder list's boxed-list
//! title prompt (create / rename), and the contents page's boxed-list edit
//! dialog, async copy/move target folder picker, and destructive confirms
//! for batch removal / cleaning invalid items.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::{Client, FavFolderInfo};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::feed_model::format_views;
use crate::runtime;
use crate::theme;

const CANCEL: &str = "cancel";
const CONFIRM: &str = "confirm";
/// Width of the boxed-list form inside a dialog (440 px dialog).
const FORM_WIDTH: i32 = 390;
const DIALOG_WIDTH: i32 = 440;
const LIST_MAX_HEIGHT: i32 = 360;

/// Centered title prompt of the folder list page (「新建收藏夹」 /
/// 「重命名」): one boxed-list `adw::EntryRow`, as wide as the edit dialog.
/// A blank title disables the confirm response, Enter confirms, and
/// `on_ok` gets the trimmed title.
pub fn present_folder_title_dialog(
    parent: Option<&gtk4::Window>,
    heading: &str,
    initial: &str,
    ok_label: &str,
    on_ok: impl Fn(String) + 'static,
) -> adw::MessageDialog {
    let title_row = adw::EntryRow::builder()
        .title("标题")
        .text(initial)
        .activates_default(true)
        .build();
    let list = gtk4::ListBox::builder()
        .css_classes(["boxed-list"])
        .selection_mode(gtk4::SelectionMode::None)
        .width_request(FORM_WIDTH)
        .build();
    list.append(&title_row);

    let dialog = adw::MessageDialog::new(parent, Some(heading), None);
    dialog.add_response(CANCEL, "取消");
    dialog.add_response(CONFIRM, ok_label);
    dialog.set_response_appearance(CONFIRM, adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some(CONFIRM));
    dialog.set_close_response(CANCEL);
    dialog.set_extra_child(Some(&list));
    dialog.set_response_enabled(CONFIRM, !title_row.text().trim().is_empty());
    {
        let dialog_weak = dialog.downgrade();
        title_row.connect_changed(move |entry| {
            if let Some(dialog) = dialog_weak.upgrade() {
                dialog.set_response_enabled(CONFIRM, !entry.text().trim().is_empty());
            }
        });
    }
    dialog.connect_response(None, move |_, response| {
        if response != CONFIRM {
            return;
        }
        let title = title_row.text().trim().to_string();
        if title.is_empty() {
            return;
        }
        on_ok(title);
    });
    dialog.present();
    dialog
}

/// 440 px centered boxed-list folder edit dialog.
pub fn present_edit_folder_dialog(
    parent: Option<&gtk4::Window>,
    info: &FavFolderInfo,
    on_save: impl Fn(String, String, i64) + 'static,
    on_delete: impl Fn() + 'static,
) -> adw::MessageDialog {
    theme::install();
    let title_row = adw::EntryRow::builder()
        .title("标题")
        .text(&info.title)
        .build();

    let intro_view = gtk4::TextView::builder()
        .wrap_mode(gtk4::WrapMode::WordChar)
        .accepts_tab(false)
        .left_margin(4)
        .right_margin(4)
        .top_margin(4)
        .bottom_margin(4)
        .hexpand(true)
        .build();
    intro_view.buffer().set_text(&info.intro);
    let intro_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .min_content_height(72)
        .hexpand(true)
        .child(&intro_view)
        .build();
    let intro_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(4)
        .margin_top(8)
        .margin_bottom(8)
        .margin_start(12)
        .margin_end(12)
        .build();
    intro_box.append(
        &gtk4::Label::builder()
            .label("简介")
            .xalign(0.0)
            .css_classes(["caption", "dim-label"])
            .build(),
    );
    intro_box.append(&intro_scroll);
    let intro_row = adw::PreferencesRow::builder()
        .activatable(false)
        .focusable(false)
        .child(&intro_box)
        .build();

    let privacy_row = adw::SwitchRow::builder()
        .title("私密收藏夹")
        .active(!info.is_public())
        .build();

    let list = gtk4::ListBox::builder()
        .css_classes(["boxed-list"])
        .selection_mode(gtk4::SelectionMode::None)
        .build();
    list.append(&title_row);
    list.append(&intro_row);
    list.append(&privacy_row);

    let form = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .width_request(FORM_WIDTH)
        .build();
    form.append(&list);

    let dialog = adw::MessageDialog::new(parent, Some("编辑收藏夹"), None);
    dialog.add_response(CANCEL, "取消");
    dialog.add_response("save", "保存");
    dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("save"));
    dialog.set_close_response(CANCEL);
    dialog.set_extra_child(Some(&form));
    dialog.set_response_enabled("save", !title_row.text().trim().is_empty());

    {
        let dialog_weak = dialog.downgrade();
        title_row.connect_changed(move |entry| {
            if let Some(dialog) = dialog_weak.upgrade() {
                dialog.set_response_enabled("save", !entry.text().trim().is_empty());
            }
        });
    }

    if info.id > 0 && !info.is_default() {
        let delete_btn = gtk4::Button::builder()
            .label("删除收藏夹")
            .css_classes([theme::DESTRUCTIVE_FILL])
            .halign(gtk4::Align::Fill)
            .build();
        form.append(&delete_btn);
        let dialog_weak = dialog.downgrade();
        delete_btn.connect_clicked(move |_| {
            if let Some(dialog) = dialog_weak.upgrade() {
                dialog.close();
            }
            on_delete();
        });
    }

    dialog.connect_response(None, move |_, response| {
        if response != "save" {
            return;
        }
        let title = title_row.text().trim().to_string();
        if title.is_empty() {
            return;
        }
        let buffer = intro_view.buffer();
        let start = buffer.start_iter();
        let end = buffer.end_iter();
        let intro = buffer.text(&start, &end, false).trim().to_string();
        let privacy = i64::from(privacy_row.is_active());
        on_save(title, intro, privacy);
    });
    dialog.present();
    dialog
}

struct TargetPickerRow {
    row: gtk4::ListBoxRow,
    folder_id: i64,
    check: gtk4::Image,
}

struct TargetPickerState {
    client: Client,
    dialog: glib::WeakRef<adw::MessageDialog>,
    stack: gtk4::Stack,
    spinner: gtk4::Spinner,
    status_label: gtk4::Label,
    list: gtk4::ListBox,
    rows: RefCell<Vec<TargetPickerRow>>,
    selected_id: Cell<Option<i64>>,
    src_media_id: i64,
    load_gen: Cell<u32>,
    loading: Cell<bool>,
}

impl TargetPickerState {
    fn set_confirm(&self, enabled: bool) {
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.set_response_enabled(CONFIRM, enabled);
            dialog.set_default_response(Some(if enabled { CONFIRM } else { CANCEL }));
        }
    }

    fn show_loading(&self) {
        self.selected_id.set(None);
        self.set_confirm(false);
        self.spinner.set_spinning(true);
        self.stack.set_visible_child_name("loading");
    }

    fn show_error(&self, text: &str) {
        self.spinner.set_spinning(false);
        self.selected_id.set(None);
        self.set_confirm(false);
        self.status_label.set_label(text);
        self.stack.set_visible_child_name("error");
    }

    fn show_candidates(&self, candidates: Vec<bili_api::FavFolder>) {
        self.spinner.set_spinning(false);
        self.selected_id.set(None);
        self.set_confirm(false);
        self.rows.borrow_mut().clear();
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        if candidates.is_empty() {
            self.list.set_selection_mode(gtk4::SelectionMode::None);
            let empty_label = gtk4::Label::builder()
                .label("没有其他收藏夹")
                .halign(gtk4::Align::Center)
                .valign(gtk4::Align::Center)
                .css_classes(["dim-label"])
                .height_request(50)
                .build();
            let empty_row = gtk4::ListBoxRow::builder()
                .activatable(false)
                .selectable(false)
                .child(&empty_label)
                .build();
            self.list.append(&empty_row);
            self.stack.set_visible_child_name("list");
            return;
        }
        self.list.set_selection_mode(gtk4::SelectionMode::Single);
        let mut rows = Vec::with_capacity(candidates.len());
        for folder in candidates {
            let visibility = if folder.is_public() {
                "公开"
            } else {
                "私密"
            };
            let subtitle = format!(
                "{} 个内容 · {visibility}",
                format_views(folder.media_count.max(0) as u64)
            );
            let check = gtk4::Image::builder()
                .icon_name(crate::icons::CHECK)
                .pixel_size(16)
                .valign(gtk4::Align::Center)
                .css_classes([theme::DIALOG_CHECK])
                .visible(false)
                .build();
            let row = adw::ActionRow::builder()
                .title(glib::markup_escape_text(&folder.title))
                .subtitle(subtitle)
                .activatable(false)
                .selectable(true)
                .build();
            row.add_suffix(&check);
            self.list.append(&row);
            rows.push(TargetPickerRow {
                row: row.upcast(),
                folder_id: folder.id,
                check,
            });
        }
        *self.rows.borrow_mut() = rows;
        self.list.unselect_all();
        self.stack.set_visible_child_name("list");
    }

    fn on_row_selected(&self, selected: Option<&gtk4::ListBoxRow>) {
        let mut picked = None;
        for entry in self.rows.borrow().iter() {
            let is_selected = selected == Some(&entry.row);
            entry.check.set_visible(is_selected);
            if is_selected {
                picked = Some(entry.folder_id);
            }
        }
        self.selected_id.set(picked);
        self.set_confirm(picked.is_some());
    }

    fn load(self: &Rc<Self>) {
        if self.loading.get() {
            return;
        }
        self.loading.set(true);
        let load_gen = self.load_gen.get().wrapping_add(1);
        self.load_gen.set(load_gen);
        self.show_loading();

        let client = self.client.clone();
        let weak_state = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result =
                runtime::spawn(async move { client.fav_created_folders_all().await }).await;
            let Some(state) = weak_state.upgrade() else {
                return;
            };
            if state.load_gen.get() != load_gen {
                return;
            }
            state.loading.set(false);
            match result {
                Ok(Ok(folders)) => {
                    let candidates: Vec<_> = folders
                        .into_iter()
                        .filter(|f| f.id > 0 && f.id != state.src_media_id)
                        .collect();
                    state.show_candidates(candidates);
                }
                Ok(Err(e)) => {
                    state.show_error(&format!("加载失败：{e}"));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "fav target picker join failed");
                    state.show_error("后台任务失败");
                }
            }
        });
    }
}

/// Centered target folder picker for batch copy / move.
pub fn present_target_folder_dialog(
    parent: Option<&gtk4::Window>,
    client: Client,
    src_media_id: i64,
    selected_count: usize,
    is_copy: bool,
    on_confirm: impl Fn(i64) + 'static,
) -> adw::MessageDialog {
    theme::install();
    let heading = if is_copy { "复制到" } else { "移动到" };
    let confirm_label = if is_copy { "复制" } else { "移动" };
    let body = format!("已选择 {selected_count} 个内容");
    let dialog = adw::MessageDialog::new(parent, Some(heading), Some(&body));
    dialog.set_default_size(DIALOG_WIDTH, -1);
    dialog.set_body_use_markup(false);
    dialog.add_response(CANCEL, "取消");
    dialog.add_response(CONFIRM, confirm_label);
    dialog.set_response_appearance(CONFIRM, adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some(CANCEL));
    dialog.set_close_response(CANCEL);
    dialog.set_response_enabled(CONFIRM, false);

    let spinner = gtk4::Spinner::builder()
        .width_request(32)
        .height_request(32)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .build();
    let loading_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .margin_top(24)
        .margin_bottom(24)
        .build();
    loading_box.append(&spinner);

    let status_label = gtk4::Label::builder()
        .wrap(true)
        .halign(gtk4::Align::Center)
        .justify(gtk4::Justification::Center)
        .css_classes(["dim-label"])
        .build();
    let retry = gtk4::Button::builder()
        .label("重试")
        .halign(gtk4::Align::Center)
        .css_classes([theme::NEUTRAL_PILL])
        .build();
    let error_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .margin_top(16)
        .margin_bottom(16)
        .build();
    error_box.append(&status_label);
    error_box.append(&retry);

    let list = gtk4::ListBox::builder()
        .css_classes(["boxed-list", theme::DIALOG_SINGLE_LIST])
        .selection_mode(gtk4::SelectionMode::Single)
        .build();
    let scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vscrollbar_policy(gtk4::PolicyType::Automatic)
        .max_content_height(LIST_MAX_HEIGHT)
        .propagate_natural_height(true)
        .child(&list)
        .build();

    let stack = gtk4::Stack::builder()
        .vhomogeneous(false)
        .hhomogeneous(false)
        .width_request(FORM_WIDTH)
        .build();
    stack.add_named(&loading_box, Some("loading"));
    stack.add_named(&error_box, Some("error"));
    stack.add_named(&scroll, Some("list"));
    stack.set_visible_child_name("loading");
    dialog.set_extra_child(Some(&stack));

    let state = Rc::new(TargetPickerState {
        client,
        dialog: dialog.downgrade(),
        stack,
        spinner: spinner.clone(),
        status_label,
        list: list.clone(),
        rows: RefCell::new(Vec::new()),
        selected_id: Cell::new(None),
        src_media_id,
        load_gen: Cell::new(0),
        loading: Cell::new(false),
    });

    {
        let weak_state = Rc::downgrade(&state);
        retry.connect_clicked(move |_| {
            if let Some(state) = weak_state.upgrade() {
                state.load();
            }
        });
    }
    {
        let weak_state = Rc::downgrade(&state);
        list.connect_row_selected(move |_, row| {
            if let Some(state) = weak_state.upgrade() {
                state.on_row_selected(row);
            }
        });
    }
    {
        let weak_spinner = spinner.downgrade();
        dialog.connect_close_request(move |_| {
            if let Some(spinner) = weak_spinner.upgrade() {
                spinner.set_spinning(false);
            }
            glib::Propagation::Proceed
        });
    }
    {
        let weak_state = Rc::downgrade(&state);
        dialog.connect_response(None, move |_, response| {
            if response != CONFIRM {
                return;
            }
            if let Some(state) = weak_state.upgrade()
                && let Some(tar_id) = state.selected_id.get()
            {
                on_confirm(tar_id);
            }
        });
    }
    // Keep `state` alive until `response` fires (MessageDialog closes first).
    let owner = RefCell::new(Some(Rc::clone(&state)));
    dialog.connect_response(None, move |_, _| {
        owner.borrow_mut().take();
    });

    state.load();
    dialog.present();
    dialog
}

/// Centered destructive confirmation for batch removing selected items.
pub fn present_batch_delete_confirm(
    parent: Option<&gtk4::Window>,
    count: usize,
    on_confirm: impl Fn() + 'static,
) -> adw::MessageDialog {
    crate::confirm_dialog::present_confirm(
        parent,
        crate::confirm_dialog::ConfirmSpec {
            heading: "移除所选收藏",
            body: &format!("确定从当前收藏夹移除所选的 {count} 项？"),
            warning: Some(crate::confirm_dialog::IRREVERSIBLE_NOTE),
            confirm_id: CONFIRM,
            confirm_label: "移除",
            tone: crate::confirm_dialog::ConfirmTone::DestructiveFill,
        },
        on_confirm,
    )
}

/// Centered destructive confirmation for cleaning all expired items.
pub fn present_clean_invalid_confirm(
    parent: Option<&gtk4::Window>,
    on_confirm: impl Fn() + 'static,
) -> adw::MessageDialog {
    crate::confirm_dialog::present_confirm(
        parent,
        crate::confirm_dialog::ConfirmSpec {
            heading: "清除失效内容",
            body: "将清除本收藏夹内所有已失效的内容。",
            warning: Some(crate::confirm_dialog::IRREVERSIBLE_NOTE),
            confirm_id: CONFIRM,
            confirm_label: "清除",
            tone: crate::confirm_dialog::ConfirmTone::DestructiveFill,
        },
        on_confirm,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24' cargo test -p bilinux fav_dialogs::tests::target_folder_dialog_widget_checks -- --ignored --exact --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn target_folder_dialog_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        theme::install();

        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let dialog = adw::MessageDialog::new(
            None::<&gtk4::Window>,
            Some("复制到"),
            Some("已选择 3 个内容"),
        );
        dialog.set_default_size(DIALOG_WIDTH, -1);
        dialog.add_response(CANCEL, "取消");
        dialog.add_response(CONFIRM, "复制");
        dialog.set_default_response(Some(CANCEL));
        dialog.set_response_enabled(CONFIRM, false);

        let spinner = gtk4::Spinner::new();
        let status_label = gtk4::Label::new(None);
        let list = gtk4::ListBox::builder()
            .css_classes(["boxed-list", theme::DIALOG_SINGLE_LIST])
            .selection_mode(gtk4::SelectionMode::Single)
            .build();
        let stack = gtk4::Stack::new();
        stack.add_named(&spinner, Some("loading"));
        stack.add_named(&status_label, Some("error"));
        stack.add_named(&list, Some("list"));

        let state = TargetPickerState {
            client,
            dialog: dialog.downgrade(),
            stack,
            spinner,
            status_label,
            list: list.clone(),
            rows: RefCell::new(Vec::new()),
            selected_id: Cell::new(None),
            src_media_id: 1,
            load_gen: Cell::new(0),
            loading: Cell::new(false),
        };

        let folder = |id: i64, title: &str| bili_api::FavFolder {
            id,
            title: title.into(),
            intro: String::new(),
            cover: String::new(),
            media_count: 10,
            attr: 2,
            mtime: 0,
        };

        state.show_loading();
        assert!(state.spinner.is_spinning());
        assert_eq!(dialog.default_response().as_deref(), Some(CANCEL));

        state.show_candidates(vec![folder(2, "夹 A"), folder(3, "夹 B")]);
        assert!(!state.spinner.is_spinning());
        assert_eq!(list.selection_mode(), gtk4::SelectionMode::Single);
        assert_eq!(state.rows.borrow().len(), 2);
        assert!(!dialog.is_response_enabled(CONFIRM));
        assert!(state.rows.borrow().iter().all(|r| !r.check.get_visible()));

        let second_row = state.rows.borrow()[1].row.clone();
        state.on_row_selected(Some(&second_row));
        assert_eq!(state.selected_id.get(), Some(3));
        assert!(!state.rows.borrow()[0].check.get_visible());
        assert!(state.rows.borrow()[1].check.get_visible());
        assert!(dialog.is_response_enabled(CONFIRM));
        assert_eq!(dialog.default_response().as_deref(), Some(CONFIRM));

        state.show_candidates(Vec::new());
        assert_eq!(list.selection_mode(), gtk4::SelectionMode::None);
        assert!(!dialog.is_response_enabled(CONFIRM));
        assert_eq!(dialog.default_response().as_deref(), Some(CANCEL));

        state.show_error("网络错误");
        assert!(!state.spinner.is_spinning());
        assert_eq!(state.stack.visible_child_name().as_deref(), Some("error"));
        assert_eq!(dialog.default_response().as_deref(), Some(CANCEL));
        dialog.close();
    }
}
