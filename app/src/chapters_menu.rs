//! Video chapters OSD menu button and thumbnail popover (zero animations).
//! Shared by the bottom OSD bar (`Wide`/`TwoRow`) and the `MoreMenu` subpage
//! (`Compact`/`Narrow`).

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::VideoChapter;
use gtk4::{pango, prelude::*};

use crate::cover_cache::CoverCache;
use crate::osd;
use crate::widgets::cover_picture::CoverPicture;

pub(crate) const THUMB_W: i32 = 80;
pub(crate) const THUMB_H: i32 = 45;
pub(crate) const THUMB_RADIUS: f32 = 6.0;

pub(crate) type ChapterSlot = (Rc<RefCell<Option<String>>>, CoverPicture);

/// Clear every in-flight `CoverCache` slot and drop decoded textures so closed
/// popovers release GPU memory and cancel pending deliveries immediately.
pub(crate) fn clear_chapter_slots(slots: &mut Vec<ChapterSlot>) {
    for (slot, thumb) in slots.drain(..) {
        *slot.borrow_mut() = None;
        thumb.set_texture(None);
    }
}

pub struct ChaptersMenu {
    pub button: gtk4::MenuButton,
    button_label: gtk4::Label,
    popover: gtk4::Popover,
    list: gtk4::Box,
    cache: RefCell<Option<Rc<CoverCache>>>,
    chapters: RefCell<Vec<VideoChapter>>,
    rows: RefCell<Vec<(gtk4::ToggleButton, gtk4::Image)>>,
    open_slots: RefCell<Vec<ChapterSlot>>,
    active_index: Cell<Option<usize>>,
    collapsed: Cell<bool>,
    on_seek: Rc<dyn Fn(f64)>,
}

impl ChaptersMenu {
    pub fn new(on_seek: Rc<dyn Fn(f64)>, on_hold: impl Fn(bool) + 'static) -> Rc<Self> {
        let button_label = gtk4::Label::builder()
            .label("章节")
            .single_line_mode(true)
            .ellipsize(pango::EllipsizeMode::End)
            .max_width_chars(14)
            .build();
        let button_content = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .build();
        button_content.append(&gtk4::Image::from_icon_name(crate::icons::CHAPTERS));
        button_content.append(&button_label);

        let list = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::Automatic)
            .propagate_natural_height(true)
            .max_content_height(360)
            .child(&list)
            .build();
        let host = crate::controls::popover_focus_host(&scroll);
        let popover = gtk4::Popover::builder()
            .child(&host)
            .focusable(false)
            .autohide(true)
            .has_arrow(false)
            .width_request(320)
            .css_classes(["bilinux-osd-popover", "bilinux-osd-chapters-popover"])
            .build();
        popover.set_offset(0, -6);
        popover.connect_unmap(crate::controls::release_popover_focus);

        let button = gtk4::MenuButton::builder()
            .child(&button_content)
            .direction(gtk4::ArrowType::Up)
            .focusable(false)
            .has_frame(false)
            .popover(&popover)
            .visible(false)
            .css_classes(["bilinux-osd-val", "bilinux-osd-chapters"])
            .build();
        crate::osd_more::gate_menu_button(&button);

        let this = Rc::new(Self {
            button,
            button_label,
            popover: popover.clone(),
            list,
            cache: RefCell::new(None),
            chapters: RefCell::new(Vec::new()),
            rows: RefCell::new(Vec::new()),
            open_slots: RefCell::new(Vec::new()),
            active_index: Cell::new(None),
            collapsed: Cell::new(false),
            on_seek,
        });

