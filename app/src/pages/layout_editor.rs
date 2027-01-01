//! Visual layout editor: draft-only preview of the rail, detail trees and
//! the live tree.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use gtk4::gdk;
use gtk4::gio;
use gtk4::glib;
use gtk4::prelude::*;
use libadwaita as adw;
use libadwaita::prelude::*;

use crate::layout_build;
use crate::layout_config::{
    self, DetailKind, DetailLayout, EditError, LayoutConfig, LayoutStore, LoadSource, NavId,
    NodePath, Orientation, PanelId, Placement, RATIO_MAX, RATIO_MIN, RailSide, TreeSlot,
};
use crate::panels::mock::MockFactory;
use crate::widgets::rail::{self, Rail};

const UNDO_LIMIT: usize = 50;
const INSPECTOR_WIDTH: i32 = 320;
/// Schematic placeholder for the editor's miniature home preview, not the
/// real grid floor. Production grid cells are `FEED_CELL_WIDTH` (296); 80
/// lets this small pane show several columns of grey blocks.
const MOCK_CARD_MIN: i32 = 80;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tab {
    Nav,
    Detail,
    Live,
}

#[derive(Clone, PartialEq, Eq)]
enum Selection {
    None,
    Panel(PanelId),
    Split(NodePath),
}

impl Selection {
    fn panel(&self) -> Option<PanelId> {
        match self {
            Self::Panel(id) => Some(*id),
            _ => None,
        }
    }
}

#[derive(Clone)]
enum AddHost {
    Panel(PanelId),
    Split(NodePath),
}

impl Tab {
    fn name(self) -> &'static str {
        match self {
            Self::Nav => "nav",
            Self::Detail => "detail",
            Self::Live => "live",
        }
    }

    fn from_name(name: Option<&str>) -> Self {
        match name {
            Some("detail") => Self::Detail,
            Some("live") => Self::Live,
            _ => Self::Nav,
        }
    }

    fn of_slot(slot: TreeSlot) -> Self {
        match slot {
            TreeSlot::Detail(_) => Self::Detail,
            TreeSlot::Live => Self::Live,
        }
    }
}

struct EditorState {
    draft: LayoutConfig,
    saved: LayoutConfig,
    undo: Vec<LayoutConfig>,
    redo: Vec<LayoutConfig>,
    selected: Selection,
    /// Tree `selected` refers to; shown only while that tree is previewed.
    selected_slot: TreeSlot,
    tab: Tab,
    load_source: LoadSource,
    editing: DetailKind,
}

impl EditorState {
    /// Tree edited by the inspector: the live tree on the live tab, else
    /// the detail tree picked by 横屏 / 竖屏.
    fn slot(&self) -> TreeSlot {
        match self.tab {
            Tab::Live => TreeSlot::Live,
            Tab::Nav | Tab::Detail => TreeSlot::Detail(self.editing),
        }
    }

    fn selection_in(&self, slot: TreeSlot) -> Selection {
        if self.selected_slot == slot {
            self.selected.clone()
        } else {
            Selection::None
        }
    }
}

pub struct EditorCtx {
    pub layout: Rc<LayoutStore>,
    pub toast: Rc<dyn Fn(&str)>,
    pub load_source: LoadSource,
}

struct LayoutEditor {
    back_btn: gtk4::Button,
    save_btn: gtk4::Button,
    switcher: adw::ViewSwitcher,
    /// Rebuilt on tab change: live presets on the live tab, else detail.
    presets_menu: gio::Menu,
    preview_frame: gtk4::AspectFrame,
    inspector_scroll: gtk4::ScrolledWindow,
    undo_action: gio::SimpleAction,
    redo_action: gio::SimpleAction,
    state: RefCell<EditorState>,
    layout: Rc<LayoutStore>,
    toast: Rc<dyn Fn(&str)>,
    mock_panels: RefCell<HashMap<TreeSlot, HashMap<PanelId, gtk4::Widget>>>,
    paneds: RefCell<HashMap<TreeSlot, Vec<(gtk4::Paned, NodePath)>>>,
    tab_handler: RefCell<Option<(adw::ViewStack, glib::SignalHandlerId)>>,
    paned_before: RefCell<Option<LayoutConfig>>,
    ratio_before: RefCell<Option<LayoutConfig>>,
    aspect_handlers: RefCell<Option<(gtk4::Window, glib::SignalHandlerId, glib::SignalHandlerId)>>,
}

pub fn build_page(ctx: EditorCtx) -> adw::NavigationPage {
    crate::theme::install();
    let EditorCtx {
        layout,
        toast,
        load_source,
    } = ctx;
    let current = layout.current();
    let state = EditorState {
        draft: current.clone(),
        saved: current,
        undo: Vec::new(),
        redo: Vec::new(),
        selected: Selection::None,
        selected_slot: TreeSlot::Detail(DetailKind::Landscape),
        tab: Tab::Nav,
        load_source,
        editing: DetailKind::Landscape,
    };

    let back_btn = gtk4::Button::builder()
        .icon_name(crate::icons::CHEVRON_LEFT)
        .css_classes(["flat", crate::theme::ICON_BTN])
        .tooltip_text("返回")
        .valign(gtk4::Align::Center)
        .visible(false)
        .build();

    let save_btn = gtk4::Button::builder()
        .label("保存")
        .css_classes(["suggested-action"])
        .sensitive(false)
        .build();

    let undo_action = gio::SimpleAction::new("undo", None);
    let redo_action = gio::SimpleAction::new("redo", None);
    undo_action.set_enabled(false);
    redo_action.set_enabled(false);

    let menu = gio::Menu::new();
    menu.append(Some("撤销"), Some("editor.undo"));
    menu.append(Some("重做"), Some("editor.redo"));
    let presets_menu = gio::Menu::new();
    fill_presets_menu(&presets_menu, Tab::Nav);
    menu.append_submenu(Some("载入预设"), &presets_menu);
    menu.append(Some("重置为默认"), Some("editor.reset"));
    let menu_btn = crate::theme::menu_button(&menu);
    menu_btn.set_icon_name(crate::icons::MENU);
    menu_btn.add_css_class("flat");
    menu_btn.add_css_class(crate::theme::ICON_BTN);
    menu_btn.set_tooltip_text(Some("菜单"));
    menu_btn.set_valign(gtk4::Align::Center);

    let switcher = adw::ViewSwitcher::new();
    switcher.set_policy(adw::ViewSwitcherPolicy::Wide);

    let header = crate::widgets::page_chrome::header_bar();
    header.pack_start(&back_btn);
    header.set_title_widget(Some(&switcher));
    header.pack_end(&menu_btn);
    header.pack_end(&save_btn);

    let preview_frame = gtk4::AspectFrame::builder()
        .obey_child(false)
        .ratio(16.0 / 9.0)
        .xalign(0.5)
        .yalign(0.5)
        .hexpand(true)
        .vexpand(true)
        .build();

    let inspector_scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .width_request(INSPECTOR_WIDTH)
        .hexpand(false)
        .vexpand(true)
        .build();
    crate::widgets::smooth_scroll::install(&inspector_scroll);

    let body = gtk4::Box::new(gtk4::Orientation::Horizontal, 12);
    body.set_margin_start(12);
    body.set_margin_end(12);
    body.set_margin_top(12);
    body.set_margin_bottom(12);
    body.append(&preview_frame);
    body.append(&inspector_scroll);

    let toolbar = crate::widgets::page_chrome::page_toolbar(&header, &[], body.upcast_ref());
    let nav_page = adw::NavigationPage::with_tag(&toolbar, "布局编辑器", "layout-editor");

    let editor = Rc::new(LayoutEditor {
        back_btn,
        save_btn,
        switcher,
        presets_menu,
        preview_frame,
        inspector_scroll,
        undo_action: undo_action.clone(),
        redo_action: redo_action.clone(),
        state: RefCell::new(state),
        layout,
        toast,
        mock_panels: RefCell::new(HashMap::new()),
        paneds: RefCell::new(HashMap::new()),
        tab_handler: RefCell::new(None),
        paned_before: RefCell::new(None),
        ratio_before: RefCell::new(None),
        aspect_handlers: RefCell::new(None),
    });
    editor.bind_actions(&undo_action, &redo_action);
    editor.bind_keys();
    editor.bind_leave();
    editor.bind_aspect();
    editor.rebuild_preview();
    editor.rebuild_inspector();
    editor.sync_chrome();
    // Keep the editor alive until the page is destroyed. Do not store
    // `nav_page` on the struct: that plus this handler would cycle.
    nav_page.connect_destroy({
        let editor = Rc::clone(&editor);
        move |_| {
            editor.disconnect_aspect();
        }
    });
    nav_page
}

