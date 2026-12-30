//! Comment composer at the bottom of the comments panel: an optional
//! 「回复 @名字 ×」 target bar over a multi-line plain-text input (Enter is a
//! newline, Ctrl+Enter sends; grows to [`MAX_LINES`] lines, then scrolls)
//! and a send button, with a toolbar row under the input (emote picker
//! button, @ button, image button, and root-only「同步到动态」checkbox). It
//! only collects input: the panel decides what the default target is, uploads
//! images, sends, and clears it on success. No timers; the placeholder and the
//! send button follow the buffer's `changed`.
//!
//! @-mentions: the text after the last `@` before the cursor (no
//! whitespace, at most [`MENTION_MAX_CHARS`]) is a keyword
//! ([`mention_query`]); the panel fetches suggestions for it and the
//! [`MentionPopup`] shows them without taking the keyboard. A picked user
//! replaces `@关键字` with `@名字 ` and is remembered; on send only the
//! picks still written out whole go to the server ([`mentions_in`]).
//!
//! Images (root comments only): picked with the file dialog, dropped onto the
//! composer, or pasted (Ctrl+V with an image and no text on the clipboard),
//! checked and thumbnailed on the blocking pool ([`reply_pictures::prepare`]),
//! shown in the [`ReplyPictures`] strip and handed to the panel to upload at
//! once. Sending waits until every image is uploaded ([`can_send`]).

use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::rc::{Rc, Weak};

use gtk4::prelude::*;
use gtk4::{gdk, gio, glib};
use libadwaita as adw;
use libadwaita::prelude::BinExt;

use crate::runtime;
use crate::theme;
use crate::widgets::mention_popup::{MentionPopup, MentionSection};
use crate::widgets::reply_pictures::{
    self, CellState, MAX_BYTES, MAX_PICTURES, Prepared, Reject, ReplyPictures,
};
use bili_api::{MentionUser, UploadedPic};

/// Default input height in lines.
pub const MIN_LINES: i32 = 1;
/// Input lines shown before the input scrolls.
pub const MAX_LINES: i32 = 5;
/// Target inner content height (px) for the single-line input so that with
/// `.bilinux-reply-input`'s 16 px vertical CSS padding (`8px 10px`) the input
/// matches the 36 px send button height.
const MIN_SINGLE_LINE_CONTENT_PX: i32 = 20;
/// Default collapsed single-line composer height (1 px top border + 24 px
/// vertical padding + 36 px input row).
pub const DEFAULT_COLLAPSED_HEIGHT: i32 = 61;
/// Longest @-mention keyword (chars) that still asks for suggestions.
pub const MENTION_MAX_CHARS: usize = 16;

/// Compute `(min_content_height, max_content_height, top_margin, bottom_margin)`
/// for a `TextView` with line height `line_px`.
fn input_line_metrics(line_px: f64) -> (i32, i32, i32, i32) {
    let one_line = (line_px * f64::from(MIN_LINES)).ceil() as i32;
    let extra = (MIN_SINGLE_LINE_CONTENT_PX - one_line).max(0);
    let top = extra / 2;
    let bottom = extra - top;
    let pad = top + bottom;
    let min = (one_line + pad).max(0);
    let max = ((line_px * f64::from(MAX_LINES)).ceil() as i32 + pad).max(min);
    (min, max, top, bottom)
}

/// The @-mention being typed: in `before` (the text right before the
/// cursor) the last `@`, followed by at most [`MENTION_MAX_CHARS`] chars
/// without whitespace. Returns the `@`'s byte index and the keyword
/// (empty right after the `@`).
pub fn mention_query(before: &str) -> Option<(usize, &str)> {
    let at = before.rfind('@')?;
    let keyword = &before[at + 1..];
    let ok =
        keyword.chars().count() <= MENTION_MAX_CHARS && !keyword.chars().any(char::is_whitespace);
    ok.then_some((at, keyword))
}

/// A char that may follow `@名字` and still end it: whitespace, another
/// `@`, punctuation (ASCII except `_` / `-`, which names use; general and
/// CJK / full-width punctuation). End of text ends it too.
fn ends_mention(c: char) -> bool {
    c.is_whitespace()
        || c == '@'
        || (c.is_ascii_punctuation() && c != '_' && c != '-')
        || matches!(
            c,
            '\u{2000}'..='\u{206F}'
                | '\u{3000}'..='\u{303F}'
                | '\u{FF01}'..='\u{FF0F}'
                | '\u{FF1A}'..='\u{FF20}'
                | '\u{FF3B}'..='\u{FF40}'
                | '\u{FF5B}'..='\u{FF65}'
        )
}

/// `text` has `@name` ending at a boundary ([`ends_mention`]).
fn has_mention(text: &str, name: &str) -> bool {
    let needle = format!("@{name}");
    text.match_indices(&needle)
        .any(|(i, m)| text[i + m.len()..].chars().next().is_none_or(ends_mention))
}

/// `at_name_to_mid` of a message typed as `text`: the `picked` users
/// (in pick order) whose `@名字` is still in it whole; one entry per name,
/// the last pick's mid. Hand-typed names are not in `picked` and the
/// 「回复 @名字 :」 prefix is not part of `text`.
pub fn mentions_in(text: &str, picked: &[(String, i64)]) -> Vec<(String, i64)> {
    let mut out: Vec<(String, i64)> = Vec::new();
    for (name, mid) in picked {
        if name.is_empty() || !has_mention(text, name) {
            continue;
        }
        match out.iter_mut().find(|(n, _)| n == name) {
            Some(slot) => slot.1 = *mid,
            None => out.push((name.clone(), *mid)),
        }
    }
    out
}

/// Chars of the token right before the cursor that one backspace deletes
/// whole: the longest of a known emote text and a picked `@名字`
/// (`mentions`, with the `@`). The space typed after a mention is not part
/// of it.
pub fn token_before(
    before: &str,
    emotes: Option<&EmoteTokens>,
    mentions: &[String],
) -> Option<usize> {
    let emote = emotes.and_then(|t| t.match_before(before));
    let mention = mentions
        .iter()
        .filter(|m| m.len() > 1 && before.ends_with(m.as_str()))
        .map(|m| m.chars().count())
        .max();
    emote.max(mention)
}

/// Texts of the loaded emote panel (`[名字]`, kaomoji): backspace right
/// after one deletes it whole. Built once per loaded panel.
#[derive(Debug, Default)]
pub struct EmoteTokens {
    texts: HashSet<String>,
    /// Longest text, in chars: how far back from the cursor to look.
    max_chars: usize,
}

impl EmoteTokens {
    pub fn new<'a>(texts: impl IntoIterator<Item = &'a str>) -> Self {
        let texts: HashSet<String> = texts
            .into_iter()
            .filter(|t| !t.is_empty())
            .map(str::to_owned)
            .collect();
        let max_chars = texts.iter().map(|t| t.chars().count()).max().unwrap_or(0);
        Self { texts, max_chars }
    }

    pub fn max_chars(&self) -> usize {
        self.max_chars
    }

    /// Chars of the longest known text that `before` (the text right
    /// before the cursor) ends with.
    pub fn match_before(&self, before: &str) -> Option<usize> {
        let starts: Vec<usize> = before
            .char_indices()
            .map(|(i, _)| i)
            .rev()
            .take(self.max_chars)
            .collect();
        // `starts` runs from the last char backwards: index k is a suffix
        // of k + 1 chars; take the longest that is known.
        starts
            .iter()
            .enumerate()
            .rev()
            .find(|(_, start)| self.texts.contains(&before[**start..]))
            .map(|(k, _)| k + 1)
    }
}

/// An explicit reply target picked with a row's「回复」.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyTo {
    pub rpid: i64,
    /// The target's own `root` (0 when the target is a root comment).
    pub root: u64,
    pub name: String,
    /// Author mid and avatar: pinned first in the @ suggestions.
    pub mid: i64,
    pub face: String,
}

/// Whether the composer takes input.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Availability {
    Ready,
    LoggedOut,
    /// `data.control.input_disable` of the main list.
    Disabled,
    /// View-only host (such as an unplayable PGC episode), regardless of
    /// account state.
    ReadOnly,
}

impl Availability {
    pub fn placeholder(self) -> &'static str {
        match self {
            Self::Ready => "发一条友善的评论",
            Self::LoggedOut => "登录后可评论",
            Self::Disabled => "该评论区暂不可评论",
            Self::ReadOnly => "评论当前仅支持查看",
        }
    }
}

/// The composer's images, as far as sending cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PicSummary {
    pub total: usize,
    /// Every image is uploaded (none uploading / failed).
    pub all_done: bool,
    /// The draft is a root comment (no explicit target, thread closed):
    /// the only kind that may carry images.
    pub root: bool,
}

/// Placeholder under `availability`, showing「回复 @{name}…」when ready
/// without an explicit reply target and focused on a named branch root.
fn placeholder_text(
    availability: Availability,
    has_target: bool,
    default_reply: Option<&str>,
) -> String {
    if availability == Availability::Ready
        && !has_target
        && let Some(name) = default_reply.filter(|s| !s.is_empty())
    {
        format!("回复 @{name}…")
    } else {
        availability.placeholder().to_owned()
    }
}

/// Whether the composer's bottom toolbar row is revealed: stays hidden when
/// unusable or completely idle, opens on focus, and stays open while an
/// auxiliary popover, file picker, draft, image strip, or explicit reply
/// target is active.
#[allow(clippy::too_many_arguments)]
fn toolbar_revealed(
    usable: bool,
    focused: bool,
    emote_open: bool,
    mention_open: bool,
    picking_files: bool,
    has_draft: bool,
    has_pics: bool,
    has_target: bool,
) -> bool {
    usable
        && (focused
            || emote_open
            || mention_open
            || picking_files
            || has_draft
            || has_pics
            || has_target)
}

/// The send button is usable: ready, idle, some text or an image, every
/// image uploaded, and images only on a root comment.
pub fn can_send(availability: Availability, busy: bool, text: &str, pics: PicSummary) -> bool {
    availability == Availability::Ready
        && !busy
        && (!text.trim().is_empty() || pics.total > 0)
        && (pics.total == 0 || (pics.all_done && pics.root))
}

/// Toolbar hint while images are held but the draft is a reply.
pub const REPLY_PICTURES_HINT: &str = "回复不能带图";
/// Toast when an image file cannot be read.
const READ_FAILED: &str = "图片读取失败";

#[derive(Debug, Clone)]
enum PicState {
    Uploading,
    Done(UploadedPic),
    Failed,
}

/// One held image: the original bytes stay for the upload and retries.
struct PicEntry {
    id: u64,
    state: PicState,
    bytes: glib::Bytes,
    mime: &'static str,
}

/// Mouse back-button guard for a page that embeds a [`ReplyComposer`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackGuard {
    /// Safe to pop the page normally.
    Allow,
    /// Empty composer currently holds keyboard focus: swallow silently.
    BlockSilent,
    /// Composer holds unsent text or images: swallow and show a toast.
    BlockWithDraft,
}

/// Pure back-guard decision from the composer's state. Non-`Ready` composers
/// (logged out, disabled, read-only) never block navigation.
pub fn back_guard_state(
    availability: Availability,
    has_text: bool,
    has_pics: bool,
    focused: bool,
) -> BackGuard {
    if availability != Availability::Ready {
        return BackGuard::Allow;
    }
    if has_text || has_pics {
        BackGuard::BlockWithDraft
    } else if focused {
        BackGuard::BlockSilent
    } else {
        BackGuard::Allow
    }
}

/// Lightweight `adw::Bin` wrapper that invokes a callback whenever its
/// allocated geometry `(width, height, root_x, root_y)` changes (zero timers,
/// zero polling).
mod resize_watch {
    use std::cell::{Cell, RefCell};

    use gtk4::prelude::*;
    use gtk4::subclass::prelude::*;
    use gtk4::{glib, graphene};
    use libadwaita as adw;
    use libadwaita::subclass::prelude::*;

    type OnResize = Box<dyn Fn()>;

    #[derive(Default)]
    pub(super) struct ResizeWatchBinImp {
        last: Cell<(i32, i32, i32, i32)>,
        on_resize: RefCell<Option<OnResize>>,
    }

    #[glib::object_subclass]
    impl ObjectSubclass for ResizeWatchBinImp {
        const NAME: &'static str = "BilinuxReplyResizeWatchBin";
        type Type = super::ResizeWatchBin;
        type ParentType = adw::Bin;
    }

    impl ObjectImpl for ResizeWatchBinImp {}

    impl WidgetImpl for ResizeWatchBinImp {
        fn size_allocate(&self, width: i32, height: i32, baseline: i32) {
            self.parent_size_allocate(width, height, baseline);
            let obj = self.obj();
            let pos = obj
                .root()
                .and_then(|root| obj.compute_point(&root, &graphene::Point::zero()))
                .map_or((0, 0), |p| (p.x().round() as i32, p.y().round() as i32));
            let geom = (width, height, pos.0, pos.1);
            if self.last.replace(geom) != geom
                && let Some(cb) = self.on_resize.borrow().as_ref()
            {
                cb();
            }
        }
    }

    impl BinImpl for ResizeWatchBinImp {}

    impl ResizeWatchBinImp {
        pub(super) fn set_on_resize(&self, cb: OnResize) {
            *self.on_resize.borrow_mut() = Some(cb);
        }
    }
}

glib::wrapper! {
    struct ResizeWatchBin(ObjectSubclass<resize_watch::ResizeWatchBinImp>)
        @extends adw::Bin, gtk4::Widget,
        @implements gtk4::Accessible, gtk4::Buildable, gtk4::ConstraintTarget;
}

impl ResizeWatchBin {
    fn new(child: &impl IsA<gtk4::Widget>) -> Self {
        let this: Self = glib::Object::new();
        this.set_hexpand(true);
        this.set_child(Some(child));
        this
    }

    fn set_on_resize(&self, f: impl Fn() + 'static) {
        use gtk4::glib::subclass::types::ObjectSubclassIsExt;
        self.imp().set_on_resize(Box::new(f));
    }
}

