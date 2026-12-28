//! Title + folded rich text (`ReplyText`: emoji images, clickable links) +
//! main block of one [`DynContent`]: the dynamics card's own content and a
//! forward's original (`DynOrigBlock`, on the card and on the forward detail
//! page). Plain widget holder (not a GObject); every block is built once,
//! `bind` only fills and toggles visibility.

use std::cell::RefCell;
use std::rc::Rc;

use bili_api::{DynBody, DynContent, DynLive, DynMedia, DynTopic, MediaKind, RichTarget};
use gtk4::prelude::*;

use crate::cover_cache::CoverCache;
use crate::feed_model::{format_duration, format_views};
use crate::link_open::{LinkFn, RichLink};
use crate::rich_text;
use crate::widgets::dyn_compact_block::DynCompactBlock;
use crate::widgets::dyn_feed_pics::DynFeedPics;
use crate::widgets::dyn_video_block::{BadgeTone, BarText, DynVideoBlock};
use crate::widgets::reply_text::ReplyText;

/// Body lines shown before folding.
pub(crate) const MAX_LINES: u32 = 6;

/// Link target for a new-style dynamic topic: prefer its normalised `jump_url`
/// (browser topic page), falling back to an in-app search for its name.
pub(crate) fn topic_link(topic: &DynTopic) -> Option<RichLink> {
    if !topic.jump_url.is_empty() {
        return Some(RichLink::Open(RichTarget::Url(topic.jump_url.clone())));
    }
    let name = topic.name.trim();
    (!name.is_empty()).then(|| RichLink::Open(RichTarget::Search(name.to_owned())))
}

/// Build a compact topic pill button (used on the dynamic detail page).
pub(crate) fn build_topic_button(topic: &DynTopic, on_link: LinkFn) -> gtk4::Button {
    let (btn, label) = make_topic_button();
    label.set_label(topic.name.trim());
    if let Some(link) = topic_link(topic) {
        btn.set_cursor_from_name(Some("pointer"));
        btn.connect_clicked(move |_| on_link(&link));
    }
    btn
}

fn make_topic_button() -> (gtk4::Button, gtk4::Label) {
    let icon = gtk4::Image::builder()
        .icon_name(crate::icons::LABEL)
        .pixel_size(14)
        .valign(gtk4::Align::Center)
        .build();
    let label = gtk4::Label::builder()
        .ellipsize(gtk4::pango::EllipsizeMode::End)
        .single_line_mode(true)
        .xalign(0.0)
        .valign(gtk4::Align::Center)
        .build();
    let inner = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Horizontal)
        .spacing(4)
        .valign(gtk4::Align::Center)
        .build();
    inner.append(&icon);
    inner.append(&label);
    let btn = gtk4::Button::builder()
        .child(&inner)
        .halign(gtk4::Align::Start)
        .css_classes(["flat", crate::theme::DYN_TOPIC])
        .build();
    (btn, label)
}

pub(crate) struct ContentView {
    pub(crate) root: gtk4::Box,
    pub(crate) topic_btn: gtk4::Button,
    topic_label: gtk4::Label,
    topic_target: Rc<RefCell<Option<RichLink>>>,
    on_link: Rc<RefCell<Option<LinkFn>>>,
    pub(crate) title: gtk4::Label,
    pub(crate) text: ReplyText,
    pub(crate) video: DynVideoBlock,
    pub(crate) pics: DynFeedPics,
    pub(crate) compact: DynCompactBlock,
    popover: gtk4::PopoverMenu,
}

impl ContentView {
    pub(crate) fn new() -> Self {
        Self::new_with_spacing(12)
    }

    pub(crate) fn new_nested() -> Self {
        Self::new_with_spacing(8)
    }