impl LayoutEditor {
    fn bind_actions(self: &Rc<Self>, undo: &gio::SimpleAction, redo: &gio::SimpleAction) {
        let group = gio::SimpleActionGroup::new();
        {
            let this = Rc::downgrade(self);
            undo.connect_activate(move |_, _| {
                if let Some(this) = this.upgrade() {
                    this.undo();
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            redo.connect_activate(move |_, _| {
                if let Some(this) = this.upgrade() {
                    this.redo();
                }
            });
        }
        group.add_action(undo);
        group.add_action(redo);

        let reset = gio::SimpleAction::new("reset", None);
        {
            let this = Rc::downgrade(self);
            reset.connect_activate(move |_, _| {
                let Some(this) = this.upgrade() else {
                    return;
                };
                // The live tab resets only the live tree; elsewhere the
                // whole draft goes back to the product defaults.
                if this.state.borrow().tab == Tab::Live {
                    this.apply(|cfg| {
                        cfg.map_tree(TreeSlot::Live, |_| Ok(layout_config::default_live()))
                    });
                } else {
                    this.apply(|_| Ok(LayoutConfig::default()));
                }
            });
        }
        group.add_action(&reset);

        let load_preset = gio::SimpleAction::new("load-preset", Some(glib::VariantTy::INT32));
        {
            let this = Rc::downgrade(self);
            load_preset.connect_activate(move |_, param| {
                let Some(idx) = param.and_then(|v| v.get::<i32>()) else {
                    return;
                };
                let Some(this) = this.upgrade() else {
                    return;
                };
                let Some((_, detail)) = layout_config::presets().into_iter().nth(idx as usize)
                else {
                    return;
                };
                let kind = this.state.borrow().editing;
                this.apply(move |cfg| cfg.map_tree(TreeSlot::Detail(kind), |_| Ok(detail.clone())));
            });
        }
        group.add_action(&load_preset);

        let load_live_preset =
            gio::SimpleAction::new("load-live-preset", Some(glib::VariantTy::INT32));
        {
            let this = Rc::downgrade(self);
            load_live_preset.connect_activate(move |_, param| {
                let Some(idx) = param.and_then(|v| v.get::<i32>()) else {
                    return;
                };
                let Some(this) = this.upgrade() else {
                    return;
                };
                let Some((_, live)) = layout_config::live_presets().into_iter().nth(idx as usize)
                else {
                    return;
                };
                this.apply(move |cfg| cfg.map_tree(TreeSlot::Live, |_| Ok(live.clone())));
            });
        }
        group.add_action(&load_live_preset);
        if let Some(page) = self.page() {
            page.insert_action_group("editor", Some(&group));
        }
    }

    fn bind_keys(self: &Rc<Self>) {
        let keys = gtk4::EventControllerKey::new();
        keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let this = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, mods| {
            let Some(this) = this.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
            let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
            if ctrl && (key == gdk::Key::z || key == gdk::Key::Z) {
                if shift {
                    this.redo();
                } else {
                    this.undo();
                }
                return glib::Propagation::Stop;
            }
            if key == gdk::Key::Escape && this.is_dirty() {
                this.request_leave();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        if let Some(page) = self.page() {
            page.add_controller(keys);
        }
    }

    fn bind_leave(self: &Rc<Self>) {
        let this = Rc::downgrade(self);
        self.back_btn.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.request_leave();
            }
        });
        let this = Rc::downgrade(self);
        self.save_btn.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.save();
            }
        });
    }

    fn bind_aspect(self: &Rc<Self>) {
        let Some(page) = self.page() else {
            return;
        };
        let this = Rc::downgrade(self);
        page.connect_map(move |page| {
            let Some(this) = this.upgrade() else {
                return;
            };
            this.sync_aspect();
            if this.aspect_handlers.borrow().is_some() {
                return;
            }
            let Some(win) = page.root().and_downcast::<gtk4::Window>() else {
                return;
            };
            let this_w = Rc::downgrade(&this);
            let width_id = win.connect_notify_local(Some("width"), move |_, _| {
                if let Some(this) = this_w.upgrade() {
                    this.sync_aspect();
                }
            });
            let this_h = Rc::downgrade(&this);
            let height_id = win.connect_notify_local(Some("height"), move |_, _| {
                if let Some(this) = this_h.upgrade() {
                    this.sync_aspect();
                }
            });
            *this.aspect_handlers.borrow_mut() = Some((win, width_id, height_id));
        });
    }

    fn disconnect_aspect(&self) {
        if let Some((win, width_id, height_id)) = self.aspect_handlers.borrow_mut().take() {
            win.disconnect(width_id);
            win.disconnect(height_id);
        }
    }

    fn sync_aspect(&self) {
        let Some(page) = self.page() else {
            return;
        };
        if !page.is_mapped() {
            return;
        }
        let Some(win) = page.root().and_downcast::<gtk4::Window>() else {
            return;
        };
        let width = win.width().max(1) as f32;
        let height = win.height().max(1) as f32;
        self.preview_frame.set_ratio(width / height);
    }

    fn page(&self) -> Option<adw::NavigationPage> {
        self.back_btn
            .ancestor(adw::NavigationPage::static_type())
            .and_downcast()
    }

    fn parent_window(&self) -> Option<gtk4::Window> {
        self.page()
            .and_then(|page| page.root())
            .and_downcast::<gtk4::Window>()
    }

    fn is_dirty(&self) -> bool {
        let state = self.state.borrow();
        state.draft != state.saved
    }

    fn toast(&self, message: &str) {
        (self.toast)(message);
    }

    fn finish_pending_ratio(&self) {
        let Some(before) = self.ratio_before.borrow_mut().take() else {
            return;
        };
        let mut state = self.state.borrow_mut();
        if state.draft == before {
            return;
        }
        push_undo(&mut state.undo, before);
        state.redo.clear();
    }

    fn finish_pending_paned(&self) {
        let Some(before) = self.paned_before.borrow_mut().take() else {
            return;
        };
        let mut state = self.state.borrow_mut();
        if state.draft == before {
            return;
        }
        push_undo(&mut state.undo, before);
        state.redo.clear();
    }

    fn finish_pending_edits(&self) {
        self.finish_pending_ratio();
        self.finish_pending_paned();
    }

    /// Edit the tree of the current tab (detail tree being edited or the
    /// live tree).
    fn apply_tree(
        self: &Rc<Self>,
        f: impl FnOnce(&DetailLayout) -> Result<DetailLayout, EditError> + 'static,
    ) {
        let slot = self.state.borrow().slot();
        self.apply(move |cfg| cfg.map_tree(slot, f));
    }

    fn set_editing(self: &Rc<Self>, kind: DetailKind) {
        self.finish_pending_edits();
        {
            let mut state = self.state.borrow_mut();
            if state.editing == kind {
                return;
            }
            state.editing = kind;
            if matches!(state.selected_slot, TreeSlot::Detail(_)) {
                state.selected_slot = TreeSlot::Detail(kind);
            }
            sanitize_selection(&mut state);
        }
        self.rebuild_preview();
        self.rebuild_inspector();
        self.sync_chrome();
    }

    fn apply(self: &Rc<Self>, f: impl FnOnce(&LayoutConfig) -> Result<LayoutConfig, EditError>) {
        self.finish_pending_edits();
        let outcome = {
            let mut state = self.state.borrow_mut();
            match f(&state.draft) {
                Err(err) => Err(err),
                Ok(next) if next == state.draft => {
                    drop(state);
                    return;
                }
                Ok(next) => {
                    let old = std::mem::replace(&mut state.draft, next);
                    push_undo(&mut state.undo, old);
                    state.redo.clear();
                    sanitize_selection(&mut state);
                    Ok(())
                }
            }
        };
        match outcome {
            Err(err) => self.toast(&edit_msg(err)),
            Ok(()) => {
                self.rebuild_preview();
                self.rebuild_inspector();
                self.sync_chrome();
            }
        }
    }

    fn undo(self: &Rc<Self>) {
        self.finish_pending_edits();
        {
            let mut state = self.state.borrow_mut();
            let Some(prev) = state.undo.pop() else {
                return;
            };
            let current = std::mem::replace(&mut state.draft, prev);
            push_undo(&mut state.redo, current);
            sanitize_selection(&mut state);
        }
        self.rebuild_preview();
        self.rebuild_inspector();
        self.sync_chrome();
    }

    fn redo(self: &Rc<Self>) {
        self.finish_pending_edits();
        {
            let mut state = self.state.borrow_mut();
            let Some(next) = state.redo.pop() else {
                return;
            };
            let current = std::mem::replace(&mut state.draft, next);
            push_undo(&mut state.undo, current);
            sanitize_selection(&mut state);
        }
        self.rebuild_preview();
        self.rebuild_inspector();
        self.sync_chrome();
    }

    fn save(self: &Rc<Self>) -> bool {
        self.finish_pending_edits();
        if self.state.borrow().load_source == LoadSource::TooNew {
            self.confirm_too_new();
            return false;
        }
        self.save_now()
    }

    fn save_now(self: &Rc<Self>) -> bool {
        self.finish_pending_edits();
        let draft = self.state.borrow().draft.clone();
        match self.layout.replace_and_save(draft.clone()) {
            Ok(()) => {
                {
                    let mut state = self.state.borrow_mut();
                    state.saved = draft;
                    state.load_source = LoadSource::File;
                }
                self.toast("已保存");
                self.sync_chrome();
                true
            }
            Err(err) => {
                tracing::warn!(error = %err, "cannot save layout");
                self.toast(save_error_msg(err.kind()));
                false
            }
        }
    }

    fn confirm_too_new(self: &Rc<Self>) {
        let this = Rc::downgrade(self);
        crate::confirm_dialog::present_confirm(
            self.parent_window().as_ref(),
            crate::confirm_dialog::ConfirmSpec {
                heading: "覆盖已保存的布局？",
                body: "已保存的布局来自更新版本的 bilinux。继续保存会用当前布局替换它，部分设置可能无法保留。",
                warning: None,
                confirm_id: "overwrite",
                confirm_label: "覆盖保存",
                tone: crate::confirm_dialog::ConfirmTone::DestructiveText,
            },
            move || {
                if let Some(this) = this.upgrade() {
                    this.save_now();
                }
            },
        );
    }

    fn request_leave(self: &Rc<Self>) {
        self.finish_pending_edits();
        self.sync_chrome();
        if !self.is_dirty() {
            self.pop();
            return;
        }
        crate::theme::install();
        let dialog = adw::MessageDialog::new(
            self.parent_window().as_ref(),
            Some("离开前要保存布局吗？"),
            Some("选择「放弃」后，这次未保存的调整就不会保留。"),
        );
        dialog.set_default_size(crate::confirm_dialog::CONFIRM_WIDTH, -1);
        dialog.set_body_use_markup(false);
        dialog.add_response("cancel", "取消");
        dialog.add_response("discard", "放弃");
        dialog.add_response("save", "保存");
        dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
        dialog.set_response_appearance("discard", adw::ResponseAppearance::Destructive);
        dialog.set_default_response(Some("cancel"));
        dialog.set_close_response("cancel");
        let this = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            let Some(this) = this.upgrade() else {
                return;
            };
            match response {
                "discard" => this.pop(),
                "save" => {
                    if this.state.borrow().load_source == LoadSource::TooNew {
                        this.confirm_too_new_then_pop();
                    } else if this.save_now() {
                        this.pop();
                    }
                }
                _ => {}
            }
        });
        dialog.connect_map(|dialog| {
            let dialog = dialog.clone();
            glib::idle_add_local_once(move || {
                crate::theme::mark_labeled_button_destructive_text(dialog.upcast_ref(), "放弃");
            });
        });
        dialog.present();
        crate::theme::mark_labeled_button_destructive_text(dialog.upcast_ref(), "放弃");
    }

    fn confirm_too_new_then_pop(self: &Rc<Self>) {
        let this = Rc::downgrade(self);
        crate::confirm_dialog::present_confirm(
            self.parent_window().as_ref(),
            crate::confirm_dialog::ConfirmSpec {
                heading: "覆盖已保存的布局？",
                body: "已保存的布局来自更新版本的 bilinux。继续保存会用当前布局替换它，部分设置可能无法保留。",
                warning: None,
                confirm_id: "overwrite",
                confirm_label: "覆盖保存",
                tone: crate::confirm_dialog::ConfirmTone::DestructiveText,
            },
            move || {
                if let Some(this) = this.upgrade()
                    && this.save_now()
                {
                    this.pop();
                }
            },
        );
    }

    fn pop(&self) {
        let Some(page) = self.page() else {
            return;
        };
        page.set_can_pop(true);
        if let Some(view) = page.parent().and_downcast::<adw::NavigationView>() {
            view.pop();
        }
    }

    fn sync_chrome(&self) {
        let dirty = self.is_dirty();
        let (can_undo, can_redo) = {
            let state = self.state.borrow();
            (!state.undo.is_empty(), !state.redo.is_empty())
        };
        self.save_btn.set_sensitive(dirty);
        self.back_btn.set_visible(dirty);
        if let Some(page) = self.page() {
            page.set_can_pop(!dirty);
        }
        self.undo_action.set_enabled(can_undo);
        self.redo_action.set_enabled(can_redo);
    }

    fn select_item(self: &Rc<Self>, slot: TreeSlot, next: Selection) {
        let tab = Tab::of_slot(slot);
        {
            let mut state = self.state.borrow_mut();
            if state.selected == next && state.selected_slot == slot && state.tab == tab {
                return;
            }
            state.selected = next;
            state.selected_slot = slot;
            state.tab = tab;
        }
        self.update_selected_classes();
        self.rebuild_inspector();
        // `state.tab` is already set, so the stack notify returns early.
        fill_presets_menu(&self.presets_menu, tab);
        if let Some((stack, _)) = self.tab_handler.borrow().as_ref() {
            stack.set_visible_child_name(tab.name());
        }
    }

    fn update_selected_classes(&self) {
        let (selected, selected_slot) = {
            let state = self.state.borrow();
            (state.selected.clone(), state.selected_slot)
        };
        let shown = |slot: TreeSlot| {
            if slot == selected_slot {
                selected.clone()
            } else {
                Selection::None
            }
        };
        for (slot, panels) in self.mock_panels.borrow().iter() {
            let selected = shown(*slot);
            for (id, widget) in panels {
                if selected.panel() == Some(*id) {
                    widget.add_css_class("bilinux-mock-selected");
                } else {
                    widget.remove_css_class("bilinux-mock-selected");
                }
            }
        }
        for (slot, paneds) in self.paneds.borrow().iter() {
            let selected = shown(*slot);
            for (paned, path) in paneds {
                if matches!(&selected, Selection::Split(p) if p == path) {
                    paned.add_css_class("bilinux-mock-selected");
                } else {
                    paned.remove_css_class("bilinux-mock-selected");
                }
            }
        }
    }

    fn rebuild_preview(self: &Rc<Self>) {
        let (draft, tab, editing) = {
            let state = self.state.borrow();
            (state.draft.clone(), state.tab, state.editing)
        };
        let side = draft.nav.position;
        let items = draft.nav.visible_destinations();
        let rail = Rail::new_preview(&items, side);

        self.mock_panels.borrow_mut().clear();
        self.paneds.borrow_mut().clear();
        let detail_root = self.build_tree_preview(&draft, TreeSlot::Detail(editing));
        let live_root = self.build_tree_preview(&draft, TreeSlot::Live);

        let stack = adw::ViewStack::new();
        stack.set_vexpand(true);
        stack.set_hexpand(true);
        stack.add_titled_with_icon(
            &mock_home(draft.home.feed_columns),
            Some("nav"),
            "导航栏",
            crate::icons::SIDEBAR,
        );
        stack.add_titled_with_icon(&detail_root, Some("detail"), "详情页", crate::icons::VIDEO);
        stack.add_titled_with_icon(&live_root, Some("live"), "直播页", crate::icons::LIVE_TV);

        let shell = gtk4::Box::new(side.shell_orientation(), 0);
        shell.add_css_class("card");
        shell.add_css_class("bilinux-mock-window");
        shell.set_overflow(gtk4::Overflow::Hidden);
        crate::widgets::page_chrome::apply_shell_side(&shell, side);
        shell.set_hexpand(true);
        shell.set_vexpand(true);
        if side.rail_first() {
            shell.append(&rail);
            shell.append(&stack);
        } else {
            shell.append(&stack);
            shell.append(&rail);
        }

        self.preview_frame.set_child(Some(&shell));
        self.bind_tab_stack(&stack, tab);
        self.update_selected_classes();
    }

    /// Mock preview of one tree; records its panels and splits under `slot`.
    fn build_tree_preview(self: &Rc<Self>, draft: &LayoutConfig, slot: TreeSlot) -> gtk4::Widget {
        let selected = self.state.borrow().selection_in(slot);
        let created = Rc::new(RefCell::new(HashMap::new()));
        let factory = MockFactory {
            selected: selected.panel(),
            on_select: self.select_cb(slot),
            created: Rc::clone(&created),
        };
        let built = layout_build::build(&draft.tree(slot).root, &factory, None);
        self.mock_panels.borrow_mut().insert(slot, created.take());
        self.paneds.borrow_mut().insert(slot, built.paneds.clone());
        self.wire_paneds(slot, &built.paneds);
        let header = mock_header_bar(match slot {
            TreeSlot::Detail(_) => "视频详情",
            TreeSlot::Live => "直播间",
        });
        crate::widgets::page_chrome::player_toolbar(&header, &built.root)
            .toolbar
            .upcast()
    }

    fn select_cb(self: &Rc<Self>, slot: TreeSlot) -> Rc<dyn Fn(PanelId)> {
        let this = Rc::downgrade(self);
        Rc::new(move |id| {
            if let Some(this) = this.upgrade() {
                this.select_item(slot, Selection::Panel(id));
            }
        })
    }

    fn bind_tab_stack(self: &Rc<Self>, stack: &adw::ViewStack, tab: Tab) {
        if let Some((old, id)) = self.tab_handler.borrow_mut().take() {
            old.disconnect(id);
        }
        self.switcher.set_stack(Some(stack));
        stack.set_visible_child_name(tab.name());
        fill_presets_menu(&self.presets_menu, tab);
        let this = Rc::downgrade(self);
        let id = stack.connect_notify_local(Some("visible-child-name"), move |stack, _| {
            let Some(this) = this.upgrade() else {
                return;
            };
            let next = Tab::from_name(stack.visible_child_name().as_deref());
            {
                let mut state = this.state.borrow_mut();
                if state.tab == next {
                    return;
                }
                state.tab = next;
            }
            fill_presets_menu(&this.presets_menu, next);
            this.rebuild_inspector();
        });
        *self.tab_handler.borrow_mut() = Some((stack.clone(), id));
    }

    fn wire_paneds(self: &Rc<Self>, slot: TreeSlot, paneds: &[(gtk4::Paned, NodePath)]) {
        for (paned, path) in paneds {
            let path = path.clone();

            let on_begin: Rc<dyn Fn()> = {
                let this = Rc::downgrade(self);

                Rc::new(move || {
                    if let Some(this) = this.upgrade() {
                        let draft = this.state.borrow().draft.clone();
                        *this.paned_before.borrow_mut() = Some(draft);
                    }
                })
            };
            let on_end: Rc<dyn Fn()> = {
                let this = Rc::downgrade(self);

                Rc::new(move || {
                    if let Some(this) = this.upgrade() {
                        this.commit_paned_drag();
                    }
                })
            };
            watch_paned_select(paned, path.clone(), {
                let this = Rc::downgrade(self);
                Rc::new(move |path| {
                    if let Some(this) = this.upgrade() {
                        this.select_item(slot, Selection::Split(path));
                    }
                })
            });
            let this = Rc::downgrade(self);
            let weak = paned.downgrade();
            let on_update: Rc<dyn Fn()> = Rc::new(move || {
                let (Some(p), Some(this)) = (weak.upgrade(), this.upgrade()) else {
                    return;
                };
                let Some(base) = layout_build::ratio_base(&p) else {
                    return;
                };
                if let Some(ratio) = crate::layout_fit::ratio_for_position(p.position(), base) {
                    this.set_ratio_live(slot, &path, ratio);
                }
            });
            watch_paned_drag(paned, &on_begin, &on_update, &on_end);
        }
    }

    fn set_ratio_live(&self, slot: TreeSlot, path: &[u8], ratio: f64) {
        let mut state = self.state.borrow_mut();
        if let Ok(next) = state.draft.map_tree(slot, |d| d.set_ratio(path, ratio)) {
            state.draft = next;
        }
    }

    fn commit_paned_drag(self: &Rc<Self>) {
        if self.paned_before.borrow().is_none() {
            return;
        }
        self.finish_pending_paned();
        self.sync_chrome();
        self.rebuild_inspector();
    }

    fn rebuild_inspector(self: &Rc<Self>) {
        let (tab, draft, slot, selected) = {
            let state = self.state.borrow();
            let slot = state.slot();
            (
                state.tab,
                state.draft.clone(),
                slot,
                state.selection_in(slot),
            )
        };
        let page = match tab {
            Tab::Nav => self.nav_inspector(&draft),
            Tab::Detail | Tab::Live => self.tree_inspector(&draft, slot, selected),
        };
        self.inspector_scroll.set_child(Some(&page));
    }

    fn nav_inspector(self: &Rc<Self>, draft: &LayoutConfig) -> gtk4::Widget {
        inspector_column(&[
            self.side_group(draft.nav.position).upcast(),
            self.nav_items_group(&draft.nav.items).upcast(),
        ])
    }

    fn side_group(self: &Rc<Self>, current: RailSide) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder().title("方位").build();
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        row.set_homogeneous(true);
        row.set_margin_top(6);
        row.set_margin_bottom(6);
        let mut leader: Option<gtk4::ToggleButton> = None;
        for (side, label, icon) in [
            (RailSide::Left, "左", crate::icons::CHEVRON_LEFT),
            (RailSide::Right, "右", crate::icons::CHEVRON_RIGHT),
            (RailSide::Top, "上", crate::icons::ARROW_UP),
            (RailSide::Bottom, "下", crate::icons::ARROW_DOWN),
        ] {
            let inner = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
            inner.set_halign(gtk4::Align::Center);
            inner.append(&gtk4::Image::from_icon_name(icon));
            inner.append(&gtk4::Label::new(Some(label)));
            let btn = gtk4::ToggleButton::new();
            btn.set_child(Some(&inner));
            btn.set_tooltip_text(Some(label));
            if let Some(leader) = &leader {
                btn.set_group(Some(leader));
            } else {
                leader = Some(btn.clone());
            }
            btn.set_active(side == current);
            let this = Rc::downgrade(self);
            btn.connect_toggled(move |btn| {
                if !btn.is_active() {
                    return;
                }
                let Some(this) = this.upgrade() else {
                    return;
                };
                this.apply(|cfg| {
                    let mut next = cfg.clone();
                    next.nav = next.nav.set_position(side);
                    Ok(next)
                });
            });
            row.append(&btn);
        }
        group.add(&row);
        group
    }

    fn nav_items_group(self: &Rc<Self>, items: &[layout_config::NavItem]) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder()
            .title("按钮")
            .description("「我的」与「设置」固定在末端、始终显示")
            .build();
        let n = items.len();
        for (i, item) in items.iter().enumerate() {
            group.add(&self.nav_item_row(*item, i, n));
        }
        group
    }

    fn nav_item_row(
        self: &Rc<Self>,
        item: layout_config::NavItem,
        index: usize,
        n: usize,
    ) -> adw::ActionRow {
        let row = adw::ActionRow::builder()
            .title(rail::nav_label(item.id))
            .build();
        row.add_prefix(&gtk4::Image::from_icon_name(rail::nav_icon_name(
            item.id, false,
        )));

        let switch = gtk4::Switch::builder()
            .valign(gtk4::Align::Center)
            .active(item.visible)
            .build();
        {
            let this = Rc::downgrade(self);
            let id = item.id;
            switch.connect_state_set(move |_, on| {
                if let Some(this) = this.upgrade() {
                    this.apply(|cfg| {
                        let mut next = cfg.clone();
                        next.nav = next.nav.set_visible(id, on)?;
                        Ok(next)
                    });
                }
                glib::Propagation::Stop
            });
        }
        row.add_suffix(&switch);

        let up = gtk4::Button::from_icon_name(crate::icons::ARROW_UP);
        up.add_css_class("flat");
        up.set_valign(gtk4::Align::Center);
        up.set_sensitive(index > 0);
        {
            let this = Rc::downgrade(self);
            up.connect_clicked(move |_| {
                if index == 0 {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.apply(|cfg| {
                        let mut next = cfg.clone();
                        next.nav = next.nav.move_item(index, index - 1)?;
                        Ok(next)
                    });
                }
            });
        }
        let down = gtk4::Button::from_icon_name(crate::icons::ARROW_DOWN);
        down.add_css_class("flat");
        down.set_valign(gtk4::Align::Center);
        down.set_sensitive(index + 1 < n);
        {
            let this = Rc::downgrade(self);
            down.connect_clicked(move |_| {
                if index + 1 >= n {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.apply(|cfg| {
                        let mut next = cfg.clone();
                        next.nav = next.nav.move_item(index, index + 1)?;
                        Ok(next)
                    });
                }
            });
        }
        row.add_suffix(&up);
        row.add_suffix(&down);

        let source = gtk4::DragSource::new();
        source.set_actions(gdk::DragAction::MOVE);
        let id_str = item.id.id();
        source.connect_prepare(move |_, _, _| {
            Some(gdk::ContentProvider::for_value(&id_str.to_value()))
        });
        row.add_controller(source);

        let drop = gtk4::DropTarget::new(String::static_type(), gdk::DragAction::MOVE);
        let this = Rc::downgrade(self);
        let to_id = item.id;
        drop.connect_drop(move |_, value, _, _| {
            let from = value
                .get::<String>()
                .ok()
                .or_else(|| value.get::<glib::GString>().ok().map(|s| s.to_string()));
            let Some(from) = from else {
                return false;
            };
            let Some(from_id) = NavId::from_id(&from) else {
                return false;
            };
            if from_id == to_id {
                return true;
            }
            let Some(this) = this.upgrade() else {
                return false;
            };
            this.apply(|cfg| {
                let from = cfg
                    .nav
                    .items
                    .iter()
                    .position(|it| it.id == from_id)
                    .ok_or(EditError::NavItemNotFound)?;
                let to = cfg
                    .nav
                    .items
                    .iter()
                    .position(|it| it.id == to_id)
                    .ok_or(EditError::NavItemNotFound)?;
                let mut next = cfg.clone();
                next.nav = next.nav.move_item(from, to)?;
                Ok(next)
            });
            true
        });
        row.add_controller(drop);
        row
    }

    fn tree_inspector(
        self: &Rc<Self>,
        draft: &LayoutConfig,
        slot: TreeSlot,
        selected: Selection,
    ) -> gtk4::Widget {
        let detail = draft.tree(slot);
        let selected_group = match selected {
            Selection::None => {
                let group = adw::PreferencesGroup::new();
                group.add(
                    &gtk4::Label::builder()
                        .label("点击预览中的面板或分割条，开始调整")
                        .wrap(true)
                        .margin_top(12)
                        .margin_bottom(12)
                        .css_classes(["dim-label"])
                        .build(),
                );
                group
            }
            Selection::Panel(id) => self.selected_panel_group(detail, slot, id),
            Selection::Split(path) => self.selected_split_group(detail, slot, path),
        };
        let mut groups: Vec<gtk4::Widget> = Vec::new();
        // The live page has a single tree: no orientation toggle.
        if let TreeSlot::Detail(kind) = slot {
            groups.push(self.kind_group(kind).upcast());
        }
        groups.push(selected_group.upcast());
        groups.push(unused_group(detail, slot).upcast());
        inspector_column(&groups)
    }

    fn kind_group(self: &Rc<Self>, current: DetailKind) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder().title("画面方向").build();
        let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        row.set_homogeneous(true);
        row.set_margin_top(6);
        row.set_margin_bottom(6);
        let landscape = gtk4::ToggleButton::with_label("横屏");
        let portrait = gtk4::ToggleButton::with_label("竖屏");
        portrait.set_group(Some(&landscape));
        landscape.set_active(current == DetailKind::Landscape);
        portrait.set_active(current == DetailKind::Portrait);
        {
            let this = Rc::downgrade(self);
            landscape.connect_toggled(move |btn| {
                if !btn.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.set_editing(DetailKind::Landscape);
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            portrait.connect_toggled(move |btn| {
                if !btn.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    this.set_editing(DetailKind::Portrait);
                }
            });
        }
        row.append(&landscape);
        row.append(&portrait);
        group.add(&row);
        group
    }

    fn selected_split_group(
        self: &Rc<Self>,
        detail: &DetailLayout,
        slot: TreeSlot,
        path: NodePath,
    ) -> adw::PreferencesGroup {
        let (orientation, ratio) = detail
            .split_at(&path)
            .unwrap_or((Orientation::Horizontal, 0.5));
        let title = match orientation {
            Orientation::Horizontal => "左右分割",
            Orientation::Vertical => "上下分割",
        };
        let group = adw::PreferencesGroup::builder().title(title).build();
        group.add(&self.add_panel_row(detail, slot, AddHost::Split(path.clone())));
        group.add(&self.split_controls(slot, path, orientation, ratio));
        group
    }

    fn selected_panel_group(
        self: &Rc<Self>,
        detail: &DetailLayout,
        slot: TreeSlot,
        id: PanelId,
    ) -> adw::PreferencesGroup {
        let group = adw::PreferencesGroup::builder().title(id.title()).build();

        let del = gtk4::Button::builder()
            .label("删除")
            .css_classes(["flat", crate::theme::DESTRUCTIVE_LABEL])
            .halign(gtk4::Align::Start)
            .sensitive(id != PanelId::Video)
            .build();
        if id == PanelId::Video {
            del.set_tooltip_text(Some("视频面板不能删除"));
        } else {
            let this = Rc::downgrade(self);
            del.connect_clicked(move |_| {
                if let Some(this) = this.upgrade() {
                    this.apply_tree(move |d| d.remove_panel(id));
                }
            });
        }
        group.add(&del);
        group.add(&self.add_panel_row(detail, slot, AddHost::Panel(id)));
        group.add(&self.swap_row(detail, id));
        if let Some((path, orientation, ratio)) = detail.parent_split(id) {
            group.add(&self.select_split_row(slot, path.clone()));
            group.add(&self.split_controls(slot, path, orientation, ratio));
        }
        group
    }

    fn select_split_row(self: &Rc<Self>, slot: TreeSlot, path: NodePath) -> gtk4::Widget {
        let btn = gtk4::Button::builder()
            .label("选中所在分割")
            .halign(gtk4::Align::Start)
            .css_classes(["flat"])
            .build();
        let this = Rc::downgrade(self);
        btn.connect_clicked(move |_| {
            if let Some(this) = this.upgrade() {
                this.select_item(slot, Selection::Split(path.clone()));
            }
        });
        btn.upcast()
    }

    fn add_panel_row(
        self: &Rc<Self>,
        detail: &DetailLayout,
        slot: TreeSlot,
        target: AddHost,
    ) -> gtk4::Widget {
        let unused = detail.unused_panels(slot);
        let btn = gtk4::MenuButton::builder()
            .label("添加面板到…")
            .halign(gtk4::Align::Start)
            .sensitive(!unused.is_empty())
            .build();
        if unused.is_empty() {
            return btn.upcast();
        }
        let pop = gtk4::Popover::builder().has_arrow(false).build();
        let col = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        col.set_margin_start(8);
        col.set_margin_end(8);
        col.set_margin_top(8);
        col.set_margin_bottom(8);
        for panel in unused {
            col.append(
                &gtk4::Label::builder()
                    .label(panel.title())
                    .xalign(0.0)
                    .build(),
            );
            let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
            for (placement, label) in [
                (Placement::Left, "左"),
                (Placement::Right, "右"),
                (Placement::Top, "上"),
                (Placement::Bottom, "下"),
                (Placement::IntoTabs, "并入标签页"),
            ] {
                let place = gtk4::Button::with_label(label);
                let illegal = match &target {
                    AddHost::Panel(PanelId::Video) if placement == Placement::IntoTabs => true,
                    AddHost::Split(_) if placement == Placement::IntoTabs => true,
                    _ => false,
                };
                place.set_sensitive(!illegal);
                if illegal {
                    let tip = match &target {
                        AddHost::Split(_) => "左右或上下两块区域不能一起并入标签页",
                        _ => "视频不能并入标签页",
                    };
                    place.set_tooltip_text(Some(tip));
                }
                let this = Rc::downgrade(self);
                let popover = pop.clone();
                let host = target.clone();
                place.connect_clicked(move |_| {
                    popover.popdown();
                    if let Some(this) = this.upgrade() {
                        this.apply_tree({
                            let host = host.clone();
                            move |d| match &host {
                                AddHost::Panel(id) => d.add_panel(panel, *id, placement),
                                AddHost::Split(path) => d.add_panel_at(panel, path, placement),
                            }
                        });
                    }
                });
                row.append(&place);
            }
            col.append(&row);
        }
        pop.set_child(Some(&col));
        btn.set_popover(Some(&pop));
        btn.upcast()
    }

    fn swap_row(self: &Rc<Self>, detail: &DetailLayout, id: PanelId) -> gtk4::Widget {
        let others: Vec<PanelId> = detail.panels().into_iter().filter(|p| *p != id).collect();
        let btn = gtk4::MenuButton::builder()
            .label("与…交换")
            .halign(gtk4::Align::Start)
            .sensitive(!others.is_empty())
            .build();
        if others.is_empty() {
            return btn.upcast();
        }
        let col = crate::widgets::popup_menu::body();
        let pop = crate::widgets::popup_menu::popover(&col);
        for other in others {
            let item = crate::widgets::popup_menu::text_button(other.title());
            let this = Rc::downgrade(self);
            let popover = pop.downgrade();
            item.connect_clicked(move |_| {
                if let Some(popover) = popover.upgrade() {
                    popover.popdown();
                }
                if let Some(this) = this.upgrade() {
                    this.apply_tree(move |d| d.swap_panels(id, other));
                }
            });
            col.append(&item);
        }
        btn.set_popover(Some(&pop));
        btn.upcast()
    }

    fn split_controls(
        self: &Rc<Self>,
        slot: TreeSlot,
        path: NodePath,
        orientation: Orientation,
        ratio: f64,
    ) -> gtk4::Widget {
        let col = gtk4::Box::new(gtk4::Orientation::Vertical, 8);
        col.set_margin_top(8);
        let dir_row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
        let horiz = gtk4::ToggleButton::with_label("左右");
        let vert = gtk4::ToggleButton::with_label("上下");
        vert.set_group(Some(&horiz));
        horiz.set_active(orientation == Orientation::Horizontal);
        vert.set_active(orientation == Orientation::Vertical);
        {
            let this = Rc::downgrade(self);
            let path = path.clone();
            horiz.connect_toggled(move |btn| {
                if !btn.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    let path = path.clone();
                    this.apply_tree(move |d| d.set_orientation(&path, Orientation::Horizontal));
                }
            });
        }
        {
            let this = Rc::downgrade(self);
            let path = path.clone();
            vert.connect_toggled(move |btn| {
                if !btn.is_active() {
                    return;
                }
                if let Some(this) = this.upgrade() {
                    let path = path.clone();
                    this.apply_tree(move |d| d.set_orientation(&path, Orientation::Vertical));
                }
            });
        }
        dir_row.append(&horiz);
        dir_row.append(&vert);
        col.append(&dir_row);

        let min_pct = RATIO_MIN * 100.0;
        let max_pct = RATIO_MAX * 100.0;
        let scale = gtk4::Scale::with_range(gtk4::Orientation::Horizontal, min_pct, max_pct, 1.0);
        scale.set_value((ratio * 100.0).round().clamp(min_pct, max_pct));
        scale.set_draw_value(true);
        scale.set_hexpand(true);
        scale.set_format_value_func(|_, v| format!("{v:.0}%"));
        {
            let this = Rc::downgrade(self);
            let path = path.clone();
            scale.connect_change_value(move |_, _, value| {
                if let Some(this) = this.upgrade() {
                    if this.ratio_before.borrow().is_none() {
                        let draft = this.state.borrow().draft.clone();
                        *this.ratio_before.borrow_mut() = Some(draft);
                    }
                    let ratio = (value / 100.0).clamp(RATIO_MIN, RATIO_MAX);
                    this.set_ratio_live(slot, &path, ratio);
                    this.apply_ratio_to_paned(slot, &path, ratio);
                    this.sync_chrome();
                }
                glib::Propagation::Proceed
            });
        }
        {
            let this = Rc::downgrade(self);
            let click = gtk4::GestureClick::new();
            click.connect_released(move |_, _, _, _| {
                if let Some(this) = this.upgrade() {
                    this.commit_ratio_drag();
                }
            });
            scale.add_controller(click);
        }
        col.append(&scale);
        col.upcast()
    }

    fn apply_ratio_to_paned(&self, slot: TreeSlot, path: &[u8], ratio: f64) {
        let paneds = self.paneds.borrow();
        let Some(paneds) = paneds.get(&slot) else {
            return;
        };
        for (paned, p) in paneds {
            if p.as_slice() != path {
                continue;
            }
            if let Some((_, pos)) = layout_build::ratio_position(paned, ratio) {
                paned.set_position(pos);
            }
        }
    }

    fn commit_ratio_drag(self: &Rc<Self>) {
        if self.ratio_before.borrow().is_none() {
            return;
        }
        self.finish_pending_ratio();
        self.sync_chrome();
    }
}