type MentionFn = Rc<dyn Fn(Option<String>)>;
type PictureFn = Rc<dyn Fn(u64, glib::Bytes, &'static str)>;
type NoticeFn = Rc<dyn Fn(&str)>;
type SurfaceWatch = (
    glib::WeakRef<gdk::Surface>,
    glib::SignalHandlerId,
    glib::SignalHandlerId,
);

pub struct ReplyComposer {
    widget: gtk4::Box,
    target_bar: gtk4::Box,
    target_label: gtk4::Label,
    view: gtk4::TextView,
    scroll: gtk4::ScrolledWindow,
    placeholder: gtk4::Label,
    send: gtk4::Button,
    /// Toolbar: opens the emote picker popover (set by the panel).
    emote: gtk4::MenuButton,
    /// Toolbar: types `@` at the cursor (suggestions follow).
    at_button: gtk4::Button,
    /// Toolbar: opens the file dialog for images.
    pic_button: gtk4::Button,
    /// Toolbar end (root comment only): sync the posted comment to dynamic feed.
    sync_check: gtk4::CheckButton,
    /// Toolbar end:「回复不能带图」 while images are held on a reply.
    pic_hint: gtk4::Label,
    /// Reveals the bottom toolbar row on focus / active draft / popovers.
    toolbar_revealer: gtk4::Revealer,
    /// True while the asynchronous image file picker dialog is open.
    picking_files: Cell<bool>,
    pictures: Rc<ReplyPictures>,
    pics: RefCell<Vec<PicEntry>>,
    next_pic_id: Cell<u64>,
    /// Bumped when the images are cleared: adds still decoding drop.
    pic_epoch: Cell<u32>,
    /// The panel shows a comment thread (its default target is the root).
    thread_open: Cell<bool>,
    /// The subject hides the image button (`upload_picture_icon_state`).
    pictures_hidden: Cell<bool>,
    on_picture: RefCell<Option<PictureFn>>,
    on_notice: RefCell<Option<NoticeFn>>,
    /// The input box: parent of the mention popup.
    input: gtk4::Overlay,
    mentions: RefCell<Option<Rc<MentionPopup>>>,
    /// Deduplicates reposition idles queued by resize / scroll events.
    reposition_pending: Cell<bool>,
    /// Deduplicates deferred `vscrollbar_policy` updates outside `size_allocate`.
    vscroll_sync_pending: Cell<bool>,
    /// Window surface size handlers connected while mapped.
    surface_watch: RefCell<Option<SurfaceWatch>>,
    /// Window-level capture click gesture that blurs the composer on clicks
    /// outside it (including non-focusable intro / list / chrome areas).
    outside_click: RefCell<Option<(glib::WeakRef<gtk4::Window>, gtk4::GestureClick)>>,
    /// The @-mention being typed: char offset of its `@` and the keyword.
    query: RefCell<Option<(i32, String)>>,
    /// `@` offset whose list Esc closed: not reopened while it is typed.
    dismissed: Cell<Option<i32>>,
    /// The input method has a preedit: the keyword waits for its commit.
    preedit: Cell<bool>,
    /// A multi-step edit (replace `@关键字`, replace the selection) is
    /// running: its intermediate `changed` / cursor moves must not ask for
    /// suggestions of some earlier `@`; recomputed once it is done.
    editing: Cell<bool>,
    /// Users picked from the list (name, mid), in order; cleared with the
    /// draft. What still counts is rebuilt from the text on send.
    picked: RefCell<Vec<(String, i64)>>,
    on_mention: RefCell<Option<MentionFn>>,
    target: RefCell<Option<ReplyTo>>,
    /// Branch root author name shown in the placeholder when no explicit
    /// target is set.
    default_reply: RefCell<Option<String>>,
    availability: Cell<Availability>,
    busy: Cell<bool>,
    /// Texts of the loaded emote panel; `None` until it loads.
    tokens: RefCell<Option<Rc<EmoteTokens>>>,
    on_send: RefCell<Option<Rc<dyn Fn()>>>,
}

impl ReplyComposer {
    pub fn new() -> Rc<Self> {
        let target_label = gtk4::Label::builder()
            .xalign(0.0)
            .hexpand(true)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .css_classes(["caption", "dim-label"])
            .build();
        let cancel = gtk4::Button::builder()
            .icon_name(crate::icons::CLOSE)
            .tooltip_text("取消回复")
            .css_classes(["flat", "circular", theme::REPLY_ACTION])
            .build();
        let target_bar = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(4)
            .visible(false)
            .build();
        target_bar.append(&target_label);
        target_bar.append(&cancel);

        let view = gtk4::TextView::builder()
            .wrap_mode(gtk4::WrapMode::WordChar)
            .accepts_tab(false)
            .hexpand(true)
            .build();
        view.update_property(&[gtk4::accessible::Property::Label("评论内容")]);
        let scroll = gtk4::ScrolledWindow::builder()
            .hscrollbar_policy(gtk4::PolicyType::Never)
            .vscrollbar_policy(gtk4::PolicyType::External)
            .propagate_natural_height(true)
            .child(&view)
            .build();
        let placeholder = gtk4::Label::builder()
            .xalign(0.0)
            .valign(gtk4::Align::Start)
            .halign(gtk4::Align::Fill)
            .ellipsize(gtk4::pango::EllipsizeMode::End)
            .can_target(false)
            .css_classes(["dim-label"])
            .build();
        let input = gtk4::Overlay::builder()
            .child(&scroll)
            .hexpand(true)
            .css_classes([theme::REPLY_INPUT])
            .build();
        input.add_overlay(&placeholder);
        let input_wrap = ResizeWatchBin::new(&input);
        let send = gtk4::Button::builder()
            .label("发送")
            .valign(gtk4::Align::End)
            .sensitive(false)
            .css_classes(["suggested-action", "pill", theme::REPLY_SEND])
            .build();
        let line = gtk4::Box::new(gtk4::Orientation::Horizontal, 8);
        line.append(&input_wrap);
        line.append(&send);
        let emote = gtk4::MenuButton::builder()
            .icon_name(crate::icons::MOOD)
            .tooltip_text("表情")
            .has_frame(false)
            .focus_on_click(false)
            .direction(gtk4::ArrowType::Up)
            .css_classes([theme::REPLY_TOOL])
            .build();
        let at_button = gtk4::Button::builder()
            .label("@")
            .tooltip_text("@ 用户")
            .has_frame(false)
            .focus_on_click(false)
            .css_classes([theme::REPLY_TOOL])
            .build();
        let pic_button = gtk4::Button::builder()
            .icon_name(crate::icons::ADD_PHOTO)
            .tooltip_text("图片")
            .has_frame(false)
            .focus_on_click(false)
            .css_classes([theme::REPLY_TOOL])
            .build();
        let sync_check = gtk4::CheckButton::builder()
            .label("同步到动态")
            .tooltip_text("评论同时转发到我的动态")
            .focus_on_click(false)
            .valign(gtk4::Align::Center)
            .halign(gtk4::Align::End)
            .hexpand(true)
            .css_classes(["caption"])
            .build();
        let pic_hint = gtk4::Label::builder()
            .label(REPLY_PICTURES_HINT)
            .hexpand(true)
            .xalign(1.0)
            .visible(false)
            .css_classes(["caption", "dim-label"])
            .build();
        let tools = gtk4::Box::new(gtk4::Orientation::Horizontal, 4);
        tools.append(&emote);
        tools.append(&at_button);
        tools.append(&pic_button);
        let toolbar = crate::widgets::wrap_box::WrapBox::new(4, 4);
        toolbar.set_justify_between(true);
        toolbar.set_margin_top(8);
        toolbar.append(&tools);
        toolbar.append(&sync_check);
        toolbar.append(&pic_hint);
        let toolbar_revealer = gtk4::Revealer::builder()
            .transition_type(gtk4::RevealerTransitionType::SlideUp)
            .transition_duration(180)
            .reveal_child(false)
            .child(&toolbar)
            .build();
        let editor_col = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        editor_col.append(&line);
        editor_col.append(&toolbar_revealer);
        let pictures = ReplyPictures::new();

        let widget = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(8)
            .css_classes([theme::REPLY_COMPOSER])
            .build();
        widget.append(&target_bar);
        widget.append(pictures.widget());
        widget.append(&editor_col);

        let this = Rc::new(Self {
            widget,
            target_bar,
            target_label,
            view,
            scroll,
            placeholder,
            send,
            emote,
            at_button,
            pic_button,
            sync_check,
            pic_hint,
            toolbar_revealer,
            picking_files: Cell::new(false),
            pictures,
            pics: RefCell::new(Vec::new()),
            next_pic_id: Cell::new(1),
            pic_epoch: Cell::new(0),
            thread_open: Cell::new(false),
            pictures_hidden: Cell::new(false),
            on_picture: RefCell::new(None),
            on_notice: RefCell::new(None),
            input,
            mentions: RefCell::new(None),
            reposition_pending: Cell::new(false),
            vscroll_sync_pending: Cell::new(false),
            surface_watch: RefCell::new(None),
            outside_click: RefCell::new(None),
            query: RefCell::new(None),
            dismissed: Cell::new(None),
            preedit: Cell::new(false),
            editing: Cell::new(false),
            picked: RefCell::new(Vec::new()),
            on_mention: RefCell::new(None),
            target: RefCell::new(None),
            default_reply: RefCell::new(None),
            availability: Cell::new(Availability::Ready),
            busy: Cell::new(false),
            tokens: RefCell::new(None),
            on_send: RefCell::new(None),
        });
        this.connect(&cancel, &input_wrap);
        this.refresh();
        this
    }

    fn connect(self: &Rc<Self>, cancel: &gtk4::Button, input_wrap: &ResizeWatchBin) {
        let weak = Rc::downgrade(self);
        let with = move |f: fn(&Self)| {
            let weak: Weak<Self> = weak.clone();
            move || {
                if let Some(this) = weak.upgrade() {
                    f(&this);
                }
            }
        };
        {
            let f = with(Self::refresh);
            self.view.buffer().connect_changed(move |_| f());
        }
        {
            let f = with(Self::submit);
            self.send.connect_clicked(move |_| f());
        }
        {
            let f = with(|this| this.insert_text("@"));
            self.at_button.connect_clicked(move |_| f());
        }
        {
            let weak = Rc::downgrade(self);
            self.pic_button.connect_clicked(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.pick_files();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.pictures.set_on_remove(move |id| {
                if let Some(this) = weak.upgrade() {
                    this.remove_picture(id);
                }
            });
            let weak = Rc::downgrade(self);
            self.pictures.set_on_retry(move |id| {
                if let Some(this) = weak.upgrade() {
                    this.retry_picture(id);
                }
            });
        }
        {
            // The keybinding signal (like `backspace`): an image-only
            // clipboard becomes a picture; anything else is GTK's paste.
            let weak = Rc::downgrade(self);
            self.view.connect_paste_clipboard(move |view| {
                if let Some(this) = weak.upgrade()
                    && this.paste_picture()
                {
                    view.stop_signal_emission_by_name("paste-clipboard");
                }
            });
        }
        {
            // Cursor moves without edits (arrows, clicks) change the
            // keyword too; leaving the input closes the list.
            let f = with(Self::update_mention);
            self.view
                .buffer()
                .connect_cursor_position_notify(move |_| f());
            let weak = Rc::downgrade(self);
            self.view.connect_has_focus_notify(move |view| {
                if let Some(this) = weak.upgrade() {
                    if !view.has_focus() {
                        // GTK resets the IM context on focus-out; clear any
                        // stale preedit flag so future backspaces are never
                        // stuck swallowed if the IME skips `preedit-changed("")`.
                        this.preedit.set(false);
                    }
                    this.update_mention();
                    this.sync_toolbar();
                }
            });
            let weak = Rc::downgrade(self);
            self.emote.connect_active_notify(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.sync_toolbar();
                }
            });
        }
        {
            let weak = Rc::downgrade(self);
            self.view.connect_preedit_changed(move |_, preedit| {
                if let Some(this) = weak.upgrade() {
                    this.preedit.set(!preedit.is_empty());
                    if preedit.is_empty() {
                        this.update_mention();
                    }
                }
            });
        }
        {
            let f = with(|this| this.set_target(None));
            cancel.connect_clicked(move |_| f());
        }
        {
            // The keybinding signal, not a key controller: normally only fires
            // once the input method passed the key on; still guard on `preedit`
            // so a stray signal during IME composition never deletes text or a
            // token. The default handler (selection, one grapheme) stays GTK's.
            let weak = Rc::downgrade(self);
            self.view.connect_backspace(move |view| {
                if let Some(this) = weak.upgrade()
                    && (this.preedit.get() || this.delete_token_before_cursor())
                {
                    view.stop_signal_emission_by_name("backspace");
                }
            });
        }
        {
            // Reposition an open mention popover on input resize, vertical
            // scroll, or window surface resize (no-op while the popup is shut).
            let weak = Rc::downgrade(self);
            input_wrap.set_on_resize(move || {
                if let Some(this) = weak.upgrade() {
                    this.schedule_reposition();
                }
            });
            let weak = Rc::downgrade(self);
            self.scroll.vadjustment().connect_value_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.schedule_reposition();
                }
            });
            let weak = Rc::downgrade(self);
            self.scroll.vadjustment().connect_upper_notify(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.schedule_vscrollbar_sync();
                }
            });
            let weak = Rc::downgrade(self);
            self.scroll
                .vadjustment()
                .connect_page_size_notify(move |_| {
                    if let Some(this) = weak.upgrade() {
                        this.schedule_vscrollbar_sync();
                    }
                });
            let weak = Rc::downgrade(self);
            self.widget.connect_map(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.connect_surface_watch();
                    this.connect_outside_click();
                }
            });
            let weak = Rc::downgrade(self);
            self.widget.connect_unmap(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.disconnect_surface_watch();
                    this.disconnect_outside_click();
                    this.set_drop_active(false);
                }
            });
        }
        {
            // Line height is known once styled; cap the input at
            // MAX_LINES lines (map is rare: no per-frame work).
            let weak = Rc::downgrade(self);
            self.view.connect_map(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.size_to_lines();
                }
            });
        }
        {
            // Capture: Ctrl+Enter sends before the view inserts a newline;
            // the mention list's keys are taken before the view moves the
            // cursor / inserts a newline or a tab.
            let keys = gtk4::EventControllerKey::new();
            keys.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let weak = Rc::downgrade(self);
            keys.connect_key_pressed(move |_, key, _, mods| match weak.upgrade() {
                Some(this) => this.on_key(key, mods),
                None => glib::Propagation::Proceed,
            });
            self.view.add_controller(keys);
        }
        {
            // Bubble, after the text view (and its input method) had the
            // key: an Esc it leaves unhandled blurs the input without
            // reaching the navigation view (pop-on-escape) or the panel.
            let keys = gtk4::EventControllerKey::new();
            let view = self.view.downgrade();
            keys.connect_key_pressed(move |_, key, _, _| {
                if key == gdk::Key::Escape
                    && let Some(v) = view.upgrade()
                    && v.has_focus()
                {
                    if let Some(win) = v.root().and_downcast::<gtk4::Window>() {
                        GtkWindowExt::set_focus(&win, None::<&gtk4::Widget>);
                    }
                    glib::Propagation::Stop
                } else {
                    glib::Propagation::Proceed
                }
            });
            self.widget.add_controller(keys);
        }
        {
            // Capture-phase file drop target: intercepts file drags (which often
            // advertise both `text/uri-list` and `text/plain`) before `TextView`
            // can paste `file://` text, while letting plain-text drags pass
            // through via GTK4's native type matching.
            let drop = gtk4::DropTarget::new(glib::Type::INVALID, gdk::DragAction::COPY);
            drop.set_types(&[gdk::FileList::static_type(), gio::File::static_type()]);
            drop.set_propagation_phase(gtk4::PropagationPhase::Capture);
            let weak = Rc::downgrade(self);
            drop.connect_enter(move |_, _, _| match weak.upgrade() {
                Some(this) => this.on_drop_hover(),
                None => gdk::DragAction::empty(),
            });
            let weak = Rc::downgrade(self);
            drop.connect_motion(move |_, _, _| match weak.upgrade() {
                Some(this) => this.on_drop_hover(),
                None => gdk::DragAction::empty(),
            });
            let weak = Rc::downgrade(self);
            drop.connect_leave(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.set_drop_active(false);
                }
            });
            let weak = Rc::downgrade(self);
            drop.connect_drop(move |_, value, _, _| match weak.upgrade() {
                Some(this) => this.on_drop_value(value),
                None => false,
            });
            self.widget.add_controller(drop);

            // When `!pictures_allowed()` our Capture target returns
            // `DragAction::empty()`, so GTK4 propagates the drag event to
            // `TextView`. Reject file drags on `TextView`'s built-in
            // `DropTarget` so file managers offering both `text/uri-list` and
            // `text/plain` never paste `file://` URIs into the input, while
            // plain-text drags keep working normally.
            let controllers = self.view.observe_controllers();
            for i in 0..controllers.n_items() {
                if let Some(target) = controllers.item(i).and_downcast::<gtk4::DropTarget>() {
                    target.connect_accept(text_view_accepts_drop);
                }
            }
        }
    }

    /// Capture-phase keys of the input: Ctrl+Enter sends (closing the
    /// list); with the list open, plain Up / Down move its selection,
    /// Enter / Tab pick, and Esc closes it while a keyword is typed. Not
    /// during an input method preedit (its keys are its own).
    fn on_key(&self, key: gdk::Key, mods: gdk::ModifierType) -> glib::Propagation {
        use gdk::Key;
        let enter = matches!(key, Key::Return | Key::KP_Enter | Key::ISO_Enter);
        if enter && mods.contains(gdk::ModifierType::CONTROL_MASK) {
            self.close_mentions();
            self.submit();
            return glib::Propagation::Stop;
        }
        let plain = !mods.intersects(
            gdk::ModifierType::CONTROL_MASK
                | gdk::ModifierType::SHIFT_MASK
                | gdk::ModifierType::ALT_MASK
                | gdk::ModifierType::SUPER_MASK
                | gdk::ModifierType::META_MASK,
        );
        if !plain || self.preedit.get() {
            return glib::Propagation::Proceed;
        }
        if key == Key::Escape {
            let at = self.query.borrow().as_ref().map(|(at, _)| *at);
            if let Some(at) = at {
                self.dismissed.set(Some(at));
                self.set_query(None);
                return glib::Propagation::Stop;
            }
            return glib::Propagation::Proceed;
        }
        // 「没有找到用户」 has nothing to pick: the keys stay the view's.
        let Some((popup, user)) = self
            .open_mentions()
            .and_then(|p| p.selected().map(|u| (p, u)))
        else {
            return glib::Propagation::Proceed;
        };
        match key {
            Key::Up | Key::KP_Up => popup.move_selection(-1),
            Key::Down | Key::KP_Down => popup.move_selection(1),
            Key::Return | Key::KP_Enter | Key::ISO_Enter | Key::Tab | Key::KP_Tab => {
                self.pick_mention(&user);
            }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    /// The mention popup when it is showing.
    fn open_mentions(&self) -> Option<Rc<MentionPopup>> {
        self.mentions.borrow().clone().filter(|p| p.is_open())
    }

    fn close_mentions(&self) {
        let popup = self.mentions.borrow().clone();
        if let Some(popup) = popup {
            popup.hide();
        }
    }

    /// Recompute the keyword from the cursor; tell the panel when it
    /// changes. Nothing while an input method composes (its commit edits
    /// the buffer, which calls this again).
    fn update_mention(&self) {
        if self.preedit.get() || self.editing.get() {
            return;
        }
        let buffer = self.view.buffer();
        let raw = if self.usable() && self.view.is_focus() && !buffer.has_selection() {
            let end = buffer.iter_at_mark(&buffer.get_insert());
            let mut start = end;
            start.backward_chars(i32::try_from(MENTION_MAX_CHARS + 1).unwrap_or(i32::MAX));
            let before = buffer.text(&start, &end, false);
            mention_query(&before).map(|(at, keyword)| {
                let back = i32::try_from(before[at..].chars().count()).unwrap_or(0);
                (end.offset() - back, keyword.to_owned())
            })
        } else {
            None
        };
        if raw.as_ref().map(|(at, _)| *at) != self.dismissed.get() {
            self.dismissed.set(None);
        }
        let next = raw.filter(|(at, _)| Some(*at) != self.dismissed.get());
        self.set_query(next);
    }

    fn set_query(&self, next: Option<(i32, String)>) {
        let before = self.query.replace(next.clone());
        let keyword = next.map(|(_, k)| k);
        if keyword.is_none() {
            self.close_mentions();
        }
        if before.map(|(_, k)| k) == keyword {
            return;
        }
        // Bind before calling: the handler may touch the composer.
        let handler = self.on_mention.borrow().clone();
        if let Some(f) = handler {
            f(keyword);
        }
    }

    /// Called with the keyword whenever it changes (`None`: no @-mention
    /// typed any more). Answer with [`Self::show_mentions`].
    pub fn set_on_mention(&self, f: impl Fn(Option<String>) + 'static) {
        *self.on_mention.borrow_mut() = Some(Rc::new(f));
    }

    /// The keyword being typed, if any.
    pub fn mention_keyword(&self) -> Option<String> {
        self.query.borrow().as_ref().map(|(_, k)| k.clone())
    }

    /// Attach the suggestion list (above the input); a click picks.
    pub fn set_mention_popup(self: &Rc<Self>, popup: Rc<MentionPopup>) {
        popup.popover().set_parent(&self.input);
        let weak = Rc::downgrade(self);
        popup.popover().connect_visible_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.sync_toolbar();
            }
        });
        let weak = Rc::downgrade(self);
        popup.set_on_pick(move |user| {
            if let Some(this) = weak.upgrade() {
                this.pick_mention(user);
            }
        });
        self.mentions.replace(Some(popup));
    }

    /// Show suggestions for `keyword` if it is still the one being typed
    /// (a late answer for an older keyword is ignored).
    pub fn show_mentions(&self, keyword: &str, sections: &[MentionSection]) {
        if !self.usable() || self.mention_keyword().as_deref() != Some(keyword) {
            return;
        }
        let Some(popup) = self.mentions.borrow().clone() else {
            return;
        };
        let anchor = self.compute_mention_anchor(&popup);
        popup.show(sections, anchor);
    }

    fn compute_mention_anchor(&self, popup: &MentionPopup) -> gdk::Rectangle {
        let at = self.query.borrow().as_ref().map_or(0, |(at, _)| *at);
        let buffer = self.view.buffer();
        let rect = self.view.iter_location(&buffer.iter_at_offset(at));
        let (x, _) =
            self.view
                .buffer_to_window_coords(gtk4::TextWindowType::Widget, rect.x(), rect.y());
        popup.anchor_at(&self.view, x as f32)
    }

    fn reposition_mentions(&self) {
        let Some(popup) = self.open_mentions() else {
            return;
        };
        let anchor = self.compute_mention_anchor(&popup);
        popup.reposition(anchor);
    }

    /// Schedule one idle reposition of an open mention popup (no-op when
    /// closed, deduplicated across same-frame width/height notifies).
    fn schedule_reposition(self: &Rc<Self>) {
        if self.open_mentions().is_none() || self.reposition_pending.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(this) = weak.upgrade() else {
                return;
            };
            this.reposition_pending.set(false);
            this.reposition_mentions();
        });
    }

    fn disconnect_surface_watch(&self) {
        if let Some((weak_surface, w_id, h_id)) = self.surface_watch.borrow_mut().take()
            && let Some(surface) = weak_surface.upgrade()
        {
            surface.disconnect(w_id);
            surface.disconnect(h_id);
        }
    }

    fn widget_in_composer(&self, picked: Option<&gtk4::Widget>) -> bool {
        let Some(w) = picked else {
            return false;
        };
        let inside = |root: &gtk4::Widget| w == root || w.is_ancestor(root);
        if inside(self.widget.upcast_ref()) {
            return true;
        }
        if let Some(popover) = self.emote.popover()
            && inside(popover.upcast_ref())
        {
            return true;
        }
        if let Some(mention) = self.mentions.borrow().as_ref()
            && inside(mention.popover().upcast_ref())
        {
            return true;
        }
        false
    }

    fn blur_if_outside(&self, window: &gtk4::Window, x: f64, y: f64) {
        if !self.view.has_focus() {
            return;
        }
        let picked = window.pick(x, y, gtk4::PickFlags::DEFAULT);
        if self.widget_in_composer(picked.as_ref()) {
            return;
        }
        GtkWindowExt::set_focus(window, None::<&gtk4::Widget>);
    }

    fn disconnect_outside_click(&self) {
        if let Some((weak_win, click)) = self.outside_click.borrow_mut().take()
            && let Some(win) = weak_win.upgrade()
        {
            win.remove_controller(&click);
        }
    }

    fn connect_outside_click(self: &Rc<Self>) {
        self.disconnect_outside_click();
        let Some(window) = self.widget.root().and_downcast::<gtk4::Window>() else {
            return;
        };
        let click = gtk4::GestureClick::new();
        click.set_button(gdk::BUTTON_PRIMARY);
        click.set_propagation_phase(gtk4::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        let win_weak = window.downgrade();
        click.connect_pressed(move |_, _, x, y| {
            if let (Some(this), Some(win)) = (weak.upgrade(), win_weak.upgrade()) {
                this.blur_if_outside(&win, x, y);
            }
        });
        window.add_controller(click.clone());
        *self.outside_click.borrow_mut() = Some((window.downgrade(), click));
    }

    fn connect_surface_watch(self: &Rc<Self>) {
        self.disconnect_surface_watch();
        let Some(surface) = self.widget.native().and_then(|n| n.surface()) else {
            return;
        };
        let weak_w = Rc::downgrade(self);
        let w_id = surface.connect_width_notify(move |_| {
            if let Some(this) = weak_w.upgrade() {
                this.schedule_reposition();
            }
        });
        let weak_h = Rc::downgrade(self);
        let h_id = surface.connect_height_notify(move |_| {
            if let Some(this) = weak_h.upgrade() {
                this.schedule_reposition();
            }
        });
        *self.surface_watch.borrow_mut() = Some((surface.downgrade(), w_id, h_id));
    }

    /// Hide the suggestions (a failed request); typing on asks again.
    pub fn hide_mentions(&self) {
        self.close_mentions();
    }

    /// Replace the typed `@关键字` with `@名字 ` (one undo step) and
    /// remember the pick; the cursor ends after the space.
    fn pick_mention(&self, user: &MentionUser) {
        if !self.usable() || user.name.is_empty() {
            return;
        }
        let Some((at, _)) = self.query.borrow().clone() else {
            return;
        };
        let buffer = self.view.buffer();
        let mut start = buffer.iter_at_offset(at);
        let mut end = buffer.iter_at_mark(&buffer.get_insert());
        if start.char() != '@' || end.offset() < at {
            return;
        }
        self.picked.borrow_mut().push((user.name.clone(), user.mid));
        self.editing.set(true);
        buffer.begin_user_action();
        buffer.delete(&mut start, &mut end);
        buffer.insert_at_cursor(&format!("@{} ", user.name));
        buffer.end_user_action();
        self.editing.set(false);
        self.update_mention();
        self.view.scroll_mark_onscreen(&buffer.get_insert());
        self.close_mentions();
        self.view.grab_focus();
    }

    /// `at_name_to_mid` for the current text ([`mentions_in`]).
    pub fn mentions(&self) -> Vec<(String, i64)> {
        mentions_in(&self.text(), &self.picked.borrow())
    }

    fn desired_vscrollbar_policy(&self) -> gtk4::PolicyType {
        let max = self.scroll.max_content_height();
        let vadj = self.scroll.vadjustment();
        let upper = vadj.upper();
        let page_size = vadj.page_size();
        // Keep `External` while <= MAX_LINES so libadwaita's ~58 px vertical
        // scrollbar minimum height never inflates the single-line input box.
        // Once content actually overflows both `max_content_height` and the
        // allocated viewport (`page_size`, so a taller custom scrollbar can
        // never lock itself open after clearing), switch to `Automatic`.
        if max >= 60 && page_size > 0.0 && upper > f64::from(max) + 1.0 && upper > page_size + 1.0 {
            gtk4::PolicyType::Automatic
        } else {
            gtk4::PolicyType::External
        }
    }

    fn schedule_vscrollbar_sync(self: &Rc<Self>) {
        if self.desired_vscrollbar_policy() == self.scroll.vscrollbar_policy()
            || self.vscroll_sync_pending.replace(true)
        {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(this) = weak.upgrade() else {
                return;
            };
            this.vscroll_sync_pending.set(false);
            let want = this.desired_vscrollbar_policy();
            if this.scroll.vscrollbar_policy() != want {
                this.scroll.set_vscrollbar_policy(want);
            }
        });
    }

    fn size_to_lines(self: &Rc<Self>) {
        let metrics = self.view.pango_context().metrics(None, None);
        let line = f64::from(metrics.ascent() + metrics.descent()) / f64::from(gtk4::pango::SCALE);
        if line <= 0.0 {
            return;
        }
        let (min, max, top, bottom) = input_line_metrics(line);
        if self.view.top_margin() != top {
            self.view.set_top_margin(top);
        }
        if self.view.bottom_margin() != bottom {
            self.view.set_bottom_margin(bottom);
        }
        if self.placeholder.margin_top() != top {
            self.placeholder.set_margin_top(top);
        }
        if min > 0 && self.scroll.min_content_height() != min {
            self.scroll.set_min_content_height(min);
        }
        if max > 0 && self.scroll.max_content_height() != max {
            self.scroll.set_max_content_height(max);
        }
        self.schedule_vscrollbar_sync();
    }

    pub fn widget(&self) -> &gtk4::Box {
        &self.widget
    }

    /// Attach the emote picker popover to the toolbar button. Closing it
    /// returns focus to the input.
    pub fn set_emote_popover(self: &Rc<Self>, popover: &gtk4::Popover) {
        self.emote.set_popover(Some(popover));
        let weak = Rc::downgrade(self);
        popover.connect_visible_notify(move |_| {
            if let Some(this) = weak.upgrade() {
                this.sync_toolbar();
            }
        });
        let weak = Rc::downgrade(self);
        popover.connect_closed(move |_| {
            if let Some(this) = weak.upgrade()
                && this.usable()
            {
                this.view.grab_focus();
            }
        });
        self.refresh();
    }

    /// Input can be edited: ready and not sending.
    fn usable(&self) -> bool {
        self.availability.get() == Availability::Ready && !self.busy.get()
    }

    /// Insert `text` at the cursor, replacing the selection; the cursor ends
    /// after it. Focus moves to the input unless the emote popover is open
    /// (it keeps the keyboard until closed, then hands focus back). Through
    /// the buffer, so `changed` refreshes the placeholder and the button.
    pub fn insert_text(&self, text: &str) {
        if !self.usable() || text.is_empty() {
            return;
        }
        let buffer = self.view.buffer();
        self.editing.set(true);
        buffer.begin_user_action();
        buffer.delete_selection(false, true);
        buffer.insert_at_cursor(text);
        buffer.end_user_action();
        self.editing.set(false);
        self.update_mention();
        self.view.scroll_mark_onscreen(&buffer.get_insert());
        let picking = self.emote.popover().is_some_and(|p| p.is_visible());
        if !picking {
            self.view.grab_focus();
            // The edit ran before the focus came (the @ button).
            self.update_mention();
        }
    }

    /// The loaded emote panel's texts (`None`: not loaded / reset); with
    /// them, backspace deletes a known text before the cursor whole.
    pub fn set_emote_tokens(&self, tokens: Option<Rc<EmoteTokens>>) {
        self.tokens.replace(tokens);
    }

    /// Backspace from the emote popover (it holds the keyboard): same as
    /// pressing it in the input, ignored during an active IME preedit.
    pub fn backspace(&self) {
        if self.usable() && !self.preedit.get() {
            self.view.emit_backspace();
        }
    }

    /// No selection and a known emote text or a picked `@名字` right
    /// before the cursor ([`token_before`]): delete it as one undo step.
    /// `false` leaves the key to GTK.
    fn delete_token_before_cursor(&self) -> bool {
        if self.preedit.get() || !self.usable() || !self.view.is_editable() {
            return false;
        }
        let tokens = self.tokens.borrow().clone();
        let mentions: Vec<String> = self
            .picked
            .borrow()
            .iter()
            .map(|(name, _)| format!("@{name}"))
            .collect();
        let look = mentions
            .iter()
            .map(|m| m.chars().count())
            .chain(tokens.as_ref().map(|t| t.max_chars()))
            .max()
            .unwrap_or(0);
        if look == 0 {
            return false;
        }
        let buffer = self.view.buffer();
        if buffer.has_selection() {
            return false;
        }
        let end = buffer.iter_at_mark(&buffer.get_insert());
        let mut start = end;
        start.backward_chars(i32::try_from(look).unwrap_or(i32::MAX));
        let before = buffer.text(&start, &end, false);
        let Some(chars) = token_before(&before, tokens.as_deref(), &mentions) else {
            return false;
        };
        let mut start = end;
        start.backward_chars(i32::try_from(chars).unwrap_or(i32::MAX));
        let mut end = end;
        buffer.begin_user_action();
        buffer.delete_interactive(&mut start, &mut end, true);
        buffer.end_user_action();
        self.view.scroll_mark_onscreen(&buffer.get_insert());
        true
    }

    /// Called on the send button and Ctrl+Enter when sending is possible.
    pub fn set_on_send(&self, f: impl Fn() + 'static) {
        *self.on_send.borrow_mut() = Some(Rc::new(f));
    }

    fn submit(&self) {
        if !can_send(
            self.availability.get(),
            self.busy.get(),
            &self.text(),
            self.pic_summary(),
        ) {
            return;
        }
        // Bind before calling: the handler may touch the composer.
        let handler = self.on_send.borrow().clone();
        if let Some(f) = handler {
            f();
        }
    }

    /// The whole input, untrimmed.
    pub fn text(&self) -> String {
        let buffer = self.view.buffer();
        buffer
            .text(&buffer.start_iter(), &buffer.end_iter(), false)
            .to_string()
    }

    /// Whether a mouse back button should be intercepted to protect the
    /// composer's draft or active typing session.
    pub fn back_guard(&self) -> BackGuard {
        if !self.widget.is_visible() {
            return BackGuard::Allow;
        }
        back_guard_state(
            self.availability.get(),
            !self.text().trim().is_empty(),
            !self.pics.borrow().is_empty(),
            self.view.has_focus(),
        )
    }

    pub fn target(&self) -> Option<ReplyTo> {
        self.target.borrow().clone()
    }

    /// Default placeholder reply author name when focused on a branch
    /// (`None` reverts to the standard placeholder).
    pub fn set_default_reply(&self, name: Option<&str>) {
        let next = name.filter(|s| !s.is_empty()).map(str::to_owned);
        if *self.default_reply.borrow() != next {
            *self.default_reply.borrow_mut() = next;
            self.refresh_placeholder();
        }
    }

    #[cfg(test)]
    pub fn placeholder_label(&self) -> String {
        self.placeholder.label().to_string()
    }

    fn refresh_placeholder(&self) {
        let label = placeholder_text(
            self.availability.get(),
            self.target.borrow().is_some(),
            self.default_reply.borrow().as_deref(),
        );
        self.placeholder.set_label(&label);
    }

    /// Show / clear the「回复 @名字」 bar; a new target focuses the input.
    pub fn set_target(&self, target: Option<ReplyTo>) {
        match &target {
            Some(t) => {
                self.target_label.set_label(&format!("回复 @{}", t.name));
                self.target_bar.set_visible(true);
            }
            None => {
                self.target_label.set_label("");
                self.target_bar.set_visible(false);
            }
        }
        let focus = target.is_some() && self.availability.get() == Availability::Ready;
        *self.target.borrow_mut() = target;
        // Explicit target overrides branch default placeholder, and vice versa.
        self.refresh_placeholder();
        // Root ↔ reply: the image button, the hint and sending follow.
        self.refresh_tools();
        if focus {
            self.view.grab_focus();
        }
    }

    /// Empty the input and drop the target, the picked mentions, the sync
    /// toggle and the images (sent, or the subject changed).
    pub fn clear(&self) {
        self.picked.borrow_mut().clear();
        self.dismissed.set(None);
        self.preedit.set(false);
        self.sync_check.set_active(false);
        self.clear_pictures();
        self.view.buffer().set_text("");
        self.set_target(None);
    }

    /// Whether「同步到动态」is checked (always `false` outside root comments).
    pub fn sync_to_dynamic(&self) -> bool {
        self.is_root() && self.sync_check.is_active()
    }

    #[cfg(test)]
    pub(crate) fn set_sync_to_dynamic(&self, active: bool) {
        self.sync_check.set_active(active);
    }

    #[cfg(test)]
    pub(crate) fn sync_check_active(&self) -> bool {
        self.sync_check.is_active()
    }

    pub fn set_availability(&self, availability: Availability) {
        if self.availability.replace(availability) != availability {
            self.refresh();
        }
    }

    /// While a send is in flight the input is read-only and the button
    /// unusable; the text stays until the send succeeds.
    pub fn set_busy(&self, busy: bool) {
        if self.busy.replace(busy) != busy {
            self.refresh();
        }
    }

    fn refresh(&self) {
        let availability = self.availability.get();
        let busy = self.busy.get();
        let text = self.text();
        let ready = availability == Availability::Ready;
        self.view.set_sensitive(ready);
        self.view.set_editable(ready && !busy);
        self.view.set_cursor_visible(ready && !busy);
        self.refresh_placeholder();
        self.placeholder.set_visible(text.is_empty());
        self.refresh_tools();
        let tools = ready && !busy;
        self.emote.set_sensitive(tools);
        self.at_button.set_sensitive(tools);
        if !tools {
            self.emote.popdown();
        }
        if !ready {
            self.sync_check.set_active(false);
            if self.target.borrow().is_some() {
                self.set_target(None);
            }
        }
        // Sending / unavailable closes the list; an edit moves the keyword.
        self.update_mention();
    }

    // ---- images ----

    /// Called with each added image (and again on retry): upload `bytes`
    /// (`mime` sniffed) and answer with [`Self::set_picture_result`].
    pub fn set_on_picture(&self, f: impl Fn(u64, glib::Bytes, &'static str) + 'static) {
        *self.on_picture.borrow_mut() = Some(Rc::new(f));
    }

    /// Called with a toast text (an image was not added).
    pub fn set_on_notice(&self, f: impl Fn(&str) + 'static) {
        *self.on_notice.borrow_mut() = Some(Rc::new(f));
    }

    fn notice(&self, text: &str) {
        let handler = self.on_notice.borrow().clone();
        if let Some(f) = handler {
            f(text);
        }
    }

    /// The panel opened / closed a comment thread (the default target).
    pub fn set_thread_open(&self, open: bool) {
        if self.thread_open.replace(open) != open {
            self.refresh_tools();
        }
    }

    /// The subject hides the image button: held images are dropped.
    pub fn set_pictures_hidden(&self, hidden: bool) {
        if self.pictures_hidden.replace(hidden) != hidden {
            if hidden {
                self.clear_pictures();
            }
            self.refresh_tools();
        }
    }

    /// The draft is a root comment: no explicit target, no thread open.
    fn is_root(&self) -> bool {
        self.target.borrow().is_none() && !self.thread_open.get()
    }

    /// New images may be added now (room is checked separately).
    fn pictures_allowed(&self) -> bool {
        self.usable() && self.is_root() && !self.pictures_hidden.get()
    }

    fn log_not_allowed(&self, from: &'static str) {
        tracing::debug!(
            from,
            usable = self.usable(),
            target = self.target.borrow().is_some(),
            thread_open = self.thread_open.get(),
            hidden = self.pictures_hidden.get(),
            "comment picture not allowed"
        );
    }

    fn has_room(&self) -> bool {
        self.pics.borrow().len() < MAX_PICTURES
    }

    fn pic_summary(&self) -> PicSummary {
        let pics = self.pics.borrow();
        PicSummary {
            total: pics.len(),
            all_done: pics.iter().all(|p| matches!(p.state, PicState::Done(_))),
            root: self.is_root(),
        }
    }

    /// Uploaded images in strip order (what a send carries).
    pub fn pictures(&self) -> Vec<UploadedPic> {
        self.pics
            .borrow()
            .iter()
            .filter_map(|p| match &p.state {
                PicState::Done(pic) => Some(pic.clone()),
                _ => None,
            })
            .collect()
    }

    /// Whether the composer is currently taller than its single-line collapsed
    /// bar (toolbar revealed/revealing, reply target bar, picture strip, or draft).
    pub fn is_expanded(&self) -> bool {
        self.toolbar_revealer.reveals_child()
            || self.toolbar_revealer.is_child_revealed()
            || self.target_bar.is_visible()
            || !self.pics.borrow().is_empty()
            || !self.text().is_empty()
    }

    /// Sync the toolbar `Revealer` with focus, draft, popovers, and target.
    fn sync_toolbar(&self) {
        let emote_open =
            self.emote.is_active() || self.emote.popover().is_some_and(|p| p.is_visible());
        let mention_open = self.open_mentions().is_some();
        let has_draft = !self.text().is_empty();
        let has_pics = !self.pics.borrow().is_empty();
        let has_target = self.target.borrow().is_some();
        let want = toolbar_revealed(
            self.usable(),
            self.view.has_focus(),
            emote_open,
            mention_open,
            self.picking_files.get(),
            has_draft,
            has_pics,
            has_target,
        );
        if self.toolbar_revealer.reveals_child() != want {
            self.toolbar_revealer.set_reveal_child(want);
        }
        let elevated = want || has_target || has_pics || has_draft;
        if elevated {
            self.widget.add_css_class(theme::REPLY_COMPOSER_EXPANDED);
        } else {
            self.widget.remove_css_class(theme::REPLY_COMPOSER_EXPANDED);
        }
    }

    /// Send button, image button, sync checkbox, hint and strip from the current state.
    fn refresh_tools(&self) {
        let summary = self.pic_summary();
        self.send.set_sensitive(can_send(
            self.availability.get(),
            self.busy.get(),
            &self.text(),
            summary,
        ));
        self.pic_button.set_visible(!self.pictures_hidden.get());
        self.pic_button
            .set_sensitive(self.pictures_allowed() && summary.total < MAX_PICTURES);
        self.sync_check.set_visible(summary.root);
        self.sync_check.set_sensitive(self.usable());
        self.pic_hint
            .set_visible(summary.total > 0 && !summary.root);
        self.pictures.widget().set_sensitive(self.usable());
        if !self.pictures_allowed() {
            self.set_drop_active(false);
        }
        self.sync_toolbar();
    }

    /// Drop every image; adds still decoding and late upload answers are
    /// ignored (their ids are gone).
    pub fn clear_pictures(&self) {
        self.pic_epoch.set(self.pic_epoch.get().wrapping_add(1));
        let had = !self.pics.borrow().is_empty();
        self.pics.borrow_mut().clear();
        self.pictures.clear();
        if had {
            self.refresh_tools();
        }
    }

    /// The upload of image `id` finished. Unknown ids (removed, cleared)
    /// are ignored.
    pub fn set_picture_result(&self, id: u64, result: Result<UploadedPic, ()>) {
        let state = {
            let mut pics = self.pics.borrow_mut();
            let Some(entry) = pics.iter_mut().find(|p| p.id == id) else {
                return;
            };
            entry.state = match result {
                Ok(pic) => PicState::Done(pic),
                Err(()) => PicState::Failed,
            };
            match entry.state {
                PicState::Done(_) => CellState::Done,
                _ => CellState::Failed,
            }
        };
        self.pictures.set_state(id, state);
        self.refresh_tools();
    }

    fn remove_picture(&self, id: u64) {
        if self.busy.get() {
            return;
        }
        self.pics.borrow_mut().retain(|p| p.id != id);
        self.pictures.remove(id);
        self.refresh_tools();
    }

    fn retry_picture(&self, id: u64) {
        if !self.usable() {
            return;
        }
        let again = {
            let mut pics = self.pics.borrow_mut();
            pics.iter_mut()
                .find(|p| p.id == id && matches!(p.state, PicState::Failed))
                .map(|entry| {
                    entry.state = PicState::Uploading;
                    (entry.bytes.clone(), entry.mime)
                })
        };
        let Some((bytes, mime)) = again else {
            return;
        };
        self.pictures.set_state(id, CellState::Uploading);
        self.refresh_tools();
        let handler = self.on_picture.borrow().clone();
        if let Some(f) = handler {
            f(id, bytes, mime);
        }
    }

    /// A prepared image arrives on the main thread: added (uploading) and
    /// handed to the panel, unless the images were cleared since `epoch`,
    /// adding is no longer possible, or the strip is full.
    fn add_prepared(
        &self,
        epoch: u32,
        bytes: glib::Bytes,
        prepared: &Prepared,
    ) -> Result<(), Reject> {
        if self.pic_epoch.get() != epoch || !self.pictures_allowed() {
            return Ok(());
        }
        if !self.has_room() {
            return Err(Reject::Full);
        }
        let id = self.next_pic_id.get();
        self.next_pic_id.set(id + 1);
        tracing::debug!(
            bytes = bytes.len(),
            width = prepared.width,
            height = prepared.height,
            mime = prepared.mime,
            "comment picture added"
        );
        self.pics.borrow_mut().push(PicEntry {
            id,
            state: PicState::Uploading,
            bytes: bytes.clone(),
            mime: prepared.mime,
        });
        self.pictures.add(id, &prepared.texture());
        self.refresh_tools();
        let handler = self.on_picture.borrow().clone();
        if let Some(f) = handler {
            f(id, bytes, prepared.mime);
        }
        Ok(())
    }

    /// Check and thumbnail `bytes` on the blocking pool, then add it.
    /// `Err` is the toast text.
    async fn add_bytes(
        this: &Weak<Self>,
        epoch: u32,
        bytes: glib::Bytes,
    ) -> Result<(), &'static str> {
        let job = bytes.clone();
        let prepared = runtime::spawn_blocking(move || reply_pictures::prepare(&job))
            .await
            .map_err(|_| READ_FAILED)?;
        let prepared = match prepared {
            Ok(p) => p,
            Err(reject) => {
                tracing::debug!(bytes = bytes.len(), ?reject, "comment picture rejected");
                return Err(reject.text());
            }
        };
        let Some(this) = this.upgrade() else {
            return Ok(());
        };
        this.add_prepared(epoch, bytes, &prepared)
            .map_err(Reject::text)
    }

    fn set_drop_active(&self, active: bool) {
        if active {
            if !self.input.has_css_class(theme::REPLY_DROP_ACTIVE) {
                self.input.add_css_class(theme::REPLY_DROP_ACTIVE);
            }
        } else if self.input.has_css_class(theme::REPLY_DROP_ACTIVE) {
            self.input.remove_css_class(theme::REPLY_DROP_ACTIVE);
        }
    }

    fn on_drop_hover(&self) -> gdk::DragAction {
        if self.pictures_allowed() {
            self.set_drop_active(true);
            gdk::DragAction::COPY
        } else {
            self.set_drop_active(false);
            gdk::DragAction::empty()
        }
    }

    fn on_drop_value(self: &Rc<Self>, value: &glib::Value) -> bool {
        self.drop_files(extract_dropped_files(value))
    }

    fn drop_files(self: &Rc<Self>, files: Vec<gio::File>) -> bool {
        self.set_drop_active(false);
        if !self.pictures_allowed() {
            self.log_not_allowed("drop");
            return false;
        }
        if files.is_empty() {
            return false;
        }
        tracing::debug!(files = files.len(), "comment pictures dropped");
        self.add_files(files);
        true
    }

    /// Add local image files in order (shared by the file dialog and
    /// drag-and-drop). Past the 9th, too big, too small or not JPEG / PNG
    /// are skipped with one toast per reason.
    fn add_files(self: &Rc<Self>, files: Vec<gio::File>) {
        let epoch = self.pic_epoch.get();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            Self::add_files_async(weak, epoch, files).await;
        });
    }

    async fn add_files_async(weak: Weak<Self>, epoch: u32, files: Vec<gio::File>) {
        let mut notices: Vec<&'static str> = Vec::new();
        for file in files {
            // Cleared, gone, logged out, sending, reply/thread or hidden:
            // stop reading (the add would be dropped anyway).
            let Some(this) = weak
                .upgrade()
                .filter(|t| t.pic_epoch.get() == epoch && t.pictures_allowed())
            else {
                return;
            };
            if !this.has_room() {
                notices.push(Reject::Full.text());
                break;
            }
            drop(this);
            let result = match read_file(&file).await {
                Ok(bytes) => Self::add_bytes(&weak, epoch, bytes).await,
                Err(text) => Err(text),
            };
            if let Err(text) = result {
                notices.push(text);
            }
        }
        let Some(this) = weak
            .upgrade()
            .filter(|t| t.pic_epoch.get() == epoch && t.pictures_allowed())
        else {
            return;
        };
        let mut shown: Vec<&str> = Vec::new();
        for text in notices {
            if !shown.contains(&text) {
                this.notice(text);
                shown.push(text);
            }
        }
    }

    /// The image button: a portal file dialog (multiple, JPEG / PNG).
    /// Files are added in the order picked; the ones past the 9th, too big,
    /// too small or not JPEG / PNG are skipped with one toast per reason.
    fn pick_files(self: &Rc<Self>) {
        if !self.pictures_allowed() {
            self.log_not_allowed("pick");
            return;
        }
        let filter = gtk4::FileFilter::new();
        filter.set_name(Some("图片（JPG / PNG）"));
        for mime in ["image/jpeg", "image/png"] {
            filter.add_mime_type(mime);
        }
        for suffix in ["jpg", "jpeg", "png"] {
            filter.add_suffix(suffix);
        }
        let filters = gio::ListStore::new::<gtk4::FileFilter>();
        filters.append(&filter);
        let dialog = gtk4::FileDialog::builder()
            .title("选择图片")
            .modal(true)
            .filters(&filters)
            .default_filter(&filter)
            .build();
        let parent = self.widget.root().and_downcast::<gtk4::Window>();
        tracing::debug!(parent = parent.is_some(), "comment picture dialog open");
        self.picking_files.set(true);
        self.sync_toolbar();
        let epoch = self.pic_epoch.get();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            // Cancelled / dismissed: nothing to do.
            let list = match dialog.open_multiple_future(parent.as_ref()).await {
                Ok(list) => list,
                Err(e) => {
                    // The message may name a path: the error kind only.
                    let kind = e.kind::<gtk4::DialogError>();
                    tracing::debug!(?kind, "comment picture dialog closed");
                    if let Some(this) = weak.upgrade() {
                        this.picking_files.set(false);
                        this.sync_toolbar();
                    }
                    return;
                }
            };
            let files: Vec<gio::File> = (0..list.n_items())
                .filter_map(|i| list.item(i).and_downcast::<gio::File>())
                .collect();
            tracing::debug!(files = files.len(), "comment pictures picked");
            Self::add_files_async(weak.clone(), epoch, files).await;
            if let Some(this) = weak.upgrade() {
                this.picking_files.set(false);
                this.sync_toolbar();
            }
        });
    }

    /// Ctrl+V: when images may be added and the clipboard offers an image
    /// but no plain text, read it as an image (PNG-encoded on the blocking
    /// pool) and return `true` (the default paste is stopped).
    fn paste_picture(self: &Rc<Self>) -> bool {
        if !self.pictures_allowed() {
            self.log_not_allowed("paste");
            return false;
        }
        let clipboard = self.view.clipboard();
        let formats = clipboard.formats();
        // Mime types only (no clipboard contents).
        tracing::debug!(formats = %formats.to_str(), "comment picture paste");
        let text = formats.contain_mime_type("text/plain")
            || formats.contain_mime_type("text/plain;charset=utf-8")
            || formats.contains_type(glib::Type::STRING);
        if text
            || !formats
                .union_deserialize_types()
                .contains_type(gdk::Texture::static_type())
        {
            return false;
        }
        if !self.has_room() {
            self.notice(Reject::Full.text());
            return true;
        }
        let epoch = self.pic_epoch.get();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let texture = match clipboard.read_texture_future().await {
                Ok(Some(t)) => t,
                Ok(None) | Err(_) => {
                    tracing::debug!("comment picture paste: no texture");
                    return;
                }
            };
            let png = runtime::spawn_blocking(move || texture.save_to_png_bytes()).await;
            let result = match png {
                Ok(bytes) => Self::add_bytes(&weak, epoch, bytes).await,
                Err(_) => Err(READ_FAILED),
            };
            if let (Err(text), Some(this)) = (result, weak.upgrade()) {
                this.notice(text);
            }
        });
        true
    }
}

