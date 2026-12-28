//! Coin and favourite dialogs for the detail page (PRD R3 / R4). Same
//! centred small `adw::MessageDialog` as the favourite folder edit dialog,
//! transient for the window the toast overlay lives in.
//!
//! Lifetime: the dialog state (`Rc<…>`) is owned by the last `response`
//! handler and dropped there (`MessageDialog` closes before it responds);
//! every other callback holds weak references. While shown, the dialog
//! registers a closer with [`CoinHost::set_dialog_closer`] so a new archive
//! (or teardown) closes it. Async answers are dropped when the host's
//! generation changed since the dialog opened (R8) or the dialog is gone.
//!
//! The coin dialog only needs a [`CoinHost`]: the video page's
//! [`Interactions`] and the article reader's controller both implement it.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use bili_api::{Client, FavFolderState};
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::interact::{Interactions, error_text};
use crate::runtime;
use crate::theme;
use crate::widgets::stat_icon::{StatGlyph, StatIcon};

const CONFIRM: &str = "confirm";
const CANCEL: &str = "cancel";
const COIN_DIALOG_WIDTH: i32 = 372;
const COIN_FORM_WIDTH: i32 = 324;
const FAV_DIALOG_WIDTH: i32 = 440;
const FAV_FORM_WIDTH: i32 = 390;
const FAV_LIST_MAX_HEIGHT: i32 = 360;

/// What the coin dialog needs from its owner. Values are read once, when
/// the dialog opens.
pub trait CoinHost: 'static {
    /// For the balance read (`nav`).
    fn client(&self) -> &Client;
    /// Recorded on open; a different value later drops async answers and
    /// the confirm.
    fn generation(&self) -> u32;
    /// Window the dialog is transient for.
    fn parent_window(&self) -> Option<gtk4::Window>;
    /// Coins that may still be given (1 or 2 enables options).
    fn coins_left(&self) -> u32;
    /// Show 「同时点赞」 (ticked by default).
    fn offer_like(&self) -> bool;
    /// The user confirmed `n` coins; `select_like` only when offered and
    /// ticked.
    fn submit_coin(self: &Rc<Self>, n: u32, select_like: bool);
    /// Install (or clear) the hook that closes the open dialog.
    fn set_dialog_closer(&self, closer: Option<Box<dyn Fn()>>);
    /// Close the open dialog, if any.
    fn close_dialog(&self);
}

impl CoinHost for Interactions {
    fn client(&self) -> &Client {
        Interactions::client(self)
    }

    fn generation(&self) -> u32 {
        Interactions::generation(self)
    }

    fn parent_window(&self) -> Option<gtk4::Window> {
        Interactions::parent_window(self)
    }

    fn coins_left(&self) -> u32 {
        self.model().coins_left()
    }

    fn offer_like(&self) -> bool {
        !self.model().liked()
    }

    fn submit_coin(self: &Rc<Self>, n: u32, select_like: bool) {
        Interactions::submit_coin(self, n, select_like);
    }

    fn set_dialog_closer(&self, closer: Option<Box<dyn Fn()>>) {
        Interactions::set_dialog_closer(self, closer);
    }

    fn close_dialog(&self) {
        Interactions::close_dialog(self);
    }
}

/// The host, if it is alive and still on the item the dialog was opened
/// for.
fn current<H: CoinHost>(ix: &Weak<H>, generation: u32) -> Option<Rc<H>> {
    let ix = ix.upgrade()?;
    (ix.generation() == generation).then_some(ix)
}

fn new_dialog<H: CoinHost>(
    ix: &Rc<H>,
    heading: &str,
    body: Option<&str>,
    confirm: &str,
    width: i32,
) -> adw::MessageDialog {
    theme::install();
    let dialog = adw::MessageDialog::new(ix.parent_window().as_ref(), Some(heading), body);
    dialog.set_default_size(width, -1);
    dialog.set_body_use_markup(false);
    dialog.add_response(CANCEL, "取消");
    dialog.add_response(CONFIRM, confirm);
    dialog.set_response_appearance(CONFIRM, adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some(CANCEL));
    dialog.set_close_response(CANCEL);
    dialog.set_response_enabled(CONFIRM, false);
    dialog
}