    fn new_with_spacing(spacing: i32) -> Self {
        let root = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(spacing)
            .build();
        let (topic_btn, topic_label) = make_topic_button();
        topic_btn.set_visible(false);
        let topic_target: Rc<RefCell<Option<RichLink>>> = Rc::new(RefCell::new(None));
        let on_link: Rc<RefCell<Option<LinkFn>>> = Rc::new(RefCell::new(None));
        {
            let topic_target = Rc::clone(&topic_target);
            let on_link = Rc::clone(&on_link);
            topic_btn.connect_clicked(move |_| {
                let target = topic_target.borrow().clone();
                let handler = on_link.borrow().clone();
                if let (Some(target), Some(handler)) = (target, handler) {
                    handler(&target);
                }
            });
        }
        let title = gtk4::Label::builder()
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .xalign(0.0)
            .css_classes([crate::theme::DYN_TITLE])
            .build();
        // Clicks off a link / non-drag fall through to the card / original block.
        let text = ReplyText::new();
        text.add_css_class(crate::theme::DYN_BODY);
        text.set_line_height(Some(22));
        text.set_max_lines(Some(MAX_LINES));
        text.set_show_more(true);

        // Right-click menu on the body text: only shown while there is an
        // active selection (no empty menu otherwise). Parented to `root` so
        // `DynCard`'s own controller list stays untouched.
        let menu = gtk4::gio::Menu::new();
        menu.append(Some("复制选中"), Some("dyn-content.copy-selection"));
        let popover = gtk4::PopoverMenu::from_model(Some(&menu));
        popover.set_has_arrow(false);
        popover.set_halign(gtk4::Align::Start);
        popover.set_parent(&root);
        let group = gtk4::gio::SimpleActionGroup::new();
        let copy_sel = gtk4::gio::SimpleAction::new("copy-selection", None);
        {
            let weak_text = text.downgrade();
            copy_sel.connect_activate(move |_, _| {
                if let Some(text) = weak_text.upgrade() {
                    text.copy_selection();
                }
            });
        }
        group.add_action(&copy_sel);
        root.insert_action_group("dyn-content", Some(&group));
        let right = gtk4::GestureClick::new();
        right.set_button(gtk4::gdk::BUTTON_SECONDARY);
        {
            let weak_text = text.downgrade();
            let weak_root = root.downgrade();
            let weak_popover = popover.downgrade();
            right.connect_pressed(move |gesture, _, x, y| {
                let Some(text) = weak_text.upgrade() else {
                    gesture.set_state(gtk4::EventSequenceState::Denied);
                    return;
                };
                if !text.has_selection() {
                    gesture.set_state(gtk4::EventSequenceState::Denied);
                    return;
                }
                gesture.set_state(gtk4::EventSequenceState::Claimed);
                if let (Some(root), Some(popover)) = (weak_root.upgrade(), weak_popover.upgrade())
                    && let Some(pt) =
                        text.compute_point(&root, &gtk4::graphene::Point::new(x as f32, y as f32))
                {
                    popover.set_pointing_to(Some(&gtk4::gdk::Rectangle::new(
                        pt.x() as i32,
                        pt.y() as i32,
                        1,
                        1,
                    )));
                    popover.popup();
                    popover.present();
                }
            });
        }
        text.add_controller(right);

        let video = DynVideoBlock::new();
        let pics = DynFeedPics::new();
        let compact = DynCompactBlock::new();
        root.append(&topic_btn);
        root.append(&title);
        root.append(&text);
        root.append(&video);
        root.append(&pics);
        root.append(&compact);
        Self {
            root,
            topic_btn,
            topic_label,
            topic_target,
            on_link,
            title,
            text,
            video,
            pics,
            compact,
            popover,
        }
    }

    pub(crate) fn set_narrow(&self, narrow: bool) {
        self.compact.set_narrow(narrow);
    }

    /// Fill from `content`; returns whether anything is visible. A forward
    /// body is not shown here (`DynOrigBlock` shows it).
    pub(crate) fn bind(&self, content: &DynContent, cache: &Rc<CoverCache>) -> bool {
        self.popover.popdown();
        let mut any = false;
        match content.topic.as_ref().filter(|t| !t.name.trim().is_empty()) {
            Some(topic) => {
                let link = topic_link(topic);
                self.topic_label.set_label(topic.name.trim());
                *self.topic_target.borrow_mut() = link;
                self.sync_topic_cursor();
                self.topic_btn.set_visible(true);
                any = true;
            }
            None => {
                self.topic_label.set_label("");
                *self.topic_target.borrow_mut() = None;
                self.sync_topic_cursor();
                self.topic_btn.set_visible(false);
            }
        }
        match &content.title {
            Some(title) => {
                self.title.set_label(title);
                self.title.set_visible(true);
                any = true;
            }
            None => {
                self.title.set_label("");
                self.title.set_visible(false);
            }
        }
        if content.nodes.is_empty() {
            self.text.clear();
            self.text.set_force_overflow(false);
            self.text.set_visible(false);
        } else {
            self.text.set_cache(cache);
            // Server-side truncation always shows「查看更多」.
            self.text.set_force_overflow(content.truncated);
            self.text
                .set_spans(&rich_text::to_spans(&content.nodes), "");
            self.text.set_visible(true);
            any = true;
        }
        // Which block shows; the others are emptied and hidden first, the
        // shown one is made visible before it is filled.
        let (video, pics, compact) = match &content.body {
            DynBody::Video(_) | DynBody::Live(_) | DynBody::Media(_) => (true, false, false),
            DynBody::Pics(_) => (false, true, false),
            DynBody::Compact(_) => (false, false, true),
            DynBody::Text | DynBody::Forward(_) => (false, false, false),
        };
        if !video {
            self.video.unbind();
        }
        if !pics {
            self.pics.clear();
        }
        if !compact {
            self.compact.unbind();
        }
        self.video.set_visible(video);
        self.pics.set_visible(pics);
        self.compact.set_visible(compact);
        match &content.body {
            DynBody::Video(video) => self.video.bind(video, cache),
            DynBody::Live(live) => {
                let (cover, title, badge, bar) = live_media(live);
                self.video
                    .bind_media(cover, title, Some(badge), &bar, cache);
            }
            DynBody::Media(media) => {
                let badge = (media.badge.as_str(), BadgeTone::Muted);
                self.video.bind_media(
                    &media.cover,
                    &media.title,
                    Some(badge),
                    &media_bar(media),
                    cache,
                );
            }
            DynBody::Pics(pics) => self.pics.set_pics(pics, cache),
            DynBody::Compact(compact) => self.compact.bind(compact, cache),
            DynBody::Text | DynBody::Forward(_) => {}
        }
        any |= video || pics || compact;
        self.root.set_visible(any);
        any
    }