fn inspector_column(groups: &[gtk4::Widget]) -> gtk4::Widget {
    let column = gtk4::Box::new(gtk4::Orientation::Vertical, 24);
    column.set_margin_start(8);
    column.set_margin_end(8);
    column.set_margin_top(8);
    column.set_margin_bottom(8);
    for group in groups {
        column.append(group);
    }
    column.upcast()
}

/// Presets for the tree the tab edits: live presets on the live tab,
/// detail presets otherwise (the nav tab keeps loading into the detail tree).
fn fill_presets_menu(menu: &gio::Menu, tab: Tab) {
    menu.remove_all();
    let (action, names): (&str, Vec<&str>) = match tab {
        Tab::Live => (
            "editor.load-live-preset",
            layout_config::live_presets()
                .iter()
                .map(|(n, _)| *n)
                .collect(),
        ),
        Tab::Nav | Tab::Detail => (
            "editor.load-preset",
            layout_config::presets().iter().map(|(n, _)| *n).collect(),
        ),
    };
    for (i, name) in names.into_iter().enumerate() {
        let item = gio::MenuItem::new(Some(name), None);
        item.set_action_and_target_value(Some(action), Some(&glib::Variant::from(i as i32)));
        menu.append_item(&item);
    }
}

fn unused_group(detail: &DetailLayout, slot: TreeSlot) -> adw::PreferencesGroup {
    let unused = detail.unused_panels(slot);
    let group = adw::PreferencesGroup::builder()
        .title("未使用的面板")
        .build();
    if unused.is_empty() {
        group.add(
            &gtk4::Label::builder()
                .label("所有面板都已使用")
                .margin_top(8)
                .margin_bottom(8)
                .css_classes(["dim-label"])
                .build(),
        );
    } else {
        for id in unused {
            group.add(
                &adw::ActionRow::builder()
                    .title(id.title())
                    .subtitle("先选中面板，再点「添加面板到…」")
                    .build(),
            );
        }
    }
    group
}