/// Show `dialog`, hand its state to the last `response` handler and register
/// the closer. Any dialog already open is closed first.
fn present<H: CoinHost, T: 'static>(
    ix: &Rc<H>,
    dialog: &adw::MessageDialog,
    state: Rc<T>,
    on_close: impl Fn() + 'static,
) {
    ix.close_dialog();
    // `MessageDialog` closes before it emits `response`, so the state must
    // outlive `close-request`. Every close ends in a response (`close-response`
    // is set), and this handler is connected after the submit handler, so it
    // runs last and drops the state.
    let owner = RefCell::new(Some(state));
    dialog.connect_response(None, move |_, _| {
        owner.borrow_mut().take();
    });
    let weak_ix = Rc::downgrade(ix);
    dialog.connect_close_request(move |_| {
        on_close();
        if let Some(ix) = weak_ix.upgrade() {
            ix.set_dialog_closer(None);
        }
        glib::Propagation::Proceed
    });
    let weak_dialog = dialog.downgrade();
    ix.set_dialog_closer(Some(Box::new(move || {
        if let Some(dialog) = weak_dialog.upgrade() {
            dialog.close();
        }
    })));
    dialog.present();
}

// ---------------------------------------------------------------- coin

struct CoinDialog<H: CoinHost> {
    ix: Weak<H>,
    generation: u32,
    dialog: glib::WeakRef<adw::MessageDialog>,
    error_row: gtk4::Box,
    one: gtk4::ToggleButton,
    two: gtk4::ToggleButton,
    shortage: gtk4::Label,
    retry: gtk4::Button,
    like_too: gtk4::CheckButton,
    coins_left: u32,
    /// 「同时点赞」 is offered (not liked when the dialog opened and host allows it).
    offer_like: bool,
    /// Generation of the latest balance read (guards retry races).
    load_gen: Cell<u32>,
    loading: Cell<bool>,
}

/// Whole coins `money` can pay for, capped at 2.
fn affordable(money: f64) -> u32 {
    if money >= 2.0 {
        2
    } else if money >= 1.0 {
        1
    } else {
        0
    }
}

/// Optional shortage hint shown under the coin cards when balance is below
/// what the item still accepts.
fn shortage_hint(coins_left: u32, money: f64) -> Option<&'static str> {
    let can_pay = affordable(money);
    if can_pay >= coins_left {
        None
    } else if can_pay >= 1 {
        Some("余额不足，本次最多可投 1 枚")
    } else {
        Some("余额不足，无法投币")
    }
}

fn money_text(money: f64) -> String {
    if money.fract() == 0.0 {
        format!("{money:.0}")
    } else {
        format!("{money:.1}")
    }
}

fn coin_option_button(label: &str) -> gtk4::ToggleButton {
    let icon = StatIcon::with_size(StatGlyph::Coin, 24);
    icon.add_css_class(theme::COIN_OPTION_ICON);
    let text = gtk4::Label::builder()
        .label(label)
        .css_classes([theme::COIN_OPTION_LABEL])
        .build();
    let inner = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(4)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .build();
    inner.append(&icon);
    inner.append(&text);
    gtk4::ToggleButton::builder()
        .child(&inner)
        .css_classes([theme::COIN_OPTION])
        .build()
}