    /// Handler for @ / link / topic clicks in the body (`None`: colored only).
    pub(crate) fn set_on_link(&self, handler: Option<LinkFn>) {
        *self.on_link.borrow_mut() = handler.clone();
        self.sync_topic_cursor();
        self.text.set_on_link(handler);
    }

    fn sync_topic_cursor(&self) {
        let clickable = self.topic_target.borrow().is_some() && self.on_link.borrow().is_some();
        self.topic_btn
            .set_cursor_from_name(clickable.then_some("pointer"));
    }

    pub(crate) fn unbind(&self) {
        self.popover.popdown();
        self.topic_label.set_label("");
        self.topic_btn.set_cursor_from_name(None);
        *self.topic_target.borrow_mut() = None;
        self.topic_btn.set_visible(false);
        self.title.set_label("");
        self.text.clear();
        self.text.set_force_overflow(false);
        self.video.unbind();
        self.pics.clear();
        self.compact.unbind();
    }

    /// Unparent the native `PopoverMenu` child so `root` can finalize cleanly
    /// when its owning widget (`DynCard` / `DynOrigBlock`) disposes.
    pub(crate) fn dispose(&self) {
        self.popover.popdown();
        if self.popover.parent().is_some() {
            self.popover.unparent();
        }
    }
}

/// Live room on the video block: 「直播中」 (accent) / 「已结束」 badge, bar
/// with the audience text and the area.
fn live_media(live: &DynLive) -> (&str, &str, (&'static str, BadgeTone), BarText) {
    let badge = if live.live {
        ("直播中", BadgeTone::Accent)
    } else {
        ("已结束", BadgeTone::Muted)
    };
    let bar = BarText {
        duration: String::new(),
        left: live.watched.clone(),
        right: live.area.clone(),
    };
    (&live.cover, &live.title, badge, bar)
}

/// Pgc: plays · danmaku; ugc season: duration · plays · danmaku. Zero
/// counts are hidden (pgc stats may be hidden server-side).
fn media_bar(media: &DynMedia) -> BarText {
    let count = |n: u64, unit: &str| {
        if n == 0 {
            String::new()
        } else {
            format!("{}{unit}", format_views(n))
        }
    };
    BarText {
        duration: match media.kind {
            MediaKind::UgcSeason { .. } if media.duration > 0 => format_duration(media.duration),
            _ => String::new(),
        },
        left: count(media.play, "播放"),
        right: count(media.danmaku, "弹幕"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn topic_link_prefers_jump_url_and_falls_back_to_search() {
        let with_url = DynTopic {
            id: 42,
            name: "日常".into(),
            jump_url: "https://m.bilibili.com/topic-detail?topic_id=42".into(),
        };
        assert_eq!(
            topic_link(&with_url),
            Some(RichLink::Open(RichTarget::Url(
                "https://m.bilibili.com/topic-detail?topic_id=42".into()
            )))
        );

        let no_url = DynTopic {
            id: 0,
            name: "  无链接话题  ".into(),
            jump_url: String::new(),
        };
        assert_eq!(
            topic_link(&no_url),
            Some(RichLink::Open(RichTarget::Search("无链接话题".into())))
        );

        let blank = DynTopic {
            id: 0,
            name: "  ".into(),
            jump_url: String::new(),
        };
        assert_eq!(topic_link(&blank), None);
    }
}