fn mock_home(feed_columns: u8) -> gtk4::Widget {
    let flow = gtk4::FlowBox::new();
    flow.set_max_children_per_line(u32::from(feed_columns.max(1)));
    flow.set_min_children_per_line(1);
    flow.set_selection_mode(gtk4::SelectionMode::None);
    flow.set_homogeneous(true);
    flow.set_column_spacing(8);
    flow.set_row_spacing(8);
    flow.set_vexpand(true);
    flow.set_hexpand(true);
    for _ in 0..12 {
        let card = gtk4::Box::new(gtk4::Orientation::Vertical, 6);
        card.add_css_class("card");
        card.set_width_request(MOCK_CARD_MIN);
        let thumb = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        thumb.add_css_class("bilinux-mock-video");
        thumb.set_size_request(MOCK_CARD_MIN, 45);
        thumb.set_hexpand(true);
        card.append(&thumb);
        let line = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        line.set_height_request(16);
        card.append(&line);
        flow.insert(&card, -1);
    }
    let scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Never)
        .vexpand(true)
        .hexpand(true)
        .child(&flow)
        .build();
    crate::widgets::smooth_scroll::install(&scroll);
    let mock_header = mock_header_bar("首页");
    crate::widgets::page_chrome::page_toolbar(&mock_header, &[], scroll.upcast_ref()).upcast()
}