impl Drop for ReplyComposer {
    fn drop(&mut self) {
        self.disconnect_surface_watch();
        self.disconnect_outside_click();
    }
}

/// Whether `TextView`'s built-in text `DropTarget` should accept `offered`
/// formats when expecting `wanted`: rejects file drags (`gdk::FileList` or
/// `gio::File`, e.g. `text/uri-list` or Wayland portal `filetransfer`, which
/// often also advertise `text/plain` with `file://` URIs) while preserving
/// plain-text drag-and-drop.
fn text_formats_accept(offered: gdk::ContentFormats, wanted: &gdk::ContentFormats) -> bool {
    let types = offered.union_deserialize_types();
    let has_files = types.contains_type(gdk::FileList::static_type())
        || types.contains_type(gio::File::static_type());
    !has_files && types.match_(wanted)
}

fn text_view_accepts_drop(target: &gtk4::DropTarget, drop: &gdk::Drop) -> bool {
    if (drop.actions() & target.actions()).is_empty() {
        return false;
    }
    target
        .formats()
        .is_some_and(|wanted| text_formats_accept(drop.formats(), &wanted))
}

/// Extract dropped files from a `DropTarget` value (`gdk::FileList` or single
/// `gio::File`). Other value types yield an empty list.
fn extract_dropped_files(value: &glib::Value) -> Vec<gio::File> {
    if let Ok(list) = value.get::<gdk::FileList>() {
        return list.files();
    }
    if let Ok(file) = value.get::<gio::File>() {
        return vec![file];
    }
    Vec::new()
}