impl<H: CoinHost> CoinDialog<H> {
    /// Enable the options up to `limit`, select the largest allowed, and keep
    /// confirm availability & default response in sync.
    fn apply_limit(&self, limit: u32, loaded: bool) {
        self.one.set_sensitive(limit >= 1);
        self.two.set_sensitive(limit >= 2);
        if limit >= 2 {
            self.two.set_active(true);
        } else if limit == 1 {
            self.one.set_active(true);
        } else {
            self.one.set_active(false);
            self.two.set_active(false);
        }
        let can_confirm = loaded && limit >= 1;
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.set_response_enabled(CONFIRM, can_confirm);
            dialog.set_default_response(Some(if can_confirm { CONFIRM } else { CANCEL }));
        }
    }

    fn selected(&self) -> u32 {
        if self.two.is_active() && self.two.is_sensitive() {
            2
        } else if self.one.is_active() && self.one.is_sensitive() {
            1
        } else {
            0
        }
    }

    fn show_loading(&self) {
        self.error_row.set_visible(false);
        self.retry.set_visible(false);
        self.shortage.set_visible(false);
        self.like_too.set_visible(self.offer_like);
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.set_body("正在读取硬币余额…");
        }
        self.apply_limit(self.coins_left, false);
    }

    fn show_failed(&self) {
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.set_body("");
        }
        self.error_row.set_visible(true);
        self.shortage.set_visible(false);
        self.retry.set_visible(true);
        self.like_too.set_visible(false);
        self.apply_limit(0, false);
    }

    fn show_balance(&self, money: f64) {
        let limit = self.coins_left.min(affordable(money));
        self.error_row.set_visible(false);
        self.retry.set_visible(false);
        self.like_too.set_visible(self.offer_like);
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.set_body(&format!("硬币余额 {}", money_text(money)));
        }
        if let Some(hint) = shortage_hint(self.coins_left, money) {
            self.shortage.set_label(hint);
            self.shortage.set_visible(true);
        } else {
            self.shortage.set_visible(false);
        }
        self.apply_limit(limit, true);
    }

    fn show_logged_out(&self) {
        self.error_row.set_visible(false);
        self.retry.set_visible(false);
        self.shortage.set_visible(false);
        self.like_too.set_visible(self.offer_like);
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.set_body("未登录，无法投币");
        }
        self.apply_limit(0, false);
    }

    fn load(self: &Rc<Self>) {
        if self.loading.get() {
            return;
        }
        let Some(ix) = current(&self.ix, self.generation) else {
            return;
        };
        self.loading.set(true);
        let load_gen = self.load_gen.get().wrapping_add(1);
        self.load_gen.set(load_gen);
        self.show_loading();

        let client = ix.client().clone();
        let weak_state = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let joined = runtime::spawn(async move { client.nav().await }).await;
            let Some(state) = weak_state.upgrade() else {
                return;
            };
            if state.load_gen.get() != load_gen {
                return;
            }
            state.loading.set(false);
            if current(&state.ix, state.generation).is_none() {
                tracing::debug!("coin dialog: late balance dropped");
                return;
            }
            match joined {
                Ok(Ok(nav)) if nav.is_login => {
                    tracing::debug!("coin dialog: balance loaded");
                    state.show_balance(nav.money);
                }
                Ok(Ok(_)) => {
                    state.show_logged_out();
                }
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "coin dialog: balance read failed");
                    state.show_failed();
                }
                Err(e) => {
                    tracing::warn!(error = %e, "coin dialog: balance task join failed");
                    state.show_failed();
                }
            }
        });
    }
}

pub fn present_coin<H: CoinHost>(ix: &Rc<H>) {
    let generation = ix.generation();
    let coins_left = ix.coins_left();
    let offer_like = ix.offer_like();

    let error_icon = gtk4::Image::builder()
        .icon_name(crate::icons::WARNING)
        .pixel_size(16)
        .valign(gtk4::Align::Center)
        .build();
    let error_label = gtk4::Label::builder()
        .label("读取硬币余额失败")
        .wrap(true)
        .build();
    let error_row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .halign(gtk4::Align::Center)
        .css_classes([theme::DIALOG_ERROR_ROW])
        .visible(false)
        .build();
    error_row.append(&error_icon);
    error_row.append(&error_label);

    let one = coin_option_button("1 枚");
    let two = coin_option_button("2 枚");
    two.set_group(Some(&one));
    let choice = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(12)
        .homogeneous(true)
        .build();
    choice.append(&one);
    choice.append(&two);

    let shortage = gtk4::Label::builder()
        .halign(gtk4::Align::Center)
        .justify(gtk4::Justification::Center)
        .wrap(true)
        .css_classes(["caption", "dim-label"])
        .visible(false)
        .build();

    let retry = gtk4::Button::builder()
        .label("重试")
        .halign(gtk4::Align::Center)
        .css_classes([theme::NEUTRAL_PILL])
        .visible(false)
        .build();

    let like_too = gtk4::CheckButton::builder()
        .label("同时点赞")
        .active(true)
        .halign(gtk4::Align::Start)
        .visible(offer_like)
        .build();

    let form = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(12)
        .width_request(COIN_FORM_WIDTH)
        .build();
    form.append(&error_row);
    form.append(&choice);
    form.append(&shortage);
    form.append(&retry);
    form.append(&like_too);

    let dialog = new_dialog(
        ix,
        "投币",
        Some("正在读取硬币余额…"),
        "投币",
        COIN_DIALOG_WIDTH,
    );
    dialog.set_extra_child(Some(&form));

    let state = Rc::new(CoinDialog {
        ix: Rc::downgrade(ix),
        generation,
        dialog: dialog.downgrade(),
        error_row,
        one,
        two,
        shortage,
        retry,
        like_too,
        coins_left,
        offer_like,
        load_gen: Cell::new(0),
        loading: Cell::new(false),
    });

    {
        let weak = Rc::downgrade(&state);
        state.retry.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.load();
            }
        });
    }
    {
        let state = Rc::downgrade(&state);
        let weak_ix = Rc::downgrade(ix);
        dialog.connect_response(None, move |_, response| {
            if response != CONFIRM {
                return;
            }
            let (Some(state), Some(ix)) = (state.upgrade(), current(&weak_ix, generation)) else {
                return;
            };
            let n = state.selected();
            if n == 0 {
                return;
            }
            // Not `is_visible()`: the dialog is already closed here, so every
            // child reads as invisible.
            let select_like = state.offer_like && state.like_too.is_active();
            ix.submit_coin(n, select_like);
        });
    }

    state.load();
    present(ix, &dialog, state, || {});
}