/// Preview-only header bar (never bound to `ShellChromeState`, so real window
/// buttons never appear inside the layout editor preview).
fn mock_header_bar(title: &str) -> adw::HeaderBar {
    adw::HeaderBar::builder()
        .show_start_title_buttons(false)
        .show_end_title_buttons(false)
        .show_back_button(false)
        .can_target(false)
        .title_widget(&gtk4::Label::new(Some(title)))
        .build()
}

fn sanitize_selection(state: &mut EditorState) {
    let tree = state.draft.tree(state.selected_slot);
    let clear = match &state.selected {
        Selection::None => false,
        Selection::Panel(id) => !tree.contains(*id),
        Selection::Split(path) => tree.split_at(path).is_none(),
    };
    if clear {
        state.selected = Selection::None;
    }
}

fn push_undo(stack: &mut Vec<LayoutConfig>, cfg: LayoutConfig) {
    stack.push(cfg);
    while stack.len() > UNDO_LIMIT {
        stack.remove(0);
    }
}

fn save_error_msg(kind: std::io::ErrorKind) -> &'static str {
    match kind {
        std::io::ErrorKind::PermissionDenied => "无法保存布局，请检查文件的写入权限",
        std::io::ErrorKind::StorageFull => "无法保存布局，存储空间已满，请清理后重试",
        _ => "暂时无法保存布局，请稍后重试",
    }
}

