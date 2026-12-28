//! Comment body with emote images inline in the text (`ReplySpan`s).
//!
//! `GtkLabel` cannot put pictures inside a paragraph, so this widget owns a
//! `pango::Layout` built from the spans:
//!
//! - Each emote is one U+FFFC carrying an `AttrShape` whose logical rect is
//!   `size x size` (20 px small / 40 px large). Pango reserves the box and
//!   draws nothing for it; the texture is painted on top in `snapshot`, so
//!   the text never reflows when an image arrives (or fails). The box is
//!   centred on the middle of the font's ascent/descent box: its top is
//!   `(descent - ascent) / 2 - size / 2` relative to the baseline.
//! - Line height is fixed (absolute `line-height` attribute: [`LINE_FACTOR`]
//!   x the font's ascent + descent, at least a small emote + [`LINE_PAD`])
//!   on everything except large emotes, so a line with small emotes is as
//!   tall as a plain one; a 40 px emote makes its own line taller.
//! - Mentions, links and the optional lead (preview author name) use the
//!   theme's `--accent-color`, read from the CSS-resolved color of the
//!   built-in「查看更多」label (class [`MORE_CLASS`]); the rest is drawn
//!   with `widget.color()`. Pango attributes are baked into the layout, so
//!   `snapshot` compares the accent with the one the layout was built with
//!   and rebuilds the attributes when it changed (accent / dark switch,
//!   user CSS). A font change bumps the `PangoContext` serial, which also
//!   rebuilds. (`adw::StyleManager::accent_color_rgba` would need the
//!   `v1_6` feature, which deprecates the `adw::MessageDialog` the UI spec
//!   keeps using.)
//!
//! Folding: with `max_lines = Some(n)` the layout ellipsizes an over-long
//! paragraph (`set_height(-n)`, which Pango counts *per paragraph*: the
//! FoldText trap of the old dynamics body) and the widget clips the *total* height at the
//! bottom of line `n`. `overflow` is true when it clipped or ellipsized.
//! With `show_more` the built-in「查看更多」line sits under the clip; it is
//! a child of this widget, so showing it never queues a resize from inside
//! another widget's allocation. Everything happens in ordinary measure /
//! allocate / snapshot: no timer, tick or idle.
//!
//! Textures: after allocation each distinct emote URL is requested once at
//! `size x surface scale` device px through [`CoverCache`]; a late result
//! is kept only if the generation and the requested URL still match, and
//! then only `queue_draw` runs (the box is already reserved). A scale
//! change re-requests; [`ReplyText::clear`] drops every texture.
//!
//! Links: @ mentions (`mid > 0`), links with a target and (when enabled
//! with [`ReplyText::set_time_links`]) timestamps are clickable once a
//! handler is set ([`ReplyText::set_on_link`]). A primary press on one is
//! claimed (so the row / preview line / card under it does not activate)
//! and the handler runs on release over the same run unless the pointer
//! dragged past the drag threshold (which cancels link activation and
//! starts text selection). Over a clickable run the cursor is `pointer`;
//! during drag selection it is `text`; the widget's own cursor comes back
//! otherwise. Hit-testing uses the layout already built for drawing
//! (`xy_to_index`), nothing is redrawn.
//!
//! Selection: dragging past the system drag threshold (or double/triple
//! clicking) highlights a UTF-8 character-aligned range clamped to the
//! visible text (never selecting folded or ellipsized text). Inline emotes
//! (U+FFFC) are atomic and serialize back to `[name]` on copy. Only one
//! `ReplyText` holds an active selection at a time; [`handle_window_key`]
//! routes window-level `Ctrl+C` and `Escape` when focus is outside editable
//! inputs, without taking keyboard focus or triggering scroll jumps.
//!
//! Used by comment bodies / preview lines and by dynamic bodies (feed
//! cards, detail page; see `rich_text::to_spans`).

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use bili_api::ReplySpan;
use gtk4::glib::subclass::types::ObjectSubclassIsExt;
use gtk4::prelude::*;
use gtk4::subclass::prelude::*;
use gtk4::{gdk, glib, graphene, gsk, pango};

use crate::cover_cache::CoverCache;
use crate::gif_decode::{AnimatedImage, DecodedImage};
use crate::link_open::{LinkFn, RichLink};
use crate::widgets::gif_player::{SCROLL_RECHECK_MS, VisibilityWatchHandle, can_play_widget};

/// Style class of the「查看更多」line (accent color, see `theme.rs`).
pub const MORE_CLASS: &str = "bilinux-dyn-more";

/// Small emote box (px), `meta.size == 1`.
pub const EMOTE_SMALL: i32 = 20;
/// Large emote box (px), `meta.size == 2`.
pub const EMOTE_LARGE: i32 = 40;
/// Line height as a multiple of the font's ascent + descent.
const LINE_FACTOR: f64 = 1.25;
/// Minimum room around a small emote within a line (px).
const LINE_PAD: i32 = 2;
/// Gap between the clipped text and「查看更多」(px).
const MORE_SPACING: i32 = 4;
/// Minimum width reported to the parent (px); the text wraps below that.
const MIN_WIDTH: i32 = 40;
/// Object replacement character standing in for an emote.
const EMOTE_CHAR: char = '\u{FFFC}';
/// Selection highlight alpha derived from the theme accent color.
const SELECTION_ALPHA: f32 = 0.28;
/// Highlight indicator width (px) for an empty line inside a multi-line selection.
const EMPTY_LINE_SEL_WIDTH: f32 = 6.0;

thread_local! {
    /// Weak reference to the single `ReplyText` that currently owns a selection.
    static ACTIVE_SELECTION: RefCell<Option<glib::WeakRef<ReplyText>>> =
        const { RefCell::new(None) };
}

fn active_selection() -> Option<ReplyText> {
    ACTIVE_SELECTION.with(|slot| {
        let mut slot = slot.borrow_mut();
        match slot.as_ref().and_then(glib::WeakRef::upgrade) {
            Some(widget) => Some(widget),
            None => {
                *slot = None;
                None
            }
        }
    })
}

fn set_active_selection(widget: &ReplyText) {
    let prev = ACTIVE_SELECTION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let old = slot.as_ref().and_then(glib::WeakRef::upgrade);
        if old.as_ref() == Some(widget) {
            return None;
        }
        *slot = Some(widget.downgrade());
        old
    });
    if let Some(prev) = prev {
        prev.clear_selection();
    }
}

fn clear_active_selection_if(widget: &ReplyText) {
    ACTIVE_SELECTION.with(|slot| {
        let mut slot = slot.borrow_mut();
        let should_clear = match slot.as_ref() {
            Some(weak) => match weak.upgrade() {
                Some(current) => current == *widget,
                None => true,
            },
            None => false,
        };
        if should_clear {
            *slot = None;
        }
    });
}

/// Whether `window`'s keyboard focus is inside an editable text widget.
fn is_editable_focus(window: &gtk4::Window) -> bool {
    gtk4::prelude::GtkWindowExt::focus(window).is_some_and(|focus| {
        focus.ancestor(gtk4::Editable::static_type()).is_some()
            || focus.ancestor(gtk4::TextView::static_type()).is_some()
    })
}

/// Whether `window`'s keyboard focus is inside an open popover (e.g. context
/// menu, emote picker, danmaku panel) so `Escape` dismisses the popover first.
fn is_popover_focus(window: &gtk4::Window) -> bool {
    gtk4::prelude::GtkWindowExt::focus(window)
        .is_some_and(|focus| focus.ancestor(gtk4::Popover::static_type()).is_some())
}

/// Window-level `Ctrl+C` / `Escape` dispatch for the active [`ReplyText`]
/// selection. Yields immediately while an editable widget or popover holds
/// focus, or while an [`crate::widgets::image_viewer::ImageViewer`] overlay is
/// open in `window`.
pub fn handle_window_key(
    window: &gtk4::Window,
    key: gdk::Key,
    mods: gdk::ModifierType,
) -> glib::Propagation {
    if is_editable_focus(window)
        || is_popover_focus(window)
        || crate::widgets::image_viewer::any_open_in(window)
    {
        return glib::Propagation::Proceed;
    }
    let Some(active) = active_selection() else {
        return glib::Propagation::Proceed;
    };
    if !active.is_mapped() || !active.has_selection() {
        return glib::Propagation::Proceed;
    }
    let same_window = active
        .root()
        .and_then(|r| r.downcast::<gtk4::Window>().ok())
        .is_some_and(|w| w == *window);
    if !same_window {
        return glib::Propagation::Proceed;
    }
    let nav_mods = mods
        & (gdk::ModifierType::CONTROL_MASK
            | gdk::ModifierType::ALT_MASK
            | gdk::ModifierType::SUPER_MASK
            | gdk::ModifierType::META_MASK);
    if nav_mods == gdk::ModifierType::CONTROL_MASK && matches!(key, gdk::Key::c | gdk::Key::C) {
        active.copy_selection();
        return glib::Propagation::Stop;
    }
    if nav_mods.is_empty() && key == gdk::Key::Escape {
        active.clear_selection();
        return glib::Propagation::Stop;
    }
    glib::Propagation::Proceed
}

/// Supersampled fetch size buckets (device px) for static emotes.
const EMOTE_PX_BUCKETS: [u32; 5] = [96, 128, 160, 192, 256];
/// Coalescing window (ms) when advancing multiple animated emotes in one wakeup.
const ANIM_COALESCE_WINDOW_MS: u64 = 8;

/// Target device-pixel size for fetching a static emote at >=2x supersampling.
/// Small emotes (`logical <= 28`) floor at `96px`; large emotes floor at
/// `160px`. Quantized to [`EMOTE_PX_BUCKETS`] and capped at `256px`.
pub(crate) fn emote_fetch_px(logical: i32, scale: f64) -> u32 {
    let logical = logical.max(1);
    let raw = (f64::from(logical) * scale.max(1.0) * 2.0).ceil() as u32;
    let floor = if logical <= 28 { 96 } else { 160 };
    let want = raw.max(floor);
    EMOTE_PX_BUCKETS
        .into_iter()
        .find(|&b| b >= want)
        .unwrap_or(256)
}

/// Emote image URL at `px x px` device pixels. PNG (not the `_1c.jpg` of
/// `bili_api::cover_url`): emotes need their alpha channel. `http://` is
/// upgraded to https. Also used by the emote picker and whisper stickers.
pub(crate) fn emote_url(base: &str, px: u32) -> String {
    let stem = base.split_once('@').map_or(base, |(stem, _)| stem);
    let stem = match stem.strip_prefix("http://") {
        Some(rest) => format!("https://{rest}"),
        None => stem.to_owned(),
    };
    format!("{stem}@{px}w_{px}h.png")
}

/// Aspect-preserving centered rect inside `(x, y, box_w, box_h)`, with edges
/// snapped to the device pixel grid (`scale >= 1.0`). Shared by `ReplyText`
/// and `EmotePicture`.
pub(crate) fn aspect_fit_snapped_rect(
    tex_w: i32,
    tex_h: i32,
    x: f32,
    y: f32,
    box_w: f32,
    box_h: f32,
    scale: f32,
) -> graphene::Rect {
    let s = scale.max(1.0);
    let min_px = 1.0 / s;
    let (fit_w, fit_h) = if tex_w > 0 && tex_h > 0 && box_w > 0.0 && box_h > 0.0 {
        let tw = tex_w as f32;
        let th = tex_h as f32;
        let ratio = (box_w / tw).min(box_h / th);
        (tw * ratio, th * ratio)
    } else {
        (box_w.max(0.0), box_h.max(0.0))
    };
    let cx = x + (box_w - fit_w) * 0.5;
    let cy = y + (box_h - fit_h) * 0.5;
    let x0 = (cx * s).round() / s;
    let y0 = (cy * s).round() / s;
    let w = ((fit_w * s).round() / s).max(min_px);
    let h = ((fit_h * s).round() / s).max(min_px);
    graphene::Rect::new(x0, y0, w, h)
}

struct EmoteAnimState {
    image: AnimatedImage,
    frame_index: usize,
    next_due: Instant,
}

/// One emote rendered inside a live chat row ([`ReplyText::set_live_chat`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveChatEmoteSpec {
    pub name: String,
    pub url: String,
    pub anim_url: Option<String>,
    /// Optional non-square logical box `(width, height)` for wide room stickers.
    pub box_size: Option<(i32, i32)>,
    /// When `true`, static fetches request the bare URL (no `@w_h.png` square crop).
    pub bare_static: bool,
}

/// One piece of a live chat message body.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveChatPiece {
    Text(String),
    Emote(LiveChatEmoteSpec),
}

