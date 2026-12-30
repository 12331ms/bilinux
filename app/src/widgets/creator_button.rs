//! Compact 20 px avatar + name flat button for collection and folder
//! creators (`SeasonPage` and `FavPage`). Clicking navigates to the
//! creator's space page when `mid > 0`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk4::gdk;
use gtk4::prelude::*;
use libadwaita as adw;

use crate::cover_cache::CoverCache;
use crate::theme;

const AVATAR_SIZE: i32 = 20;

type OpenSpaceCb = Rc<dyn Fn(i64, String)>;

pub struct CreatorButton {
    button: gtk4::Button,
    avatar: adw::Avatar,
    label: gtk4::Label,
    mid: Cell<i64>,
    name: RefCell<String>,
    request_url: RefCell<Option<String>>,
    on_open: RefCell<Option<OpenSpaceCb>>,
}

impl CreatorButton {
    pub fn new() -> Rc<Self> {
        let avatar = adw::Avatar::new(AVATAR_SIZE, None, true);
        let label = gtk4::Label::builder()
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .single_line_mode(true)
            .build();
        let row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(6)
            .build();
        row.append(&avatar);
        row.append(&label);

        let button = gtk4::Button::builder()
            .child(&row)
            .css_classes(["flat", theme::CREATOR_BTN])
            .halign(gtk4::Align::Start)
            .valign(gtk4::Align::Center)
            .visible(false)
            .build();

        let this = Rc::new(Self {
            button,
            avatar,
            label,
            mid: Cell::new(0),
            name: RefCell::new(String::new()),
            request_url: RefCell::new(None),
            on_open: RefCell::new(None),
        });
        let weak = Rc::downgrade(&this);
        this.button.connect_clicked(move |_| {
            let Some(this) = weak.upgrade() else {
                return;
            };
            let mid = this.mid.get();
            if mid > 0
                && let Some(cb) = this.on_open.borrow().clone()
            {
                cb(mid, this.name.borrow().clone());
            }
        });
        this
    }

    pub fn widget(&self) -> &gtk4::Button {
        &self.button
    }

    pub fn connect_open_space(&self, f: impl Fn(i64, String) + 'static) {
        *self.on_open.borrow_mut() = Some(Rc::new(f));
    }

    pub fn set_creator(
        self: &Rc<Self>,
        mid: i64,
        name: &str,
        face_url: &str,
        cache: &Rc<CoverCache>,
    ) {
        let trimmed = name.trim();
        self.mid.set(mid);
        *self.name.borrow_mut() = trimmed.to_owned();

        let visible = !trimmed.is_empty() || mid > 0;
        self.button.set_visible(visible);
        self.button.set_sensitive(mid > 0);
        if !visible {
            *self.request_url.borrow_mut() = None;
            self.avatar.set_text(None);
            self.avatar.set_custom_image(None::<&gdk::Texture>);
            self.label.set_label("");
            return;
        }

        let display_name = if trimmed.is_empty() {
            format!("UID {mid}")
        } else {
            trimmed.to_owned()
        };
        self.label.set_label(&display_name);
        self.avatar.set_text(Some(&display_name));
        self.avatar.set_custom_image(None::<&gdk::Texture>);

        let face = face_url.trim();
        if face.is_empty() {
            *self.request_url.borrow_mut() = None;
            return;
        }
        let url = crate::cover_cache::avatar_url(face);
        *self.request_url.borrow_mut() = Some(url.clone());
        let weak = Rc::downgrade(self);
        let guard = url.clone();
        cache.request_once(&url, move |texture| {
            if let Some(this) = weak.upgrade()
                && this.request_url.borrow().as_deref() == Some(guard.as_str())
                && let Some(texture) = texture
            {
                crate::cover_cache::set_avatar_image(&this.avatar, texture);
            }
        });
    }
}