fn edit_msg(err: EditError) -> String {
    match err {
        EditError::CannotHideSettings => "这个导航按钮会一直显示，不能隐藏".into(),
        EditError::CannotRemoveVideo => "视频面板不能删除".into(),
        EditError::CannotPlaceVideoInTabs => "视频不能并入标签页".into(),
        EditError::PanelAlreadyPresent => "布局里已经有这个面板了".into(),
        EditError::PanelNotFound => "找不到这个面板，请重新选择".into(),
        EditError::TargetNotFound => "找不到要放置的位置，请重新选择".into(),
        EditError::WouldBreakInvariant => "这样无法摆放面板，请换个位置试试".into(),
        EditError::IndexOutOfRange | EditError::NavItemNotFound => {
            "找不到这个按钮，请重新选择".into()
        }
        EditError::InvalidPath | EditError::NotASplit | EditError::NotTabs => {
            "找不到要调整的区域，请重新选择".into()
        }
    }
}

fn watch_paned_select(paned: &gtk4::Paned, path: NodePath, on_select: Rc<dyn Fn(NodePath)>) {
    let attach = {
        let on_select = Rc::clone(&on_select);
        let path = path.clone();
        move |handle: &gtk4::Widget| {
            let click = gtk4::GestureClick::new();
            let on_select = Rc::clone(&on_select);
            let path = path.clone();
            click.connect_released(move |_, n_press, _, _| {
                if n_press == 1 {
                    on_select(path.clone());
                }
            });
            handle.add_controller(click);
        }
    };
    if let Some(handle) = paned_handle(paned) {
        attach(&handle);
        return;
    }
    let paned = paned.clone();
    paned.connect_realize(move |p| {
        if let Some(handle) = paned_handle(p) {
            attach(&handle);
        }
    });
}