// ----------------------------------------------------------- favourite

struct FavRow {
    id: i64,
    initial: bool,
    check: gtk4::CheckButton,
}

struct FavDialog {
    ix: Weak<Interactions>,
    generation: u32,
    aid: u64,
    is_pgc: bool,
    dialog: glib::WeakRef<adw::MessageDialog>,
    stack: gtk4::Stack,
    spinner: gtk4::Spinner,
    error: gtk4::Label,
    list: gtk4::ListBox,
    add_row: gtk4::ListBoxRow,
    entry_row: adw::EntryRow,
    create_error_row: gtk4::Box,
    create_error_label: gtk4::Label,
    rows: RefCell<Vec<FavRow>>,
    creating: Cell<bool>,
    load_gen: Cell<u32>,
    loading: Cell<bool>,
}

fn folder_row(title: &str, media_count: i64, checked: bool) -> (adw::ActionRow, gtk4::CheckButton) {
    let check = gtk4::CheckButton::builder()
        .active(checked)
        .valign(gtk4::Align::Center)
        .build();
    let row = adw::ActionRow::builder()
        .title(glib::markup_escape_text(title))
        .subtitle(format!("{} 个内容", media_count.max(0)))
        .activatable_widget(&check)
        .build();
    row.add_prefix(&check);
    (row, check)
}

impl FavDialog {
    fn set_confirm(&self, enabled: bool) {
        if let Some(dialog) = self.dialog.upgrade() {
            dialog.set_response_enabled(CONFIRM, enabled);
            dialog.set_default_response(Some(if enabled { CONFIRM } else { CANCEL }));
        }
    }

    fn show_create_error(&self, text: &str) {
        self.create_error_label.set_label(text);
        self.create_error_row.set_visible(!text.is_empty());
    }

    fn show_loading(&self) {
        self.spinner.set_spinning(true);
        self.stack.set_visible_child_name("loading");
        self.show_create_error("");
        self.set_confirm(false);
    }

    fn show_error(&self, text: &str) {
        self.spinner.set_spinning(false);
        self.error.set_label(text);
        self.stack.set_visible_child_name("error");
        self.show_create_error("");
        self.set_confirm(false);
    }

    fn show_list(&self, folders: Vec<FavFolderState>) {
        self.spinner.set_spinning(false);
        self.show_create_error("");
        self.entry_row.set_text("");
        self.entry_row.set_sensitive(true);
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
        let mut rows = Vec::with_capacity(folders.len());
        for f in folders {
            let (row, check) = folder_row(&f.folder.title, f.folder.media_count, f.faved);
            self.list.append(&row);
            rows.push(FavRow {
                id: f.folder.id,
                initial: f.faved,
                check,
            });
        }
        self.list.append(&self.add_row);
        *self.rows.borrow_mut() = rows;
        self.stack.set_visible_child_name("list");
        self.set_confirm(true);
    }

    fn open_create_row(&self) {
        if self.add_row.parent().as_ref() == Some(self.list.upcast_ref::<gtk4::Widget>()) {
            self.list.remove(&self.add_row);
        }
        if self.entry_row.parent().is_none() {
            self.list.append(&self.entry_row);
        }
        self.entry_row.set_visible(true);
        self.entry_row.grab_focus();
    }