/// Read a picked file: its size first (over [`MAX_BYTES`] is not read),
/// then the contents. `Err` is the toast text. Paths and names are not
/// logged.
async fn read_file(file: &gio::File) -> Result<glib::Bytes, &'static str> {
    let info = file
        .query_info_future(
            gio::FILE_ATTRIBUTE_STANDARD_SIZE,
            gio::FileQueryInfoFlags::NONE,
            glib::Priority::DEFAULT,
        )
        .await;
    if let Ok(info) = info
        && usize::try_from(info.size()).unwrap_or(usize::MAX) >= MAX_BYTES
    {
        return Err(Reject::TooLarge.text());
    }
    match file.load_contents_future().await {
        Ok((contents, _)) => Ok(glib::Bytes::from_owned(contents)),
        Err(e) => {
            // The message may name the path: the IO error kind only.
            let kind = e.kind::<gio::IOErrorEnum>();
            tracing::warn!(?kind, "comment picture read failed");
            Err(READ_FAILED)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NO_PICS: PicSummary = PicSummary {
        total: 0,
        all_done: true,
        root: true,
    };

    #[test]
    fn send_needs_ready_idle_and_text() {
        let send = |a, busy, text| can_send(a, busy, text, NO_PICS);
        assert!(send(Availability::Ready, false, "你好"));
        assert!(send(Availability::Ready, false, " 第一行\n第二行 "));
        assert!(!send(Availability::Ready, false, " \n\t"));
        assert!(!send(Availability::Ready, true, "你好"));
        assert!(!send(Availability::LoggedOut, false, "你好"));
        assert!(!send(Availability::Disabled, false, "你好"));
        // A reply without images is fine.
        let reply = PicSummary {
            root: false,
            ..NO_PICS
        };
        assert!(can_send(Availability::Ready, false, "你好", reply));
    }

    #[test]
    fn send_with_pictures_needs_uploads_and_a_root_comment() {
        let pics = |total, all_done, root| PicSummary {
            total,
            all_done,
            root,
        };
        let ready = |text, p| can_send(Availability::Ready, false, text, p);
        // Images only: text may be empty once uploaded.
        assert!(ready("", pics(1, true, true)));
        assert!(ready(" ", pics(9, true, true)));
        assert!(ready("配图", pics(2, true, true)));
        // Uploading / failed images block sending.
        assert!(!ready("配图", pics(2, false, true)));
        assert!(!ready("", pics(1, false, true)));
        // A reply holding images cannot be sent.
        assert!(!ready("配图", pics(1, true, false)));
        assert!(!ready("", pics(1, true, false)));
        assert!(!can_send(
            Availability::Ready,
            true,
            "",
            pics(1, true, true)
        ));
        assert!(!can_send(
            Availability::LoggedOut,
            false,
            "",
            pics(1, true, true)
        ));
    }

    #[test]
    fn placeholders_per_availability() {
        assert_eq!(Availability::Ready.placeholder(), "发一条友善的评论");
        assert_eq!(Availability::LoggedOut.placeholder(), "登录后可评论");
        assert_eq!(Availability::Disabled.placeholder(), "该评论区暂不可评论");
    }

    #[test]
    fn default_reply_placeholder_rules() {
        assert_eq!(
            placeholder_text(Availability::Ready, false, None),
            "发一条友善的评论"
        );
        assert_eq!(
            placeholder_text(Availability::Ready, false, Some("")),
            "发一条友善的评论"
        );
        assert_eq!(
            placeholder_text(Availability::Ready, false, Some("甲")),
            "回复 @甲…"
        );
        assert_eq!(
            placeholder_text(Availability::Ready, true, Some("甲")),
            "发一条友善的评论"
        );
        assert_eq!(
            placeholder_text(Availability::LoggedOut, false, Some("甲")),
            "登录后可评论"
        );
        assert_eq!(
            placeholder_text(Availability::Disabled, false, Some("甲")),
            "该评论区暂不可评论"
        );
    }

    #[test]
    fn tokens_match_longest_known_before_cursor() {
        let tokens = EmoteTokens::new(["[doge]", "[笑哭]", "(⌒▽⌒)", "[x]", "]", ""]);
        assert_eq!(tokens.max_chars(), 6);
        assert_eq!(tokens.match_before("你好[doge]"), Some(6));
        assert_eq!(tokens.match_before("[doge]"), Some(6));
        assert_eq!(tokens.match_before("哈哈[笑哭]"), Some(4));
        assert_eq!(tokens.match_before("a(⌒▽⌒)"), Some(5));
        assert_eq!(tokens.match_before("[abc]"), Some(1), "only the known `]`");
        assert_eq!(tokens.match_before("[x]"), Some(3), "longest wins");
        assert_eq!(tokens.match_before("[doge] "), None);
        assert_eq!(tokens.match_before("doge]"), Some(1));
        assert_eq!(tokens.match_before(""), None);
        let plain = EmoteTokens::new(["[doge]"]);
        assert_eq!(plain.match_before("[abc]"), None, "unknown text");
        assert_eq!(plain.match_before("世界"), None);
        assert_eq!(plain.match_before("oge]"), None);
        assert_eq!(EmoteTokens::default().match_before("[doge]"), None);
    }

    #[test]
    fn mention_query_is_the_last_at_before_the_cursor() {
        assert_eq!(mention_query("@"), Some((0, "")));
        assert_eq!(mention_query("你好@测试"), Some((6, "测试")));
        assert_eq!(mention_query("@甲 @乙"), Some((5, "乙")), "last @ wins");
        assert_eq!(mention_query("@甲@乙"), Some((4, "乙")));
        assert_eq!(mention_query("@甲 "), None, "whitespace ends it");
        assert_eq!(mention_query("@甲\n"), None);
        assert_eq!(mention_query("@a b"), None);
        assert_eq!(mention_query("没有"), None);
        assert_eq!(mention_query(""), None);
        let sixteen = "一二三四五六七八九十一二三四五六";
        assert_eq!(mention_query(&format!("@{sixteen}")), Some((0, sixteen)));
        assert_eq!(mention_query(&format!("@{sixteen}七")), None, "17 chars");
        assert_eq!(mention_query("x@ab_c-1"), Some((1, "ab_c-1")));
    }

    fn picks(list: &[(&str, i64)]) -> Vec<(String, i64)> {
        list.iter().map(|(n, m)| ((*n).to_owned(), *m)).collect()
    }

    #[test]
    fn mentions_rebuilt_from_the_text() {
        let picked = picks(&[("甲", 1), ("乙", 2), ("丙", 3)]);
        // Still whole: kept, in pick order; boundaries: space, end,
        // punctuation, another @.
        assert_eq!(
            mentions_in("@乙 你好 @甲，@丙", &picked),
            picks(&[("甲", 1), ("乙", 2), ("丙", 3)])
        );
        assert_eq!(
            mentions_in("@甲@乙", &picked),
            picks(&[("甲", 1), ("乙", 2)])
        );
        // Edited into another name / deleted: gone (AC5).
        assert_eq!(mentions_in("@甲乙 ", &picked), Vec::new());
        assert_eq!(mentions_in("@甲_x @乙-2", &picked), Vec::new());
        assert_eq!(mentions_in("甲 乙", &picked), Vec::new(), "no @");
        // Same name picked twice: one entry, the last mid.
        let again = picks(&[("甲", 1), ("乙", 2), ("甲", 9)]);
        assert_eq!(
            mentions_in("@甲 @乙", &again),
            picks(&[("甲", 9), ("乙", 2)])
        );
        // A longer pick does not keep a shorter one and vice versa.
        let both = picks(&[("甲", 1), ("甲乙", 5)]);
        assert_eq!(mentions_in("@甲乙 hi", &both), picks(&[("甲乙", 5)]));
        // The reply prefix is added outside the typed text; hand-typed
        // names were never picked.
        assert_eq!(mentions_in("@路人 好", &picked), Vec::new());
        assert!(mentions_in("", &[]).is_empty());
    }

    #[test]
    fn backspace_token_is_the_longest_emote_or_mention() {
        let emotes = EmoteTokens::new(["[doge]"]);
        let mentions = vec!["@测试甲".to_owned(), "@测试甲乙".to_owned()];
        assert_eq!(token_before("你好@测试甲", None, &mentions), Some(4));
        assert_eq!(token_before("@测试甲乙", None, &mentions), Some(5));
        assert_eq!(
            token_before("@测试甲 ", None, &mentions),
            None,
            "space first"
        );
        assert_eq!(token_before("测试甲", None, &mentions), None);
        assert_eq!(
            token_before("@测试甲[doge]", Some(&emotes), &mentions),
            Some(6)
        );
        assert_eq!(
            token_before("[doge]@测试甲", Some(&emotes), &mentions),
            Some(4)
        );
        assert_eq!(token_before("x", Some(&emotes), &[]), None);
        assert_eq!(token_before("@", None, &["@".to_owned()]), None);
    }

    /// Typing `@ab` asks for suggestions; the shown list leaves the
    /// keyboard focus in the input; Down + Enter picks the second user
    /// (`@名字 `), backspace removes the space, then the mention whole;
    /// Esc dismisses; busy closes.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn mention_list_keeps_focus_and_picks() {
        use crate::widgets::mention_popup::MentionSection;
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        let pump = || while glib::MainContext::default().iteration(false) {};
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let composer = ReplyComposer::new();
        let popup = MentionPopup::new(crate::cover_cache::CoverCache::new(client));
        composer.set_mention_popup(Rc::clone(&popup));
        let asked: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
        {
            let asked = Rc::clone(&asked);
            composer.set_on_mention(move |k| asked.borrow_mut().push(k));
        }
        let window = gtk4::Window::builder()
            .default_width(400)
            .default_height(300)
            .child(composer.widget())
            .build();
        window.present();
        pump();
        composer.view.grab_focus();
        pump();
        let buffer = composer.view.buffer();
        buffer.insert_at_cursor("你好@a");
        buffer.insert_at_cursor("b");
        assert_eq!(
            *asked.borrow(),
            [Some("a".to_owned()), Some("ab".to_owned())]
        );
        let user = |mid: i64, name: &str| MentionUser {
            mid,
            name: name.to_owned(),
            face: String::new(),
        };
        let sections = [MentionSection {
            title: Some("我的关注".into()),
            users: vec![user(1, "测试甲"), user(2, "测试乙")],
        }];
        composer.show_mentions("a", &sections);
        assert!(!popup.is_open(), "stale keyword ignored");
        composer.show_mentions("ab", &sections);
        pump();
        assert!(popup.is_open());
        assert!(popup.popover().is_mapped(), "shown on screen");
        assert_eq!(popup.shown(), ["测试甲", "测试乙"]);
        assert!(composer.view.is_focus(), "input keeps the focus");
        assert_eq!(
            gtk4::prelude::GtkWindowExt::focus(&window).as_ref(),
            Some(composer.view.upcast_ref::<gtk4::Widget>())
        );

        let none = gdk::ModifierType::empty();
        assert_eq!(
            composer.on_key(gdk::Key::Down, none),
            glib::Propagation::Stop
        );
        assert_eq!(
            composer.on_key(gdk::Key::Return, none),
            glib::Propagation::Stop
        );
        pump();
        assert_eq!(composer.text(), "你好@测试乙 ");
        assert!(!popup.is_open());
        assert!(composer.view.is_focus());
        assert_eq!(asked.borrow().last(), Some(&None));
        assert_eq!(composer.mentions(), [("测试乙".to_owned(), 2)]);
        // Closed list: Enter / Down are the view's again.
        assert_eq!(
            composer.on_key(gdk::Key::Return, none),
            glib::Propagation::Proceed
        );

        composer.backspace();
        assert_eq!(composer.text(), "你好@测试乙", "space first");
        composer.backspace();
        assert_eq!(composer.text(), "你好", "then the mention whole");
        assert!(composer.mentions().is_empty());

        // Esc leaves `@x` as text and does not reopen while typing on.
        buffer.insert_at_cursor("@x");
        assert_eq!(asked.borrow().last(), Some(&Some("x".to_owned())));
        assert_eq!(
            composer.on_key(gdk::Key::Escape, none),
            glib::Propagation::Stop
        );
        assert_eq!(asked.borrow().last(), Some(&None));
        buffer.insert_at_cursor("y");
        assert_eq!(asked.borrow().last(), Some(&None), "dismissed");
        assert_eq!(composer.text(), "你好@xy");
        assert_eq!(
            composer.on_key(gdk::Key::Escape, none),
            glib::Propagation::Proceed
        );

        // No users: the list says so and Enter stays a newline.
        buffer.insert_at_cursor(" @z");
        composer.show_mentions("z", &[]);
        pump();
        assert!(popup.is_open());
        assert!(popup.shown().is_empty());
        assert_eq!(
            composer.on_key(gdk::Key::Return, none),
            glib::Propagation::Proceed
        );
        buffer.insert_at_cursor(" ");
        assert!(!popup.is_open(), "whitespace closes the list");

        // The @ button types `@` and asks with an empty keyword.
        composer.at_button.emit_clicked();
        assert_eq!(asked.borrow().last(), Some(&Some(String::new())));
        composer.show_mentions("", &sections);
        pump();
        assert!(popup.is_open());
        composer.set_busy(true);
        pump();
        assert!(!popup.is_open(), "busy closes the list");
        assert!(!composer.at_button.is_sensitive());
        composer.set_busy(false);
        composer.clear();
        assert!(composer.picked.borrow().is_empty());

        // Replacing `@a` right after `@q` does not ask for `q` mid-edit.
        composer.view.grab_focus();
        buffer.insert_at_cursor("@q@a");
        composer.show_mentions("a", &sections);
        pump();
        let before = asked.borrow().len();
        assert_eq!(
            composer.on_key(gdk::Key::Return, none),
            glib::Propagation::Stop
        );
        assert_eq!(composer.text(), "@q@测试甲 ");
        assert_eq!(asked.borrow()[before..], [None]);
        composer.clear();
        window.destroy();
        pump();
    }

    /// `insert_text` replaces the selection and leaves the cursor after the
    /// insert; unusable composers ignore it and disable the emote button.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn insert_text_replaces_selection() {
        gtk4::init().expect("display");
        let composer = ReplyComposer::new();
        let buffer = composer.view.buffer();
        buffer.set_text("你好世界");
        buffer.place_cursor(&buffer.iter_at_offset(2));
        composer.insert_text("[doge]");
        assert_eq!(composer.text(), "你好[doge]世界");
        let cursor = buffer.iter_at_mark(&buffer.get_insert()).offset();
        assert_eq!(cursor, 8);

        let (a, b) = (buffer.iter_at_offset(0), buffer.iter_at_offset(2));
        buffer.select_range(&a, &b);
        composer.insert_text("(⌒▽⌒)");
        assert_eq!(composer.text(), "(⌒▽⌒)[doge]世界");
        let cursor = buffer.iter_at_mark(&buffer.get_insert()).offset();
        assert_eq!(cursor, 5);
        assert!(!buffer.has_selection());

        assert!(composer.emote.is_sensitive());
        composer.set_busy(true);
        assert!(!composer.emote.is_sensitive());
        composer.insert_text("[x]");
        assert_eq!(composer.text(), "(⌒▽⌒)[doge]世界", "busy ignores inserts");
        composer.set_busy(false);

        // Backspace: a known text goes whole, an unknown one char by char.
        buffer.set_text("你[abc][doge]");
        buffer.place_cursor(&buffer.end_iter());
        composer.backspace();
        assert_eq!(composer.text(), "你[abc][doge", "no tokens yet");
        composer.set_emote_tokens(Some(Rc::new(EmoteTokens::new(["[doge]"]))));
        buffer.set_text("你[abc][doge]");
        buffer.place_cursor(&buffer.end_iter());
        composer.backspace();
        assert_eq!(composer.text(), "你[abc]");
        composer.backspace();
        assert_eq!(composer.text(), "你[abc");
        let (a, b) = (buffer.iter_at_offset(0), buffer.iter_at_offset(2));
        buffer.select_range(&a, &b);
        composer.backspace();
        assert_eq!(composer.text(), "abc", "selection deleted");

        composer.set_availability(Availability::LoggedOut);
        assert!(!composer.emote.is_sensitive());
    }

    #[test]
    fn input_line_metrics_aligns_single_line_and_caps_five_lines() {
        assert_eq!(MIN_LINES, 1);
        assert_eq!(MAX_LINES, 5);
        // Exact 20 px line height: no extra vertical margins, 20 + 16 CSS padding = 36 px.
        assert_eq!(input_line_metrics(20.0), (20, 100, 0, 0));
        // Standard desktop line height >= 20 px: no clipping, no extra margins.
        assert_eq!(input_line_metrics(21.4), (22, 107, 0, 0));
        // Smaller font (< 20 px): vertically centered inside the 20 px single-line slot.
        assert_eq!(input_line_metrics(16.0), (20, 84, 2, 2));
        // Odd deficit distributes cleanly across top / bottom margins.
        assert_eq!(input_line_metrics(17.0), (20, 88, 1, 2));
    }

    /// Empty composer starts at single-line height aligned with the 36 px send
    /// button, ellipsizes long placeholders within the input box, grows smoothly
    /// across multi-line input, caps and scrolls past [`MAX_LINES`], and draws
    /// zero frames once idle.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn single_line_default_grows_to_five_lines_and_scrolls() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        gtk4::Settings::default()
            .expect("settings")
            .set_gtk_cursor_blink(false);
        let run = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            let ctx = glib::MainContext::default();
            while std::time::Instant::now() < end {
                glib::timeout_add_local_once(std::time::Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };

        let composer = ReplyComposer::new();
        composer.set_default_reply(Some(
            "非常非常非常非常长的用户名用来验证窄面板单行占位文字省略",
        ));
        let host = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let spacer = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        spacer.set_vexpand(true);
        host.append(&spacer);
        host.append(composer.widget());

        let window = gtk4::Window::builder()
            .default_width(320)
            .default_height(360)
            .child(&host)
            .build();
        window.present();
        run(250);

        let send_bounds = composer.send.compute_bounds(&window).expect("send bounds");
        let input_1 = composer
            .input
            .compute_bounds(&window)
            .expect("1-line input bounds");
        let scroll_min = composer.scroll.min_content_height();
        let scroll_max = composer.scroll.max_content_height();
        assert!(scroll_min >= MIN_SINGLE_LINE_CONTENT_PX);
        assert!(scroll_max > scroll_min * 3);
        assert!(
            (send_bounds.height() - 36.0).abs() <= 1.0,
            "send button should stay 36 px tall, got {}",
            send_bounds.height()
        );
        // Single-line input aligns closely with the 36 px send button and stays
        // well below the old 2-line height (~56-60 px).
        assert_eq!(
            composer.scroll.vscrollbar_policy(),
            gtk4::PolicyType::External
        );
        assert!(
            input_1.height() >= 35.0 && input_1.height() <= 44.0,
            "expected single-line input height near 36 px, got {}",
            input_1.height()
        );
        // Long placeholder stays inside the input bounds and shares top margin with view.
        let ph_bounds = composer
            .placeholder
            .compute_bounds(&composer.input)
            .expect("placeholder bounds");
        assert!(
            ph_bounds.x() + ph_bounds.width() <= input_1.width() + 0.5,
            "placeholder overflowed input: {:?} vs width {}",
            ph_bounds,
            input_1.width()
        );
        assert_eq!(
            composer.placeholder.margin_top(),
            composer.view.top_margin()
        );

        // Growing to 3 lines expands the input strictly above 1-line height.
        let buffer = composer.view.buffer();
        buffer.set_text("第一行\n第二行\n第三行");
        run(150);
        let input_3 = composer
            .input
            .compute_bounds(&window)
            .expect("3-line input bounds");
        assert!(
            input_3.height() > input_1.height() + 20.0,
            "3-line input should grow ({} -> {})",
            input_1.height(),
            input_3.height()
        );

        // Past MAX_LINES (8 lines): caps at max_content_height and enables vertical scroll.
        buffer.set_text("1\n2\n3\n4\n5\n6\n7\n8");
        run(150);
        let input_8 = composer
            .input
            .compute_bounds(&window)
            .expect("8-line input bounds");
        let scroll_8 = composer
            .scroll
            .compute_bounds(&window)
            .expect("8-line scroll bounds");
        assert!(input_8.height() > input_3.height());
        assert!(
            (scroll_8.height() - scroll_max as f32).abs() <= 2.0,
            "8-line scroll height {} should cap at max_content_height {}",
            scroll_8.height(),
            scroll_max
        );
        let vadj = composer.scroll.vadjustment();
        assert!(
            vadj.upper() > vadj.page_size(),
            "overflowing text must scroll internally (upper={} <= page_size={})",
            vadj.upper(),
            vadj.page_size()
        );
        assert_eq!(
            composer.scroll.vscrollbar_policy(),
            gtk4::PolicyType::Automatic
        );

        // Clearing shrinks back to single-line height and settles to 0 idle paints.
        composer.clear();
        run(300);
        assert_eq!(
            composer.scroll.vscrollbar_policy(),
            gtk4::PolicyType::External
        );
        let input_after = composer
            .input
            .compute_bounds(&window)
            .expect("cleared input bounds");
        assert!(
            (input_after.height() - input_1.height()).abs() <= 1.0,
            "cleared input should return to single-line height ({} vs {})",
            input_after.height(),
            input_1.height()
        );

        let frames = Rc::new(Cell::new(0u32));
        {
            let frames = Rc::clone(&frames);
            window
                .frame_clock()
                .expect("frame clock")
                .connect_after_paint(move |_| frames.set(frames.get() + 1));
        }
        run(1500);
        assert_eq!(frames.get(), 0, "idle composer draws zero frames");

        window.destroy();
        run(100);
    }

    #[test]
    fn back_guard_follows_draft_focus_and_availability() {
        // Ready with text or pictures: always block with draft toast.
        assert_eq!(
            back_guard_state(Availability::Ready, true, false, false),
            BackGuard::BlockWithDraft
        );
        assert_eq!(
            back_guard_state(Availability::Ready, true, false, true),
            BackGuard::BlockWithDraft
        );
        assert_eq!(
            back_guard_state(Availability::Ready, false, true, false),
            BackGuard::BlockWithDraft
        );
        assert_eq!(
            back_guard_state(Availability::Ready, true, true, true),
            BackGuard::BlockWithDraft
        );
        // Ready, empty draft, focused: block silently.
        assert_eq!(
            back_guard_state(Availability::Ready, false, false, true),
            BackGuard::BlockSilent
        );
        // Ready, empty draft, unfocused: allow back navigation.
        assert_eq!(
            back_guard_state(Availability::Ready, false, false, false),
            BackGuard::Allow
        );
        // Non-ready states never block navigation.
        for avail in [
            Availability::LoggedOut,
            Availability::Disabled,
            Availability::ReadOnly,
        ] {
            assert_eq!(
                back_guard_state(avail, true, true, true),
                BackGuard::Allow,
                "{avail:?}"
            );
        }
    }

    #[test]
    fn toolbar_revealed_covers_all_eight_flags() {
        for mask in 0u8..=255 {
            let usable = (mask & (1 << 0)) != 0;
            let focused = (mask & (1 << 1)) != 0;
            let emote_open = (mask & (1 << 2)) != 0;
            let mention_open = (mask & (1 << 3)) != 0;
            let picking_files = (mask & (1 << 4)) != 0;
            let has_draft = (mask & (1 << 5)) != 0;
            let has_pics = (mask & (1 << 6)) != 0;
            let has_target = (mask & (1 << 7)) != 0;
            let any_reason = focused
                || emote_open
                || mention_open
                || picking_files
                || has_draft
                || has_pics
                || has_target;
            assert_eq!(
                toolbar_revealed(
                    usable,
                    focused,
                    emote_open,
                    mention_open,
                    picking_files,
                    has_draft,
                    has_pics,
                    has_target,
                ),
                usable && any_reason,
                "mask={mask:#010b}"
            );
        }
    }

    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn toolbar_reveals_on_focus_and_retains_without_idle_frames() {
        use crate::widgets::mention_popup::MentionSection;
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        gtk4::Settings::default()
            .expect("settings")
            .set_gtk_cursor_blink(false);
        let run = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            let ctx = glib::MainContext::default();
            while std::time::Instant::now() < end {
                glib::timeout_add_local_once(std::time::Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };

        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let composer = ReplyComposer::new();
        let popup = MentionPopup::new(crate::cover_cache::CoverCache::new(client));
        composer.set_mention_popup(Rc::clone(&popup));
        composer.set_on_mention(|_| {});
        let emote_pop = gtk4::Popover::builder()
            .child(&crate::controls::popover_focus_host(&gtk4::Label::new(
                Some("emotes"),
            )))
            .build();
        composer.set_emote_popover(&emote_pop);

        let dummy_focus = gtk4::Button::with_label("其他焦点");
        let outside_area = gtk4::Label::builder()
            .label("视频简介空白区")
            .focusable(false)
            .height_request(60)
            .build();
        let host = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        host.append(&dummy_focus);
        host.append(&outside_area);
        let spacer = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        spacer.set_vexpand(true);
        host.append(&spacer);
        host.append(composer.widget());

        let window = gtk4::Window::builder()
            .default_width(480)
            .default_height(360)
            .child(&host)
            .build();
        window.present();
        dummy_focus.grab_focus();
        run(200);

        // Initially hidden with zero dead gap underneath `line`.
        assert!(!composer.toolbar_revealer.reveals_child());
        let collapsed_h = composer.widget().height();
        let line_h = composer.input.height();
        assert!(
            collapsed_h <= line_h + 30,
            "collapsed composer should have no dead toolbar gap (total={collapsed_h}, input={line_h})"
        );
        assert!(!composer.emote.gets_focus_on_click());

        // Focus reveals toolbar and expands height.
        composer.view.grab_focus();
        run(260);
        assert!(composer.toolbar_revealer.reveals_child());
        assert!(composer.widget().height() > collapsed_h + 16);

        // Unfocusing while empty collapses toolbar back down.
        dummy_focus.grab_focus();
        run(260);
        assert!(!composer.toolbar_revealer.reveals_child());
        assert!((composer.widget().height() - collapsed_h).abs() <= 1);

        // Clicking a non-focusable outside area blurs the composer and collapses empty toolbar.
        composer.view.grab_focus();
        run(260);
        assert!(composer.view.has_focus());
        assert!(composer.toolbar_revealer.reveals_child());
        let out_b = outside_area
            .compute_bounds(&window)
            .expect("outside bounds");
        composer.blur_if_outside(
            &window,
            f64::from(out_b.x() + out_b.width() * 0.5),
            f64::from(out_b.y() + out_b.height() * 0.5),
        );
        run(260);
        assert!(!composer.view.has_focus());
        assert!(!composer.toolbar_revealer.reveals_child());

        // Clicking inside the composer keeps focus and toolbar open.
        composer.view.grab_focus();
        run(260);
        let in_b = composer
            .input
            .compute_bounds(&window)
            .expect("input bounds");
        composer.blur_if_outside(
            &window,
            f64::from(in_b.x() + in_b.width() * 0.5),
            f64::from(in_b.y() + in_b.height() * 0.5),
        );
        run(80);
        assert!(composer.view.has_focus());
        assert!(composer.toolbar_revealer.reveals_child());

        // Clicking outside with a draft blurs focus while keeping draft and toolbar open.
        composer.view.buffer().set_text("草稿保留");
        composer.blur_if_outside(
            &window,
            f64::from(out_b.x() + out_b.width() * 0.5),
            f64::from(out_b.y() + out_b.height() * 0.5),
        );
        run(260);
        assert!(!composer.view.has_focus());
        assert_eq!(composer.text(), "草稿保留");
        assert!(composer.toolbar_revealer.reveals_child());
        composer.clear();
        run(260);
        assert!(!composer.toolbar_revealer.reveals_child());

        // Retained by emote popover even when unfocused.
        emote_pop.popup();
        run(80);
        assert!(composer.toolbar_revealer.reveals_child());
        emote_pop.popdown();
        run(80);
        dummy_focus.grab_focus();
        run(260);
        assert!(!composer.toolbar_revealer.reveals_child());

        // Retained by draft.
        composer.view.buffer().set_text("草稿");
        dummy_focus.grab_focus();
        run(260);
        assert!(composer.toolbar_revealer.reveals_child());

        // Retained by mention popup while open.
        composer.view.grab_focus();
        composer.view.buffer().set_text("@");
        composer.show_mentions(
            "",
            &[MentionSection {
                title: None,
                users: vec![MentionUser {
                    mid: 1,
                    name: "甲".into(),
                    face: String::new(),
                }],
            }],
        );
        run(80);
        assert!(popup.is_open());
        assert!(composer.toolbar_revealer.reveals_child());
        composer.hide_mentions();

        // Retained by explicit reply target even without draft/focus.
        composer.clear();
        composer.set_target(Some(ReplyTo {
            rpid: 1,
            root: 0,
            name: "甲".into(),
            mid: 1,
            face: String::new(),
        }));
        dummy_focus.grab_focus();
        run(260);
        assert!(composer.toolbar_revealer.reveals_child());

        // Retained by picking_files flag.
        composer.clear();
        composer.picking_files.set(true);
        composer.sync_toolbar();
        dummy_focus.grab_focus();
        run(260);
        assert!(composer.toolbar_revealer.reveals_child());
        composer.picking_files.set(false);
        composer.sync_toolbar();
        run(260);
        assert!(!composer.toolbar_revealer.reveals_child());

        // Retained by uploaded/pending picture even when unfocused and empty.
        let weak = Rc::downgrade(&composer);
        let epoch = composer.pic_epoch.get();
        let ctx = glib::MainContext::default();
        assert_eq!(
            ctx.block_on(ReplyComposer::add_bytes(&weak, epoch, test_png(32, 32))),
            Ok(())
        );
        dummy_focus.grab_focus();
        run(260);
        assert!(composer.toolbar_revealer.reveals_child());

        // Clear + unfocus collapses and draws 0 idle frames.
        composer.clear();
        dummy_focus.grab_focus();
        run(320);
        assert!(!composer.toolbar_revealer.reveals_child());
        let frames = Rc::new(Cell::new(0u32));
        {
            let frames = Rc::clone(&frames);
            window
                .frame_clock()
                .expect("clock")
                .connect_after_paint(move |_| frames.set(frames.get() + 1));
        }
        run(1500);
        assert_eq!(frames.get(), 0, "idle composer draws 0 frames");

        window.destroy();
        run(100);
    }

    /// Resizing the window while the mention list is open updates its
    /// `pointing_to` anchor within the input's bounds and draws zero frames
    /// once idle again.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn mention_list_repositions_on_resize() {
        use crate::widgets::mention_popup::MentionSection;
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        gtk4::Settings::default()
            .expect("settings")
            .set_gtk_cursor_blink(false);
        let run = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            let ctx = glib::MainContext::default();
            while std::time::Instant::now() < end {
                glib::timeout_add_local_once(std::time::Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let composer = ReplyComposer::new();
        let popup = MentionPopup::new(crate::cover_cache::CoverCache::new(client));
        composer.set_mention_popup(Rc::clone(&popup));
        composer.set_on_mention(|_| {});
        let window = gtk4::Window::builder()
            .default_width(600)
            .default_height(300)
            .child(composer.widget())
            .build();
        window.present();
        run(300);
        composer.view.grab_focus();
        run(100);
        // Long prefix so `@` sits far right at 600 px and wraps onto a new line
        // when the window narrows to 240 px.
        composer
            .view
            .buffer()
            .insert_at_cursor("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa@");
        let sections = [MentionSection {
            title: Some("我的关注".into()),
            users: vec![MentionUser {
                mid: 1,
                name: "测试甲".into(),
                face: String::new(),
            }],
        }];
        composer.show_mentions("", &sections);
        run(300);
        assert!(popup.is_open());
        let (has_wide, wide_before) = popup.popover().pointing_to();
        assert!(has_wide, "pointing_to set");
        let wide_input = composer.input.width();
        assert!(
            wide_before.x() > 40 && wide_before.x() < wide_input,
            "initial anchor x={} in [0, {wide_input})",
            wide_before.x()
        );

        // Shrink window: `@` wraps and the popover anchor updates within bounds.
        window.set_default_size(240, 300);
        run(400);
        let (has_narrow, narrow) = popup.popover().pointing_to();
        assert!(has_narrow);
        let narrow_input = composer.input.width();
        assert!(
            narrow_input < wide_input,
            "input narrowed: {narrow_input} < {wide_input}"
        );
        assert!(
            narrow.x() >= 0 && narrow.x() < narrow_input,
            "narrow anchor x={} in [0, {narrow_input})",
            narrow.x()
        );
        assert_ne!(
            narrow.x(),
            wide_before.x(),
            "anchor moved after resize ({} -> {})",
            wide_before.x(),
            narrow.x()
        );

        // Widen back: anchor follows `@` to the right again.
        window.set_default_size(600, 300);
        run(400);
        let (has_wide_after, wide_after) = popup.popover().pointing_to();
        assert!(has_wide_after);
        let wide_input_after = composer.input.width();
        assert!(
            wide_after.x() > narrow.x() && wide_after.x() < wide_input_after,
            "widened anchor x={} > {} and < {wide_input_after}",
            wide_after.x(),
            narrow.x()
        );

        // Once settled, no continuous frames are drawn.
        let frames = Rc::new(Cell::new(0u32));
        let clock = window.frame_clock().expect("frame clock");
        {
            let frames = Rc::clone(&frames);
            clock.connect_after_paint(move |_| frames.set(frames.get() + 1));
        }
        run(2000);
        assert_eq!(frames.get(), 0, "idle after resize: no frames");

        composer.clear();
        window.destroy();
        run(100);
    }

    /// While an IME preedit is active, `backspace` signals (both directly on
    /// the view and via `composer.backspace()`) do not delete existing text or
    /// known emote / mention tokens, and `@` mention queries are suppressed.
    /// Ending the preedit restores whole-token deletion and `@` queries.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn preedit_blocks_backspace_and_mention() {
        use crate::widgets::mention_popup::MentionSection;
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        let pump = || while glib::MainContext::default().iteration(false) {};
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let composer = ReplyComposer::new();
        let popup = MentionPopup::new(crate::cover_cache::CoverCache::new(client));
        composer.set_mention_popup(Rc::clone(&popup));
        composer.set_emote_tokens(Some(Rc::new(EmoteTokens::new(["[doge]"]))));
        let asked: Rc<RefCell<Vec<Option<String>>>> = Rc::default();
        {
            let asked = Rc::clone(&asked);
            composer.set_on_mention(move |k| asked.borrow_mut().push(k));
        }
        let window = gtk4::Window::builder()
            .default_width(400)
            .default_height(300)
            .child(composer.widget())
            .build();
        window.present();
        pump();
        composer.view.grab_focus();
        pump();

        let buffer = composer.view.buffer();
        let sections = [MentionSection {
            title: Some("我的关注".into()),
            users: vec![MentionUser {
                mid: 1,
                name: "测试甲".into(),
                face: String::new(),
            }],
        }];
        buffer.insert_at_cursor("你好@a");
        composer.show_mentions("a", &sections);
        pump();
        assert_eq!(
            composer.on_key(gdk::Key::Return, gdk::ModifierType::empty()),
            glib::Propagation::Stop
        );
        // Strip the trailing space so cursor sits right after `@测试甲`, then add `[doge]`.
        composer.backspace();
        composer.insert_text("[doge]");
        assert_eq!(composer.text(), "你好@测试甲[doge]");

        // Enter IME preedit: neither view backspace nor forwarded backspace touches text/tokens.
        composer
            .view
            .emit_by_name::<()>("preedit-changed", &[&"ni"]);
        assert!(composer.preedit.get());
        composer.view.emit_backspace();
        assert_eq!(composer.text(), "你好@测试甲[doge]");
        composer.backspace();
        assert_eq!(composer.text(), "你好@测试甲[doge]");

        // End preedit: whole emote token deletes cleanly.
        composer.view.emit_by_name::<()>("preedit-changed", &[&""]);
        assert!(!composer.preedit.get());
        composer.view.emit_backspace();
        assert_eq!(composer.text(), "你好@测试甲");

        // Enter preedit again before a picked mention token: stays intact.
        composer
            .view
            .emit_by_name::<()>("preedit-changed", &[&"ha"]);
        composer.view.emit_backspace();
        composer.backspace();
        assert_eq!(composer.text(), "你好@测试甲");

        // End preedit: whole mention token deletes cleanly.
        composer.view.emit_by_name::<()>("preedit-changed", &[&""]);
        composer.backspace();
        assert_eq!(composer.text(), "你好");

        // `@` mention query is suppressed during preedit and runs once preedit ends.
        asked.borrow_mut().clear();
        composer
            .view
            .emit_by_name::<()>("preedit-changed", &[&"ceshi"]);
        buffer.insert_at_cursor("@a");
        assert!(
            asked.borrow().is_empty(),
            "no mention request during preedit: {:?}",
            *asked.borrow()
        );
        composer.view.emit_by_name::<()>("preedit-changed", &[&""]);
        assert_eq!(*asked.borrow(), [Some("a".to_owned())]);

        composer.clear();
        window.destroy();
        pump();
    }

    /// The open list draws nothing while idle: built from 704 followed
    /// users it holds [`MAX_ROWS`] rows, and after the frames of showing
    /// it and of moving the selection the window's frame clock stops.
    /// Cursor blinking is turned off: GTK animates it with a tick callback
    /// (every frame for `gtk-cursor-blink-timeout` after a key), which is
    /// the text view's own cost, not the list's.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn mention_list_idle_draws_nothing() {
        use crate::widgets::mention_popup::{MAX_ROWS, mention_sections};
        use bili_api::MentionGroup;
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        gtk4::Settings::default()
            .expect("settings")
            .set_gtk_cursor_blink(false);
        // Real time passes: frames are paced by the clock, not by pumping.
        let run = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            let ctx = glib::MainContext::default();
            while std::time::Instant::now() < end {
                glib::timeout_add_local_once(std::time::Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };
        let client = bili_api::Client::new(bili_api::ClientConfig::default()).expect("client");
        let composer = ReplyComposer::new();
        let popup = MentionPopup::new(crate::cover_cache::CoverCache::new(client));
        composer.set_mention_popup(Rc::clone(&popup));
        composer.set_on_mention(|_| {});
        let window = gtk4::Window::builder()
            .default_width(400)
            .default_height(300)
            .child(composer.widget())
            .build();
        window.present();
        run(300);
        composer.view.grab_focus();
        let frames = Rc::new(Cell::new(0u32));
        let clock = window.frame_clock().expect("frame clock");
        {
            let frames = Rc::clone(&frames);
            clock.connect_after_paint(move |_| frames.set(frames.get() + 1));
        }
        let users = (1..=704)
            .map(|mid| MentionUser {
                mid,
                name: format!("测试用户{mid}"),
                face: String::new(),
            })
            .collect();
        let groups = vec![MentionGroup {
            name: "我的关注".into(),
            kind: bili_api::MENTION_GROUP_FOLLOWING,
            users,
        }];
        composer.view.buffer().insert_at_cursor("@");
        composer.show_mentions("", &mention_sections(groups, None, ""));
        run(500);
        assert!(popup.popover().is_mapped());
        assert_eq!(popup.popover().frame_clock().as_ref(), Some(&clock));
        assert_eq!(popup.shown().len(), MAX_ROWS);
        assert!(frames.get() > 0, "showing the list draws");
        frames.set(0);
        run(2000);
        assert_eq!(frames.get(), 0, "open and idle: no frames");
        composer.on_key(gdk::Key::Down, gdk::ModifierType::empty());
        run(500);
        assert!(frames.get() > 0, "moving the selection draws");
        frames.set(0);
        run(2000);
        assert_eq!(frames.get(), 0, "idle again: no frames");
        composer.clear();
        window.destroy();
        run(100);
    }

    fn test_png(width: i32, height: i32) -> glib::Bytes {
        use gtk4::gdk_pixbuf::{Colorspace, Pixbuf};
        let pb = Pixbuf::new(Colorspace::Rgb, false, 8, width, height).expect("pixbuf");
        pb.fill(0x4488_ccff);
        glib::Bytes::from_owned(pb.save_to_bufferv("png", &[]).expect("png"))
    }

    /// Images: an added PNG shows a spinning thumbnail and is handed to the
    /// panel; sending waits for the upload and allows no text; a reply
    /// target / open thread blocks sending and shows the hint; failure +
    /// retry re-uploads the same id; the 10th image and a cleared epoch are
    /// refused; the idle strip draws nothing.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn pictures_strip_follows_uploads() {
        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        gtk4::Settings::default()
            .expect("settings")
            .set_gtk_cursor_blink(false);
        let ctx = glib::MainContext::default();
        let run = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                glib::timeout_add_local_once(std::time::Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };
        let composer = ReplyComposer::new();
        type Uploads = Vec<(u64, usize, &'static str)>;
        let uploads: Rc<RefCell<Uploads>> = Rc::default();
        {
            let uploads = Rc::clone(&uploads);
            composer.set_on_picture(move |id, bytes, mime| {
                uploads.borrow_mut().push((id, bytes.len(), mime));
            });
        }
        let window = gtk4::Window::builder()
            .default_width(480)
            .default_height(300)
            .child(composer.widget())
            .build();
        window.present();
        run(200);
        let weak = Rc::downgrade(&composer);
        let add = |bytes: glib::Bytes| {
            let epoch = composer.pic_epoch.get();
            ctx.block_on(ReplyComposer::add_bytes(&weak, epoch, bytes))
        };
        let pic = |n: u32| UploadedPic {
            url: format!("http://i0.hdslb.com/bfs/new_dyn/fixture-{n}.png"),
            width: 64,
            height: 48,
            size_kb: 1.5,
        };

        assert!(!composer.pictures.widget().is_visible(), "empty: hidden");
        assert_eq!(add(test_png(64, 48)), Ok(()));
        let id = composer.pictures.ids()[0];
        assert_eq!(
            uploads.borrow().as_slice(),
            [(id, test_png(64, 48).len(), "image/png")]
        );
        assert!(composer.pictures.widget().is_visible());
        assert!(composer.pictures.spinning());
        assert!(!composer.send.is_sensitive(), "uploading");
        composer.set_picture_result(id, Ok(pic(1)));
        assert!(!composer.pictures.spinning());
        assert!(composer.send.is_sensitive(), "image only, no text");
        assert_eq!(composer.pictures(), [pic(1)]);

        // Reply target / open thread: kept, not sendable, hinted.
        composer.set_target(Some(ReplyTo {
            rpid: 5,
            root: 0,
            name: "测试楼主".into(),
            mid: 1000,
            face: String::new(),
        }));
        assert!(!composer.send.is_sensitive());
        assert!(composer.pic_hint.is_visible());
        assert!(!composer.pic_button.is_sensitive());
        composer.set_target(None);
        assert!(composer.send.is_sensitive());
        assert!(!composer.pic_hint.is_visible());
        composer.set_thread_open(true);
        assert!(!composer.send.is_sensitive());
        assert!(composer.pic_hint.is_visible());
        composer.set_thread_open(false);

        // Failure, retry with the same id, then done.
        assert_eq!(add(test_png(30, 30)), Ok(()));
        let second = composer.pictures.ids()[1];
        composer.set_picture_result(second, Err(()));
        assert!(!composer.send.is_sensitive(), "a failed image blocks");
        composer.retry_picture(second);
        assert_eq!(uploads.borrow().last().map(|u| u.0), Some(second));
        composer.set_picture_result(second, Ok(pic(2)));
        assert_eq!(composer.pictures(), [pic(1), pic(2)]);
        composer.remove_picture(id);
        assert_eq!(composer.pictures.ids(), [second]);
        composer.set_picture_result(id, Ok(pic(9)));
        assert_eq!(composer.pictures(), [pic(2)], "removed id ignored");

        // Rejections.
        assert_eq!(add(test_png(9, 40)), Err("图片太小"));
        assert_eq!(
            add(glib::Bytes::from_static(b"GIF89a....")),
            Err("只支持 JPG / PNG 图片")
        );
        for _ in 0..8 {
            assert_eq!(add(test_png(16, 16)), Ok(()));
        }
        assert_eq!(composer.pictures.ids().len(), MAX_PICTURES);
        assert!(!composer.pic_button.is_sensitive(), "full");
        assert_eq!(add(test_png(16, 16)), Err("最多 9 张图片"));
        for id in composer.pictures.ids() {
            composer.set_picture_result(id, Ok(pic(3)));
        }

        // Idle: nothing spins, nothing draws.
        run(300);
        let frames = Rc::new(Cell::new(0u32));
        {
            let frames = Rc::clone(&frames);
            window
                .frame_clock()
                .expect("clock")
                .connect_after_paint(move |_| frames.set(frames.get() + 1));
        }
        run(1500);
        assert_eq!(frames.get(), 0, "idle strip draws nothing");

        // A cleared epoch drops a late add; hiding clears and hides.
        let stale = composer.pic_epoch.get();
        composer.clear_pictures();
        assert!(!composer.pictures.widget().is_visible());
        assert_eq!(
            ctx.block_on(ReplyComposer::add_bytes(&weak, stale, test_png(16, 16))),
            Ok(())
        );
        assert!(composer.pictures.ids().is_empty(), "stale add dropped");
        add(test_png(16, 16)).expect("add");
        composer.set_pictures_hidden(true);
        assert!(composer.pictures.ids().is_empty());
        assert!(!composer.pic_button.is_visible());
        composer.clear();
        window.destroy();
        run(100);
    }

    #[test]
    fn extract_dropped_files_handles_file_list_single_file_and_text() {
        let f1 = gio::File::for_path("/tmp/bilinux-dnd-1.png");
        let f2 = gio::File::for_path("/tmp/bilinux-dnd-2.jpg");
        let list = gdk::FileList::from_array(&[f1.clone(), f2.clone()]);
        let got_list = extract_dropped_files(&list.to_value());
        assert_eq!(got_list.len(), 2);
        assert_eq!(got_list[0].path(), f1.path());
        assert_eq!(got_list[1].path(), f2.path());

        let got_single = extract_dropped_files(&f1.to_value());
        assert_eq!(got_single.len(), 1);
        assert_eq!(got_single[0].path(), f1.path());

        let got_text = extract_dropped_files(&"file:///tmp/bilinux-dnd-1.png".to_value());
        assert!(got_text.is_empty(), "plain text must not extract as files");
    }

    /// Drag-and-drop files (single `gio::File` and `gdk::FileList`): hover
    /// highlight, validation & deduped toasts, 9-image cap, refusal in reply /
    /// thread / hidden / non-Ready / busy states without pasting paths; plus
    /// the root-only「同步到动态」checkbox lifecycle and 0 idle frames.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn drop_files_and_sync_to_dynamic_follow_root_state() {
        struct TempDir(std::path::PathBuf);
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        gtk4::init().expect("display");
        libadwaita::init().expect("adw");
        crate::theme::install();
        gtk4::Settings::default()
            .expect("settings")
            .set_gtk_cursor_blink(false);
        let ctx = glib::MainContext::default();
        let run = |ms: u64| {
            let end = std::time::Instant::now() + std::time::Duration::from_millis(ms);
            while std::time::Instant::now() < end {
                glib::timeout_add_local_once(std::time::Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
        };
        let pump_until = |cond: &dyn Fn() -> bool| {
            let end = std::time::Instant::now() + std::time::Duration::from_secs(3);
            while std::time::Instant::now() < end {
                while ctx.pending() {
                    ctx.iteration(false);
                }
                if cond() {
                    return;
                }
                glib::timeout_add_local_once(std::time::Duration::from_millis(5), || {});
                ctx.iteration(true);
            }
            assert!(cond(), "condition timed out");
        };

        let dir = TempDir(std::env::temp_dir().join(format!(
            "bilinux-dnd-test-{}-{}",
            std::process::id(),
            glib::monotonic_time()
        )));
        std::fs::create_dir_all(&dir.0).expect("mkdir");
        let write_bytes = |name: &str, data: &[u8]| -> gio::File {
            let path = dir.0.join(name);
            std::fs::write(&path, data).expect("write fixture");
            gio::File::for_path(path)
        };
        let valid1 = write_bytes("valid1.png", test_png(32, 32).as_ref());
        let valid2 = write_bytes("valid2.png", test_png(24, 24).as_ref());
        let gif = write_bytes("anim.gif", b"GIF89a....");
        let tiny = write_bytes("tiny.png", test_png(9, 9).as_ref());
        let huge_path = dir.0.join("huge.png");
        std::fs::File::create(&huge_path)
            .expect("create huge")
            .set_len(MAX_BYTES as u64)
            .expect("set_len");
        let huge = gio::File::for_path(huge_path);
        let subdir_path = dir.0.join("subdir");
        std::fs::create_dir(&subdir_path).expect("mkdir subdir");
        let subdir = gio::File::for_path(subdir_path);

        let composer = ReplyComposer::new();
        let uploads: Rc<RefCell<Vec<u64>>> = Rc::default();
        let notices: Rc<RefCell<Vec<String>>> = Rc::default();
        {
            let uploads = Rc::clone(&uploads);
            composer.set_on_picture(move |id, _, _| uploads.borrow_mut().push(id));
        }
        {
            let notices = Rc::clone(&notices);
            composer.set_on_notice(move |text| notices.borrow_mut().push(text.to_owned()));
        }
        let window = gtk4::Window::builder()
            .default_width(480)
            .default_height(300)
            .child(composer.widget())
            .build();
        window.present();
        run(200);

        let pic = |n: u32| UploadedPic {
            url: format!("http://i0.hdslb.com/bfs/new_dyn/fixture-dnd-{n}.png"),
            width: 32,
            height: 32,
            size_kb: 1.0,
        };

        // TextView's built-in DropTarget rejects file drags (even when they
        // also advertise text/plain) while still accepting plain text drags.
        let tv_wanted = (0..composer.view.observe_controllers().n_items())
            .filter_map(|i| {
                composer
                    .view
                    .observe_controllers()
                    .item(i)
                    .and_downcast::<gtk4::DropTarget>()
            })
            .find_map(|dt| dt.formats())
            .expect("TextView has a built-in DropTarget");
        assert!(text_formats_accept(
            gdk::ContentFormats::new(&["text/plain"]),
            &tv_wanted,
        ));
        assert!(text_formats_accept(
            gdk::ContentFormats::new(&["text/plain;charset=utf-8"]),
            &tv_wanted,
        ));
        assert!(text_formats_accept(
            gdk::ContentFormats::for_type(glib::Type::STRING),
            &tv_wanted,
        ));
        assert!(!text_formats_accept(
            gdk::ContentFormats::new(&["text/uri-list", "text/plain"]),
            &tv_wanted,
        ));
        assert!(!text_formats_accept(
            gdk::ContentFormats::new(&["application/vnd.portal.filetransfer", "text/plain"]),
            &tv_wanted,
        ));
        assert!(!text_formats_accept(
            gdk::ContentFormatsBuilder::new()
                .add_type(gdk::FileList::static_type())
                .add_type(glib::Type::STRING)
                .build(),
            &tv_wanted,
        ));
        assert!(!text_formats_accept(
            gdk::ContentFormats::new(&["image/png"]),
            &tv_wanted,
        ));

        // Hover adds static highlight; leave / drop clears it.
        assert!(!composer.input.has_css_class(theme::REPLY_DROP_ACTIVE));
        assert_eq!(composer.on_drop_hover(), gdk::DragAction::COPY);
        assert!(composer.input.has_css_class(theme::REPLY_DROP_ACTIVE));
        composer.set_drop_active(false);
        assert!(!composer.input.has_css_class(theme::REPLY_DROP_ACTIVE));

        // Single gio::File drop.
        assert_eq!(composer.on_drop_hover(), gdk::DragAction::COPY);
        assert!(composer.input.has_css_class(theme::REPLY_DROP_ACTIVE));
        assert!(composer.on_drop_value(&valid1.to_value()));
        assert!(!composer.input.has_css_class(theme::REPLY_DROP_ACTIVE));
        pump_until(&|| composer.pictures.ids().len() == 1);
        assert_eq!(uploads.borrow().len(), 1);
        assert!(notices.borrow().is_empty());

        // FileList drop mixing valid + invalid (duplicates deduped per batch).
        let mixed = gdk::FileList::from_array(&[
            valid2.clone(),
            gif.clone(),
            gif.clone(),
            tiny.clone(),
            huge.clone(),
            subdir.clone(),
        ]);
        assert!(composer.on_drop_value(&mixed.to_value()));
        pump_until(&|| composer.pictures.ids().len() == 2 && notices.borrow().len() == 4);
        assert_eq!(
            *notices.borrow(),
            vec![
                "只支持 JPG / PNG 图片".to_owned(),
                "图片太小".to_owned(),
                "图片不能超过 20MB".to_owned(),
                "图片读取失败".to_owned(),
            ]
        );

        // Dropping past the 9-image limit stops at 9 and notices once.
        notices.borrow_mut().clear();
        let many: Vec<gio::File> = (0..9).map(|_| valid1.clone()).collect();
        assert!(composer.on_drop_value(&gdk::FileList::from_array(&many).to_value()));
        pump_until(&|| {
            composer.pictures.ids().len() == MAX_PICTURES && !notices.borrow().is_empty()
        });
        assert_eq!(*notices.borrow(), vec!["最多 9 张图片".to_owned()]);
        for id in composer.pictures.ids() {
            composer.set_picture_result(id, Ok(pic(1)));
        }
        assert!(composer.send.is_sensitive());

        // Refusal in all disallowed states: no highlight, returns false, no text pasted.
        let reply_to = ReplyTo {
            rpid: 55,
            root: 0,
            name: "测试楼主".into(),
            mid: 1000,
            face: String::new(),
        };
        assert_eq!(composer.on_drop_hover(), gdk::DragAction::COPY);
        assert!(composer.input.has_css_class(theme::REPLY_DROP_ACTIVE));
        composer.set_target(Some(reply_to));
        assert!(
            !composer.input.has_css_class(theme::REPLY_DROP_ACTIVE),
            "entering reply clears active drop highlight"
        );
        assert_eq!(composer.on_drop_hover(), gdk::DragAction::empty());
        assert!(!composer.input.has_css_class(theme::REPLY_DROP_ACTIVE));
        assert!(!composer.on_drop_value(&valid1.to_value()));
        composer.set_target(None);

        composer.set_thread_open(true);
        assert_eq!(composer.on_drop_hover(), gdk::DragAction::empty());
        assert!(!composer.on_drop_value(&valid1.to_value()));
        composer.set_thread_open(false);

        composer.set_pictures_hidden(true);
        assert_eq!(composer.on_drop_hover(), gdk::DragAction::empty());
        assert!(!composer.on_drop_value(&valid1.to_value()));
        composer.set_pictures_hidden(false);

        for avail in [
            Availability::LoggedOut,
            Availability::Disabled,
            Availability::ReadOnly,
        ] {
            composer.set_availability(avail);
            assert_eq!(composer.on_drop_hover(), gdk::DragAction::empty());
            assert!(!composer.on_drop_value(&valid1.to_value()));
        }
        composer.set_availability(Availability::Ready);

        composer.set_busy(true);
        assert_eq!(composer.on_drop_hover(), gdk::DragAction::empty());
        assert!(!composer.on_drop_value(&valid1.to_value()));
        composer.set_busy(false);
        assert!(composer.text().is_empty(), "paths never pasted into input");

        //「同步到动态」checkbox visibility, focus retention, sensitivity & reset rules.
        assert!(composer.sync_check.is_visible());
        assert!(composer.sync_check.is_sensitive());
        assert!(!composer.sync_check.gets_focus_on_click());
        assert!(!composer.sync_to_dynamic());

        composer.view.grab_focus();
        run(50);
        assert!(composer.view.is_focus());
        composer.sync_check.set_active(true);
        assert!(composer.view.is_focus(), "checking sync keeps input focus");
        assert!(composer.sync_to_dynamic());

        composer.set_target(Some(ReplyTo {
            rpid: 55,
            root: 0,
            name: "测试楼主".into(),
            mid: 1000,
            face: String::new(),
        }));
        assert!(!composer.sync_check.is_visible());
        assert!(!composer.sync_to_dynamic());
        composer.set_target(None);
        assert!(composer.sync_check.is_visible());
        assert!(composer.sync_to_dynamic());

        composer.set_thread_open(true);
        assert!(!composer.sync_check.is_visible());
        assert!(!composer.sync_to_dynamic());
        composer.set_thread_open(false);
        assert!(composer.sync_check.is_visible());
        assert!(composer.sync_to_dynamic());

        // Busy disables without clearing (preserving state on send failure).
        composer.set_busy(true);
        assert!(!composer.sync_check.is_sensitive());
        composer.set_busy(false);
        assert!(composer.sync_check.is_sensitive());
        assert!(composer.sync_to_dynamic());

        // clear() resets checkbox.
        composer.clear();
        assert!(!composer.sync_check.is_active());
        assert!(!composer.sync_to_dynamic());

        // Non-Ready resets checkbox and disables it.
        for avail in [
            Availability::LoggedOut,
            Availability::Disabled,
            Availability::ReadOnly,
        ] {
            composer.sync_check.set_active(true);
            composer.set_availability(avail);
            assert!(!composer.sync_check.is_sensitive());
            assert!(!composer.sync_check.is_active());
            assert!(!composer.sync_to_dynamic());
            composer.set_availability(Availability::Ready);
            assert!(!composer.sync_check.is_active());
        }

        // Idle: zero painted frames over 1.5 s.
        run(300);
        let frames = Rc::new(Cell::new(0u32));
        {
            let frames = Rc::clone(&frames);
            window
                .frame_clock()
                .expect("clock")
                .connect_after_paint(move |_| frames.set(frames.get() + 1));
        }
        run(1500);
        assert_eq!(
            frames.get(),
            0,
            "idle composer after dnd/sync draws 0 frames"
        );

        composer.clear();
        window.destroy();
        run(100);
    }
}

#[cfg(test)]
mod readonly_tests {
    use super::*;
    #[test]
    fn readonly_composer_never_sends_even_with_complete_text_and_pictures() {
        assert!(!can_send(
            Availability::ReadOnly,
            false,
            "fixture",
            PicSummary {
                total: 1,
                all_done: true,
                root: true
            }
        ));
        assert!(can_send(
            Availability::Ready,
            false,
            "fixture",
            PicSummary {
                total: 1,
                all_done: true,
                root: true
            }
        ));
        assert!(Availability::ReadOnly.placeholder().contains("仅支持查看"));
    }
}