fn watch_paned_drag(
    paned: &gtk4::Paned,
    begin: &Rc<dyn Fn()>,
    update: &Rc<dyn Fn()>,
    end: &Rc<dyn Fn()>,
) {
    let mut gestures = layout_build::paned_drag_gestures(paned);
    if gestures.is_empty()
        && let Some(handle) = paned_handle(paned)
    {
        let list = handle.observe_controllers();
        gestures = (0..list.n_items())
            .filter_map(|i| list.item(i)?.downcast::<gtk4::GestureDrag>().ok())
            .collect();
        if gestures.is_empty() {
            let drag = gtk4::GestureDrag::new();
            handle.add_controller(drag.clone());
            gestures.push(drag);
        }
    }
    for drag in gestures {
        watch_existing_drag(&drag, begin.clone(), update.clone(), end.clone());
    }
}

fn watch_existing_drag(
    drag: &gtk4::GestureDrag,
    begin: Rc<dyn Fn()>,
    update: Rc<dyn Fn()>,
    end: Rc<dyn Fn()>,
) {
    // Read only recognized updates, after GtkPaned moved its handle.
    // A denied press can emit a nested end before our begin handler.
    let active = Rc::new(Cell::new(false));
    drag.connect_drag_update({
        let active = active.clone();
        move |g, _, _| {
            if !layout_build::drag_recognized(g) {
                return;
            }
            if !active.replace(true) {
                begin();
            }
            update();
        }
    });
    drag.connect_drag_end(move |_, _, _| {
        if active.replace(false) {
            end();
        }
    });
}