    fn restore_add_row(&self) {
        if self.entry_row.parent().as_ref() == Some(self.list.upcast_ref::<gtk4::Widget>()) {
            self.list.remove(&self.entry_row);
        }
        self.entry_row.set_text("");
        if self.add_row.parent().is_none() {
            self.list.append(&self.add_row);
        }
    }

    fn load(self: &Rc<Self>) {
        if self.loading.get() {
            return;
        }
        let Some(ix) = current(&self.ix, self.generation) else {
            return;
        };
        self.loading.set(true);
        let load_gen = self.load_gen.get().wrapping_add(1);
        self.load_gen.set(load_gen);
        self.show_loading();
        let client = ix.client().clone();
        let aid = self.aid;
        let is_pgc = self.is_pgc;
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let joined = runtime::spawn(async move {
                if is_pgc {
                    client.pgc_fav_folders_for(aid).await
                } else {
                    client.fav_folders_for(aid).await
                }
            })
            .await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            if this.load_gen.get() != load_gen {
                return;
            }
            this.loading.set(false);
            if current(&this.ix, this.generation).is_none() {
                this.spinner.set_spinning(false);
                tracing::debug!("fav dialog: late folder list dropped");
                return;
            }
            match joined {
                Ok(Ok(folders)) => {
                    tracing::debug!(folders = folders.len(), "fav dialog: folders loaded");
                    this.show_list(folders);
                }
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "fav dialog: folder list failed");
                    this.show_error(&format!("加载收藏夹失败：{}", error_text(&e)));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "fav dialog: folder task join failed");
                    this.show_error("加载收藏夹失败");
                }
            }
        });
    }

    fn create(self: &Rc<Self>) {
        let title = self.entry_row.text().trim().to_owned();
        if title.is_empty() || self.creating.get() {
            return;
        }
        let Some(ix) = current(&self.ix, self.generation) else {
            return;
        };
        self.creating.set(true);
        self.entry_row.set_sensitive(false);
        self.show_create_error("");
        let client = ix.client().clone();
        let weak = Rc::downgrade(self);
        crate::runtime::spawn_for_identity(async move {
            let joined = runtime::spawn(async move { client.fav_folder_add(&title).await }).await;
            let Some(this) = weak.upgrade() else {
                return;
            };
            this.creating.set(false);
            this.entry_row.set_sensitive(true);
            if current(&this.ix, this.generation).is_none() {
                tracing::debug!("fav dialog: late folder create dropped");
                return;
            }
            match joined {
                Ok(Ok(folder)) => {
                    tracing::debug!("fav dialog: folder created");
                    this.show_create_error("");
                    let (row, check) = folder_row(&folder.title, folder.media_count, true);
                    this.list.prepend(&row);
                    this.rows.borrow_mut().insert(
                        0,
                        FavRow {
                            id: folder.id,
                            initial: false,
                            check,
                        },
                    );
                    this.restore_add_row();
                }
                Ok(Err(e)) => {
                    tracing::debug!(error = %e, "fav dialog: folder create failed");
                    this.show_create_error(&format!("新建收藏夹失败：{}", error_text(&e)));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "fav dialog: folder create join failed");
                    this.show_create_error("新建收藏夹失败");
                }
            }
        });
    }

    /// `(add, del, faved_after)` against the state the list opened with.
    fn diff(&self) -> (Vec<i64>, Vec<i64>, bool) {
        let rows = self.rows.borrow();
        let mut add = Vec::new();
        let mut del = Vec::new();
        let mut any = false;
        for row in rows.iter() {
            let on = row.check.is_active();
            any |= on;
            match (row.initial, on) {
                (false, true) => add.push(row.id),
                (true, false) => del.push(row.id),
                _ => {}
            }
        }
        (add, del, any)
    }
}