        let on_hold: Rc<dyn Fn(bool)> = Rc::new(on_hold);
        {
            let weak = Rc::downgrade(&this);
            let hold = Rc::clone(&on_hold);
            popover.connect_show(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.populate_popover();
                    this.button.add_css_class("bilinux-osd-open");
                    hold(true);
                }
            });
        }
        {
            let weak = Rc::downgrade(&this);
            popover.connect_closed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.clear_popover();
                    this.button.remove_css_class("bilinux-osd-open");
                    on_hold(false);
                }
            });
        }
        this
    }

    pub fn set_cache(&self, cache: Rc<CoverCache>) {
        *self.cache.borrow_mut() = Some(cache);
    }

    pub fn set_chapters(&self, chapters: Vec<VideoChapter>) {
        self.popdown();
        self.clear_popover();
        let changed = *self.chapters.borrow() != chapters;
        if changed {
            *self.chapters.borrow_mut() = chapters;
            self.active_index.set(None);
        }
        self.sync_button_text();
        self.sync_visibility();
    }

    pub fn has_chapters(&self) -> bool {
        !self.chapters.borrow().is_empty()
    }

    pub fn set_collapsed(&self, collapsed: bool) {
        self.collapsed.set(collapsed);
        if collapsed {
            self.popdown();
        }
        self.sync_visibility();
    }

    pub fn set_active_pos(&self, pos_s: f64) {
        let next = osd::active_chapter_index(&self.chapters.borrow(), pos_s);
        if self.active_index.replace(next) == next {
            return;
        }
        self.sync_button_text();
        if self.popover.is_visible() {
            self.sync_row_highlight();
        }
    }

    pub fn summary_text(&self) -> String {
        let chapters = self.chapters.borrow();
        if chapters.is_empty() {
            return String::new();
        }
        if let Some(idx) = self.active_index.get()
            && let Some(ch) = chapters.get(idx)
        {
            return ch.title.clone();
        }
        format!("共 {} 章", chapters.len())
    }

    /// Populate any container (the bar popover or the `MoreMenu` subpage) with
    /// chapter rows and start no-fade async thumbnail loads on demand.
    pub(crate) fn populate_into(
        self: &Rc<Self>,
        list_box: &gtk4::Box,
        on_picked: Rc<dyn Fn(f64)>,
        slots: &mut Vec<ChapterSlot>,
    ) -> Vec<(gtk4::ToggleButton, gtk4::Image)> {
        while let Some(child) = list_box.first_child() {
            list_box.remove(&child);
        }
        clear_chapter_slots(slots);
        let chapters = self.chapters.borrow().clone();
        let active = self.active_index.get();
        let cache = self.cache.borrow().clone();
        let mut built = Vec::with_capacity(chapters.len());
        for (idx, ch) in chapters.iter().enumerate() {
            let content = gtk4::Box::new(gtk4::Orientation::Horizontal, 10);
            content.set_valign(gtk4::Align::Center);
            if !ch.img_url.is_empty()
                && let Some(cache) = &cache
            {
                let thumb = CoverPicture::new();
                thumb.set_fixed_size(THUMB_W, THUMB_H);
                thumb.set_radius(THUMB_RADIUS);
                thumb.add_css_class("bilinux-osd-chapter-thumb");
                let slot = Rc::new(RefCell::new(None));
                let weak_thumb = thumb.downgrade();
                cache.request_picture_no_fade(&thumb, &slot, &ch.img_url, THUMB_W, move || {
                    if let Some(thumb) = weak_thumb.upgrade() {
                        thumb.set_visible(false);
                    }
                });
                content.append(&thumb);
                slots.push((slot, thumb));
            }
            let text_col = gtk4::Box::new(gtk4::Orientation::Vertical, 2);
            text_col.set_hexpand(true);
            text_col.set_valign(gtk4::Align::Center);
            text_col.append(
                &gtk4::Label::builder()
                    .label(&ch.title)
                    .xalign(0.0)
                    .wrap(true)
                    .wrap_mode(pango::WrapMode::WordChar)
                    .lines(2)
                    .ellipsize(pango::EllipsizeMode::End)
                    .build(),
            );
            text_col.append(
                &gtk4::Label::builder()
                    .label(osd::format_time(ch.from_s as f64))
                    .xalign(0.0)
                    .css_classes(["bilinux-osd-dim", "bilinux-osd-time"])
                    .build(),
            );
            content.append(&text_col);

            let check = gtk4::Image::builder()
                .pixel_size(16)
                .width_request(16)
                .build();
            let is_active = active == Some(idx);
            if is_active {
                check.set_icon_name(Some(crate::icons::CHECK));
            }
            content.append(&check);

            let row = gtk4::ToggleButton::builder()
                .child(&content)
                .can_focus(false)
                .focusable(false)
                .focus_on_click(false)
                .css_classes(["bilinux-osd-item", "bilinux-osd-chapter-row"])
                .build();
            row.set_active(is_active);
            let on_picked = Rc::clone(&on_picked);
            let from_s = ch.from_s as f64;
            row.connect_clicked(move |_| {
                on_picked(from_s);
            });
            list_box.append(&row);
            built.push((row, check));
        }
        built
    }

    pub(crate) fn seek_to(&self, from_s: f64) {
        (self.on_seek)(from_s);
    }

    fn populate_popover(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let on_picked: Rc<dyn Fn(f64)> = Rc::new(move |from_s| {
            if let Some(this) = weak.upgrade() {
                this.popdown();
                this.seek_to(from_s);
            }
        });
        let mut slots = self.open_slots.borrow_mut();
        let rows = self.populate_into(&self.list, on_picked, &mut slots);
        drop(slots);
        *self.rows.borrow_mut() = rows;
    }

    fn clear_popover(&self) {
        clear_chapter_slots(&mut self.open_slots.borrow_mut());
        self.rows.borrow_mut().clear();
        while let Some(child) = self.list.first_child() {
            self.list.remove(&child);
        }
    }

    fn sync_row_highlight(&self) {
        let active = self.active_index.get();
        for (idx, (row, check)) in self.rows.borrow().iter().enumerate() {
            let on = active == Some(idx);
            if row.is_active() != on {
                row.set_active(on);
            }
            let icon = on.then_some(crate::icons::CHECK);
            if check.icon_name().as_deref() != icon {
                check.set_icon_name(icon);
            }
        }
    }

    fn sync_button_text(&self) {
        let chapters = self.chapters.borrow();
        let (label, tip) = if let Some(idx) = self.active_index.get()
            && let Some(ch) = chapters.get(idx)
        {
            (
                ch.title.clone(),
                format!("{}（共 {} 章）", ch.title, chapters.len()),
            )
        } else if chapters.is_empty() {
            ("章节".to_owned(), "视频章节".to_owned())
        } else {
            (
                "章节".to_owned(),
                format!("视频章节（共 {} 章）", chapters.len()),
            )
        };
        if self.button_label.label().as_str() != label {
            self.button_label.set_label(&label);
        }
        if self.button.tooltip_text().as_deref() != Some(tip.as_str()) {
            self.button.set_tooltip_text(Some(&tip));
        }
    }

    fn sync_visibility(&self) {
        let visible = !self.collapsed.get() && !self.chapters.borrow().is_empty();
        if self.button.get_visible() != visible {
            self.button.set_visible(visible);
        }
    }

    pub fn popdown(&self) {
        self.popover.popdown();
    }

    pub fn is_open(&self) -> bool {
        self.popover.is_visible()
    }

    pub fn set_label_max_chars(&self, chars: i32) {
        if self.button_label.max_width_chars() != chars {
            self.button_label.set_max_width_chars(chars);
        }
    }

    pub fn teardown(&self) {
        self.popdown();
        self.clear_popover();
        *self.cache.borrow_mut() = None;
        self.button.set_popover(None::<&gtk4::Popover>);
        self.popover.set_child(None::<&gtk4::Widget>);
    }

    #[cfg(test)]
    pub(crate) fn test_label(&self) -> String {
        self.button_label.label().to_string()
    }

    #[cfg(test)]
    pub(crate) fn test_open_slot_count(&self) -> usize {
        self.open_slots.borrow().len()
    }

    #[cfg(test)]
    pub(crate) fn test_click_row(&self, idx: usize) {
        let row = self.rows.borrow()[idx].0.clone();
        row.emit_clicked();
    }

    #[cfg(test)]
    pub(crate) fn test_row_thumb(&self, idx: usize) -> Option<CoverPicture> {
        self.rows
            .borrow()
            .get(idx)
            .and_then(|(row, _)| row.child().and_downcast::<gtk4::Box>())
            .and_then(|b| b.first_child())
            .and_then(|w| w.downcast::<CoverPicture>().ok())
    }

    #[cfg(test)]
    pub(crate) fn test_row_slot(&self, idx: usize) -> Option<Rc<RefCell<Option<String>>>> {
        self.open_slots.borrow().get(idx).map(|(s, _)| Rc::clone(s))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vod::playback::tests::LocalMock;

    fn sample_chapters(img: &str) -> Vec<VideoChapter> {
        vec![
            VideoChapter {
                from_s: 0,
                to_s: 30,
                title: "序章".into(),
                img_url: img.to_owned(),
                kind: 2,
            },
            VideoChapter {
                from_s: 30,
                to_s: 90,
                title: "纯文字章".into(),
                img_url: String::new(),
                kind: 2,
            },
        ]
    }

    #[test]
    #[ignore = "needs Xvfb + GDK_BACKEND=x11"]
    fn chapters_menu_popover_fallback_seek_and_cleanup() {
        gtk4::test_synced(|| {
            gtk4::init().expect("display");
            crate::icons::install();
            let server = LocalMock::new(vec![]);
            let cache = CoverCache::new(server.client());
            let seeked = Rc::new(RefCell::new(Vec::<f64>::new()));
            let holds = Rc::new(Cell::new(0i32));
            let s_cb = Rc::clone(&seeked);
            let h_cb = Rc::clone(&holds);
            let menu = ChaptersMenu::new(Rc::new(move |t| s_cb.borrow_mut().push(t)), move |on| {
                h_cb.set(h_cb.get() + if on { 1 } else { -1 })
            });
            menu.set_cache(cache);

            let win = gtk4::Window::builder().child(&menu.button).build();
            crate::app_window::reset_stale_focus_chain(&win);
            win.present();
            while gtk4::glib::MainContext::default().iteration(false) {}

            assert!(!menu.button.get_visible());
            assert_eq!(menu.button.direction(), gtk4::ArrowType::Up);
            assert!(!menu.popover.has_arrow());

            // Set chapters with one bad URL (will fail download -> fallback) and one empty URL.
            let bad_url = server
                .media_url()
                .replace("p6-local.wav", "missing-thumb.jpg");
            menu.set_chapters(sample_chapters(&bad_url));
            assert!(menu.button.get_visible());
            assert_eq!(menu.test_label(), "章节");

            menu.set_active_pos(35.0);
            assert_eq!(menu.test_label(), "纯文字章");
            assert_eq!(menu.summary_text(), "纯文字章");

            // Open popover -> populates rows & requests thumbnail on demand.
            menu.button.popup();
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < deadline {
                gtk4::glib::MainContext::default().iteration(false);
                if menu.test_row_thumb(0).is_some_and(|t| !t.get_visible()) {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            assert!(menu.button.has_css_class("bilinux-osd-open"));
            assert_eq!(holds.get(), 1);
            assert_eq!(menu.test_open_slot_count(), 1);
            // Row 1 had no img_url -> no CoverPicture created.
            assert!(menu.test_row_thumb(1).is_none());
            // Row 0 failed -> thumbnail hidden (falls back to text-only row).
            assert!(
                menu.test_row_thumb(0).is_some_and(|t| !t.get_visible()),
                "failed chapter thumbnail should hide to fall back to text-only"
            );
            let slot = menu.test_row_slot(0).expect("slot");
            assert!(slot.borrow().is_some());

            // Clicking row 0 seeks to 0.0 and closes popover, clearing slots.
            menu.test_click_row(0);
            while gtk4::glib::MainContext::default().iteration(false) {}
            assert_eq!(*seeked.borrow(), vec![0.0]);
            assert!(!menu.is_open());
            assert_eq!(holds.get(), 0);
            assert_eq!(menu.test_open_slot_count(), 0);
            assert!(slot.borrow().is_none(), "slot must be cleared on close");

            // Collapsed hides button and closes popover.
            menu.set_collapsed(true);
            assert!(!menu.button.get_visible());

            // Teardown drops popover child and leaves no strong cycle.
            let weak = Rc::downgrade(&menu);
            menu.teardown();
            drop(menu);
            win.destroy();
            while gtk4::glib::MainContext::default().iteration(false) {}
            assert!(
                weak.upgrade().is_none(),
                "ChaptersMenu leaked after teardown"
            );
        });
    }
}