fn paned_handle(paned: &gtk4::Paned) -> Option<gtk4::Widget> {
    let start = paned.start_child();
    let end = paned.end_child();
    let mut child = paned.first_child();
    while let Some(node) = child {
        child = node.next_sibling();
        if start.as_ref() == Some(&node) || end.as_ref() == Some(&node) {
            continue;
        }
        return Some(node);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pages::settings::tests::{isolate_widget_test, settle};

    #[test]
    fn save_errors_offer_readable_guidance() {
        for (kind, expected) in [
            (std::io::ErrorKind::PermissionDenied, "写入权限"),
            (std::io::ErrorKind::StorageFull, "存储空间已满"),
            (std::io::ErrorKind::Other, "稍后重试"),
        ] {
            assert!(save_error_msg(kind).contains(expected));
        }
    }

    #[test]
    #[ignore = "isolated Xvfb + xdotool"]
    fn preview_ignores_denied_clicks() {
        if isolate_widget_test("pages::layout_editor::tests::preview_ignores_denied_clicks") {
            return;
        }
        adw::init().unwrap();
        let p = gtk4::Paned::new(gtk4::Orientation::Horizontal);
        let btn = gtk4::Button::new();
        p.set_start_child(Some(&btn));
        let end = gtk4::Button::new();
        end.set_width_request(180);
        p.set_end_child(Some(&end));
        p.set_shrink_end_child(false);
        p.set_position(320);
        let window = gtk4::Window::builder()
            .default_width(800)
            .default_height(500)
            .child(&p)
            .build();
        let active = Rc::new(Cell::new(false));
        let begin: Rc<dyn Fn()> = {
            let a = active.clone();
            Rc::new(move || a.set(true))
        };
        let finish: Rc<dyn Fn()> = {
            let a = active.clone();
            Rc::new(move || a.set(false))
        };
        watch_paned_drag(&p, &begin, &begin, &finish);
        window.present();
        settle(150);
        assert!(
            std::process::Command::new("xdotool")
                .args(["mousemove", "110", "110", "click", "1"])
                .status()
                .unwrap()
                .success()
        );
        settle(100);
        assert!(!active.get());
        let base = layout_build::ratio_base(&p).unwrap();
        assert!(base > p.max_position());
        assert_eq!(
            layout_build::ratio_position(&p, 0.5).unwrap().1,
            crate::layout_fit::position_for_ratio(0.5, base)
        );
        assert_eq!(
            layout_build::ratio_position(&p, 0.98).unwrap().1,
            p.max_position()
        );
        window.close();
    }
}