/// What a byte range of the layout text is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PieceKind {
    Plain,
    Accent,
    /// Live chat username (86% size, semibold, accent color).
    ChatUser,
    /// Live chat colon separator (86% size, 60% alpha).
    ChatColon,
    /// Index into `Content::emotes`.
    Emote(usize),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Piece {
    start: u32,
    end: u32,
    kind: PieceKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct EmoteSlot {
    /// Byte offset of its U+FFFC in the layout text.
    byte: i32,
    large: bool,
    /// Optional non-square logical box `(w, h)`.
    box_size: Option<(i32, i32)>,
    /// Fetch static fallback without `@w_h.png` suffix (for wide stickers).
    bare_static: bool,
    /// Base static image URL (no size suffix; may be empty if only `anim_url` exists).
    url: String,
    /// Optional animated image URL (`.webp` / `.gif`).
    anim_url: Option<String>,
    /// Cache/lookup key inside this widget (`anim_url` when present, else `url`).
    media_key: String,
    /// Cleaned emote name (e.g. `"[doge]"`) restored when copying selected text.
    name: String,
}

impl EmoteSlot {
    fn box_dims(&self, small: i32) -> (i32, i32) {
        if let Some((w, h)) = self.box_size {
            (w.max(1), h.max(1))
        } else {
            let s = emote_size(self.large, small);
            (s, s)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Selection {
    anchor: usize,
    cursor: usize,
}

impl Selection {
    fn range(self) -> Option<(usize, usize)> {
        if self.anchor == self.cursor {
            None
        } else if self.anchor < self.cursor {
            Some((self.anchor, self.cursor))
        } else {
            Some((self.cursor, self.anchor))
        }
    }
}

#[derive(Clone, Copy)]
struct DragState {
    start_x: f64,
    start_y: f64,
    anchor: usize,
    press_link: Option<usize>,
    had_selection_on_press: bool,
    dragging: bool,
    /// 1 = normal click/drag, 2 = word select, 3 = paragraph select.
    multi_click: u8,
    /// Initial `(start, end)` range for multi-click drag extension.
    multi_base: (usize, usize),
}

fn collect_emote_requests_for(
    emotes: &[EmoteSlot],
    small: i32,
    scale: f64,
) -> Vec<(String, String, Option<String>, u32, bool)> {
    let mut by_key: HashMap<String, (String, Option<String>, u32, bool)> = HashMap::new();
    for slot in emotes {
        let (bw, bh) = slot.box_dims(small);
        let px = emote_fetch_px(bw.max(bh), scale);
        by_key
            .entry(slot.media_key.clone())
            .and_modify(|entry| {
                entry.2 = entry.2.max(px);
                entry.3 |= slot.bare_static;
            })
            .or_insert_with(|| {
                (
                    slot.url.clone(),
                    slot.anim_url.clone(),
                    px,
                    slot.bare_static,
                )
            });
    }
    by_key
        .into_iter()
        .map(|(k, (url, anim, px, bare))| (k, url, anim, px, bare))
        .collect()
}

/// A clickable byte range of the layout text.
#[derive(Debug, Clone, PartialEq, Eq)]
struct LinkSlot {
    start: u32,
    end: u32,
    link: RichLink,
}

/// Layout text built from spans (independent of font and color).
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct Content {
    text: String,
    pieces: Vec<Piece>,
    emotes: Vec<EmoteSlot>,
    /// Clickable runs, in text order (non-overlapping).
    links: Vec<LinkSlot>,
    /// Text with emote names (accessible label).
    plain: String,
}

/// Drop control characters other than `\n \t \r` (an inner NUL would cut
/// the string at the C boundary; same rule as `rich_text`).
fn push_clean(out: &mut String, s: &str) {
    out.extend(
        s.chars()
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t' | '\r')),
    );
}

/// `time_links`: timestamps are accented and clickable (else plain text).
fn build_content(lead: &str, spans: &[ReplySpan], fallback: &str, time_links: bool) -> Content {
    let mut c = Content::default();
    let push = |c: &mut Content, s: &str, kind: PieceKind| {
        let start = c.text.len() as u32;
        push_clean(&mut c.text, s);
        let end = c.text.len() as u32;
        if end > start {
            c.pieces.push(Piece { start, end, kind });
        }
    };
    // An accented run, clickable when `link` is set.
    let push_link = |c: &mut Content, s: &str, link: Option<RichLink>| {
        let start = c.text.len() as u32;
        push(c, s, PieceKind::Accent);
        let end = c.text.len() as u32;
        if let Some(link) = link
            && end > start
        {
            c.links.push(LinkSlot { start, end, link });
        }
    };
    if !lead.is_empty() {
        push(&mut c, lead, PieceKind::Accent);
        push_clean(&mut c.plain, lead);
    }
    let fallback_span;
    let spans = if spans.is_empty() && !fallback.is_empty() {
        fallback_span = [ReplySpan::Text(fallback.to_owned())];
        &fallback_span[..]
    } else {
        spans
    };
    for span in spans {
        match span {
            ReplySpan::Text(t) => {
                push(&mut c, t, PieceKind::Plain);
                push_clean(&mut c.plain, t);
            }
            ReplySpan::Mention { name, mid } => {
                let at = format!("@{name}");
                let link = (*mid > 0).then(|| RichLink::User {
                    mid: *mid,
                    name: name.clone(),
                });
                push_link(&mut c, &at, link);
                push_clean(&mut c.plain, &at);
            }
            ReplySpan::Link { text: k, target } => {
                push_link(&mut c, k, target.clone().map(RichLink::Open));
                push_clean(&mut c.plain, k);
            }
            ReplySpan::Time { text: t, secs } if time_links => {
                push_link(&mut c, t, Some(RichLink::Seek(*secs)));
                push_clean(&mut c.plain, t);
            }
            // Plain text unless the host can seek.
            ReplySpan::Time { text: t, .. } => {
                push(&mut c, t, PieceKind::Plain);
                push_clean(&mut c.plain, t);
            }
            // No image to show: keep the `[name]` text.
            ReplySpan::Emote {
                name,
                url,
                anim_url,
                ..
            } if url.is_empty() && anim_url.is_none() => {
                push(&mut c, name, PieceKind::Plain);
                push_clean(&mut c.plain, name);
            }
            ReplySpan::Emote {
                name,
                url,
                anim_url,
                large,
            } => {
                let mut clean_name = String::new();
                push_clean(&mut clean_name, name);
                let media_key = anim_url.as_deref().unwrap_or(url.as_str()).to_owned();
                let slot = c.emotes.len();
                c.emotes.push(EmoteSlot {
                    byte: c.text.len() as i32,
                    large: *large,
                    box_size: None,
                    bare_static: false,
                    url: url.clone(),
                    anim_url: anim_url.clone(),
                    media_key,
                    name: clean_name.clone(),
                });
                let mut buf = [0u8; 4];
                push(
                    &mut c,
                    EMOTE_CHAR.encode_utf8(&mut buf),
                    PieceKind::Emote(slot),
                );
                c.plain.push_str(&clean_name);
            }
        }
    }
    c
}

fn build_live_chat_content(uname: &str, pieces: &[LiveChatPiece]) -> Content {
    let mut c = Content::default();
    let push = |c: &mut Content, s: &str, kind: PieceKind| {
        let start = c.text.len() as u32;
        push_clean(&mut c.text, s);
        let end = c.text.len() as u32;
        if end > start {
            c.pieces.push(Piece { start, end, kind });
        }
    };
    if !uname.is_empty() {
        push(&mut c, uname, PieceKind::ChatUser);
        push_clean(&mut c.plain, uname);
        push(&mut c, "：", PieceKind::ChatColon);
        c.plain.push('：');
    }
    for piece in pieces {
        match piece {
            LiveChatPiece::Text(t) => {
                push(&mut c, t, PieceKind::Plain);
                push_clean(&mut c.plain, t);
            }
            LiveChatPiece::Emote(em) if em.url.is_empty() && em.anim_url.is_none() => {
                push(&mut c, &em.name, PieceKind::Plain);
                push_clean(&mut c.plain, &em.name);
            }
            LiveChatPiece::Emote(em) => {
                let mut clean_name = String::new();
                push_clean(&mut clean_name, &em.name);
                let media_key = em.anim_url.as_deref().unwrap_or(em.url.as_str()).to_owned();
                let large = em.box_size.is_some_and(|(_, h)| h > EMOTE_SMALL);
                let slot = c.emotes.len();
                c.emotes.push(EmoteSlot {
                    byte: c.text.len() as i32,
                    large,
                    box_size: em.box_size,
                    bare_static: em.bare_static,
                    url: em.url.clone(),
                    anim_url: em.anim_url.clone(),
                    media_key,
                    name: clean_name.clone(),
                });
                let mut buf = [0u8; 4];
                push(
                    &mut c,
                    EMOTE_CHAR.encode_utf8(&mut buf),
                    PieceKind::Emote(slot),
                );
                c.plain.push_str(&clean_name);
            }
        }
    }
    c
}

/// Clamp `idx` to `0..=text.len()` on a valid UTF-8 character boundary.
fn clamp_char_boundary(text: &str, idx: usize) -> usize {
    let mut pos = idx.min(text.len());
    while pos > 0 && !text.is_char_boundary(pos) {
        pos -= 1;
    }
    pos
}

/// Step back by one UTF-8 character from `idx` (stays at 0 when `idx == 0`).
fn prev_char_boundary(text: &str, idx: usize) -> usize {
    let pos = clamp_char_boundary(text, idx);
    text[..pos].char_indices().next_back().map_or(0, |(i, _)| i)
}

/// Advance `byte` forward by `chars` UTF-8 characters within `text`.
fn advance_chars(text: &str, byte: usize, chars: usize) -> usize {
    let mut pos = clamp_char_boundary(text, byte);
    for _ in 0..chars {
        let Some(ch) = text[pos..].chars().next() else {
            break;
        };
        pos += ch.len_utf8();
    }
    pos
}

/// Serialize `content.text[start..end]` to plain text, restoring every inline
/// emote placeholder (`U+FFFC`) inside `[start..end)` to its `[name]`.
fn extract_selected_text(content: &Content, start: usize, end: usize) -> String {
    let start = clamp_char_boundary(&content.text, start);
    let end = clamp_char_boundary(&content.text, end);
    if start >= end {
        return String::new();
    }
    let mut out = String::with_capacity(end - start);
    let mut pos = start;
    let emote_len = EMOTE_CHAR.len_utf8();
    for emote in &content.emotes {
        let eb = emote.byte as usize;
        if eb < start {
            continue;
        }
        if eb >= end {
            break;
        }
        if eb > pos {
            out.push_str(&content.text[pos..eb]);
        }
        out.push_str(&emote.name);
        pos = (eb + emote_len).min(end);
    }
    if pos < end {
        out.push_str(&content.text[pos..end]);
    }
    out
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WordClass {
    Atomic,
    Whitespace,
    AsciiWord,
    UnicodeWord,
    Punct,
}

fn word_class(ch: char) -> WordClass {
    if ch == EMOTE_CHAR || matches!(ch, '\n' | '\r') {
        WordClass::Atomic
    } else if ch.is_whitespace() {
        WordClass::Whitespace
    } else if ch.is_ascii_alphanumeric() || ch == '_' {
        WordClass::AsciiWord
    } else if ch.is_alphanumeric() {
        WordClass::UnicodeWord
    } else {
        WordClass::Punct
    }
}

/// Word range containing `byte`, clamped to `text[..max_byte]`.
fn word_bounds_at(text: &str, byte: usize, max_byte: usize) -> (usize, usize) {
    let max_byte = clamp_char_boundary(text, max_byte);
    let visible = &text[..max_byte];
    if visible.is_empty() {
        return (0, 0);
    }
    let mut pos = clamp_char_boundary(visible, byte);
    if pos == visible.len() {
        pos = prev_char_boundary(visible, pos);
    }
    let Some(ch) = visible[pos..].chars().next() else {
        return (0, 0);
    };
    let cls = word_class(ch);
    let mut start = pos;
    let mut end = pos + ch.len_utf8();
    if cls == WordClass::Atomic {
        return (start, end);
    }
    while start > 0 {
        let prev = prev_char_boundary(visible, start);
        let Some(c) = visible[prev..start].chars().next() else {
            break;
        };
        if word_class(c) != cls {
            break;
        }
        start = prev;
    }
    while end < visible.len() {
        let Some(c) = visible[end..].chars().next() else {
            break;
        };
        if word_class(c) != cls {
            break;
        }
        end += c.len_utf8();
    }
    (start, end)
}

/// Paragraph range (`\n`-delimited) containing `byte`, clamped to
/// `text[..max_byte]`. Falls back to the full visible range on an empty line.
fn paragraph_bounds_at(text: &str, byte: usize, max_byte: usize) -> (usize, usize) {
    let max_byte = clamp_char_boundary(text, max_byte);
    let visible = &text[..max_byte];
    if visible.is_empty() {
        return (0, 0);
    }
    let mut pos = clamp_char_boundary(visible, byte);
    if pos == visible.len() {
        pos = prev_char_boundary(visible, pos);
    }
    let start = visible[..pos].rfind('\n').map_or(0, |i| i + 1);
    let end = visible[pos..].find('\n').map_or(visible.len(), |i| pos + i);
    if start < end {
        (start, end)
    } else {
        (0, visible.len())
    }
}

/// Pango units to px, rounded up.
fn ceil_px(units: i32) -> i32 {
    (units + pango::SCALE - 1).div_euclid(pango::SCALE)
}

fn emote_size(large: bool, small: i32) -> i32 {
    if large { EMOTE_LARGE } else { small }
}

/// One emote placed in the laid-out text (px, widget coordinates).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Placed {
    slot: usize,
    x: f32,
    y: f32,
}

/// Layout result at one width.
#[derive(Debug, Clone, PartialEq)]
struct Metrics {
    width: i32,
    /// Full layout height (px).
    height: i32,
    /// Bottom of line `max_lines` when more lines are laid out.
    clip: Option<i32>,
    overflow: bool,
    /// Emotes that are drawn (not ellipsized away, not below the clip).
    placed: Vec<Placed>,
}

impl Metrics {
    fn shown_height(&self) -> i32 {
        self.clip.map_or(self.height, |c| c.min(self.height))
    }
}

/// The built layout plus what was needed to build it.
struct Built {
    layout: pango::Layout,
    /// `PangoContext` serial at build time (font / CSS changes bump it).
    serial: u32,
    /// Emote box top relative to the baseline is `mid - size / 2` (units).
    mid: i32,
    small_emote: i32,
    /// Accent color baked into the attributes.
    accent: gdk::RGBA,
}

/// Middle-click link handler with an upfront predicate so non-matching links
/// (e.g. `@mention`, timestamps, external URLs) leave the gesture `Denied`.
#[derive(Clone)]
pub struct MiddleLinkHandler {
    pub accepts: Rc<dyn Fn(&RichLink) -> bool>,
    pub on_click: LinkFn,
}

mod imp {
    use super::*;

    pub struct ReplyText {
        pub(super) more: gtk4::Label,
        pub(super) content: RefCell<Content>,
        pub(super) max_lines: Cell<Option<u32>>,
        pub(super) line_height: Cell<Option<i32>>,
        pub(super) small_emote: Cell<i32>,
        pub(super) show_more: Cell<bool>,
        /// Always fold (server-side truncation): show「查看更多」even when
        /// the text fits.
        pub(super) force_overflow: Cell<bool>,
        /// Timestamps are clickable (read by the next `set_content`).
        pub(super) time_links: Cell<bool>,
        /// Link click handler; without one nothing is clickable.
        pub(super) on_link: RefCell<Option<LinkFn>>,
        /// Middle-click link handler (background tab open for playable links).
        pub(super) on_link_middle: RefCell<Option<MiddleLinkHandler>>,
        /// Link index pressed with the middle mouse button.
        pub(super) press_middle_link: Cell<Option<usize>>,
        /// Current text selection range (byte offsets in `Content::text`).
        pub(super) selection: Cell<Option<Selection>>,
        /// Active primary-button press / drag interaction.
        pub(super) drag: Cell<Option<DragState>>,
        /// Last non-link press `(time, x, y, click_count)` for multi-click detection.
        pub(super) last_press: Cell<Option<(u32, f64, f64, u8)>>,
        /// Pointer is currently over a clickable link run.
        pub(super) hover_link: Cell<bool>,
        /// Drag selection is actively showing the `"text"` cursor.
        pub(super) dragging_cursor: Cell<bool>,
        /// The widget's own cursor saved while an override (`pointer` / `text`) is active.
        pub(super) saved_cursor: RefCell<Option<Option<gdk::Cursor>>>,
        pub(super) built: RefCell<Option<Built>>,
        /// Last `metrics` result (one width), cleared with `built`.
        pub(super) metrics: RefCell<Option<Metrics>>,
        /// Unwrapped width (px), cleared with `built`.
        pub(super) natural: Cell<Option<i32>>,
        pub(super) overflow: Cell<bool>,
        pub(super) cache: RefCell<Option<Rc<CoverCache>>>,
        /// Bumped by `set_content` / `clear`; late textures are dropped.
        pub(super) generation: Cell<u64>,
        /// `media_key` -> full URL last requested for it (anim URL or HD static URL).
        pub(super) requested: RefCell<HashMap<String, String>>,
        /// `media_key` -> static texture (or single-frame fallback).
        pub(super) textures: RefCell<HashMap<String, gdk::Texture>>,
        /// `media_key` -> active multi-frame animated emote state.
        pub(super) animations: RefCell<HashMap<String, EmoteAnimState>>,
        /// Coalesced single one-shot timer driving all placed animated emotes.
        pub(super) anim_timer: RefCell<Option<glib::SourceId>>,
        /// Debounced scroll recheck timer (50 ms).
        pub(super) recheck_timer: RefCell<Option<glib::SourceId>>,
        /// Shared ancestor scroll & toplevel state watches.
        pub(super) watches: RefCell<VisibilityWatchHandle>,
        #[cfg(test)]
        pub(super) anim_ticks: Cell<u64>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ReplyText {
        type ParentType = gtk4::Widget;
        type Type = super::ReplyText;
        const NAME: &'static str = "BilinuxReplyText";

        fn class_init(klass: &mut Self::Class) {
            klass.set_accessible_role(gtk4::AccessibleRole::Label);
        }

        fn new() -> Self {
            let more = gtk4::Label::builder()
                .label("查看更多")
                .xalign(0.0)
                .css_classes([MORE_CLASS])
                .build();
            Self {
                more,
                content: RefCell::new(Content::default()),
                max_lines: Cell::new(None),
                line_height: Cell::new(None),
                small_emote: Cell::new(EMOTE_SMALL),
                show_more: Cell::new(false),
                force_overflow: Cell::new(false),
                time_links: Cell::new(false),
                on_link: RefCell::new(None),
                on_link_middle: RefCell::new(None),
                press_middle_link: Cell::new(None),
                selection: Cell::new(None),
                drag: Cell::new(None),
                last_press: Cell::new(None),
                hover_link: Cell::new(false),
                dragging_cursor: Cell::new(false),
                saved_cursor: RefCell::new(None),
                built: RefCell::new(None),
                metrics: RefCell::new(None),
                natural: Cell::new(None),
                overflow: Cell::new(false),
                cache: RefCell::new(None),
                generation: Cell::new(0),
                requested: RefCell::new(HashMap::new()),
                textures: RefCell::new(HashMap::new()),
                animations: RefCell::new(HashMap::new()),
                anim_timer: RefCell::new(None),
                recheck_timer: RefCell::new(None),
                watches: RefCell::new(VisibilityWatchHandle::new()),
                #[cfg(test)]
                anim_ticks: Cell::new(0),
            }
        }
    }

    impl ObjectImpl for ReplyText {
        fn properties() -> &'static [glib::ParamSpec] {
            static PROPS: OnceLock<Vec<glib::ParamSpec>> = OnceLock::new();
            PROPS.get_or_init(|| {
                vec![
                    glib::ParamSpecBoolean::builder("overflow")
                        .read_only()
                        .build(),
                ]
            })
        }

        fn property(&self, _id: usize, pspec: &glib::ParamSpec) -> glib::Value {
            match pspec.name() {
                "overflow" => self.overflow.get().to_value(),
                _ => unreachable!("unknown property"),
            }
        }

        fn constructed(&self) {
            self.parent_constructed();
            let obj = self.obj();
            self.more.set_parent(&*obj);
            self.more.set_child_visible(false);
            // Clicks fall through to the row / list item.
            self.more.set_can_target(false);
            self.install_link_controllers();
        }

        fn dispose(&self) {
            self.stop_anim_and_detach_watches();
            self.animations.borrow_mut().clear();
            clear_active_selection_if(&self.obj());
            self.selection.set(None);
            self.drag.set(None);
            self.press_middle_link.set(None);
            self.more.unparent();
        }
    }

    impl WidgetImpl for ReplyText {
        fn map(&self) {
            self.parent_map();
            self.sync_anim_watches_and_timer();
        }

        fn unmap(&self) {
            self.stop_anim_and_detach_watches();
            self.obj().clear_selection();
            self.drag.set(None);
            self.press_middle_link.set(None);
            self.last_press.set(None);
            self.dragging_cursor.set(false);
            self.hover_link.set(false);
            self.sync_cursor();
            self.parent_unmap();
        }

        fn request_mode(&self) -> gtk4::SizeRequestMode {
            gtk4::SizeRequestMode::HeightForWidth
        }

        fn measure(&self, orientation: gtk4::Orientation, for_size: i32) -> (i32, i32, i32, i32) {
            let more_shown = self.show_more.get() && self.max_lines.get().is_some();
            if orientation == gtk4::Orientation::Horizontal {
                let nat = self.natural_width();
                let mut min = nat.min(MIN_WIDTH);
                let mut nat = nat;
                if more_shown {
                    let (m, _, _, _) = self.more.measure(orientation, -1);
                    min = min.max(m);
                    nat = nat.max(m);
                }
                return (min, nat, -1, -1);
            }
            let width = if for_size > 0 {
                for_size
            } else {
                // Natural width including「查看更多」.
                self.measure(gtk4::Orientation::Horizontal, -1).1
            };
            let (h, overflow) = self.with_metrics(width, |m| (m.shown_height(), m.overflow));
            let overflow = overflow || self.forced();
            if more_shown && overflow {
                let (m, n, _, _) = self.more.measure(orientation, width);
                (h + MORE_SPACING + m, h + MORE_SPACING + n, -1, -1)
            } else {
                (h, h, -1, -1)
            }
        }

        fn size_allocate(&self, width: i32, height: i32, _baseline: i32) {
            let (shown, overflow) = self.with_metrics(width, |m| (m.shown_height(), m.overflow));
            let overflow = overflow || self.forced();
            let more = self.show_more.get() && self.max_lines.get().is_some() && overflow;
            if self.more.is_child_visible() != more {
                self.more.set_child_visible(more);
            }
            if more {
                let (_, more_h, _, _) = self.more.measure(gtk4::Orientation::Vertical, width);
                let y = shown + MORE_SPACING;
                let more_h = more_h.max(height - y).max(0);
                self.more
                    .size_allocate(&gtk4::Allocation::new(0, y, width, more_h), -1);
            }
            if self.overflow.get() != overflow {
                self.overflow.set(overflow);
                // Observers must not resize from this handler.
                self.obj().notify("overflow");
            }
            // If narrowing a folded widget hid part of an active selection
            // behind the fold/ellipsis, clamp it to the new visible range.
            if self.max_lines.get().is_some()
                && let Some(sel) = self.selection.get()
            {
                let max_byte = self.visible_end_byte(width);
                if sel.anchor > max_byte || sel.cursor > max_byte {
                    let clamped = Selection {
                        anchor: sel.anchor.min(max_byte),
                        cursor: sel.cursor.min(max_byte),
                    };
                    self.set_selection(clamped.range().map(|_| clamped));
                }
            }
            self.request_textures();
            self.sync_anim_watches_and_timer();
        }

        fn snapshot(&self, snapshot: &gtk4::Snapshot) {
            let obj = self.obj();
            let width = obj.width();
            if width <= 0 || self.content.borrow().text.is_empty() {
                return;
            }
            // Theme / accent switched since the layout was built: same
            // size, new color attributes.
            let accent_changed = self
                .built
                .borrow()
                .as_ref()
                .is_some_and(|b| b.accent != self.more.color());
            if accent_changed {
                self.invalidate();
            }
            let (clip, placed) = self.with_metrics(width, |m| (m.clip, m.placed.clone()));
            if let Some(clip) = clip {
                snapshot.push_clip(&graphene::Rect::new(0.0, 0.0, width as f32, clip as f32));
            }
            if let Some(built) = self.built.borrow().as_ref() {
                if let Some((sel_start, sel_end)) = self.selection.get().and_then(Selection::range)
                {
                    self.snapshot_selection(snapshot, &built.layout, sel_start, sel_end);
                }
                snapshot.append_layout(&built.layout, &obj.color());
            }
            let scale = obj
                .native()
                .and_then(|n| n.surface())
                .map_or_else(|| obj.scale_factor() as f32, |s| s.scale() as f32)
                .max(1.0);
            let content = self.content.borrow();
            let textures = self.textures.borrow();
            let animations = self.animations.borrow();
            for p in &placed {
                let Some(slot) = content.emotes.get(p.slot) else {
                    continue;
                };
                // Animated current frame takes precedence over static texture.
                let texture = animations
                    .get(&slot.media_key)
                    .map(|st| &st.image.frame(st.frame_index).texture)
                    .or_else(|| textures.get(&slot.media_key));
                // Not loaded yet (or failed): the box stays empty.
                if let Some(texture) = texture {
                    let (bw, bh) = slot.box_dims(self.small_emote.get());
                    let rect = aspect_fit_snapped_rect(
                        texture.width(),
                        texture.height(),
                        p.x,
                        p.y,
                        bw as f32,
                        bh as f32,
                        scale,
                    );
                    snapshot.append_scaled_texture(texture, gsk::ScalingFilter::Trilinear, &rect);
                }
            }
            drop(animations);
            drop(textures);
            drop(content);
            if clip.is_some() {
                snapshot.pop();
            }
            obj.snapshot_child(&self.more, snapshot);
        }
    }

    impl ReplyText {
        /// Forced fold (only with a line limit, like the computed one).
        fn forced(&self) -> bool {
            self.force_overflow.get() && self.max_lines.get().is_some()
        }

        /// Index of the link run under `(x, y)` (widget coordinates): a drawn
        /// (not clipped, not past a line end) character of a link.
        pub(super) fn link_index_at(&self, x: f64, y: f64) -> Option<usize> {
            if self.content.borrow().links.is_empty() {
                return None;
            }
            let width = self.obj().width();
            let shown = self.with_metrics(width, |m| m.shown_height());
            if x < 0.0 || y < 0.0 || y >= f64::from(shown) || width <= 0 {
                return None;
            }
            let built = self.built.borrow();
            let built = built.as_ref()?;
            let scale = f64::from(pango::SCALE);
            let (inside, index, _) = built
                .layout
                .xy_to_index((x * scale) as i32, (y * scale) as i32);
            if !inside || index < 0 || in_ellipsis(&built.layout, index) {
                return None;
            }
            let index = index as u32;
            self.content
                .borrow()
                .links
                .iter()
                .position(|l| l.start <= index && index < l.end)
        }

        /// Index of the clickable run under `(x, y)` (widget coordinates):
        /// a drawn (not clipped, not past a line end) character of a link,
        /// and only while a primary handler is set.
        pub(super) fn link_at(&self, x: f64, y: f64) -> Option<usize> {
            if self.on_link.borrow().is_none() {
                return None;
            }
            self.link_index_at(x, y)
        }

        pub(super) fn has_selection(&self) -> bool {
            self.selection.get().and_then(Selection::range).is_some()
        }

        pub(super) fn set_selection(&self, sel: Option<Selection>) {
            let normalized = sel.filter(|s| s.range().is_some());
            if self.selection.get() == normalized {
                return;
            }
            self.selection.set(normalized);
            let obj = self.obj();
            if normalized.is_some() {
                set_active_selection(&obj);
            } else {
                clear_active_selection_if(&obj);
            }
            obj.queue_draw();
        }

        fn visible_end_byte(&self, width: i32) -> usize {
            self.with_metrics(width, |_| ());
            let built = self.built.borrow();
            let content = self.content.borrow();
            match built.as_ref() {
                Some(built) => visible_end_byte(&built.layout, self.max_lines.get(), &content.text),
                None => 0,
            }
        }

        /// Map widget coordinates `(x, y)` to a UTF-8 byte index clamped to
        /// the visible (non-folded, non-ellipsized) prefix of `Content::text`.
        pub(super) fn point_to_index(&self, x: f64, y: f64) -> Option<usize> {
            let width = self.obj().width();
            if width <= 0 || self.content.borrow().text.is_empty() {
                return None;
            }
            let shown = self.with_metrics(width, |m| m.shown_height());
            let built = self.built.borrow();
            let built = built.as_ref()?;
            let content = self.content.borrow();
            let max_byte = visible_end_byte(&built.layout, self.max_lines.get(), &content.text);
            if y < 0.0 {
                return Some(0);
            }
            if y >= f64::from(shown) {
                return Some(max_byte);
            }
            let scale = f64::from(pango::SCALE);
            let clamped_x = x.clamp(0.0, f64::from(width) + 1.0);
            let (_inside, index, trailing) = built
                .layout
                .xy_to_index((clamped_x * scale) as i32, (y * scale) as i32);
            if index < 0 {
                return Some(0);
            }
            if in_ellipsis(&built.layout, index) {
                return Some(max_byte);
            }
            let byte = advance_chars(&content.text, index as usize, trailing.max(0) as usize);
            Some(byte.min(max_byte))
        }

        /// Release focus only if an editable widget currently holds it so
        /// `Ctrl+C` acts on the newly selected text without scrolling lists.
        fn unfocus_editable(&self) {
            let Some(root) = self.obj().root() else {
                return;
            };
            let Ok(window) = root.downcast::<gtk4::Window>() else {
                return;
            };
            if is_editable_focus(&window) {
                gtk4::prelude::GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);
            }
        }

        /// Paint selection rectangles beneath text and inline emotes using the
        /// theme accent color at [`SELECTION_ALPHA`].
        fn snapshot_selection(
            &self,
            snapshot: &gtk4::Snapshot,
            layout: &pango::Layout,
            sel_start: usize,
            sel_end: usize,
        ) {
            let max_byte =
                visible_end_byte(layout, self.max_lines.get(), &self.content.borrow().text);
            let sel_start = sel_start.min(max_byte);
            let sel_end = sel_end.min(max_byte);
            if sel_start >= sel_end {
                return;
            }
            let accent = self.more.color();
            let sel_rgba =
                gdk::RGBA::new(accent.red(), accent.green(), accent.blue(), SELECTION_ALPHA);
            let limit = self.max_lines.get().map(|n| n.max(1) as i32);
            let scale = pango::SCALE as f32;
            let mut iter = layout.iter();
            let mut line_idx = 0i32;
            loop {
                if limit.is_some_and(|n| line_idx >= n) {
                    break;
                }
                if let Some(line) = iter.line_readonly() {
                    let line_start = line.start_index().max(0) as usize;
                    let line_end = line_start + line.length().max(0) as usize;
                    let (y0, y1) = iter.line_yrange();
                    let top = y0 as f32 / scale;
                    let height = ((y1 - y0) as f32 / scale).max(1.0);
                    let a = sel_start.max(line_start);
                    let b = sel_end.min(line_end);
                    if a < b {
                        let line_x = iter.line_extents().1.x();
                        let ranges = line.x_ranges(a as i32, b as i32);
                        for &[r0, r1] in ranges.as_chunks::<2>().0 {
                            let x0 = line_x + r0;
                            let x1 = line_x + r1;
                            let left = x0.min(x1) as f32 / scale;
                            let w = (x1 - x0).abs() as f32 / scale;
                            if w > 0.0 {
                                snapshot.append_color(
                                    &sel_rgba,
                                    &graphene::Rect::new(left, top, w, height),
                                );
                            }
                        }
                    } else if sel_start <= line_start
                        && sel_end > line_end
                        && line_start == line_end
                    {
                        snapshot.append_color(
                            &sel_rgba,
                            &graphene::Rect::new(0.0, top, EMPTY_LINE_SEL_WIDTH, height),
                        );
                    }
                }
                line_idx += 1;
                if !iter.next_line() {
                    break;
                }
            }
        }

        /// Apply desired temporary cursor (`text` while dragging > `pointer`
        /// over a link > widget's own cursor).
        pub(super) fn sync_cursor(&self) {
            let want = if self.dragging_cursor.get() {
                Some("text")
            } else if self.hover_link.get() {
                Some("pointer")
            } else {
                None
            };
            let obj = self.obj();
            let mut saved = self.saved_cursor.borrow_mut();
            match want {
                Some(name) => {
                    if saved.is_none() {
                        *saved = Some(obj.cursor());
                    }
                    obj.set_cursor_from_name(Some(name));
                }
                None => {
                    if let Some(previous) = saved.take() {
                        obj.set_cursor(previous.as_ref());
                    }
                }
            }
        }

        /// `pointer` over a link, the widget's own cursor elsewhere.
        pub(super) fn set_hover(&self, on_link: bool) {
            if self.hover_link.replace(on_link) != on_link {
                self.sync_cursor();
            }
        }

        pub(super) fn begin_drag(
            &self,
            start_x: f64,
            start_y: f64,
            time: u32,
        ) -> Option<gtk4::EventSequenceState> {
            let width = self.obj().width();
            if width <= 0 || self.content.borrow().text.is_empty() {
                self.drag.set(None);
                return Some(gtk4::EventSequenceState::Denied);
            }
            let shown = self.with_metrics(width, |m| m.shown_height());
            if start_y < 0.0 || start_y >= f64::from(shown) {
                self.drag.set(None);
                return Some(gtk4::EventSequenceState::Denied);
            }
            let hit = self.link_at(start_x, start_y);
            let Some(anchor) = self.point_to_index(start_x, start_y) else {
                self.drag.set(None);
                return Some(gtk4::EventSequenceState::Denied);
            };
            let had_selection_on_press = self.has_selection();
            let multi_click = if hit.is_some() {
                self.last_press.set(None);
                1
            } else {
                let settings = self.obj().settings();
                let dc_time = settings.gtk_double_click_time().max(0) as u32;
                let dc_dist = f64::from(settings.gtk_double_click_distance().max(0));
                let count = match self.last_press.get() {
                    Some((prev_t, prev_x, prev_y, prev_n))
                        if time != 0
                            && prev_t != 0
                            && time.wrapping_sub(prev_t) <= dc_time
                            && (start_x - prev_x).abs() <= dc_dist
                            && (start_y - prev_y).abs() <= dc_dist =>
                    {
                        match prev_n {
                            1 => 2,
                            2 => 3,
                            _ => 1,
                        }
                    }
                    _ => 1,
                };
                self.last_press.set(Some((time, start_x, start_y, count)));
                count
            };
            if multi_click >= 2 {
                let max_byte = self.visible_end_byte(width);
                let multi_base = {
                    let content = self.content.borrow();
                    if multi_click == 2 {
                        word_bounds_at(&content.text, anchor, max_byte)
                    } else {
                        paragraph_bounds_at(&content.text, anchor, max_byte)
                    }
                };
                self.set_selection(Some(Selection {
                    anchor: multi_base.0,
                    cursor: multi_base.1,
                }));
                if self.has_selection() {
                    self.unfocus_editable();
                }
                self.drag.set(Some(DragState {
                    start_x,
                    start_y,
                    anchor,
                    press_link: None,
                    had_selection_on_press,
                    dragging: false,
                    multi_click,
                    multi_base,
                }));
                return Some(gtk4::EventSequenceState::Claimed);
            }
            self.drag.set(Some(DragState {
                start_x,
                start_y,
                anchor,
                press_link: hit,
                had_selection_on_press,
                dragging: false,
                multi_click: 1,
                multi_base: (anchor, anchor),
            }));
            (hit.is_some() || had_selection_on_press).then_some(gtk4::EventSequenceState::Claimed)
        }

        pub(super) fn update_drag(
            &self,
            offset_x: f64,
            offset_y: f64,
        ) -> Option<gtk4::EventSequenceState> {
            let mut state = self.drag.get()?;
            let mut claim = false;
            if !state.dragging {
                if !self.obj().drag_check_threshold(
                    0,
                    0,
                    offset_x.round() as i32,
                    offset_y.round() as i32,
                ) {
                    return None;
                }
                state.dragging = true;
                state.press_link = None;
                self.last_press.set(None);
                self.unfocus_editable();
                self.dragging_cursor.set(true);
                self.sync_cursor();
                claim = true;
            }
            self.drag.set(Some(state));
            let Some(cur) = self.point_to_index(state.start_x + offset_x, state.start_y + offset_y)
            else {
                return claim.then_some(gtk4::EventSequenceState::Claimed);
            };
            let sel = if state.multi_click >= 2 {
                let (base_start, base_end) = state.multi_base;
                if cur < base_start {
                    Selection {
                        anchor: base_end,
                        cursor: cur,
                    }
                } else if cur > base_end {
                    Selection {
                        anchor: base_start,
                        cursor: cur,
                    }
                } else {
                    Selection {
                        anchor: base_start,
                        cursor: base_end,
                    }
                }
            } else {
                Selection {
                    anchor: state.anchor,
                    cursor: cur,
                }
            };
            self.set_selection(sel.range().map(|_| sel));
            claim.then_some(gtk4::EventSequenceState::Claimed)
        }

        pub(super) fn end_drag(
            &self,
            offset_x: f64,
            offset_y: f64,
        ) -> Option<gtk4::EventSequenceState> {
            let state = self.drag.take()?;
            self.dragging_cursor.set(false);
            self.sync_cursor();
            if state.dragging || state.multi_click >= 2 {
                if !self.has_selection() {
                    self.set_selection(None);
                }
                return Some(gtk4::EventSequenceState::Claimed);
            }
            if let Some(pressed) = state.press_link {
                self.set_selection(None);
                if self.link_at(state.start_x + offset_x, state.start_y + offset_y) == Some(pressed)
                {
                    // Clone both out first: the handler may push a page that
                    // rebinds or drops this widget.
                    let link = self
                        .content
                        .borrow()
                        .links
                        .get(pressed)
                        .map(|l| l.link.clone());
                    let handler = self.on_link.borrow().clone();
                    if let (Some(link), Some(handler)) = (link, handler) {
                        handler(&link);
                    }
                }
                return Some(gtk4::EventSequenceState::Claimed);
            }
            if state.had_selection_on_press {
                self.set_selection(None);
                return Some(gtk4::EventSequenceState::Claimed);
            }
            Some(gtk4::EventSequenceState::Denied)
        }

        pub(super) fn cancel_drag(&self) {
            self.drag.set(None);
            self.dragging_cursor.set(false);
            self.sync_cursor();
        }

        /// Unified primary-button drag/click controller (Target phase) +
        /// motion controller for link hover cursor.
        fn install_link_controllers(&self) {
            let obj = self.obj();
            let drag = gtk4::GestureDrag::new();
            drag.set_button(gdk::BUTTON_PRIMARY);
            drag.set_propagation_phase(gtk4::PropagationPhase::Target);
            {
                let weak = obj.downgrade();
                drag.connect_drag_begin(move |gesture, start_x, start_y| {
                    let Some(obj) = weak.upgrade() else {
                        return;
                    };
                    let time = gesture.current_event_time();
                    if let Some(state) = obj.imp().begin_drag(start_x, start_y, time) {
                        gesture.set_state(state);
                    }
                });
            }
            {
                let weak = obj.downgrade();
                drag.connect_drag_update(move |gesture, offset_x, offset_y| {
                    let Some(obj) = weak.upgrade() else {
                        return;
                    };
                    if let Some(state) = obj.imp().update_drag(offset_x, offset_y) {
                        gesture.set_state(state);
                    }
                });
            }
            {
                let weak = obj.downgrade();
                drag.connect_drag_end(move |gesture, offset_x, offset_y| {
                    let Some(obj) = weak.upgrade() else {
                        return;
                    };
                    if let Some(state) = obj.imp().end_drag(offset_x, offset_y) {
                        gesture.set_state(state);
                    }
                });
            }
            {
                let weak = obj.downgrade();
                drag.connect_cancel(move |_, _| {
                    if let Some(obj) = weak.upgrade() {
                        obj.imp().cancel_drag();
                    }
                });
            }
            obj.add_controller(drag);

            let motion = gtk4::EventControllerMotion::new();
            let weak = obj.downgrade();
            motion.connect_motion(move |_, x, y| {
                if let Some(obj) = weak.upgrade() {
                    let imp = obj.imp();
                    imp.set_hover(imp.link_at(x, y).is_some());
                }
            });
            let weak = obj.downgrade();
            motion.connect_leave(move |_| {
                if let Some(obj) = weak.upgrade() {
                    obj.imp().set_hover(false);
                }
            });
            obj.add_controller(motion);

            let middle = gtk4::GestureClick::new();
            middle.set_button(gdk::BUTTON_MIDDLE);
            middle.set_propagation_phase(gtk4::PropagationPhase::Target);
            {
                let weak = obj.downgrade();
                middle.connect_pressed(move |gesture, _, x, y| {
                    let Some(obj) = weak.upgrade() else {
                        return;
                    };
                    let imp = obj.imp();
                    let Some(handler) = imp.on_link_middle.borrow().clone() else {
                        imp.press_middle_link.set(None);
                        gesture.set_state(gtk4::EventSequenceState::Denied);
                        return;
                    };
                    let hit = imp.link_index_at(x, y).filter(|&idx| {
                        imp.content
                            .borrow()
                            .links
                            .get(idx)
                            .is_some_and(|l| (handler.accepts)(&l.link))
                    });
                    imp.press_middle_link.set(hit);
                    if hit.is_some() {
                        gesture.set_state(gtk4::EventSequenceState::Claimed);
                    } else {
                        gesture.set_state(gtk4::EventSequenceState::Denied);
                    }
                });
            }
            {
                let weak = obj.downgrade();
                middle.connect_released(move |_, _, x, y| {
                    let Some(obj) = weak.upgrade() else {
                        return;
                    };
                    let imp = obj.imp();
                    let Some(pressed) = imp.press_middle_link.take() else {
                        return;
                    };
                    if imp.link_index_at(x, y) != Some(pressed) {
                        return;
                    }
                    let link = imp
                        .content
                        .borrow()
                        .links
                        .get(pressed)
                        .map(|l| l.link.clone());
                    let handler = imp.on_link_middle.borrow().clone();
                    if let (Some(link), Some(handler)) = (link, handler)
                        && (handler.accepts)(&link)
                    {
                        (handler.on_click)(&link);
                    }
                });
            }
            {
                let weak = obj.downgrade();
                middle.connect_cancel(move |_, _| {
                    if let Some(obj) = weak.upgrade() {
                        obj.imp().press_middle_link.set(None);
                    }
                });
            }
            obj.add_controller(middle);
        }

        /// Drop the layout and every cached measurement.
        pub(super) fn invalidate(&self) {
            self.built.replace(None);
            self.metrics.replace(None);
            self.natural.set(None);
        }

        /// Make sure `built` holds a layout for the current content, font
        /// and colors.
        fn ensure_layout(&self) {
            let obj = self.obj();
            let ctx = obj.pango_context();
            if let Some(built) = self.built.borrow().as_ref()
                && built.serial == ctx.serial()
            {
                return;
            }
            self.metrics.replace(None);
            self.natural.set(None);
            let built = self.build_layout(&ctx);
            self.built.replace(Some(built));
        }

        fn build_layout(&self, ctx: &pango::Context) -> Built {
            let obj = self.obj();
            let content = self.content.borrow();
            let layout = obj.create_pango_layout(Some(&content.text));
            layout.set_wrap(pango::WrapMode::WordChar);
            if let Some(n) = self.max_lines.get() {
                layout.set_ellipsize(pango::EllipsizeMode::End);
                layout.set_height(-(n.max(1) as i32));
            }
            let fm = ctx.metrics(ctx.font_description().as_ref(), None);
            let (ascent, descent) = (fm.ascent(), fm.descent());
            let mid = (descent - ascent) / 2;
            let line_h = self
                .line_height
                .get()
                .map(|px| px * pango::SCALE)
                .unwrap_or_else(|| {
                    ((f64::from(ascent + descent) * LINE_FACTOR).round() as i32)
                        .max((self.small_emote.get() + 2 * LINE_PAD) * pango::SCALE)
                });
            let accent = self.more.color();
            let channel = |v: f32| (v.clamp(0.0, 1.0) * 65535.0).round() as u16;

            let attrs = pango::AttrList::new();
            for piece in &content.pieces {
                let mut list: Vec<pango::Attribute> = Vec::new();
                let mut line_height = Some(line_h);
                match piece.kind {
                    PieceKind::Plain => {}
                    PieceKind::Accent => {
                        list.push(
                            pango::AttrColor::new_foreground(
                                channel(accent.red()),
                                channel(accent.green()),
                                channel(accent.blue()),
                            )
                            .into(),
                        );
                        if accent.alpha() < 1.0 {
                            list.push(
                                pango::AttrInt::new_foreground_alpha(channel(accent.alpha()))
                                    .into(),
                            );
                        }
                    }
                    PieceKind::ChatUser => {
                        list.push(pango::AttrFloat::new_scale(0.86).into());
                        list.push(pango::AttrInt::new_weight(pango::Weight::Semibold).into());
                        list.push(
                            pango::AttrColor::new_foreground(
                                channel(accent.red()),
                                channel(accent.green()),
                                channel(accent.blue()),
                            )
                            .into(),
                        );
                        if accent.alpha() < 1.0 {
                            list.push(
                                pango::AttrInt::new_foreground_alpha(channel(accent.alpha()))
                                    .into(),
                            );
                        }
                    }
                    PieceKind::ChatColon => {
                        list.push(pango::AttrFloat::new_scale(0.86).into());
                        list.push(pango::AttrInt::new_foreground_alpha(channel(0.60)).into());
                    }
                    PieceKind::Emote(slot) => {
                        let emote = &content.emotes[slot];
                        let (bw_px, bh_px) = emote.box_dims(self.small_emote.get());
                        let bw = bw_px * pango::SCALE;
                        let bh = bh_px * pango::SCALE;
                        let rect = pango::Rectangle::new(0, mid - bh / 2, bw, bh);
                        list.push(pango::AttrShape::new(&rect, &rect).into());
                        if bh_px > self.small_emote.get() {
                            // Its own height decides the line.
                            line_height = None;
                        }
                    }
                }
                if let Some(h) = line_height {
                    list.push(pango::AttrInt::new_line_height_absolute(h).into());
                }
                for mut attr in list {
                    attr.set_start_index(piece.start);
                    attr.set_end_index(piece.end);
                    attrs.insert(attr);
                }
            }
            layout.set_attributes(Some(&attrs));
            Built {
                layout,
                serial: ctx.serial(),
                mid,
                small_emote: self.small_emote.get(),
                accent,
            }
        }

        fn natural_width(&self) -> i32 {
            if let Some(w) = self.natural.get() {
                return w;
            }
            if self.content.borrow().text.is_empty() {
                return 0;
            }
            self.ensure_layout();
            let built = self.built.borrow();
            let Some(built) = built.as_ref() else {
                return 0;
            };
            let layout = built.layout.copy();
            layout.set_width(-1);
            let w = ceil_px(layout.extents().1.width());
            self.natural.set(Some(w));
            w
        }

        /// Run `f` on the metrics at `width`, (re)computing them and
        /// setting the layout's width as needed.
        pub(super) fn with_metrics<R>(&self, width: i32, f: impl FnOnce(&Metrics) -> R) -> R {
            let empty = self.content.borrow().text.is_empty();
            if empty || width <= 0 {
                return f(&Metrics {
                    width,
                    height: 0,
                    clip: None,
                    overflow: false,
                    placed: Vec::new(),
                });
            }
            self.ensure_layout();
            let built = self.built.borrow();
            let built = built.as_ref().expect("layout just built");
            let want = width * pango::SCALE;
            if built.layout.width() != want {
                built.layout.set_width(want);
            }
            if let Some(m) = self.metrics.borrow().as_ref()
                && m.width == width
            {
                return f(m);
            }
            let m = compute_metrics(built, &self.content.borrow(), self.max_lines.get(), width);
            let r = f(&m);
            self.metrics.replace(Some(m));
            r
        }

        /// Collect distinct emote requests at the current device scale, picking
        /// the largest supersampled bucket when one URL appears in both small
        /// and large slots.
        fn collect_emote_requests(
            &self,
            scale: f64,
        ) -> Vec<(String, String, Option<String>, u32, bool)> {
            collect_emote_requests_for(&self.content.borrow().emotes, self.small_emote.get(), scale)
        }

        /// Request every distinct emote at the current device scale.
        fn request_textures(&self) {
            let Some(cache) = self.cache.borrow().clone() else {
                return;
            };
            let obj = self.obj();
            let scale = obj
                .native()
                .and_then(|n| n.surface())
                .map_or_else(|| f64::from(obj.scale_factor()), |s| s.scale())
                .max(1.0);
            let wanted = self.collect_emote_requests(scale);
            let generation = self.generation.get();
            for (media_key, static_url, anim_url, max_px, bare_static) in wanted {
                if let Some(anim_url) = anim_url {
                    let req = bili_api::image_url_width(&anim_url, 0);
                    let static_guard = (!static_url.is_empty()).then(|| {
                        if bare_static {
                            bili_api::image_url_width(&static_url, 0)
                        } else {
                            emote_url(&static_url, max_px)
                        }
                    });
                    let already = self.requested.borrow().get(&media_key).cloned();
                    if already.as_deref() == Some(req.as_str())
                        || (static_guard.is_some() && already == static_guard)
                    {
                        continue;
                    }
                    self.requested
                        .borrow_mut()
                        .insert(media_key.clone(), req.clone());

                    let alive_weak = obj.downgrade();
                    let alive_key = media_key.clone();
                    let alive_guard = req.clone();
                    let is_alive = move || {
                        alive_weak.upgrade().is_some_and(|o| {
                            let imp = o.imp();
                            imp.generation.get() == generation
                                && imp.requested.borrow().get(&alive_key) == Some(&alive_guard)
                        })
                    };
                    let weak = obj.downgrade();
                    let guard = req.clone();
                    let fallback_cache = Rc::clone(&cache);
                    let fallback_static = static_url;
                    let fallback_anim = anim_url;
                    let key_cb = media_key;
                    cache.request_animated_emote_while(&req, is_alive, move |image| {
                        let Some(obj) = weak.upgrade() else {
                            return;
                        };
                        let imp = obj.imp();
                        if imp.generation.get() != generation
                            || imp.requested.borrow().get(&key_cb) != Some(&guard)
                        {
                            return;
                        }
                        match image {
                            Some(DecodedImage::Animated(anim)) if anim.is_animated() => {
                                let delay = anim.frame(0).delay_ms;
                                imp.textures.borrow_mut().remove(&key_cb);
                                imp.animations.borrow_mut().insert(
                                    key_cb.clone(),
                                    EmoteAnimState {
                                        image: anim,
                                        frame_index: 0,
                                        next_due: Instant::now()
                                            + Duration::from_millis(u64::from(delay)),
                                    },
                                );
                                obj.queue_draw();
                                imp.sync_anim_watches_and_timer();
                            }
                            Some(DecodedImage::Animated(anim)) => {
                                let tex = anim.frame(0).texture.clone();
                                imp.animations.borrow_mut().remove(&key_cb);
                                imp.textures.borrow_mut().insert(key_cb.clone(), tex);
                                obj.queue_draw();
                                imp.sync_anim_watches_and_timer();
                            }
                            Some(DecodedImage::Static(tex)) => {
                                imp.animations.borrow_mut().remove(&key_cb);
                                imp.textures.borrow_mut().insert(key_cb.clone(), tex);
                                obj.queue_draw();
                                imp.sync_anim_watches_and_timer();
                            }
                            None => {
                                if !fallback_static.is_empty() && fallback_static != fallback_anim {
                                    imp.request_static_emote(
                                        &fallback_cache,
                                        key_cb.clone(),
                                        &fallback_static,
                                        max_px,
                                        bare_static,
                                        generation,
                                    );
                                }
                            }
                        }
                    });
                } else {
                    self.request_static_emote(
                        &cache,
                        media_key,
                        &static_url,
                        max_px,
                        bare_static,
                        generation,
                    );
                }
            }
        }

        fn request_static_emote(
            &self,
            cache: &Rc<CoverCache>,
            media_key: String,
            static_url: &str,
            px: u32,
            bare_static: bool,
            generation: u64,
        ) {
            if static_url.is_empty() {
                return;
            }
            let full = if bare_static {
                bili_api::image_url_width(static_url, 0)
            } else {
                emote_url(static_url, px)
            };
            if self.requested.borrow().get(&media_key) == Some(&full) {
                return;
            }
            self.requested
                .borrow_mut()
                .insert(media_key.clone(), full.clone());
            // Log the size suffix only, never the URL.
            if tracing::enabled!(tracing::Level::DEBUG)
                && let Some((_, suffix)) = full.rsplit_once('@')
            {
                tracing::debug!(suffix, "reply emote fetch");
            }
            let obj = self.obj();
            let alive_weak = obj.downgrade();
            let alive_key = media_key.clone();
            let alive_guard = full.clone();
            let is_alive = move || {
                alive_weak.upgrade().is_some_and(|o| {
                    let imp = o.imp();
                    imp.generation.get() == generation
                        && imp.requested.borrow().get(&alive_key) == Some(&alive_guard)
                })
            };
            let weak = obj.downgrade();
            let guard = full.clone();
            cache.request_while(&full, is_alive, move |texture| {
                let Some(obj) = weak.upgrade() else {
                    return;
                };
                let imp = obj.imp();
                if imp.generation.get() != generation
                    || imp.requested.borrow().get(&media_key) != Some(&guard)
                {
                    return;
                }
                if let Some(texture) = texture {
                    imp.animations.borrow_mut().remove(&media_key);
                    imp.textures
                        .borrow_mut()
                        .insert(media_key.clone(), texture.clone());
                    obj.queue_draw();
                }
            });
        }

        /// Keys of animated emotes that are actually placed (not folded away
        /// or ellipsized) at the last layout width.
        fn placed_anim_keys(&self) -> HashSet<String> {
            let animations = self.animations.borrow();
            if animations.is_empty() {
                return HashSet::new();
            }
            let content = self.content.borrow();
            let mut keys = HashSet::new();
            if let Some(m) = self.metrics.borrow().as_ref() {
                for p in &m.placed {
                    if let Some(slot) = content.emotes.get(p.slot)
                        && animations.contains_key(&slot.media_key)
                    {
                        keys.insert(slot.media_key.clone());
                    }
                }
            }
            keys
        }

        pub(super) fn stop_anim_timers(&self) {
            if let Some(id) = self.anim_timer.borrow_mut().take() {
                id.remove();
            }
            if let Some(id) = self.recheck_timer.borrow_mut().take() {
                id.remove();
            }
        }

        pub(super) fn stop_anim_and_detach_watches(&self) {
            self.stop_anim_timers();
            self.watches.borrow_mut().detach();
        }

        pub(super) fn sync_anim_watches_and_timer(&self) {
            let has_placed_anim = !self.placed_anim_keys().is_empty();
            let obj = self.obj();
            if !has_placed_anim || !obj.is_mapped() {
                self.stop_anim_and_detach_watches();
                return;
            }
            if !self.watches.borrow().is_attached() {
                let weak_s = obj.downgrade();
                let weak_t = obj.downgrade();
                self.watches.borrow_mut().attach(
                    obj.upcast_ref(),
                    true,
                    move || {
                        if let Some(o) = weak_s.upgrade() {
                            o.imp().on_anim_scroll_changed();
                        }
                    },
                    move || {
                        if let Some(o) = weak_t.upgrade() {
                            o.imp().sync_anim_timer();
                        }
                    },
                );
            }
            self.sync_anim_timer();
        }

        fn on_anim_scroll_changed(&self) {
            self.sync_anim_timer();
            let obj = self.obj();
            if !obj.is_mapped() || self.placed_anim_keys().is_empty() {
                return;
            }
            let weak = obj.downgrade();
            let id =
                glib::timeout_add_local_once(Duration::from_millis(SCROLL_RECHECK_MS), move || {
                    let Some(o) = weak.upgrade() else {
                        return;
                    };
                    o.imp().recheck_timer.borrow_mut().take();
                    o.imp().sync_anim_timer();
                });
            if let Some(old) = self.recheck_timer.borrow_mut().replace(id) {
                old.remove();
            }
        }

        fn sync_anim_timer(&self) {
            let placed_keys = self.placed_anim_keys();
            let obj = self.obj();
            if placed_keys.is_empty() || !can_play_widget(obj.upcast_ref(), true) {
                if let Some(id) = self.anim_timer.borrow_mut().take() {
                    id.remove();
                }
                return;
            }
            let now = Instant::now();
            let mut earliest: Option<Instant> = None;
            {
                let mut anims = self.animations.borrow_mut();
                for key in &placed_keys {
                    if let Some(st) = anims.get_mut(key) {
                        if st.next_due <= now {
                            let delay = st.image.frame(st.frame_index).delay_ms;
                            st.next_due = now + Duration::from_millis(u64::from(delay));
                        }
                        earliest = Some(match earliest {
                            Some(cur) => cur.min(st.next_due),
                            None => st.next_due,
                        });
                    }
                }
            }
            let Some(next_at) = earliest else {
                return;
            };
            let wait = next_at
                .saturating_duration_since(now)
                .max(Duration::from_millis(1));
            let weak = obj.downgrade();
            let id = glib::timeout_add_local_once(wait, move || {
                let Some(o) = weak.upgrade() else {
                    return;
                };
                o.imp().on_anim_timer_tick();
            });
            if let Some(old) = self.anim_timer.borrow_mut().replace(id) {
                old.remove();
            }
        }

        fn on_anim_timer_tick(&self) {
            self.anim_timer.borrow_mut().take();
            let placed_keys = self.placed_anim_keys();
            let obj = self.obj();
            if placed_keys.is_empty() || !can_play_widget(obj.upcast_ref(), true) {
                return;
            }
            let now = Instant::now();
            let horizon = now + Duration::from_millis(ANIM_COALESCE_WINDOW_MS);
            let mut advanced = false;
            {
                let mut anims = self.animations.borrow_mut();
                for key in &placed_keys {
                    if let Some(st) = anims.get_mut(key)
                        && st.next_due <= horizon
                    {
                        st.frame_index = (st.frame_index + 1) % st.image.frame_count();
                        let delay = st.image.frame(st.frame_index).delay_ms;
                        st.next_due = now + Duration::from_millis(u64::from(delay));
                        advanced = true;
                    }
                }
            }
            if advanced {
                #[cfg(test)]
                self.anim_ticks.set(self.anim_ticks.get() + 1);
                obj.queue_draw();
            }
            self.sync_anim_timer();
        }
    }

    /// Lay out at `width` (the layout's width is already set) and find the
    /// fold and the emote boxes.
    pub(super) fn compute_metrics(
        built: &Built,
        content: &Content,
        max_lines: Option<u32>,
        width: i32,
    ) -> Metrics {
        let layout = &built.layout;
        let height = ceil_px(layout.extents().1.height());
        let lines = layout.line_count();
        let mut clip = None;
        let limit = max_lines.map(|n| n.max(1) as i32);
        if let Some(n) = limit
            && lines > n
        {
            let mut iter = layout.iter();
            for _ in 1..n {
                iter.next_line();
            }
            clip = Some(ceil_px(iter.line_yrange().1));
        }
        let overflow = clip.is_some() || (limit.is_some() && layout.is_ellipsized());

        let mut placed = Vec::new();
        if !content.emotes.is_empty() {
            let mut iter = layout.iter();
            let mut line = 0i32;
            loop {
                match iter.run_readonly() {
                    Some(run) => {
                        if limit.is_none_or(|n| line < n) {
                            place_run(&run, iter.baseline(), built, content, &mut placed);
                        }
                    }
                    None => line += 1,
                }
                if !iter.next_run() {
                    break;
                }
            }
        }
        Metrics {
            width,
            height,
            clip,
            overflow,
            placed,
        }
    }

    /// `index` lies under the「…」of an ellipsized paragraph. That run's
    /// item covers the hidden text, so `xy_to_index` on the「…」lands in
    /// text that is not drawn (possibly a link): such hits do not count.
    fn in_ellipsis(layout: &pango::Layout, index: i32) -> bool {
        if !layout.is_ellipsized() {
            return false;
        }
        let mut iter = layout.iter();
        loop {
            if let Some(run) = iter.run_readonly() {
                let item = run.item();
                if item.offset() <= index && index < item.offset() + item.length() {
                    return (item.analysis().flags() & (pango::ANALYSIS_FLAG_IS_ELLIPSIS as u8))
                        != 0;
                }
            }
            if !iter.next_run() {
                return false;
            }
        }
    }

    /// Byte offset past the last visible character (before any ellipsis run or
    /// folded line past `max_lines`).
    pub(super) fn visible_end_byte(
        layout: &pango::Layout,
        max_lines: Option<u32>,
        text: &str,
    ) -> usize {
        if max_lines.is_none() && !layout.is_ellipsized() {
            return text.len();
        }
        let limit = max_lines.map(|n| n.max(1) as i32);
        let mut iter = layout.iter();
        let mut line = 0i32;
        let mut end = 0usize;
        loop {
            if limit.is_some_and(|n| line >= n) {
                break;
            }
            match iter.run_readonly() {
                Some(run) => {
                    let item = run.item();
                    let offset = item.offset().max(0) as usize;
                    if layout.is_ellipsized()
                        && (item.analysis().flags() & (pango::ANALYSIS_FLAG_IS_ELLIPSIS as u8)) != 0
                    {
                        return clamp_char_boundary(text, offset);
                    }
                    let run_end = (item.offset() + item.length()).max(0) as usize;
                    end = end.max(run_end);
                }
                None => {
                    if let Some(layout_line) = iter.line_readonly() {
                        let line_end =
                            (layout_line.start_index() + layout_line.length()).max(0) as usize;
                        end = end.max(line_end);
                    }
                    line += 1;
                }
            }
            if !iter.next_run() {
                break;
            }
        }
        clamp_char_boundary(text, end)
    }

    /// Emotes inside one laid-out run. Only real shape runs count: every
    /// glyph empty (shape boxes draw nothing) and one glyph per char. That
    /// rejects the ellipsis run, which covers the hidden text's byte range
    /// with a single glyph.
    fn place_run(
        run: &pango::GlyphItem,
        baseline: i32,
        built: &Built,
        content: &Content,
        placed: &mut Vec<Placed>,
    ) {
        let item = run.item();
        let glyphs = run.glyph_string();
        let info = glyphs.glyph_info();
        if info.is_empty()
            || info.len() != item.num_chars().max(0) as usize
            || info.iter().any(|g| g.glyph() != pango::GLYPH_EMPTY)
        {
            return;
        }
        let (start, end) = (item.offset(), item.offset() + item.length());
        for (slot, emote) in content.emotes.iter().enumerate() {
            if emote.byte < start || emote.byte >= end {
                continue;
            }
            let pos = built.layout.index_to_pos(emote.byte);
            let x = pos.x().min(pos.x() + pos.width());
            let (_, bh_px) = emote.box_dims(built.small_emote);
            let size = bh_px * pango::SCALE;
            let top = baseline + built.mid - size / 2;
            placed.push(Placed {
                slot,
                x: x as f32 / pango::SCALE as f32,
                y: top as f32 / pango::SCALE as f32,
            });
        }
    }
}

glib::wrapper! {
    pub struct ReplyText(ObjectSubclass<imp::ReplyText>)
        @extends gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl ReplyText {
    pub fn new() -> Self {
        glib::Object::new()
    }

    /// Cover cache used for emote images (without one, boxes stay empty).
    pub fn set_cache(&self, cache: &Rc<CoverCache>) {
        *self.imp().cache.borrow_mut() = Some(Rc::clone(cache));
    }

    /// Show `spans`; `fallback` (normally `reply.text`) is used when there
    /// are no spans.
    pub fn set_spans(&self, spans: &[ReplySpan], fallback: &str) {
        self.set_content("", spans, fallback);
    }

    /// Like [`Self::set_spans`] with an accent-colored `lead` before the
    /// spans (preview lines: `"名字: "`). Empty `lead` = none.
    pub fn set_content(&self, lead: &str, spans: &[ReplySpan], fallback: &str) {
        let imp = self.imp();
        let content = build_content(lead, spans, fallback, imp.time_links.get());
        if *imp.content.borrow() == content {
            return;
        }
        self.update_property(&[gtk4::accessible::Property::Label(&content.plain)]);
        self.clear_selection();
        imp.drag.set(None);
        imp.press_middle_link.set(None);
        imp.last_press.set(None);
        imp.dragging_cursor.set(false);
        imp.hover_link.set(false);
        imp.sync_cursor();
        imp.content.replace(content);
        self.reset_images();
        imp.invalidate();
        self.queue_resize();
    }

    /// Bind a live chat line (`uname：` prefix + inline/big emote pieces).
    pub fn set_live_chat(&self, uname: &str, pieces: &[LiveChatPiece]) {
        let imp = self.imp();
        let content = build_live_chat_content(uname, pieces);
        if *imp.content.borrow() == content {
            return;
        }
        self.update_property(&[gtk4::accessible::Property::Label(&content.plain)]);
        self.clear_selection();
        imp.drag.set(None);
        imp.press_middle_link.set(None);
        imp.last_press.set(None);
        imp.dragging_cursor.set(false);
        imp.hover_link.set(false);
        imp.sync_cursor();
        imp.content.replace(content);
        self.reset_images();
        imp.invalidate();
        self.queue_resize();
    }

    /// Fold at `max_lines` total lines (`None` = never).
    pub fn set_max_lines(&self, max_lines: Option<u32>) {
        let imp = self.imp();
        if imp.max_lines.get() == max_lines {
            return;
        }
        self.clear_selection();
        imp.max_lines.set(max_lines);
        imp.invalidate();
        self.queue_resize();
    }

    pub fn set_line_height(&self, px: Option<i32>) {
        let imp = self.imp();
        let px = px.map(|value| value.max(1));
        if imp.line_height.replace(px) != px {
            imp.invalidate();
            self.queue_resize();
        }
    }

    pub fn set_small_emote(&self, px: i32) {
        let imp = self.imp();
        let px = px.max(1);
        if imp.small_emote.replace(px) != px {
            imp.invalidate();
            self.reset_images();
            self.queue_resize();
        }
    }

    /// Show the built-in「查看更多」line under folded text.
    pub fn set_show_more(&self, show: bool) {
        let imp = self.imp();
        if imp.show_more.get() != show {
            imp.show_more.set(show);
            self.queue_resize();
        }
    }

    /// Fold even when the text fits (server-side truncation): with a line
    /// limit and `show_more`,「查看更多」is always shown.
    pub fn set_force_overflow(&self, force: bool) {
        let imp = self.imp();
        if imp.force_overflow.get() != force {
            imp.force_overflow.set(force);
            self.queue_resize();
        }
    }

    /// Make timestamps accented and clickable ([`RichLink::Seek`]). Read
    /// by the next [`Self::set_content`]; set it before binding content.
    pub fn set_time_links(&self, enabled: bool) {
        self.imp().time_links.set(enabled);
    }

    /// Handler for clicks on @ mentions, links and (if enabled)
    /// timestamps. `None`: they are only colored.
    pub fn set_on_link(&self, handler: Option<LinkFn>) {
        let imp = self.imp();
        if handler.is_none() {
            if let Some(mut drag) = imp.drag.get() {
                drag.press_link = None;
                imp.drag.set(Some(drag));
            }
            imp.set_hover(false);
        }
        imp.on_link.replace(handler);
    }

    /// Handler for middle-clicks on links (e.g. background tab open for
    /// playable video / PGC / live links).
    pub fn set_on_link_middle(&self, handler: Option<MiddleLinkHandler>) {
        let imp = self.imp();
        if handler.is_none() {
            imp.press_middle_link.set(None);
        }
        imp.on_link_middle.replace(handler);
    }

    /// Read-only link hit-test under `(x, y)` (widget coordinates).
    pub fn link_at_point(&self, x: f64, y: f64) -> Option<RichLink> {
        let imp = self.imp();
        let idx = imp.link_index_at(x, y)?;
        imp.content.borrow().links.get(idx).map(|l| l.link.clone())
    }

    /// A clickable run is under `(x, y)` (widget coordinates). Hosts with
    /// their own click gesture on this widget leave such presses alone.
    pub fn has_link_at(&self, x: f64, y: f64) -> bool {
        self.imp().link_at(x, y).is_some()
    }

    /// Whether this widget currently has a non-empty text selection.
    pub fn has_selection(&self) -> bool {
        self.imp().has_selection()
    }

    /// Selected text with inline emotes restored as `[name]`, or `None`.
    pub fn selected_text(&self) -> Option<String> {
        let imp = self.imp();
        let (start, end) = imp.selection.get()?.range()?;
        let content = imp.content.borrow();
        let text = extract_selected_text(&content, start, end);
        (!text.is_empty()).then_some(text)
    }

    /// Clear the current selection (no-op if empty).
    pub fn clear_selection(&self) {
        self.imp().set_selection(None);
    }

    /// Copy the current selection to the display clipboard; returns whether
    /// any text was copied.
    pub fn copy_selection(&self) -> bool {
        let Some(text) = self.selected_text() else {
            return false;
        };
        self.clipboard().set_text(&text);
        true
    }

    /// The text is clipped or ellipsized at `max_lines`, or the fold is
    /// forced (as of the last allocation; `notify::overflow` on change).
    pub fn overflow(&self) -> bool {
        self.imp().overflow.get()
    }

    /// Empty text, drop every texture and ignore in-flight requests (row
    /// unbind).
    pub fn clear(&self) {
        self.clear_selection();
        self.set_content("", &[], "");
        self.reset_images();
    }

    #[cfg(test)]
    pub(crate) fn select_range_for_test(&self, start: usize, end: usize) {
        self.imp().set_selection(Some(Selection {
            anchor: start,
            cursor: end,
        }));
    }

    fn reset_images(&self) {
        let imp = self.imp();
        imp.stop_anim_and_detach_watches();
        imp.generation.set(imp.generation.get().wrapping_add(1));
        imp.requested.borrow_mut().clear();
        imp.textures.borrow_mut().clear();
        imp.animations.borrow_mut().clear();
    }
}

impl Default for ReplyText {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn emote(name: &str, large: bool) -> ReplySpan {
        ReplySpan::Emote {
            name: format!("[{name}]"),
            url: format!("https://i0.hdslb.com/bfs/emote/{name}.png"),
            anim_url: None,
            large,
        }
    }

    #[test]
    fn content_maps_spans_to_pieces() {
        let spans = [
            ReplySpan::Text("a".into()),
            emote("x", false),
            ReplySpan::Mention {
                name: "b".into(),
                mid: 1,
            },
            emote("y", true),
            ReplySpan::Emote {
                name: "[z]".into(),
                url: String::new(),
                anim_url: None,
                large: false,
            },
            ReplySpan::Link {
                text: "k\0w".into(),
                target: None,
            },
        ];
        let c = build_content("名: ", &spans, "ignored", false);
        assert_eq!(c.text, "名: a\u{FFFC}@b\u{FFFC}[z]kw");
        assert_eq!(c.plain, "名: a[x]@b[y][z]kw");
        assert_eq!(c.emotes.len(), 2);
        assert_eq!(c.emotes[0].byte, "名: a".len() as i32);
        assert!(!c.emotes[0].large);
        assert!(c.emotes[1].large);
        let kinds: Vec<_> = c.pieces.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            [
                PieceKind::Accent,
                PieceKind::Plain,
                PieceKind::Emote(0),
                PieceKind::Accent,
                PieceKind::Emote(1),
                PieceKind::Plain,
                PieceKind::Accent,
            ]
        );
        assert_eq!(build_content("", &[], "fb", false).text, "fb");
    }

    #[test]
    fn emote_size_uses_custom_small_size_and_fixed_large_size() {
        assert_eq!(emote_size(false, 22), 22);
        assert_eq!(emote_size(true, 22), EMOTE_LARGE);
    }

    /// `(text of the run, link)` of every clickable slot.
    fn slots(c: &Content) -> Vec<(&str, RichLink)> {
        c.links
            .iter()
            .map(|l| (&c.text[l.start as usize..l.end as usize], l.link.clone()))
            .collect()
    }

    #[test]
    fn clickable_runs_become_slots() {
        use bili_api::RichTarget;
        let url = RichTarget::Url("https://www.bilibili.com/video/BV1".into());
        let spans = [
            ReplySpan::Text("看".into()),
            ReplySpan::Mention {
                name: "甲".into(),
                mid: 7,
            },
            ReplySpan::Mention {
                name: "乙".into(),
                mid: 0,
            },
            emote("x", false),
            ReplySpan::Link {
                text: "▶ 标题".into(),
                target: Some(url.clone()),
            },
            ReplySpan::Link {
                text: "只着色".into(),
                target: None,
            },
            ReplySpan::Time {
                text: "03:25".into(),
                secs: 205,
            },
        ];
        let c = build_content("名: ", &spans, "", false);
        assert_eq!(
            slots(&c),
            vec![
                (
                    "@甲",
                    RichLink::User {
                        mid: 7,
                        name: "甲".into()
                    }
                ),
                ("▶ 标题", RichLink::Open(url.clone())),
            ]
        );
        // Without time links the timestamp is a plain piece.
        assert_eq!(c.pieces.last().map(|p| p.kind), Some(PieceKind::Plain));

        let c = build_content("", &spans, "", true);
        let s = slots(&c);
        assert_eq!(s.len(), 3);
        assert_eq!(s[2], ("03:25", RichLink::Seek(205)));
        assert_eq!(c.pieces.last().map(|p| p.kind), Some(PieceKind::Accent));
        // Slots are in order and never overlap.
        for pair in c.links.windows(2) {
            assert!(pair[0].end <= pair[1].start);
        }
    }

    #[test]
    fn emote_fetch_px_buckets_supersample_and_cap() {
        assert_eq!(emote_fetch_px(20, 1.0), 96);
        assert_eq!(emote_fetch_px(22, 1.5), 96);
        assert_eq!(emote_fetch_px(20, 2.5), 128);
        assert_eq!(emote_fetch_px(24, 2.5), 128);
        assert_eq!(emote_fetch_px(40, 1.0), 160);
        assert_eq!(emote_fetch_px(40, 2.0), 160);
        assert_eq!(emote_fetch_px(48, 2.0), 192);
        assert_eq!(emote_fetch_px(64, 3.0), 256);
    }

    #[test]
    fn aspect_fit_snapped_rect_preserves_ratio_and_snaps() {
        // 2:1 landscape texture inside a 20×20 box at scale 1.0 -> 20×10 centered vertically.
        let r = aspect_fit_snapped_rect(200, 100, 1.3, 2.2, 20.0, 20.0, 1.0);
        assert_eq!(r.width(), 20.0);
        assert_eq!(r.height(), 10.0);
        assert_eq!(r.x(), 1.0);
        assert_eq!(r.y(), 7.0);

        // 1:2 portrait texture inside a 40×40 box at scale 2.0 -> 20×40 centered horizontally, snapped to 0.5px grid.
        let r = aspect_fit_snapped_rect(100, 200, 0.2, 0.3, 40.0, 40.0, 2.0);
        assert_eq!(r.width(), 20.0);
        assert_eq!(r.height(), 40.0);
        assert!(((r.x() * 2.0).fract()).abs() < 1e-4);
        assert!(((r.y() * 2.0).fract()).abs() < 1e-4);
        assert!((r.x() - 10.0).abs() <= 0.5);
    }

    #[test]
    fn same_url_prefers_max_size_bucket() {
        let url = "https://i0.hdslb.com/bfs/emote/shared.png";
        let content = build_content(
            "",
            &[
                ReplySpan::Emote {
                    name: "[s]".into(),
                    url: url.into(),
                    anim_url: None,
                    large: false,
                },
                ReplySpan::Emote {
                    name: "[l]".into(),
                    url: url.into(),
                    anim_url: None,
                    large: true,
                },
            ],
            "",
            false,
        );
        let reqs = collect_emote_requests_for(&content.emotes, EMOTE_SMALL, 1.0);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].3, 160);
    }

    #[test]
    fn live_chat_content_sets_prefix_box_size_and_bare_static() {
        let content = build_live_chat_content(
            "主播",
            &[
                LiveChatPiece::Text("hi ".into()),
                LiveChatPiece::Emote(LiveChatEmoteSpec {
                    name: "[room_wide]".into(),
                    url: "https://i0.hdslb.com/bfs/live/wide.png".into(),
                    anim_url: None,
                    box_size: Some((88, 44)),
                    bare_static: true,
                }),
            ],
        );
        let kinds: Vec<_> = content.pieces.iter().map(|p| p.kind).collect();
        assert_eq!(
            kinds,
            [
                PieceKind::ChatUser,
                PieceKind::ChatColon,
                PieceKind::Plain,
                PieceKind::Emote(0),
            ]
        );
        assert_eq!(content.emotes[0].box_dims(EMOTE_SMALL), (88, 44));
        let reqs = collect_emote_requests_for(&content.emotes, EMOTE_SMALL, 1.0);
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].3, 192);
        assert!(reqs[0].4, "bare_static must propagate to fetch request");
        assert_eq!(
            bili_api::image_url_width(&reqs[0].1, 0),
            "https://i0.hdslb.com/bfs/live/wide.png"
        );
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn reply_text_animated_emotes_checks() {
        use crate::gif_decode::AnimatedFrame;
        use std::time::Instant;

        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();

        let make_solid = |r: u8, g: u8, b: u8| -> gdk::Texture {
            let bytes: Vec<u8> = [r, g, b, 255]
                .into_iter()
                .cycle()
                .take(16 * 16 * 4)
                .collect();
            gdk::MemoryTexture::new(
                16,
                16,
                gdk::MemoryFormat::R8g8b8a8,
                &glib::Bytes::from_owned(bytes),
                16 * 4,
            )
            .upcast()
        };
        let make_anim = |delay_ms: u32| {
            AnimatedImage::from_frames(
                vec![
                    AnimatedFrame {
                        texture: make_solid(255, 0, 0),
                        delay_ms,
                    },
                    AnimatedFrame {
                        texture: make_solid(0, 255, 0),
                        delay_ms,
                    },
                    AnimatedFrame {
                        texture: make_solid(0, 0, 255),
                        delay_ms,
                    },
                ],
                48,
                48,
                16 * 16 * 4 * 3,
            )
        };

        let ctx = glib::MainContext::default();
        let run = |ms: u64| {
            let end = Instant::now() + Duration::from_millis(ms);
            while Instant::now() < end {
                glib::timeout_add_local_once(Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };
        let count_paints = |win: &gtk4::Window, ms: u64| -> u32 {
            let clock = win.frame_clock().expect("frame clock");
            let paints = Rc::new(Cell::new(0u32));
            let paints_c = Rc::clone(&paints);
            let id = clock.connect_after_paint(move |_| paints_c.set(paints_c.get() + 1));
            run(ms);
            clock.disconnect(id);
            paints.get()
        };

        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let cache = CoverCache::new(client);
        let anim_a = "https://i0.hdslb.com/bfs/emote/anim_a.webp";
        let anim_b = "https://i0.hdslb.com/bfs/emote/anim_b.gif";
        let static_fallback = "https://i0.hdslb.com/bfs/emote/missing.png";
        cache.insert_test_emote_anim(anim_a, DecodedImage::Animated(make_anim(50)));
        cache.insert_test_emote_anim(anim_b, DecodedImage::Animated(make_anim(50)));
        cache.insert_test_texture(&emote_url(static_fallback, 96), make_solid(90, 90, 90));

        let rt = ReplyText::new();
        rt.set_cache(&cache);
        let spacer = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .height_request(1200)
            .build();
        let content = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        content.append(&rt);
        content.append(&spacer);
        let scrolled = gtk4::ScrolledWindow::builder()
            .overlay_scrolling(false)
            .vexpand(true)
            .hexpand(true)
            .child(&content)
            .build();
        let win = gtk4::Window::builder()
            .default_width(360)
            .default_height(260)
            .child(&scrolled)
            .build();
        win.present();
        run(100);

        // 1. Multi-emote coalesced advance inside viewport.
        rt.set_spans(
            &[
                ReplySpan::Text("动图".into()),
                ReplySpan::Emote {
                    name: "[a]".into(),
                    url: "https://i0.hdslb.com/bfs/emote/anim_a.png".into(),
                    anim_url: Some(anim_a.into()),
                    large: false,
                },
                ReplySpan::Emote {
                    name: "[b]".into(),
                    url: "https://i0.hdslb.com/bfs/emote/anim_b.png".into(),
                    anim_url: Some(anim_b.into()),
                    large: false,
                },
            ],
            "",
        );
        run(260);
        assert!(
            rt.imp().anim_timer.borrow().is_some(),
            "timer must be armed"
        );
        let ticks_before = rt.imp().anim_ticks.get();
        let paints = count_paints(&win, 260);
        assert!(paints > 0, "visible animated emotes must redraw");
        assert!(
            rt.imp().anim_ticks.get() > ticks_before,
            "coalesced timer must advance frames"
        );

        // 2. Scroll out -> stops immediately, 0 paints over 1.2s.
        scrolled.vadjustment().set_value(900.0);
        run(200);
        assert!(rt.imp().anim_timer.borrow().is_none());
        assert_eq!(count_paints(&win, 1200), 0, "off-screen must paint 0");

        // 3. Scroll back -> resumes automatically.
        scrolled.vadjustment().set_value(0.0);
        run(220);
        assert!(rt.imp().anim_timer.borrow().is_some());

        // 4. Folded-out animated emote must NOT arm a timer or paint.
        rt.set_max_lines(Some(1));
        rt.set_spans(
            &[
                ReplySpan::Text("第一行\n第二行".into()),
                ReplySpan::Emote {
                    name: "[a]".into(),
                    url: "https://i0.hdslb.com/bfs/emote/anim_a.png".into(),
                    anim_url: Some(anim_a.into()),
                    large: false,
                },
            ],
            "",
        );
        run(200);
        assert!(
            rt.imp().anim_timer.borrow().is_none(),
            "folded animated emote must not arm timer"
        );
        assert_eq!(
            count_paints(&win, 1200),
            0,
            "folded animated emote must paint 0"
        );

        // 5. Clear & unmap & static-only -> 0 paints over 1.2s.
        rt.set_max_lines(None);
        rt.set_spans(
            &[ReplySpan::Emote {
                name: "[a]".into(),
                url: "https://i0.hdslb.com/bfs/emote/anim_a.png".into(),
                anim_url: Some(anim_a.into()),
                large: false,
            }],
            "",
        );
        run(200);
        assert!(rt.imp().anim_timer.borrow().is_some());
        rt.clear();
        run(160);
        assert!(rt.imp().anim_timer.borrow().is_none());
        assert_eq!(
            count_paints(&win, 1200),
            0,
            "cleared ReplyText must paint 0"
        );

        rt.set_spans(
            &[ReplySpan::Emote {
                name: "[a]".into(),
                url: "https://i0.hdslb.com/bfs/emote/anim_a.png".into(),
                anim_url: Some(anim_a.into()),
                large: false,
            }],
            "",
        );
        run(200);
        rt.set_visible(false);
        run(160);
        assert!(rt.imp().anim_timer.borrow().is_none());
        assert_eq!(
            count_paints(&win, 1200),
            0,
            "unmapped ReplyText must paint 0"
        );

        // 6. Static-only emote (via HD cache hit) never arms timer.
        rt.set_visible(true);
        rt.set_spans(
            &[ReplySpan::Emote {
                name: "[s]".into(),
                url: static_fallback.into(),
                anim_url: None,
                large: false,
            }],
            "",
        );
        run(200);
        assert!(rt.imp().anim_timer.borrow().is_none());
        assert!(rt.imp().textures.borrow().contains_key(static_fallback));
        assert_eq!(count_paints(&win, 1200), 0, "static emote must paint 0");

        win.close();
        run(60);
    }

    #[test]
    fn emote_url_replaces_suffix_and_keeps_alpha() {
        assert_eq!(
            emote_url("https://i0.hdslb.com/bfs/emote/a.png", 40),
            "https://i0.hdslb.com/bfs/emote/a.png@40w_40h.png"
        );
        assert_eq!(
            emote_url("https://i0.hdslb.com/bfs/emote/a.png@20w.webp", 60),
            "https://i0.hdslb.com/bfs/emote/a.png@60w_60h.png"
        );
        assert_eq!(
            emote_url("http://i0.hdslb.com/bfs/emote/a.png", 48),
            "https://i0.hdslb.com/bfs/emote/a.png@48w_48h.png"
        );
    }

    #[test]
    fn extract_selected_text_restores_emotes_and_clamps() {
        let spans = [
            ReplySpan::Text("你好".into()),
            emote("doge", false),
            ReplySpan::Mention {
                name: "甲".into(),
                mid: 7,
            },
            emote("大笑", true),
            ReplySpan::Emote {
                name: "[缺图]".into(),
                url: String::new(),
                anim_url: None,
                large: false,
            },
            ReplySpan::Text("结束".into()),
        ];
        let c = build_content("名: ", &spans, "", false);
        // Full selection matches `plain` byte-for-byte.
        assert_eq!(extract_selected_text(&c, 0, c.text.len()), c.plain);
        // Out-of-bounds end clamps cleanly.
        assert_eq!(extract_selected_text(&c, 0, c.text.len() + 99), c.plain);
        // Empty and reversed ranges return empty string.
        assert_eq!(extract_selected_text(&c, 5, 5), "");
        assert_eq!(extract_selected_text(&c, 10, 2), "");
        // Sub-range spanning the first emote restores `[doge]`.
        let e0 = c.emotes[0].byte as usize;
        let e0_end = e0 + EMOTE_CHAR.len_utf8();
        assert_eq!(extract_selected_text(&c, e0, e0_end), "[doge]");
        assert_eq!(
            extract_selected_text(&c, "名: ".len(), e0_end),
            "你好[doge]"
        );
        // Mid-UTF-8 offsets clamp down safely without panicking:
        // byte 1 sits inside `"名"` (0..3) -> clamps to 0; `e0 + 1` sits
        // inside U+FFFC -> clamps to `e0`.
        assert_eq!(extract_selected_text(&c, 1, e0 + 1), "名: 你好");
    }

    #[test]
    fn word_and_paragraph_bounds_handle_cjk_ascii_emotes_and_clamp() {
        let mixed = format!("看BV1abc吧 hello{EMOTE_CHAR}世界");
        let bv_pos = mixed.find("BV1").expect("bv");
        let (s, e) = word_bounds_at(&mixed, bv_pos + 2, mixed.len());
        assert_eq!(&mixed[s..e], "BV1abc");

        let hello_pos = mixed.find("hello").expect("hello");
        let (s, e) = word_bounds_at(&mixed, hello_pos + 1, mixed.len());
        assert_eq!(&mixed[s..e], "hello");

        let emote_pos = mixed.find(EMOTE_CHAR).expect("emote");
        let (s, e) = word_bounds_at(&mixed, emote_pos, mixed.len());
        assert_eq!(&mixed[s..e], EMOTE_CHAR.to_string());

        // Clamped max_byte cuts the word cleanly at the visible boundary.
        let (s, e) = word_bounds_at(&mixed, bv_pos, bv_pos + 3);
        assert_eq!(&mixed[s..e], "BV1");

        let paras = "第一段\n第二段内容\n\n第三段";
        let p2 = paras.find("第二").expect("p2");
        let (s, e) = paragraph_bounds_at(paras, p2 + 3, paras.len());
        assert_eq!(&paras[s..e], "第二段内容");

        let empty_line = paras.find("\n\n").expect("empty") + 1;
        let (s, e) = paragraph_bounds_at(paras, empty_line, paras.len());
        assert_eq!(&paras[s..e], paras);

        // Paragraph clamped to visible prefix never leaks hidden lines.
        let clip = p2 + "第二".len();
        let (s, e) = paragraph_bounds_at(paras, p2, clip);
        assert_eq!(&paras[s..e], "第二");
    }

    /// Solid texture standing in for a downloaded emote.
    fn solid(rgba: [u8; 4]) -> gdk::Texture {
        let px = 40usize;
        let data: Vec<u8> = (0..px * px).flat_map(|_| rgba).collect();
        gdk::MemoryTexture::new(
            px as i32,
            px as i32,
            gdk::MemoryFormat::R8g8b8a8,
            &glib::Bytes::from_owned(data),
            px * 4,
        )
        .upcast()
    }

    fn pump(until: impl Fn() -> bool) {
        let ctx = glib::MainContext::default();
        for _ in 0..400 {
            while ctx.iteration(false) {}
            if until() {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    /// Hit-testing on a laid-out widget: only drawn characters of a
    /// clickable run count, and only while a handler is set.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn link_hit_test() {
        gtk4::init().expect("display");
        let t = ReplyText::new();
        t.set_content(
            "",
            &[
                ReplySpan::Mention {
                    name: "某个用户".into(),
                    mid: 9,
                },
                ReplySpan::Text(" 之后是普通文字".into()),
            ],
            "",
        );
        let window = gtk4::Window::new();
        window.set_default_size(360, 200);
        let column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        column.append(&t);
        window.set_child(Some(&column));
        window.present();
        pump(|| t.width() > 0);
        let h = t.height() as f64;
        assert!(!t.has_link_at(4.0, h / 2.0), "no handler: not clickable");
        let hits = Rc::new(Cell::new(0));
        let counter = Rc::clone(&hits);
        t.set_on_link(Some(Rc::new(move |link: &RichLink| {
            assert_eq!(
                link,
                &RichLink::User {
                    mid: 9,
                    name: "某个用户".into()
                }
            );
            counter.set(counter.get() + 1);
        })));
        assert!(t.has_link_at(4.0, h / 2.0), "on the mention");
        assert!(
            !t.has_link_at(t.width() as f64 - 2.0, h / 2.0),
            "past the line end"
        );
        assert!(!t.has_link_at(4.0, h + 4.0), "below the text");

        // A link hidden behind the「…」of an ellipsized paragraph: no x on
        // the drawn line (the「…」included) reaches it.
        let folded = ReplyText::new();
        folded.set_max_lines(Some(1));
        folded.set_content(
            "",
            &[
                ReplySpan::Text("很长的一段普通文字，".repeat(12)),
                ReplySpan::Mention {
                    name: "藏起来的人".into(),
                    mid: 9,
                },
            ],
            "",
        );
        folded.set_on_link(Some(Rc::new(|_: &RichLink| {})));
        column.append(&folded);
        pump(|| folded.width() > 0 && folded.overflow());
        assert!(folded.overflow(), "one line, ellipsized");
        let fh = folded.height() as f64;
        let mut x = 0.0;
        while x < folded.width() as f64 {
            assert!(!folded.has_link_at(x, fh / 2.0), "hidden link hit at x={x}");
            x += 0.05;
        }
        window.close();
    }

    /// Diagnostic render (not acceptance): mixed small / large emotes,
    /// a 6-line fold (long paragraph and many short paragraphs), a 2-line
    /// preview with a lead, light and dark. Writes PNGs when
    /// `BILINUX_DIAG_DIR` is set.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn renders_emotes_and_fold() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();

        let long = "这是一段很长的评论正文，用来测试六行折叠。".repeat(16);
        let paragraphs = (1..=8)
            .map(|i| format!("第{i}段"))
            .collect::<Vec<_>>()
            .join("\n");
        let mixed = vec![
            ReplySpan::Text("开头文字".into()),
            emote("a", false),
            ReplySpan::Text("小表情和文字混排，".into()),
            ReplySpan::Mention {
                name: "某个用户".into(),
                mid: 1,
            },
            ReplySpan::Text(" 继续写一点让它换行的内容 ".into()),
            emote("b", false),
            emote("c", false),
            ReplySpan::Link {
                text: "关键词".into(),
                target: None,
            },
            ReplySpan::Text("，再来一些 English words to wrap ".into()),
            emote("d", false),
            ReplySpan::Text(" 结尾。".into()),
        ];
        let large = vec![
            ReplySpan::Text("大表情".into()),
            emote("e", true),
            ReplySpan::Text("和小表情".into()),
            emote("a", false),
            ReplySpan::Text(
                "同一行，下一行是纯文字用来比较行高，下一行是纯文字用来比较行高。".into(),
            ),
        ];
        let preview = vec![
            ReplySpan::Text("回复 ".into()),
            ReplySpan::Mention {
                name: "楼主".into(),
                mid: 2,
            },
            ReplySpan::Text(" :预览两行省略".repeat(6)),
            emote("b", false),
            ReplySpan::Text("末尾".into()),
        ];

        let column = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
        column.set_margin_start(12);
        column.set_margin_end(12);
        column.set_margin_top(12);
        column.set_margin_bottom(12);
        let reference = gtk4::Label::new(Some("参考 GtkLabel：同字体纯文字一行"));
        reference.set_xalign(0.0);
        column.append(&reference);
        let mut texts = Vec::new();
        let colors = [[230, 60, 60, 255], [60, 160, 60, 255], [60, 90, 230, 255]];
        for (i, (spans, lead, max, more)) in [
            (mixed, "", None, false),
            (large, "", None, false),
            (vec![ReplySpan::Text(long)], "", Some(6), true),
            (vec![ReplySpan::Text(paragraphs)], "", Some(6), true),
            (preview, "用户名: ", Some(2), false),
        ]
        .into_iter()
        .enumerate()
        {
            let t = ReplyText::new();
            t.set_max_lines(max);
            t.set_show_more(more);
            t.set_content(lead, &spans, "");
            let imp = t.imp();
            for (j, slot) in imp.content.borrow().emotes.iter().enumerate() {
                imp.textures
                    .borrow_mut()
                    .insert(slot.url.clone(), solid(colors[(i + j) % colors.len()]));
            }
            column.append(&t);
            texts.push(t);
        }

        let window = gtk4::Window::new();
        window.set_default_size(360, 900);
        window.set_child(Some(&column));
        window.present();
        pump(|| texts.iter().all(|t| t.width() > 0));

        // Fold: long paragraph and eight short paragraphs both overflow.
        assert!(texts[2].overflow(), "long text folds");
        assert!(texts[3].overflow(), "eight paragraphs fold at six lines");
        assert!(!texts[0].overflow());
        // Every emote of the unfolded rows is placed inside the widget.
        for t in &texts[..2] {
            let w = t.width();
            let imp = t.imp();
            let (placed, h) = imp.with_metrics(w, |m| (m.placed.clone(), m.height));
            assert_eq!(placed.len(), imp.content.borrow().emotes.len());
            for p in placed {
                assert!(
                    p.x >= 0.0 && p.y >= 0.0 && p.y < h as f32,
                    "{p:?} in {w}x{h}"
                );
            }
        }

        let dir = std::env::var_os("BILINUX_DIAG_DIR");
        let save = |name: &str| {
            let Some(dir) = dir.as_ref() else {
                return;
            };
            pump(|| false);
            let (w, h) = (window.width(), window.height());
            let paintable = gtk4::WidgetPaintable::new(Some(&window));
            let snap = gtk4::Snapshot::new();
            paintable.snapshot(&snap, f64::from(w), f64::from(h));
            let node = snap.to_node().expect("render node");
            let renderer = window.renderer().expect("renderer");
            let tex = renderer.render_texture(&node, None);
            let path = std::path::Path::new(dir).join(name);
            tex.save_to_png(&path).expect("png");
            eprintln!("wrote {}", path.display());
        };
        save("reply-text-light.png");
        libadwaita::StyleManager::default().set_color_scheme(libadwaita::ColorScheme::ForceDark);
        save("reply-text-dark.png");
        window.close();
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn selection_drag_fold_links_and_keys() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();

        let t1 = ReplyText::new();
        t1.set_content(
            "",
            &[
                ReplySpan::Mention {
                    name: "某个用户".into(),
                    mid: 9,
                },
                ReplySpan::Text(" 你好".into()),
                emote("doge", false),
                ReplySpan::Text(" 结尾文字".into()),
            ],
            "",
        );
        let hits = Rc::new(Cell::new(0u32));
        let counter = Rc::clone(&hits);
        t1.set_on_link(Some(Rc::new(move |_: &RichLink| {
            counter.set(counter.get() + 1);
        })));

        let t2 = ReplyText::new();
        t2.set_content(
            "",
            &[ReplySpan::Text("hello world\n第二段\n第三段".into())],
            "",
        );

        let folded = ReplyText::new();
        folded.set_max_lines(Some(1));
        folded.set_show_more(true);
        folded.set_content(
            "",
            &[
                ReplySpan::Text("这是一段很长会被单行省略的文字，".repeat(8)),
                ReplySpan::Text("绝对不能被选中的折叠文字".into()),
            ],
            "",
        );

        let folded_paras = ReplyText::new();
        folded_paras.set_max_lines(Some(2));
        folded_paras.set_content(
            "",
            &[ReplySpan::Text("第一行\n第二行\n第三行隐藏".into())],
            "",
        );

        let entry = gtk4::Entry::new();

        let column = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
        column.append(&entry);
        column.append(&t1);
        column.append(&t2);
        column.append(&folded);
        column.append(&folded_paras);

        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let viewer = crate::widgets::image_viewer::ImageViewer::new(client);
        let overlay = gtk4::Overlay::new();
        overlay.set_child(Some(&column));
        overlay.add_overlay(viewer.widget());

        let window = gtk4::Window::new();
        window.set_default_size(360, 480);
        window.set_child(Some(&overlay));
        window.present();
        pump(|| {
            t1.width() > 0
                && t2.width() > 0
                && folded.width() > 0
                && folded.overflow()
                && folded_paras.width() > 0
                && folded_paras.overflow()
        });

        assert!(
            !t1.is_focusable(),
            "ReplyText must stay out of Tab focus chain"
        );
        let h1 = t1.height() as f64;

        // 1. Drag starting on a link cancels link activation and selects text
        //    with inline emotes restored as `[name]`.
        assert!(t1.has_link_at(4.0, h1 / 2.0));
        assert_eq!(
            t1.imp().begin_drag(4.0, h1 / 2.0, 100),
            Some(gtk4::EventSequenceState::Claimed)
        );
        assert_eq!(
            t1.imp().update_drag(t1.width() as f64, 0.0),
            Some(gtk4::EventSequenceState::Claimed)
        );
        assert_eq!(
            t1.imp().end_drag(t1.width() as f64, 0.0),
            Some(gtk4::EventSequenceState::Claimed)
        );
        assert_eq!(
            hits.get(),
            0,
            "dragging from a link must not trigger on_link"
        );
        let sel = t1.selected_text().expect("selection after drag");
        assert!(sel.contains("某个用户"), "got {sel:?}");
        assert!(
            sel.contains("[doge]"),
            "emote must restore to [name], got {sel:?}"
        );

        // 2. Snapshot with active selection renders cleanly.
        for _ in 0..20 {
            while glib::MainContext::default().iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let paintable = gtk4::WidgetPaintable::new(Some(&t1));
        let snap = gtk4::Snapshot::new();
        paintable.snapshot(&snap, f64::from(t1.width()), f64::from(t1.height()));
        assert!(snap.to_node().is_some());

        // 3. Single click on non-link while selected claims on press (so host
        //    never sees an active press) and clears selection on release.
        let plain_x = t1.width() as f64 - 20.0;
        assert!(!t1.has_link_at(plain_x, h1 / 2.0));
        assert_eq!(
            t1.imp().begin_drag(plain_x, h1 / 2.0, 600),
            Some(gtk4::EventSequenceState::Claimed)
        );
        assert_eq!(
            t1.imp().end_drag(0.0, 0.0),
            Some(gtk4::EventSequenceState::Claimed)
        );
        assert!(!t1.has_selection());

        // 4. Single click on non-link with no selection denies (falls through).
        assert_eq!(t1.imp().begin_drag(plain_x, h1 / 2.0, 1200), None);
        assert_eq!(
            t1.imp().end_drag(0.0, 0.0),
            Some(gtk4::EventSequenceState::Denied)
        );

        // 5. Click on link without drag fires on_link.
        assert_eq!(
            t1.imp().begin_drag(4.0, h1 / 2.0, 1800),
            Some(gtk4::EventSequenceState::Claimed)
        );
        assert_eq!(
            t1.imp().end_drag(0.0, 0.0),
            Some(gtk4::EventSequenceState::Claimed)
        );
        assert_eq!(hits.get(), 1, "click without drag opens link");

        // 6. Double-click selects word and triple-click selects paragraph on t2;
        //    starting a selection on t2 clears any selection on t1.
        assert_eq!(
            t1.imp().begin_drag(4.0, h1 / 2.0, 2400),
            Some(gtk4::EventSequenceState::Claimed)
        );
        t1.imp().update_drag(120.0, 0.0);
        t1.imp().end_drag(120.0, 0.0);
        assert!(t1.has_selection());

        let y2 = 6.0;
        assert_eq!(t2.imp().begin_drag(6.0, y2, 3000), None);
        assert_eq!(
            t2.imp().end_drag(0.0, 0.0),
            Some(gtk4::EventSequenceState::Denied)
        );
        assert_eq!(
            t2.imp().begin_drag(6.0, y2, 3150),
            Some(gtk4::EventSequenceState::Claimed)
        );
        assert_eq!(
            t2.imp().end_drag(0.0, 0.0),
            Some(gtk4::EventSequenceState::Claimed)
        );
        assert_eq!(t2.selected_text().as_deref(), Some("hello"));
        assert!(
            !t1.has_selection(),
            "global unique selection clears previous widget"
        );

        assert_eq!(
            t2.imp().begin_drag(6.0, y2, 3300),
            Some(gtk4::EventSequenceState::Claimed)
        );
        assert_eq!(
            t2.imp().end_drag(0.0, 0.0),
            Some(gtk4::EventSequenceState::Claimed)
        );
        assert_eq!(t2.selected_text().as_deref(), Some("hello world"));

        // 7. Folded clamping: neither ellipsized text nor clipped lines leak.
        assert_eq!(folded.imp().begin_drag(2.0, 6.0, 4000), None);
        folded
            .imp()
            .update_drag(folded.width() as f64 + 40.0, folded.height() as f64 + 40.0);
        folded
            .imp()
            .end_drag(folded.width() as f64 + 40.0, folded.height() as f64 + 40.0);
        let f_sel = folded.selected_text().expect("folded selection");
        assert!(
            !f_sel.contains("绝对不能被选中的折叠文字"),
            "ellipsized hidden text leaked: {f_sel:?}"
        );

        assert_eq!(folded_paras.imp().begin_drag(2.0, 6.0, 4600), None);
        folded_paras.imp().update_drag(
            folded_paras.width() as f64,
            folded_paras.height() as f64 + 40.0,
        );
        folded_paras.imp().end_drag(
            folded_paras.width() as f64,
            folded_paras.height() as f64 + 40.0,
        );
        assert_eq!(
            folded_paras.selected_text().as_deref(),
            Some("第一行\n第二行")
        );

        // 8. Editable focus yields Ctrl+C / Esc; starting drag unfocuses editable
        //    so Ctrl+C / Esc immediately act on the selection.
        entry.grab_focus();
        pump(|| is_editable_focus(&window));
        assert!(is_editable_focus(&window));
        assert_eq!(
            handle_window_key(&window, gdk::Key::c, gdk::ModifierType::CONTROL_MASK),
            glib::Propagation::Proceed
        );
        assert_eq!(
            handle_window_key(&window, gdk::Key::Escape, gdk::ModifierType::empty()),
            glib::Propagation::Proceed
        );
        // Drag on t1 unfocuses entry without making t1 focusable.
        assert_eq!(
            t1.imp().begin_drag(4.0, h1 / 2.0, 5200),
            Some(gtk4::EventSequenceState::Claimed)
        );
        t1.imp().update_drag(160.0, 0.0);
        t1.imp().end_drag(160.0, 0.0);
        assert!(!is_editable_focus(&window));
        assert!(gtk4::prelude::GtkWindowExt::focus(&window).is_none());
        assert_eq!(
            handle_window_key(&window, gdk::Key::c, gdk::ModifierType::empty()),
            glib::Propagation::Proceed,
            "plain 'c' stays free for subtitle toggle"
        );
        assert_eq!(
            handle_window_key(&window, gdk::Key::c, gdk::ModifierType::CONTROL_MASK),
            glib::Propagation::Stop
        );

        // Open PopoverMenu holds focus -> Escape yields to dismiss the menu
        // without clearing the selection underneath.
        let menu = gtk4::gio::Menu::new();
        menu.append(Some("复制选中"), None);
        let popover = gtk4::PopoverMenu::from_model(Some(&menu));
        popover.set_parent(&column);
        popover.popup();
        pump(|| is_popover_focus(&window));
        assert!(is_popover_focus(&window));
        assert_eq!(
            handle_window_key(&window, gdk::Key::Escape, gdk::ModifierType::empty()),
            glib::Propagation::Proceed,
            "open popover must keep Escape"
        );
        assert!(
            t1.has_selection(),
            "popover Escape must not clear selection"
        );
        popover.popdown();
        popover.unparent();
        pump(|| !is_popover_focus(&window));

        // Open ImageViewer overlay in the same window -> Escape and Ctrl+C
        // yield so the lightbox closes instead of acting on text behind it.
        viewer.open(
            Rc::from(vec![bili_api::DynPic {
                url: "https://i0.hdslb.com/bfs/test.jpg".into(),
                width: 100,
                height: 100,
            }]),
            0,
        );
        pump(|| crate::widgets::image_viewer::any_open_in(&window));
        assert!(crate::widgets::image_viewer::any_open_in(&window));
        assert_eq!(
            handle_window_key(&window, gdk::Key::Escape, gdk::ModifierType::empty()),
            glib::Propagation::Proceed,
            "open ImageViewer must keep Escape"
        );
        assert_eq!(
            handle_window_key(&window, gdk::Key::c, gdk::ModifierType::CONTROL_MASK),
            glib::Propagation::Proceed,
            "open ImageViewer must suppress hidden Ctrl+C"
        );
        assert!(t1.has_selection());
        viewer.close();
        pump(|| !crate::widgets::image_viewer::any_open_in(&window));
        // `viewer.close()` parks focus on the first focusable child (`entry`).
        gtk4::prelude::GtkWindowExt::set_focus(&window, None::<&gtk4::Widget>);

        assert_eq!(
            handle_window_key(&window, gdk::Key::Escape, gdk::ModifierType::empty()),
            glib::Propagation::Stop
        );
        assert!(!t1.has_selection(), "Escape clears active selection");

        // Ellipsized text with common Latin ligatures ("fi"/"fl") must not
        // jump selection to `max_byte` when dragging across the first word.
        let lig = ReplyText::new();
        lig.set_max_lines(Some(1));
        lig.set_content(
            "",
            &[ReplySpan::Text("different profile file flags ".repeat(10))],
            "",
        );
        column.append(&lig);
        pump(|| lig.width() > 0 && lig.overflow());
        assert_eq!(lig.imp().begin_drag(2.0, 6.0, 5600), None);
        lig.imp().update_drag(36.0, 0.0);
        lig.imp().end_drag(36.0, 0.0);
        let lig_sel = lig.selected_text().expect("ligature prefix selection");
        assert!(
            lig_sel.len() < 20,
            "ligature in ellipsized line must not jump to visible end, got {lig_sel:?}"
        );

        // Narrowing a folded widget clamps an active selection so newly hidden
        // text cannot be copied.
        lig.imp().begin_drag(2.0, 6.0, 5700);
        lig.imp().update_drag(lig.width() as f64 + 20.0, 0.0);
        lig.imp().end_drag(lig.width() as f64 + 20.0, 0.0);
        let wide_len = lig.selected_text().expect("wide selection").len();
        lig.set_size_request(120, -1);
        window.set_default_size(140, 480);
        pump(|| lig.width() <= 140);
        let narrow_len = lig.selected_text().map_or(0, |s| s.len());
        assert!(
            narrow_len < wide_len,
            "narrowing folded ReplyText must clamp selection ({narrow_len} < {wide_len})"
        );
        lig.set_size_request(-1, -1);
        window.set_default_size(360, 480);
        pump(|| t1.width() >= 300);

        // 9. set_content / clear / unmap clear selection cleanly.
        t1.imp().begin_drag(4.0, h1 / 2.0, 5800);
        t1.imp().update_drag(120.0, 0.0);
        t1.imp().end_drag(120.0, 0.0);
        assert!(t1.has_selection());
        t1.set_content("", &[ReplySpan::Text("新内容".into())], "");
        assert!(!t1.has_selection());

        // 9b. `link_at_point` & middle-click on playable vs non-playable link.
        let bv_link = ReplyText::new();
        bv_link.set_content(
            "",
            &[
                ReplySpan::Link {
                    text: "BV1GJ411x7h7".into(),
                    target: Some(bili_api::RichTarget::Url(
                        "https://www.bilibili.com/video/BV1GJ411x7h7".into(),
                    )),
                },
                ReplySpan::Text(" ".into()),
                ReplySpan::Link {
                    text: "@测试UP".into(),
                    target: Some(bili_api::RichTarget::User(42)),
                },
                ReplySpan::Text(" 后面是普通文字".into()),
            ],
            "",
        );
        let middle_hits: Rc<RefCell<Vec<RichLink>>> = Rc::default();
        {
            let middle_hits = Rc::clone(&middle_hits);
            bv_link.set_on_link_middle(Some(MiddleLinkHandler {
                accepts: Rc::new(|link| crate::tab_open::spec_from_rich_link(link).is_some()),
                on_click: Rc::new(move |link: &RichLink| {
                    middle_hits.borrow_mut().push(link.clone());
                }),
            }));
        }
        column.append(&bv_link);
        pump(|| bv_link.width() > 0 && bv_link.height() > 0);
        let hit = bv_link.link_at_point(8.0, f64::from(bv_link.height()) / 2.0);
        assert_eq!(
            hit,
            Some(RichLink::Open(bili_api::RichTarget::Url(
                "https://www.bilibili.com/video/BV1GJ411x7h7".into()
            )))
        );
        assert!(
            bv_link
                .link_at_point(
                    f64::from(bv_link.width()) - 4.0,
                    f64::from(bv_link.height()) / 2.0
                )
                .is_none(),
            "plain text tail must not report a link"
        );
        if std::process::Command::new("xdotool")
            .arg("--version")
            .output()
            .is_ok()
            && let Some(pt) = bv_link.compute_point(
                &window,
                &graphene::Point::new(8.0, bv_link.height() as f32 / 2.0),
            )
        {
            let _ = std::process::Command::new("xdotool")
                .args([
                    "mousemove",
                    &(pt.x().round() as i32).to_string(),
                    &(pt.y().round() as i32).to_string(),
                ])
                .status();
            let _ = std::process::Command::new("xdotool")
                .args(["mousedown", "2"])
                .status();
            let _ = std::process::Command::new("xdotool")
                .args(["mouseup", "2"])
                .status();
            pump(|| !middle_hits.borrow().is_empty());
            assert_eq!(
                *middle_hits.borrow(),
                vec![RichLink::Open(bili_api::RichTarget::Url(
                    "https://www.bilibili.com/video/BV1GJ411x7h7".into()
                ))]
            );
            // Middle-clicking a non-playable @mention link must be ignored.
            let y_mid = f64::from(bv_link.height()) / 2.0;
            let mut mention_x = None;
            let mut probe = 4.0;
            while probe < f64::from(bv_link.width()) {
                if matches!(
                    bv_link.link_at_point(probe, y_mid),
                    Some(RichLink::Open(bili_api::RichTarget::User(_)))
                ) {
                    mention_x = Some(probe);
                    break;
                }
                probe += 4.0;
            }
            if let Some(mx) = mention_x
                && let Some(mpt) =
                    bv_link.compute_point(&window, &graphene::Point::new(mx as f32, y_mid as f32))
            {
                let _ = std::process::Command::new("xdotool")
                    .args([
                        "mousemove",
                        &(mpt.x().round() as i32).to_string(),
                        &(mpt.y().round() as i32).to_string(),
                    ])
                    .status();
                let _ = std::process::Command::new("xdotool")
                    .args(["mousedown", "2"])
                    .status();
                let _ = std::process::Command::new("xdotool")
                    .args(["mouseup", "2"])
                    .status();
                let ctx = glib::MainContext::default();
                let end = std::time::Instant::now() + std::time::Duration::from_millis(60);
                while std::time::Instant::now() < end {
                    while ctx.iteration(false) {}
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
                assert_eq!(
                    middle_hits.borrow().len(),
                    1,
                    "non-playable @mention middle-click must not trigger handler"
                );
                assert!(bv_link.imp().press_middle_link.get().is_none());
            }
        }

        t2.imp().begin_drag(6.0, y2, 6400);
        t2.imp().update_drag(80.0, 0.0);
        t2.imp().end_drag(80.0, 0.0);
        assert!(t2.has_selection());
        t2.set_visible(false);
        pump(|| !t2.is_mapped());
        assert!(!t2.has_selection(), "unmap clears selection");

        // 10. Idle paints remain 0 while a selection is displayed.
        t2.set_visible(true);
        pump(|| t2.is_mapped() && t2.width() > 0);
        t2.imp().begin_drag(6.0, y2, 7000);
        t2.imp().update_drag(80.0, 0.0);
        t2.imp().end_drag(80.0, 0.0);
        assert!(t2.has_selection());
        // Let the single redraw settle.
        for _ in 0..30 {
            while glib::MainContext::default().iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let paints = Rc::new(Cell::new(0u32));
        if let Some(clock) = window.frame_clock() {
            let p = Rc::clone(&paints);
            clock.connect_after_paint(move |_| p.set(p.get() + 1));
        }
        for _ in 0..30 {
            while glib::MainContext::default().iteration(false) {}
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(paints.get(), 0, "selection must cause zero idle paints");

        window.close();
    }
}