pub fn present_fav(ix: &Rc<Interactions>) {
    let generation = ix.generation();

    let spinner = gtk4::Spinner::builder()
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .width_request(32)
        .height_request(32)
        .build();
    let loading_box = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .margin_top(24)
        .margin_bottom(24)
        .build();
    loading_box.append(&spinner);

    let error = gtk4::Label::builder()
        .wrap(true)
        .justify(gtk4::Justification::Center)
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
    error_box.append(&error);
    error_box.append(&retry);

    let list = gtk4::ListBox::builder()
        .selection_mode(gtk4::SelectionMode::None)
        .css_classes(["boxed-list"])
        .build();
    let scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .propagate_natural_height(true)
        .max_content_height(FAV_LIST_MAX_HEIGHT)
        .child(&list)
        .build();

    let add_content = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .build();
    add_content.append(
        &gtk4::Image::builder()
            .icon_name(crate::icons::ADD)
            .pixel_size(16)
            .build(),
    );
    add_content.append(&gtk4::Label::new(Some("新建收藏夹")));
    let add_row = gtk4::ListBoxRow::builder()
        .activatable(true)
        .css_classes([theme::FOLLOW_DIALOG_ADD_ROW])
        .child(&add_content)
        .build();

    let create_confirm = gtk4::Button::builder()
        .icon_name(crate::icons::CHECK)
        .tooltip_text("创建")
        .css_classes(["flat", theme::ICON_BTN])
        .valign(gtk4::Align::Center)
        .build();
    let entry_row = adw::EntryRow::builder()
        .title("收藏夹名称")
        .activates_default(false)
        .build();
    entry_row.add_suffix(&create_confirm);

    let create_error_icon = gtk4::Image::builder()
        .icon_name(crate::icons::WARNING)
        .pixel_size(12)
        .valign(gtk4::Align::Center)
        .css_classes([theme::FOLLOW_DIALOG_ERROR])
        .build();
    let create_error_label = gtk4::Label::builder()
        .wrap(true)
        .xalign(0.0)
        .css_classes([theme::FOLLOW_DIALOG_ERROR])
        .build();
    let create_error_row = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(6)
        .visible(false)
        .build();
    create_error_row.append(&create_error_icon);
    create_error_row.append(&create_error_label);

    let list_page = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(8)
        .build();
    list_page.append(&scroll);
    list_page.append(&create_error_row);

    let stack = gtk4::Stack::builder()
        .vhomogeneous(false)
        .hhomogeneous(false)
        .width_request(FAV_FORM_WIDTH)
        .build();
    stack.add_named(&loading_box, Some("loading"));
    stack.add_named(&error_box, Some("error"));
    stack.add_named(&list_page, Some("list"));

    let dialog = new_dialog(ix, "收藏到", None, "确定", FAV_DIALOG_WIDTH);
    dialog.set_extra_child(Some(&stack));

    let state = Rc::new(FavDialog {
        ix: Rc::downgrade(ix),
        generation,
        aid: ix.aid(),
        is_pgc: ix.is_pgc(),
        dialog: dialog.downgrade(),
        stack,
        spinner: spinner.clone(),
        error,
        list: list.clone(),
        add_row,
        entry_row,
        create_error_row,
        create_error_label,
        rows: RefCell::new(Vec::new()),
        creating: Cell::new(false),
        load_gen: Cell::new(0),
        loading: Cell::new(false),
    });

    {
        let weak = Rc::downgrade(&state);
        retry.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.load();
            }
        });
    }
    {
        let weak = Rc::downgrade(&state);
        list.connect_row_activated(move |_, row| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            if *row == this.add_row {
                this.open_create_row();
            }
        });
    }
    {
        let weak = Rc::downgrade(&state);
        state.entry_row.connect_entry_activated(move |_| {
            if let Some(this) = weak.upgrade() {
                this.create();
            }
        });
    }
    {
        let weak = Rc::downgrade(&state);
        create_confirm.connect_clicked(move |_| {
            if let Some(this) = weak.upgrade() {
                this.create();
            }
        });
    }
    {
        let weak = Rc::downgrade(&state);
        dialog.connect_response(None, move |_, response| {
            if response != CONFIRM {
                return;
            }
            let Some(this) = weak.upgrade() else {
                return;
            };
            let Some(ix) = current(&this.ix, this.generation) else {
                return;
            };
            let (add, del, faved_after) = this.diff();
            ix.submit_fav(add, del, faved_after);
        });
    }

    state.load();
    let weak_spinner = spinner.downgrade();
    present(ix, &dialog, state, move || {
        if let Some(spinner) = weak_spinner.upgrade() {
            spinner.set_spinning(false);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn affordable_floors_and_caps() {
        assert_eq!(affordable(0.0), 0);
        assert_eq!(affordable(0.9), 0);
        assert_eq!(affordable(1.0), 1);
        assert_eq!(affordable(1.9), 1);
        assert_eq!(affordable(2.0), 2);
        assert_eq!(affordable(37.5), 2);
        assert_eq!(affordable(f64::NAN), 0);
    }

    #[test]
    fn shortage_hint_matches_balance_and_limit() {
        assert_eq!(shortage_hint(2, 23.5), None);
        assert_eq!(shortage_hint(2, 2.0), None);
        assert_eq!(shortage_hint(2, 1.9), Some("余额不足，本次最多可投 1 枚"));
        assert_eq!(shortage_hint(2, 1.0), Some("余额不足，本次最多可投 1 枚"));
        assert_eq!(shortage_hint(2, 0.5), Some("余额不足，无法投币"));
        assert_eq!(shortage_hint(1, 1.0), None);
        assert_eq!(shortage_hint(1, 0.9), Some("余额不足，无法投币"));
        assert_eq!(shortage_hint(0, 0.0), None);
    }

    #[test]
    fn money_text_drops_whole_decimals() {
        assert_eq!(money_text(12.0), "12");
        assert_eq!(money_text(12.5), "12.5");
    }

    struct DummyCoinHost {
        client: Client,
        parent: gtk4::Window,
        coins_left: u32,
        offer_like: bool,
        submitted: RefCell<Vec<(u32, bool)>>,
        closer: RefCell<Option<Box<dyn Fn()>>>,
    }

    impl CoinHost for DummyCoinHost {
        fn client(&self) -> &Client {
            &self.client
        }
        fn generation(&self) -> u32 {
            1
        }
        fn parent_window(&self) -> Option<gtk4::Window> {
            Some(self.parent.clone())
        }
        fn coins_left(&self) -> u32 {
            self.coins_left
        }
        fn offer_like(&self) -> bool {
            self.offer_like
        }
        fn submit_coin(self: &Rc<Self>, n: u32, select_like: bool) {
            self.submitted.borrow_mut().push((n, select_like));
        }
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

    // GDK_BACKEND=x11 xvfb-run -a -s '-screen 0 2560x1440x24' cargo test -p bilinux interact_dialogs::tests::coin_and_fav_dialog_widget_checks -- --ignored --exact --test-threads=1
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn coin_and_fav_dialog_widget_checks() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        theme::install();

        let parent = gtk4::Window::new();
        parent.present();
        let client = Client::new(bili_api::ClientConfig::default()).expect("client");
        let host = Rc::new(DummyCoinHost {
            client: client.clone(),
            parent: parent.clone(),
            coins_left: 2,
            offer_like: true,
            submitted: RefCell::new(Vec::new()),
            closer: RefCell::new(None),
        });

        // Build CoinDialog directly to exercise every state transition offline.
        let error_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let one = coin_option_button("1 枚");
        let two = coin_option_button("2 枚");
        two.set_group(Some(&one));
        let shortage = gtk4::Label::new(None);
        let retry = gtk4::Button::builder()
            .label("重试")
            .css_classes([theme::NEUTRAL_PILL])
            .build();
        let like_too = gtk4::CheckButton::builder()
            .label("同时点赞")
            .active(true)
            .build();
        let dialog = new_dialog(
            &host,
            "投币",
            Some("正在读取硬币余额…"),
            "投币",
            COIN_DIALOG_WIDTH,
        );
        let state = CoinDialog {
            ix: Rc::downgrade(&host),
            generation: 1,
            dialog: dialog.downgrade(),
            error_row,
            one,
            two,
            shortage,
            retry,
            like_too,
            coins_left: 2,
            offer_like: true,
            load_gen: Cell::new(0),
            loading: Cell::new(false),
        };

        state.show_loading();
        assert_eq!(dialog.body(), "正在读取硬币余额…");
        assert!(!dialog.is_response_enabled(CONFIRM));
        assert_eq!(dialog.default_response().as_deref(), Some(CANCEL));
        assert!(state.one.has_css_class(theme::COIN_OPTION));

        state.show_balance(1.5);
        assert_eq!(dialog.body(), "硬币余额 1.5");
        assert!(state.shortage.get_visible());
        assert_eq!(state.shortage.label(), "余额不足，本次最多可投 1 枚");
        assert!(state.one.is_sensitive() && state.one.is_active());
        assert!(!state.two.is_sensitive());
        assert!(dialog.is_response_enabled(CONFIRM));
        assert_eq!(dialog.default_response().as_deref(), Some(CONFIRM));

        state.show_failed();
        assert_eq!(dialog.body(), "");
        assert!(state.error_row.get_visible());
        assert!(state.retry.get_visible());
        assert!(!state.like_too.get_visible());
        assert!(!state.one.is_sensitive() && !state.two.is_sensitive());
        assert!(!dialog.is_response_enabled(CONFIRM));
        assert_eq!(dialog.default_response().as_deref(), Some(CANCEL));

        state.show_balance(23.5);
        assert_eq!(dialog.body(), "硬币余额 23.5");
        assert!(!state.shortage.get_visible());
        assert!(state.like_too.get_visible());
        assert_eq!(state.selected(), 2);
        assert_eq!(dialog.default_response().as_deref(), Some(CONFIRM));
        dialog.close();

        // Exercise FavDialog state transitions (boxed-list, in-place EntryRow, inline error).
        let spinner = gtk4::Spinner::new();
        let error = gtk4::Label::new(None);
        let list = gtk4::ListBox::builder()
            .selection_mode(gtk4::SelectionMode::None)
            .css_classes(["boxed-list"])
            .build();
        let add_row = gtk4::ListBoxRow::builder()
            .activatable(true)
            .css_classes([theme::FOLLOW_DIALOG_ADD_ROW])
            .build();
        let entry_row = adw::EntryRow::builder()
            .title("收藏夹名称")
            .activates_default(false)
            .build();
        let create_error_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let create_error_label = gtk4::Label::new(None);
        let stack = gtk4::Stack::new();
        stack.add_named(
            &gtk4::Box::new(gtk4::Orientation::Vertical, 0),
            Some("loading"),
        );
        stack.add_named(
            &gtk4::Box::new(gtk4::Orientation::Vertical, 0),
            Some("error"),
        );
        stack.add_named(&list, Some("list"));
        let fav_dlg = new_dialog(&host, "收藏到", None, "确定", FAV_DIALOG_WIDTH);
        let fav = FavDialog {
            ix: Weak::new(),
            generation: 1,
            aid: 1,
            is_pgc: false,
            dialog: fav_dlg.downgrade(),
            stack,
            spinner,
            error,
            list: list.clone(),
            add_row,
            entry_row,
            create_error_row,
            create_error_label,
            rows: RefCell::new(Vec::new()),
            creating: Cell::new(false),
            load_gen: Cell::new(0),
            loading: Cell::new(false),
        };
        fav.show_loading();
        assert!(fav.spinner.is_spinning());
        assert_eq!(fav_dlg.default_response().as_deref(), Some(CANCEL));

        fav.show_list(vec![FavFolderState {
            folder: bili_api::FavFolder {
                id: 11,
                title: "默认收藏夹".into(),
                intro: String::new(),
                cover: String::new(),
                media_count: 5,
                attr: 0,
                mtime: 0,
            },
            faved: false,
        }]);
        assert!(!fav.spinner.is_spinning());
        assert_eq!(fav_dlg.default_width(), FAV_DIALOG_WIDTH);
        assert_eq!(fav_dlg.default_response().as_deref(), Some(CONFIRM));
        assert!(fav.add_row.parent().is_some());
        assert!(fav.entry_row.parent().is_none());

        fav.open_create_row();
        assert!(fav.add_row.parent().is_none());
        assert!(fav.entry_row.parent().is_some());
        assert!(!fav.entry_row.activates_default());

        fav.show_create_error("新建收藏夹失败：名称重复");
        assert!(fav.create_error_row.get_visible());
        assert_eq!(fav.create_error_label.label(), "新建收藏夹失败：名称重复");

        fav.restore_add_row();
        assert!(fav.add_row.parent().is_some());
        assert!(fav.entry_row.parent().is_none());

        fav.show_error("加载失败");
        assert!(!fav.spinner.is_spinning());
        assert_eq!(fav_dlg.default_response().as_deref(), Some(CANCEL));
        fav_dlg.close();
        parent.close();
    }
}
