//! Article body (专栏正文): paragraphs → GTK widgets, one widget per
//! paragraph in a vertical `gtk::Box` (no ListView: a few hundred static
//! widgets at most). Text runs become Pango markup (pure functions below,
//! unit-tested without a display); the light and dark variants are both
//! kept so a theme switch only re-sets markup on the existing labels.
//!
//! Pictures, card covers and formulas are not requested when built: each
//! registers with [`LazyLoads`], which requests the ones within one
//! viewport above / below the visible part of the scrolled column when the
//! column scrolls or is (re)laid out. No timers, no tick callbacks.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use bili_api::{
    Align, ArticleCard, ArticlePara, ArticlePic, ArticleRef, ArticleSpan, AuthorColor, Client,
    DynPic, FontLevel, LinkTarget, ListTheme, Rgba, VideoId, WordStyle,
};
use gtk4::glib;
use gtk4::prelude::*;

use crate::cover_cache::{CoverCache, decode_cover};
use crate::rich_text::push_escaped;
use crate::runtime;
use crate::theme;
use crate::widgets::article_embed_card::{ArticleEmbedCard, EMBED_COVER_RATIO, EMBED_COVER_W};
use crate::widgets::dyn_pics::{self, PicTile};

/// Scheme of body links: `bilinux-article:N` indexes the label's link
/// targets; [`NO_TARGET`] marks highlight-only nodes (topics, @, web).
const LINK_SCHEME: &str = "bilinux-article";
const NO_TARGET: &str = "-";
/// Left margin per indent / list nesting level (the web page's 22px).
const INDENT_PX: i32 = 22;
/// Card-cover request sizes are rounded up to this step (device px).
const CARD_COVER_STEP: u32 = 60;
/// Corner radius of single body pictures and top images (matches the CSS).
const PIC_RADIUS: f32 = 10.0;
/// Corner radius of gallery grid tiles.
const GALLERY_RADIUS: f32 = 6.0;
/// hdslb refuses resized images taller than this (device px).
const CDN_MAX_HEIGHT: u64 = 16000;
/// Highlighter backgrounds are drawn at this fraction of their alpha: the
/// web page fills only the lower half of the line, a full-height fill at
/// full strength would swamp the text.
const HIGHLIGHT_ALPHA: f64 = 0.5;

// ---- pure markup ----

/// Relative size of a word run's `font_level` against the 16 px reading base:
/// small 14, regular 16, large 19, xLarge/xxLarge 22.
pub fn font_scale(level: FontLevel) -> f64 {
    match level {
        FontLevel::Small => 14.0 / 16.0,
        FontLevel::Regular => 1.0,
        FontLevel::Large => 19.0 / 16.0,
        FontLevel::XLarge | FontLevel::XxLarge => 22.0 / 16.0,
    }
}

/// CSS class for a heading level (H1 20/700/28, H2 17/700/24, H3+ 15/700/22).
pub fn heading_class(level: u8) -> &'static str {
    match level {
        0 | 1 => theme::ARTICLE_H1,
        2 => theme::ARTICLE_H2,
        _ => theme::ARTICLE_H3,
    }
}

/// Gallery column count for multi-image article galleries: ≥ 4 images lay out
/// in 2 columns, 2–3 images in 3 columns.
pub fn gallery_columns(count: usize) -> i32 {
    if count >= 4 { 2 } else { 3 }
}

/// Resolved foreground colour of a word run. `rgb: None` keeps the GTK default
/// foreground while still allowing `alpha < 255` (`fgalpha`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResolvedFg {
    pub rgb: Option<Rgba>,
    pub alpha: u8,
}

/// Official Bilibili `opus-detail` author foreground colour resolution (no
/// luminance / contrast fallback):
/// - Light mode: use `color` (literal or theme fallback); a theme variable
///   without a fallback RGB keeps default foreground with its alpha.
/// - Dark mode: prefer `dark_color` (keeping the lower alpha between `color`
///   and `dark_color`). When `dark_color` is absent, theme variables map to
///   default dark foreground + alpha, while hardcoded hex literals render
///   as-is.
pub fn pick_foreground(style: &WordStyle, dark: bool) -> Option<ResolvedFg> {
    if !dark {
        return match style.color? {
            AuthorColor::Literal(c) => Some(ResolvedFg {
                rgb: Some(c),
                alpha: c.a,
            }),
            AuthorColor::Theme {
                light: Some(c),
                alpha,
            } => Some(ResolvedFg {
                rgb: Some(c),
                alpha,
            }),
            AuthorColor::Theme { light: None, alpha } => {
                (alpha < 255).then_some(ResolvedFg { rgb: None, alpha })
            }
        };
    }
    if let Some(dc) = style.dark_color {
        let color_alpha = match style.color {
            Some(AuthorColor::Literal(c)) => c.a,
            Some(AuthorColor::Theme { alpha, .. }) => alpha,
            None => 255,
        };
        return Some(ResolvedFg {
            rgb: Some(dc),
            alpha: color_alpha.min(dc.a),
        });
    }
    match style.color? {
        AuthorColor::Theme { alpha, .. } => {
            (alpha < 255).then_some(ResolvedFg { rgb: None, alpha })
        }
        AuthorColor::Literal(c) => Some(ResolvedFg {
            rgb: Some(c),
            alpha: c.a,
        }),
    }
}

/// The highlighter background in the current mode (dark value first).
pub fn pick_background(style: &WordStyle, dark: bool) -> Option<Rgba> {
    if dark {
        style.dark_background.or(style.background)
    } else {
        style.background
    }
}

/// Pango alpha attributes take whole percentages only (1–100).
fn percent(fraction: f64) -> String {
    format!("{}%", (fraction * 100.0).round().clamp(1.0, 100.0))
}

fn size_attr(scale: f64) -> String {
    format!("{}%", (scale * 1000.0).round() / 10.0)
}

/// Pango `<span>` attributes of a word run (empty when it is unstyled).
/// Inside a heading the heading's CSS size wins over `font_level`.
fn word_attrs(style: &WordStyle, dark: bool, in_heading: bool) -> Vec<String> {
    let mut attrs = Vec::new();
    if !in_heading && style.font_level != FontLevel::Regular {
        attrs.push(format!(
            "size=\"{}\"",
            size_attr(font_scale(style.font_level))
        ));
    }
    if style.bold {
        attrs.push("weight=\"bold\"".to_owned());
    }
    if style.italic {
        attrs.push("style=\"italic\"".to_owned());
    }
    if style.strikethrough {
        attrs.push("strikethrough=\"true\"".to_owned());
    }
    if style.underline {
        attrs.push("underline=\"single\"".to_owned());
    }
    if let Some(fg) = pick_foreground(style, dark) {
        if let Some(rgb) = fg.rgb {
            attrs.push(format!("foreground=\"{}\"", rgb.hex_rgb()));
        }
        if fg.alpha < 255 {
            attrs.push(format!(
                "fgalpha=\"{}\"",
                percent(f64::from(fg.alpha) / 255.0)
            ));
        }
    }
    if let Some(bg) = pick_background(style, dark) {
        attrs.push(format!("background=\"{}\"", bg.hex_rgb()));
        let alpha = f64::from(bg.a) / 255.0 * HIGHLIGHT_ALPHA;
        attrs.push(format!("bgalpha=\"{}\"", percent(alpha)));
    }
    attrs
}

/// Label markup of one text / heading paragraph, plus the targets its
/// `bilinux-article:N` links index. Heading font sizes come from CSS
/// ([`heading_class`]); markup only marks them bold and ignores `font_level`.
/// Formulas inside running text render as 14 px monospace LaTeX source;
/// formula-only paragraphs are drawn as images by the widget builder instead.
pub fn spans_markup(
    spans: &[ArticleSpan],
    dark: bool,
    heading: Option<u8>,
) -> (String, Vec<LinkTarget>) {
    let mut out = String::new();
    let mut targets = Vec::new();
    if heading.is_some() {
        out.push_str("<span weight=\"bold\">");
    }
    for span in spans {
        match span {
            ArticleSpan::Word { text, style } => {
                let attrs = word_attrs(style, dark, heading.is_some());
                if attrs.is_empty() {
                    push_escaped(&mut out, text);
                } else {
                    out.push_str("<span ");
                    out.push_str(&attrs.join(" "));
                    out.push('>');
                    push_escaped(&mut out, text);
                    out.push_str("</span>");
                }
            }
            ArticleSpan::Link { text, target } => {
                let href = match target {
                    Some(target) => {
                        targets.push(target.clone());
                        (targets.len() - 1).to_string()
                    }
                    None => NO_TARGET.to_owned(),
                };
                out.push_str(&format!("<a href=\"{LINK_SCHEME}:{href}\">"));
                push_escaped(&mut out, text);
                out.push_str("</a>");
            }
            ArticleSpan::Formula { latex } => {
                out.push_str("<span font_family=\"monospace\" size=\"87.5%\">");
                push_escaped(&mut out, latex);
                out.push_str("</span>");
            }
            ArticleSpan::Emoji { text } => push_escaped(&mut out, text),
        }
    }
    if heading.is_some() {
        out.push_str("</span>");
    }
    (out, targets)
}

/// The target a clicked `bilinux-article:N` URI names, if any.
pub fn link_index(uri: &str) -> Option<usize> {
    uri.strip_prefix(LINK_SCHEME)?
        .strip_prefix(':')?
        .parse()
        .ok()
}

/// Detect whether a MathJax formula SVG contains explicit chromatic colour
/// (e.g. `red`, `#d03171`, `rgb(255, 0, 0)`). Monochrome SVGs (`currentColor`,
/// `none`, black / grey) return `false` so dark mode can invert them cleanly;
/// coloured SVGs return `true` and get a `--card-bg-color` backing plate
/// instead of inversion.
pub fn is_colored_formula_svg(bytes: &[u8]) -> bool {
    let Ok(svg) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut rest = svg;
    while let Some(eq) = rest.find('=') {
        let before = &rest[..eq];
        let after = rest[eq + 1..].trim_start();
        let Some(quote) = after.as_bytes().first().copied() else {
            break;
        };
        if quote != b'"' && quote != b'\'' {
            rest = &rest[eq + 1..];
            continue;
        }
        let body = &after[1..];
        let Some(end) = body.find(quote as char) else {
            break;
        };
        let value = &body[..end];
        let attr = before
            .trim_end()
            .rsplit(|c: char| c.is_ascii_whitespace() || c == '<')
            .next()
            .unwrap_or("");
        if attr.eq_ignore_ascii_case("fill")
            || attr.eq_ignore_ascii_case("stroke")
            || attr.eq_ignore_ascii_case("color")
            || attr.eq_ignore_ascii_case("stop-color")
        {
            if !is_achromatic_svg_color(value) {
                return true;
            }
        } else if attr.eq_ignore_ascii_case("style") {
            for decl in value.split(';') {
                if let Some((prop, val)) = decl.split_once(':') {
                    let prop = prop.trim();
                    if (prop.eq_ignore_ascii_case("fill")
                        || prop.eq_ignore_ascii_case("stroke")
                        || prop.eq_ignore_ascii_case("color")
                        || prop.eq_ignore_ascii_case("stop-color"))
                        && !is_achromatic_svg_color(val)
                    {
                        return true;
                    }
                }
            }
        }
        rest = &body[end + 1..];
    }
    false
}

fn is_achromatic_svg_color(raw: &str) -> bool {
    let v = raw.trim();
    let v = v
        .strip_suffix("!important")
        .or_else(|| v.strip_suffix("!IMPORTANT"))
        .unwrap_or(v)
        .trim()
        .to_ascii_lowercase();
    if v.is_empty()
        || matches!(
            v.as_str(),
            "none"
                | "transparent"
                | "currentcolor"
                | "inherit"
                | "initial"
                | "unset"
                | "black"
                | "white"
                | "gray"
                | "grey"
        )
    {
        return true;
    }
    if let Some(hex) = v.strip_prefix('#') {
        return parse_hex_rgb(hex).is_some_and(|(r, g, b)| is_gray(r, g, b));
    }
    if let Some(inner) = v
        .strip_prefix("rgb(")
        .or_else(|| v.strip_prefix("rgba("))
        .and_then(|s| s.strip_suffix(')'))
    {
        let mut parts = inner
            .split(|c: char| c == ',' || c == '/' || c.is_ascii_whitespace())
            .filter(|p| !p.is_empty());
        if let (Some(r), Some(g), Some(b)) = (parts.next(), parts.next(), parts.next())
            && let (Some(r), Some(g), Some(b)) = (
                parse_rgb_channel(r),
                parse_rgb_channel(g),
                parse_rgb_channel(b),
            )
        {
            return is_gray(r, g, b);
        }
    }
    false
}

fn is_gray(r: u8, g: u8, b: u8) -> bool {
    r.max(g).max(b) - r.min(g).min(b) <= 8
}

fn parse_hex_rgb(hex: &str) -> Option<(u8, u8, u8)> {
    let bytes = hex.as_bytes();
    let nibble = |b: u8| -> Option<u8> {
        match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        }
    };
    match bytes.len() {
        3 | 4 => {
            let r = nibble(bytes[0])?;
            let g = nibble(bytes[1])?;
            let b = nibble(bytes[2])?;
            Some((r * 17, g * 17, b * 17))
        }
        6 | 8 => {
            let r = (nibble(bytes[0])? << 4) | nibble(bytes[1])?;
            let g = (nibble(bytes[2])? << 4) | nibble(bytes[3])?;
            let b = (nibble(bytes[4])? << 4) | nibble(bytes[5])?;
            Some((r, g, b))
        }
        _ => None,
    }
}

fn parse_rgb_channel(token: &str) -> Option<u8> {
    if let Some(pct) = token.strip_suffix('%') {
        let v: f64 = pct.parse().ok()?;
        return Some((v * 2.55).round().clamp(0.0, 255.0) as u8);
    }
    let v: f64 = token.parse().ok()?;
    Some(v.round().clamp(0.0, 255.0) as u8)
}

/// Marker text of each item of one list, given each item's nesting level
/// (≥ 1). Ordinals count per level: the first level starts at `start`,
/// deeper levels at 1 and restart whenever a shallower item intervenes.
pub fn list_markers(ordered: bool, start: u32, theme: ListTheme, levels: &[u8]) -> Vec<String> {
    let mut counters: Vec<u32> = Vec::new();
    levels
        .iter()
        .map(|&level| {
            let idx = usize::from(level.max(1)) - 1;
            if counters.len() > idx {
                counters.truncate(idx + 1);
                counters[idx] = counters[idx].saturating_add(1);
            } else {
                while counters.len() <= idx {
                    let init = if counters.is_empty() { start.max(1) } else { 1 };
                    counters.push(init);
                }
            }
            marker(ordered, theme, idx, counters[idx])
        })
        .collect()
}

fn marker(ordered: bool, theme: ListTheme, depth: usize, n: u32) -> String {
    let theme = match theme {
        ListTheme::Default if ordered => [
            ListTheme::ArabicNum,
            ListTheme::LowerLetter,
            ListTheme::RomanNum,
        ][depth % 3],
        ListTheme::Default => [ListTheme::Dot, ListTheme::Circle, ListTheme::Square][depth % 3],
        theme => theme,
    };
    match theme {
        ListTheme::Dot | ListTheme::Default => "•".to_owned(),
        ListTheme::Circle => "◦".to_owned(),
        ListTheme::Square => "▪".to_owned(),
        ListTheme::ArabicNum => format!("{n}."),
        ListTheme::LowerLetter => format!("{}.", letters(n)),
        ListTheme::RomanNum => format!("{}.", roman(n)),
    }
}

/// 1 → a, 26 → z, 27 → aa (spreadsheet columns).
fn letters(mut n: u32) -> String {
    if n == 0 {
        return "0".to_owned();
    }
    let mut out = Vec::new();
    while n > 0 {
        n -= 1;
        out.push(b'a' + (n % 26) as u8);
        n /= 26;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// Lower-case roman numerals; 0 and values above 3999 stay decimal.
fn roman(n: u32) -> String {
    if n == 0 || n > 3999 {
        return n.to_string();
    }
    const TABLE: [(u32, &str); 13] = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut n = n;
    let mut out = String::new();
    for (value, text) in TABLE {
        while n >= value {
            out.push_str(text);
            n -= value;
        }
    }
    out
}

/// Request width (device px) of a single body picture: the column width
/// rule of `dyn_pics`, also kept under the CDN height cap.
pub fn pic_request_width(scale: f64, width: u32, height: u32) -> u32 {
    let w = dyn_pics::single_request_width(scale, width);
    if width == 0 || height == 0 {
        return w;
    }
    let cap = CDN_MAX_HEIGHT * u64::from(width) / u64::from(height);
    u32::try_from(cap).map_or(w, |cap| w.min(cap)).max(1)
}

/// Request size of a 16:10 embedded card cover (device px).
fn card_cover_px(scale: f64) -> (u32, u32) {
    let w = (f64::from(EMBED_COVER_W) * scale.max(1.0)).ceil() as u32;
    let w = w.div_ceil(CARD_COVER_STEP) * CARD_COVER_STEP;
    let h = (f64::from(w) / EMBED_COVER_RATIO).round() as u32;
    (w, h)
}

fn xalign(align: Align) -> f32 {
    match align {
        Align::Left => 0.0,
        Align::Center => 0.5,
        Align::Right => 1.0,
    }
}

fn justify(align: Align) -> gtk4::Justification {
    match align {
        Align::Left => gtk4::Justification::Left,
        Align::Center => gtk4::Justification::Center,
        Align::Right => gtk4::Justification::Right,
    }
}

/// The paragraph is formulas (and blank words) only: show it as images.
fn is_display_formula(spans: &[ArticleSpan]) -> bool {
    let mut any = false;
    for span in spans {
        match span {
            ArticleSpan::Formula { .. } => any = true,
            ArticleSpan::Word { text, .. } if text.trim().is_empty() => {}
            _ => return false,
        }
    }
    any
}

// ---- lazy loading ----

struct Pending {
    widget: glib::WeakRef<gtk4::Widget>,
    load: Box<dyn FnOnce(f64)>,
}

/// Body pictures / covers / formulas waiting to be requested. Owned by the
/// page; [`LazyLoads::new`] wires it to the scrolled column.
#[derive(Default)]
pub struct LazyLoads {
    pending: RefCell<Vec<Pending>>,
    /// The column scrolls; positions are relative to this child.
    scrolled: glib::WeakRef<gtk4::ScrolledWindow>,
    content: glib::WeakRef<gtk4::Widget>,
    /// An idle check is queued (relayout coalescing).
    queued: Cell<bool>,
}

impl LazyLoads {
    /// `content` is the scrolled window's (viewport's) child: its
    /// coordinates do not move with the scroll offset.
    pub fn new(scrolled: &gtk4::ScrolledWindow, content: &impl IsA<gtk4::Widget>) -> Rc<Self> {
        let this = Rc::new(Self::default());
        this.scrolled.set(Some(scrolled));
        this.content.set(Some(content.upcast_ref()));
        let adj = scrolled.vadjustment();
        {
            // Allocations are current when the user scrolls: check now.
            let weak = Rc::downgrade(&this);
            adj.connect_value_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.check();
                }
            });
        }
        {
            // Emitted while the viewport allocates, before its child is:
            // check once the layout pass is over (one-shot idle, coalesced).
            let weak = Rc::downgrade(&this);
            adj.connect_changed(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.schedule();
                }
            });
        }
        {
            // Shown again (a page pushed on top was popped) with the same
            // geometry: `changed` does not fire then.
            let weak = Rc::downgrade(&this);
            scrolled.connect_map(move |_| {
                if let Some(this) = weak.upgrade() {
                    this.schedule();
                }
            });
        }
        this
    }

    pub fn add(&self, widget: &impl IsA<gtk4::Widget>, load: impl FnOnce(f64) + 'static) {
        self.pending.borrow_mut().push(Pending {
            widget: widget.upcast_ref::<gtk4::Widget>().downgrade(),
            load: Box::new(load),
        });
    }

    pub fn clear(&self) {
        self.pending.borrow_mut().clear();
    }

    /// Check after the current layout pass (new body, relayout).
    pub fn schedule(self: &Rc<Self>) {
        if self.pending.borrow().is_empty() || self.queued.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            if let Some(this) = weak.upgrade() {
                this.queued.set(false);
                this.check();
            }
        });
    }

    /// Request everything within one viewport above / below the visible
    /// part. Unallocated widgets wait for the next check.
    fn check(&self) {
        if self.pending.borrow().is_empty() {
            return;
        }
        let (Some(scrolled), Some(content)) = (self.scrolled.upgrade(), self.content.upgrade())
        else {
            return;
        };
        if !scrolled.is_mapped() {
            return;
        }
        let adj = scrolled.vadjustment();
        let page = adj.page_size();
        if page <= 0.0 {
            return;
        }
        let top = adj.value() - page;
        let bottom = adj.value() + 2.0 * page;
        let mut due = Vec::new();
        self.pending.borrow_mut().retain_mut(|p| {
            let Some(widget) = p.widget.upgrade() else {
                return false;
            };
            let Some(rect) = widget.compute_bounds(&content) else {
                return true;
            };
            if rect.width() <= 0.0 || !widget.is_mapped() {
                return true;
            }
            let (y0, y1) = (f64::from(rect.y()), f64::from(rect.y() + rect.height()));
            if y1 >= top && y0 <= bottom {
                // Taken out by value; the empty box left behind is dropped
                // with the entry.
                due.push(std::mem::replace(&mut p.load, Box::new(|_| {})));
                false
            } else {
                true
            }
        });
        if due.is_empty() {
            return;
        }
        let scale = dyn_pics::surface_scale(&scrolled);
        tracing::debug!(count = due.len(), "article lazy image requests");
        for load in due {
            load(scale);
        }
    }
}

// ---- widgets ----

/// A text / heading label and its two markups (theme switch re-sets one).
pub struct MarkupLabel {
    label: glib::WeakRef<gtk4::Label>,
    light: String,
    dark: String,
}

/// Re-set every label's markup for the new mode (no widget is rebuilt).
pub fn restyle(labels: &[MarkupLabel], dark: bool) {
    for item in labels {
        if let Some(label) = item.label.upgrade() {
            label.set_markup(if dark { &item.dark } else { &item.light });
        }
    }
}

/// Whether a single body picture has enough known logical area to display the
/// 32 px static placeholder icon without clipping (excludes thin divider images
/// such as 520 × 2 cut-offs and unknown-dimension 16 px strips).
pub fn single_pic_shows_placeholder(w: u32, h: u32) -> bool {
    if w == 0 || h == 0 {
        return false;
    }
    let natural = i32::try_from(w)
        .unwrap_or(i32::MAX)
        .min(dyn_pics::COLUMN_MAX_WIDTH);
    let est_h = (f64::from(natural) * f64::from(h) / f64::from(w)).round() as i32;
    natural >= 48 && est_h >= 48
}

/// Build one single article picture (body image or top banner): 10 px rounded
/// corners, static 32 px centred placeholder icon that hides once the texture
/// lands, hover opacity dim (no CSS transition), click → `on_open`, and
/// viewport-lazy loading.
pub fn build_single_pic(
    pic: &DynPic,
    cache: &Rc<CoverCache>,
    generation: &Rc<Cell<u32>>,
    lazy: &Rc<LazyLoads>,
    on_open: dyn_pics::OpenFn,
) -> gtk4::Overlay {
    let (w, h) = (pic.width, pic.height);
    let ratio = if w > 0 && h > 0 {
        f64::from(w) / f64::from(h)
    } else {
        0.0
    };
    let natural = i32::try_from(w)
        .unwrap_or(0)
        .min(dyn_pics::COLUMN_MAX_WIDTH);
    let tile = PicTile::plain(ratio, natural, 0, PIC_RADIUS);
    tile.add_css_class(theme::ARTICLE_PIC);
    tile.add_css_class(theme::ARTICLE_PIC_HOVER);

    let placeholder = gtk4::Image::builder()
        .icon_name(crate::icons::IMAGE)
        .pixel_size(32)
        .halign(gtk4::Align::Center)
        .valign(gtk4::Align::Center)
        .can_target(false)
        .visible(single_pic_shows_placeholder(w, h))
        .css_classes([theme::ARTICLE_PIC_PH])
        .build();

    let overlay = gtk4::Overlay::builder()
        .child(&tile)
        .overflow(gtk4::Overflow::Hidden)
        .halign(if natural > 0 {
            gtk4::Align::Center
        } else {
            gtk4::Align::Fill
        })
        .build();
    overlay.add_overlay(&placeholder);

    dyn_pics::hook_click(&tile, 0, &on_open);

    let built_gen = generation.get();
    let weak_tile = tile.downgrade();
    let weak_ph = placeholder.downgrade();
    let cache = Rc::downgrade(cache);
    let generation = Rc::downgrade(generation);
    let url = pic.url.clone();
    lazy.add(&tile, move |scale| {
        let (Some(tile), Some(cache)) = (weak_tile.upgrade(), cache.upgrade()) else {
            return;
        };
        let sized = if bili_api::is_gif_url(&url) {
            bili_api::image_url_width(&url, 0)
        } else {
            bili_api::image_url_width(&url, pic_request_width(scale, w, h))
        };
        tracing::debug!(
            suffix = if bili_api::is_gif_url(&sized) {
                "gif"
            } else {
                sized.rsplit_once('@').map_or("", |(_, s)| s)
            },
            "article image request"
        );
        dyn_pics::request_texture_then(&tile, &cache, &generation, built_gen, &sized, move || {
            if let Some(ph) = weak_ph.upgrade() {
                ph.set_visible(false);
            }
        });
    });

    overlay
}

/// What the body needs from its page; every callback is weak on the page
/// side.
pub struct BodyCtx {
    pub client: Client,
    pub cache: Rc<CoverCache>,
    pub generation: Rc<Cell<u32>>,
    pub lazy: Rc<LazyLoads>,
    /// A video / article link or card was activated.
    pub on_link: Rc<dyn Fn(LinkTarget)>,
    /// A body picture was clicked: index into the page's viewer list.
    pub on_open_pic: Rc<dyn Fn(usize)>,
    /// Optional tab-open hooks for embedded video cards.
    pub tab_open: Option<crate::tab_open::TabOpenHooks>,
}

pub struct RenderedBody {
    pub widget: gtk4::Box,
    /// Every body picture in reading order (the viewer's list after the
    /// pictures before the body).
    pub pics: Vec<DynPic>,
    pub labels: Vec<MarkupLabel>,
}

/// Build the body. `pic_offset` is the viewer index of the first body
/// picture (pictures shown before the body, e.g. the top image).
pub fn render(paras: &[ArticlePara], ctx: &BodyCtx, pic_offset: usize) -> RenderedBody {
    let mut b = Builder {
        ctx,
        built_gen: ctx.generation.get(),
        dark: libadwaita::StyleManager::default().is_dark(),
        pic_offset,
        in_quote: false,
        pics: Vec::new(),
        labels: Vec::new(),
    };
    let widget = b.body_paras(paras);
    RenderedBody {
        widget,
        pics: b.pics,
        labels: b.labels,
    }
}

#[derive(Clone, Copy)]
enum ParaKind {
    Heading1,
    Heading23,
    Other,
}

fn para_kind(para: &ArticlePara) -> ParaKind {
    match para {
        ArticlePara::Heading { level: 0 | 1, .. } => ParaKind::Heading1,
        ArticlePara::Heading { .. } => ParaKind::Heading23,
        _ => ParaKind::Other,
    }
}

struct Builder<'a> {
    ctx: &'a BodyCtx,
    built_gen: u32,
    dark: bool,
    pic_offset: usize,
    in_quote: bool,
    pics: Vec<DynPic>,
    labels: Vec<MarkupLabel>,
}

impl Builder<'_> {
    /// Top-level paragraphs with exact reading-rhythm spacing:
    /// body 16, H1 top 32 / bottom 12, H2/H3 top 24 / bottom 8.
    fn body_paras(&mut self, paras: &[ArticlePara]) -> gtk4::Box {
        let column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        let mut prev: Option<ParaKind> = None;
        for para in paras {
            let Some(widget) = self.para(para) else {
                continue;
            };
            let kind = para_kind(para);
            if let Some(prev_kind) = prev {
                let top = match (kind, prev_kind) {
                    (ParaKind::Heading1, _) => 32,
                    (ParaKind::Heading23, _) => 24,
                    (ParaKind::Other, ParaKind::Heading1) => 12,
                    (ParaKind::Other, ParaKind::Heading23) => 8,
                    (ParaKind::Other, ParaKind::Other) => 16,
                };
                widget.set_margin_top(top);
            }
            prev = Some(kind);
            column.append(&widget);
        }
        column
    }

    fn paras(&mut self, paras: &[ArticlePara], spacing: i32) -> gtk4::Box {
        let column = gtk4::Box::new(gtk4::Orientation::Vertical, spacing);
        for para in paras {
            if let Some(widget) = self.para(para) {
                column.append(&widget);
            }
        }
        column
    }

    fn para(&mut self, para: &ArticlePara) -> Option<gtk4::Widget> {
        match para {
            ArticlePara::Text {
                nodes,
                align,
                indent,
            } => {
                if nodes.is_empty() {
                    return None;
                }
                let widget = if is_display_formula(nodes) {
                    self.formulas(nodes)
                } else {
                    self.text_label(nodes, None, *align).upcast()
                };
                widget.set_margin_start(i32::from(*indent) * INDENT_PX);
                Some(widget)
            }
            ArticlePara::Heading {
                level,
                nodes,
                align,
            } => {
                if nodes.is_empty() {
                    return None;
                }
                let label = self.text_label(nodes, Some(*level), *align);
                Some(label.upcast())
            }
            ArticlePara::Pics { pics, gallery } => self.pics_para(pics, *gallery),
            ArticlePara::Line { pic } => Some(self.line(pic.as_ref())),
            ArticlePara::Quote(children) => {
                let prev = self.in_quote;
                self.in_quote = true;
                let quote = self.paras(children, 8);
                self.in_quote = prev;
                quote.add_css_class(theme::ARTICLE_QUOTE);
                Some(quote.upcast())
            }
            ArticlePara::List {
                ordered,
                start,
                theme: list_theme,
                items,
            } => {
                let levels: Vec<u8> = items.iter().map(|i| i.level).collect();
                let markers = list_markers(*ordered, *start, *list_theme, &levels);
                let list = gtk4::Box::new(gtk4::Orientation::Vertical, 4);
                for (item, marker) in items.iter().zip(markers) {
                    let row = gtk4::Box::new(gtk4::Orientation::Horizontal, 6);
                    row.set_margin_start(i32::from(item.level.max(1) - 1) * INDENT_PX);
                    let mark = gtk4::Label::builder()
                        .label(marker)
                        .xalign(1.0)
                        .valign(gtk4::Align::Start)
                        .width_request(INDENT_PX)
                        .css_classes(["dim-label", theme::ARTICLE_BODY])
                        .build();
                    if self.in_quote {
                        mark.add_css_class(theme::ARTICLE_QUOTE_TEXT);
                    }
                    let content = self.paras(&item.paras, 6);
                    content.set_hexpand(true);
                    row.append(&mark);
                    row.append(&content);
                    list.append(&row);
                }
                Some(list.upcast())
            }
            ArticlePara::Card(card) => Some(self.card(card)),
            ArticlePara::Code { lang, content } => Some(code(lang, content)),
        }
    }

    fn text_label(
        &mut self,
        spans: &[ArticleSpan],
        heading: Option<u8>,
        align: Align,
    ) -> gtk4::Label {
        let (light, targets) = spans_markup(spans, false, heading);
        let (dark, _) = spans_markup(spans, true, heading);
        let label = gtk4::Label::builder()
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .selectable(true)
            .xalign(xalign(align))
            .justify(justify(align))
            .use_markup(true)
            .build();
        if let Some(level) = heading {
            label.add_css_class(heading_class(level));
        } else {
            label.add_css_class(theme::ARTICLE_BODY);
            if self.in_quote {
                label.add_css_class(theme::ARTICLE_QUOTE_TEXT);
            }
        }
        label.set_markup(if self.dark { &dark } else { &light });
        let targets: Rc<[LinkTarget]> = Rc::from(targets);
        let on_link = Rc::clone(&self.ctx.on_link);
        label.connect_activate_link(move |_, uri| {
            if let Some(target) = link_index(uri).and_then(|i| targets.get(i)) {
                on_link(target.clone());
            }
            glib::Propagation::Stop
        });
        self.labels.push(MarkupLabel {
            label: label.downgrade(),
            light,
            dark,
        });
        label
    }

    /// Formula-only paragraph: each formula centred as an image, LaTeX source
    /// until (or unless) the image decodes.
    fn formulas(&mut self, spans: &[ArticleSpan]) -> gtk4::Widget {
        let row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Vertical)
            .spacing(6)
            .halign(gtk4::Align::Center)
            .build();
        for span in spans {
            if let ArticleSpan::Formula { latex } = span {
                row.append(&self.formula(latex));
            }
        }
        row.upcast()
    }

    fn formula(&mut self, latex: &str) -> gtk4::Widget {
        let slot = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .halign(gtk4::Align::Center)
            .build();
        let source = gtk4::Label::builder()
            .label(latex)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .selectable(true)
            .xalign(0.5)
            .css_classes(["monospace"])
            .build();
        slot.append(&source);
        let url = bili_api::formula_image_url(latex);
        let client = self.ctx.client.clone();
        let generation = Rc::downgrade(&self.ctx.generation);
        let built_gen = self.built_gen;
        let weak = slot.downgrade();
        self.ctx.lazy.add(&slot, move |_scale| {
            glib::spawn_future_local(async move {
                let bytes = runtime::spawn(async move { client.fetch_image(&url).await }).await;
                let colored = bytes
                    .as_ref()
                    .ok()
                    .and_then(|res| res.as_ref().ok())
                    .is_some_and(|raw| is_colored_formula_svg(raw));
                let texture = decode_cover(bytes).await;
                if generation.upgrade().map(|g| g.get()) != Some(built_gen) {
                    return;
                }
                let Some(slot) = weak.upgrade() else {
                    return;
                };
                match texture {
                    Ok(texture) => apply_formula_picture(&slot, &texture, colored),
                    // The source label stays. Never log the URL: its
                    // query is the article text.
                    Err(_) => tracing::debug!("formula svg decode failed"),
                }
            });
        });
        slot.upcast()
    }

    /// Next viewer index for a body picture, and remember it.
    fn push_pic(&mut self, pic: &DynPic) -> usize {
        let index = self.pic_offset + self.pics.len();
        self.pics.push(pic.clone());
        index
    }

    fn lazy_tile(&self, tile: &PicTile, url_for_scale: dyn_pics::UrlFn) {
        let weak = tile.downgrade();
        let cache = Rc::downgrade(&self.ctx.cache);
        let generation = Rc::downgrade(&self.ctx.generation);
        let built_gen = self.built_gen;
        self.ctx.lazy.add(tile, move |scale| {
            let (Some(tile), Some(cache)) = (weak.upgrade(), cache.upgrade()) else {
                return;
            };
            let url = url_for_scale(scale);
            tracing::debug!(
                suffix = if bili_api::is_gif_url(&url) {
                    "gif"
                } else {
                    url.rsplit_once('@').map_or("", |(_, s)| s)
                },
                "article image request"
            );
            dyn_pics::request_texture(&tile, &cache, &generation, built_gen, &url);
        });
    }

    fn pics_para(&mut self, pics: &[ArticlePic], gallery: bool) -> Option<gtk4::Widget> {
        if pics.is_empty() {
            return None;
        }
        if gallery && pics.len() > 1 {
            let column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
            let base = self.pic_offset + self.pics.len();
            let dyn_list: Vec<DynPic> = pics.iter().map(|p| p.pic.clone()).collect();
            self.pics.extend(dyn_list.iter().cloned());
            let on_open = Rc::clone(&self.ctx.on_open_pic);
            let open: dyn_pics::OpenFn = Rc::new(move |i| on_open(base + i));
            let mut load = |tile: &PicTile, url: dyn_pics::UrlFn| self.lazy_tile(tile, url);
            let cols = gallery_columns(pics.len());
            let grid =
                dyn_pics::grid_with_options(&dyn_list, cols, GALLERY_RADIUS, &open, &mut load);
            grid.add_css_class(theme::ARTICLE_GALLERY);
            column.append(&grid);
            let captions = dedup(pics.iter().map(|p| p.caption.as_str()));
            let warnings = dedup(pics.iter().map(|p| p.warning.as_str()));
            append_notes(&column, &captions.join(" · "), &warnings.join(" · "));
            Some(column.upcast())
        } else {
            let column = gtk4::Box::new(gtk4::Orientation::Vertical, 12);
            for pic in pics {
                column.append(&self.single_pic(pic));
            }
            Some(column.upcast())
        }
    }

    fn single_pic(&mut self, pic: &ArticlePic) -> gtk4::Widget {
        let index = self.push_pic(&pic.pic);
        let on_open = Rc::clone(&self.ctx.on_open_pic);
        let open: dyn_pics::OpenFn = Rc::new(move |_| on_open(index));
        let overlay = build_single_pic(
            &pic.pic,
            &self.ctx.cache,
            &self.ctx.generation,
            &self.ctx.lazy,
            open,
        );
        let column = gtk4::Box::new(gtk4::Orientation::Vertical, 0);
        column.append(&overlay);
        append_notes(&column, &pic.caption, &pic.warning);
        column.upcast()
    }

    fn line(&mut self, pic: Option<&DynPic>) -> gtk4::Widget {
        let Some(pic) = pic else {
            let rule = gtk4::Separator::new(gtk4::Orientation::Horizontal);
            rule.set_margin_top(6);
            rule.set_margin_bottom(6);
            return rule.upcast();
        };
        // Width unknown: the ratio comes from the texture; `height` caps it.
        let max_h = i32::try_from(pic.height).unwrap_or(16);
        let tile = PicTile::plain(0.0, 0, max_h, 0.0);
        let url = pic.url.clone();
        self.lazy_tile(
            &tile,
            Box::new(move |scale| {
                if bili_api::is_gif_url(&url) {
                    bili_api::image_url_width(&url, 0)
                } else {
                    bili_api::image_url_width(&url, dyn_pics::single_request_width(scale, 0))
                }
            }),
        );
        tile.upcast()
    }

    fn card(&mut self, card: &ArticleCard) -> gtk4::Widget {
        let (target, cover) = match card {
            ArticleCard::Video { bvid, cover, .. } => (
                (!bvid.is_empty()).then(|| LinkTarget::Video(VideoId::Bvid(bvid.clone()))),
                cover.as_str(),
            ),
            ArticleCard::Article { opus_id, cover, .. } => (
                (!opus_id.is_empty())
                    .then(|| LinkTarget::Article(ArticleRef::Opus(opus_id.clone()))),
                cover.as_deref().unwrap_or(""),
            ),
            ArticleCard::Other { text } => {
                let text = text.trim();
                let label = gtk4::Label::builder()
                    .label(if text.is_empty() {
                        "无法展示的卡片"
                    } else {
                        text
                    })
                    .wrap(true)
                    .wrap_mode(gtk4::pango::WrapMode::WordChar)
                    .xalign(0.0)
                    .css_classes(["dim-label"])
                    .build();
                return label.upcast();
            }
        };
        let on_activate = target.map(|target| {
            let on_link = Rc::clone(&self.ctx.on_link);
            Box::new(move || on_link(target.clone())) as Box<dyn Fn()>
        });
        let embed = ArticleEmbedCard::new(card, on_activate);
        if let Some(hooks) = &self.ctx.tab_open
            && let Some(spec) = crate::tab_open::spec_from_article_card(card)
        {
            crate::tab_open::attach_tab_open_widget(&embed, hooks.clone(), spec);
        }
        if !cover.is_empty() {
            let url = cover.to_owned();
            let weak_tile = embed.cover_tile().downgrade();
            let weak_embed = embed.downgrade();
            let cache = Rc::downgrade(&self.ctx.cache);
            let generation = Rc::downgrade(&self.ctx.generation);
            let built_gen = self.built_gen;
            self.ctx.lazy.add(embed.cover_tile(), move |scale| {
                let (Some(tile), Some(cache)) = (weak_tile.upgrade(), cache.upgrade()) else {
                    return;
                };
                let (w, h) = card_cover_px(scale);
                let sized = bili_api::cover_url(&url, w, h);
                tracing::debug!(
                    suffix = sized.rsplit_once('@').map_or("", |(_, s)| s),
                    "article image request"
                );
                dyn_pics::request_texture_then(
                    &tile,
                    &cache,
                    &generation,
                    built_gen,
                    &sized,
                    move || {
                        if let Some(embed) = weak_embed.upgrade() {
                            embed.hide_cover_placeholder();
                        }
                    },
                );
            });
        }
        embed.upcast()
    }
}

/// Replace the fallback LaTeX label inside a formula slot with the decoded
/// SVG picture, applying monochrome dark-mode inversion or the coloured
/// backing plate class.
pub(crate) fn apply_formula_picture(slot: &gtk4::Box, texture: &gtk4::gdk::Texture, colored: bool) {
    let picture = gtk4::Picture::builder()
        .paintable(texture)
        .can_shrink(true)
        .content_fit(gtk4::ContentFit::ScaleDown)
        .halign(gtk4::Align::Center)
        .build();
    if colored {
        slot.add_css_class(theme::ARTICLE_FORMULA_COLORED);
    } else {
        picture.add_css_class(theme::ARTICLE_FORMULA_INVERT);
    }
    while let Some(child) = slot.first_child() {
        slot.remove(&child);
    }
    slot.append(&picture);
}

fn dedup<'a>(texts: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    let mut out: Vec<&str> = Vec::new();
    for text in texts.map(str::trim).filter(|t| !t.is_empty()) {
        if !out.contains(&text) {
            out.push(text);
        }
    }
    out
}

/// Caption (8 px below image) and AI notice (with 12 px info icon) under a
/// picture block, each only when non-empty.
fn append_notes(column: &gtk4::Box, caption: &str, warning: &str) {
    let caption = caption.trim();
    if !caption.is_empty() {
        let label = gtk4::Label::builder()
            .label(caption)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .justify(gtk4::Justification::Center)
            .halign(gtk4::Align::Center)
            .margin_top(8)
            .css_classes(["caption", "dim-label"])
            .build();
        column.append(&label);
    }
    let warning = warning.trim();
    if !warning.is_empty() {
        let row = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .spacing(4)
            .halign(gtk4::Align::Center)
            .margin_top(if caption.is_empty() { 8 } else { 4 })
            .build();
        let icon = gtk4::Image::builder()
            .icon_name(crate::icons::INFO)
            .pixel_size(12)
            .valign(gtk4::Align::Center)
            .css_classes(["dim-label"])
            .build();
        let label = gtk4::Label::builder()
            .label(warning)
            .wrap(true)
            .wrap_mode(gtk4::pango::WrapMode::WordChar)
            .justify(gtk4::Justification::Center)
            .css_classes(["caption", "dim-label"])
            .build();
        row.append(&icon);
        row.append(&label);
        column.append(&row);
    }
}

fn code(lang: &str, content: &str) -> gtk4::Widget {
    let column = gtk4::Box::builder()
        .orientation(gtk4::Orientation::Vertical)
        .spacing(0)
        .overflow(gtk4::Overflow::Hidden)
        .css_classes([theme::ARTICLE_CODE])
        .build();
    let lang = lang.trim();
    if !lang.is_empty() && !lang.eq_ignore_ascii_case("plaintext") {
        let head = gtk4::Box::builder()
            .orientation(gtk4::Orientation::Horizontal)
            .css_classes([theme::ARTICLE_CODE_HEAD])
            .build();
        let tag = gtk4::Label::builder()
            .label(lang)
            .xalign(0.0)
            .valign(gtk4::Align::Center)
            .css_classes(["dim-label"])
            .build();
        head.append(&tag);
        column.append(&head);
    }
    let text = gtk4::Label::builder()
        .label(content.trim_end_matches('\n'))
        .selectable(true)
        .xalign(0.0)
        .css_classes(["monospace", theme::ARTICLE_CODE_BODY])
        .build();
    let scroll = gtk4::ScrolledWindow::builder()
        .hscrollbar_policy(gtk4::PolicyType::Automatic)
        .vscrollbar_policy(gtk4::PolicyType::Never)
        .propagate_natural_height(true)
        .child(&text)
        .build();
    claim_horizontal_scroll(&scroll);
    column.append(&scroll);
    column.upcast()
}

/// A horizontally scrolling block inside the vertically scrolling article
/// column. The built-in scroll controller of an overflowing
/// `ScrolledWindow` claims any event with a horizontal delta, swallowing
/// the vertical part of a slightly diagonal touchpad swipe; it is turned
/// off, and only horizontal-dominant scrolls (or Shift + wheel) are
/// handled here. Everything else bubbles to the article column.
fn claim_horizontal_scroll(scroll: &gtk4::ScrolledWindow) {
    let controllers = scroll.observe_controllers();
    for i in 0..controllers.n_items() {
        if let Some(builtin) = controllers
            .item(i)
            .and_downcast::<gtk4::EventControllerScroll>()
        {
            builtin.set_propagation_phase(gtk4::PropagationPhase::None);
        }
    }
    let controller = gtk4::EventControllerScroll::new(gtk4::EventControllerScrollFlags::BOTH_AXES);
    let weak = scroll.downgrade();
    controller.connect_scroll(move |controller, dx, dy| {
        let Some(scroll) = weak.upgrade() else {
            return glib::Propagation::Proceed;
        };
        let shifted = controller
            .current_event_state()
            .contains(gtk4::gdk::ModifierType::SHIFT_MASK);
        let (dx, dy) = if shifted { (dy, dx) } else { (dx, dy) };
        let adj = scroll.hadjustment();
        let overflows = adj.upper() - adj.lower() > adj.page_size();
        if dx.abs() <= dy.abs() || !overflows {
            return glib::Propagation::Proceed;
        }
        // GTK's wheel step for a scrolled window; touchpads report pixels.
        let step = if controller.unit() == gtk4::gdk::ScrollUnit::Wheel {
            adj.page_size().powf(2.0 / 3.0)
        } else {
            1.0
        };
        adj.set_value(adj.value() + dx * step);
        glib::Propagation::Stop
    });
    scroll.add_controller(controller);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(text: &str, style: WordStyle) -> ArticleSpan {
        ArticleSpan::Word {
            text: text.to_owned(),
            style,
        }
    }

    fn plain(text: &str) -> ArticleSpan {
        word(text, WordStyle::default())
    }

    fn rgba(r: u8, g: u8, b: u8, a: u8) -> Rgba {
        Rgba { r, g, b, a }
    }

    fn markup(spans: &[ArticleSpan]) -> String {
        spans_markup(spans, false, None).0
    }

    #[test]
    fn plain_text_is_escaped_with_controls_dropped() {
        assert_eq!(
            markup(&[plain("<a>&\"'\0x\n")]),
            "&lt;a&gt;&amp;&quot;&apos;x\n"
        );
    }

    #[test]
    fn styles_combine_in_one_span() {
        let style = WordStyle {
            bold: true,
            italic: true,
            strikethrough: true,
            underline: true,
            ..WordStyle::default()
        };
        assert_eq!(
            markup(&[word("x", style)]),
            "<span weight=\"bold\" style=\"italic\" strikethrough=\"true\" underline=\"single\">x</span>"
        );
        let bold = WordStyle {
            bold: true,
            ..WordStyle::default()
        };
        assert_eq!(
            markup(&[plain("a"), word("b", bold)]),
            "a<span weight=\"bold\">b</span>"
        );
    }

    #[test]
    fn font_levels_map_to_reading_base_sizes() {
        for (level, size) in [
            (FontLevel::Small, "87.5%"),
            (FontLevel::Large, "118.8%"),
            (FontLevel::XLarge, "137.5%"),
            (FontLevel::XxLarge, "137.5%"),
        ] {
            let style = WordStyle {
                font_level: level,
                ..WordStyle::default()
            };
            assert_eq!(
                markup(&[word("x", style)]),
                format!("<span size=\"{size}\">x</span>")
            );
        }
        assert_eq!(font_scale(FontLevel::Regular), 1.0);
    }

    #[test]
    fn headings_use_css_classes_and_ignore_font_level() {
        assert_eq!(heading_class(0), theme::ARTICLE_H1);
        assert_eq!(heading_class(1), theme::ARTICLE_H1);
        assert_eq!(heading_class(2), theme::ARTICLE_H2);
        assert_eq!(heading_class(3), theme::ARTICLE_H3);
        assert_eq!(heading_class(6), theme::ARTICLE_H3);

        let large = WordStyle {
            font_level: FontLevel::XxLarge,
            ..WordStyle::default()
        };
        for level in [1, 2, 3, 4] {
            let (out, _) = spans_markup(&[word("标题", large.clone())], false, Some(level));
            assert_eq!(out, "<span weight=\"bold\">标题</span>");
        }
    }

    #[test]
    fn official_author_colors_in_light_and_dark() {
        // Theme var with fallback + explicit dark_color (e.g. var(--Pi7, #D03171)).
        let themed = WordStyle {
            color: Some(AuthorColor::Theme {
                light: Some(rgba(0xd0, 0x31, 0x71, 255)),
                alpha: 255,
            }),
            dark_color: Some(rgba(0xe3, 0x8c, 0xaa, 255)),
            ..WordStyle::default()
        };
        assert_eq!(
            spans_markup(&[word("x", themed.clone())], false, None).0,
            "<span foreground=\"#d03171\">x</span>"
        );
        assert_eq!(
            spans_markup(&[word("x", themed)], true, None).0,
            "<span foreground=\"#e38caa\">x</span>"
        );

        // Theme var without dark_color: opaque → default dark fg (None);
        // translucent rgba(var(--Ga9_rgb), 0.6) → fgalpha only (no foreground).
        let themed_opaque_no_dark = WordStyle {
            color: Some(AuthorColor::Theme {
                light: Some(rgba(0x2f, 0x32, 0x38, 255)),
                alpha: 255,
            }),
            dark_color: None,
            ..WordStyle::default()
        };
        assert_eq!(
            pick_foreground(&themed_opaque_no_dark, false),
            Some(ResolvedFg {
                rgb: Some(rgba(0x2f, 0x32, 0x38, 255)),
                alpha: 255,
            })
        );
        assert_eq!(pick_foreground(&themed_opaque_no_dark, true), None);

        let themed_alpha = WordStyle {
            color: Some(AuthorColor::Theme {
                light: None,
                alpha: 153, // 0.6 * 255
            }),
            dark_color: None,
            ..WordStyle::default()
        };
        assert_eq!(
            spans_markup(&[word("x", themed_alpha.clone())], false, None).0,
            "<span fgalpha=\"60%\">x</span>"
        );
        assert_eq!(
            spans_markup(&[word("x", themed_alpha)], true, None).0,
            "<span fgalpha=\"60%\">x</span>"
        );

        // Theme rgb-var with alpha + dark_color keeps the lower alpha in dark mode.
        let themed_alpha_with_dark = WordStyle {
            color: Some(AuthorColor::Theme {
                light: None,
                alpha: 153,
            }),
            dark_color: Some(rgba(0xd0, 0xd3, 0xd7, 255)),
            ..WordStyle::default()
        };
        assert_eq!(
            spans_markup(&[word("x", themed_alpha_with_dark)], true, None).0,
            "<span foreground=\"#d0d3d7\" fgalpha=\"60%\">x</span>"
        );

        // Hardcoded dark hex without dark_color stays as-is (no luminance fallback).
        let dark_hex = rgba(0x1a, 0x23, 0x7e, 255);
        let literal = WordStyle {
            color: Some(AuthorColor::Literal(dark_hex)),
            dark_color: None,
            ..WordStyle::default()
        };
        assert_eq!(
            pick_foreground(&literal, true),
            Some(ResolvedFg {
                rgb: Some(dark_hex),
                alpha: 255,
            })
        );
        let black = rgba(0, 0, 0, 255);
        let literal_black = WordStyle {
            color: Some(AuthorColor::Literal(black)),
            dark_color: None,
            ..WordStyle::default()
        };
        assert_eq!(
            pick_foreground(&literal_black, true),
            Some(ResolvedFg {
                rgb: Some(black),
                alpha: 255,
            })
        );
        assert_eq!(
            pick_foreground(&literal_black, false),
            Some(ResolvedFg {
                rgb: Some(black),
                alpha: 255,
            })
        );
    }

    #[test]
    fn translucent_foreground_gets_fgalpha() {
        let style = WordStyle {
            color: Some(AuthorColor::Literal(rgba(0x10, 0x20, 0x30, 128))),
            ..WordStyle::default()
        };
        assert_eq!(
            markup(&[word("x", style)]),
            "<span foreground=\"#102030\" fgalpha=\"50%\">x</span>"
        );
    }

    #[test]
    fn highlighter_background_uses_dark_value_and_half_alpha() {
        let style = WordStyle {
            background: Some(rgba(0xff, 0xe0, 0x00, 255)),
            dark_background: Some(rgba(0x80, 0x60, 0x00, 255)),
            ..WordStyle::default()
        };
        assert_eq!(
            spans_markup(&[word("x", style.clone())], false, None).0,
            "<span background=\"#ffe000\" bgalpha=\"50%\">x</span>"
        );
        assert_eq!(
            spans_markup(&[word("x", style.clone())], true, None).0,
            "<span background=\"#806000\" bgalpha=\"50%\">x</span>"
        );
        let light_only = WordStyle {
            dark_background: None,
            ..style
        };
        assert_eq!(pick_background(&light_only, true), light_only.background);
    }

    #[test]
    fn links_index_their_targets_and_highlights_have_none() {
        let video = LinkTarget::Video(VideoId::Bvid("BV1xx411c7mD".into()));
        let article = LinkTarget::Article(ArticleRef::Cv(2));
        let spans = [
            ArticleSpan::Link {
                text: "#话题#".into(),
                target: None,
            },
            ArticleSpan::Link {
                text: "视频<1>".into(),
                target: Some(video.clone()),
            },
            plain(" "),
            ArticleSpan::Link {
                text: "cv2".into(),
                target: Some(article.clone()),
            },
        ];
        let (out, targets) = spans_markup(&spans, false, None);
        assert_eq!(
            out,
            "<a href=\"bilinux-article:-\">#话题#</a><a href=\"bilinux-article:0\">视频&lt;1&gt;</a> <a href=\"bilinux-article:1\">cv2</a>"
        );
        assert_eq!(targets, vec![video, article]);
        assert_eq!(link_index("bilinux-article:1"), Some(1));
        assert_eq!(link_index("bilinux-article:-"), None);
        assert_eq!(link_index("https://example.com/"), None);
        assert_eq!(link_index("bilinux-rich:0"), None);
    }

    #[test]
    fn formula_and_emoji_spans() {
        let spans = [
            plain("设 "),
            ArticleSpan::Formula {
                latex: "x<y & z".into(),
            },
            ArticleSpan::Emoji {
                text: "[doge]".into(),
            },
        ];
        assert_eq!(
            markup(&spans),
            "设 <span font_family=\"monospace\" size=\"87.5%\">x&lt;y &amp; z</span>[doge]"
        );
        assert!(!is_display_formula(&spans));
        assert!(is_display_formula(&[
            plain(" "),
            ArticleSpan::Formula { latex: "e".into() }
        ]));
        assert!(!is_display_formula(&[plain(" ")]));
    }

    #[test]
    fn colored_formula_svg_detection() {
        assert!(!is_colored_formula_svg(
            br##"<svg><g stroke="currentColor" fill="currentColor"><path d="M0 0"/></g></svg>"##
        ));
        assert!(!is_colored_formula_svg(
            br##"<svg><g fill="#000" stroke="none"><path fill="#222222" stroke="rgb(0, 0, 0)"/></g></svg>"##
        ));
        assert!(!is_colored_formula_svg(
            br##"<svg><g fill-opacity="0.5" stroke-width="2" fill="black"/></svg>"##
        ));
        assert!(is_colored_formula_svg(
            br##"<svg><g fill="currentColor"><g fill="red"><path/></g></g></svg>"##
        ));
        assert!(is_colored_formula_svg(
            br##"<svg><g fill="#d03171"><path/></g></svg>"##
        ));
        assert!(is_colored_formula_svg(
            br##"<svg><g style="color: #1e88e5; fill: currentColor"><path/></g></svg>"##
        ));
        assert!(is_colored_formula_svg(
            br##"<svg><g stroke='rgb(20, 180, 40)'><path/></g></svg>"##
        ));
        assert!(!is_colored_formula_svg(&[0xff, 0xfe]));
    }

    #[test]
    fn gallery_columns_follow_article_rule() {
        assert_eq!(gallery_columns(2), 3);
        assert_eq!(gallery_columns(3), 3);
        assert_eq!(gallery_columns(4), 2);
        assert_eq!(gallery_columns(6), 2);
        assert_eq!(gallery_columns(9), 2);
    }

    /// Every markup form must parse (a rejected markup leaves a label's
    /// previous text). Pango has no `<a>`, so links are stripped first.
    #[test]
    fn pango_accepts_every_form() {
        let style = WordStyle {
            bold: true,
            italic: true,
            strikethrough: true,
            underline: true,
            font_level: FontLevel::XLarge,
            font_size: 20,
            color: Some(AuthorColor::Literal(rgba(1, 2, 3, 100))),
            dark_color: None,
            background: Some(rgba(250, 240, 0, 200)),
            dark_background: None,
        };
        let spans = [
            word("a<&>'\"", style),
            word(
                "S",
                WordStyle {
                    font_level: FontLevel::Small,
                    color: Some(AuthorColor::Theme {
                        light: None,
                        alpha: 153,
                    }),
                    ..WordStyle::default()
                },
            ),
            word(
                "L",
                WordStyle {
                    font_level: FontLevel::Large,
                    color: Some(AuthorColor::Literal(rgba(0xd0, 0x31, 0x71, 255))),
                    dark_color: Some(rgba(0xff, 0x88, 0xaa, 255)),
                    ..WordStyle::default()
                },
            ),
            ArticleSpan::Formula {
                latex: "\\frac{a}{b}".into(),
            },
            ArticleSpan::Emoji {
                text: "[笑]".into(),
            },
        ];
        for dark in [false, true] {
            for heading in [None, Some(1), Some(3)] {
                let (out, _) = spans_markup(&spans, dark, heading);
                let (_, text, _) =
                    pango::parse_markup(&out, '\0').unwrap_or_else(|e| panic!("{out:?}: {e}"));
                assert_eq!(text.as_str(), "a<&>'\"SL\\frac{a}{b}[笑]");
            }
        }
    }

    #[test]
    fn list_markers_count_per_level() {
        assert_eq!(
            list_markers(true, 3, ListTheme::Default, &[1, 1, 2, 2, 1, 2]),
            ["3.", "4.", "a.", "b.", "5.", "a."]
        );
        assert_eq!(
            list_markers(false, 1, ListTheme::Default, &[1, 2, 3, 1]),
            ["•", "◦", "▪", "•"]
        );
        assert_eq!(
            list_markers(true, 1, ListTheme::RomanNum, &[1, 1, 1, 1]),
            ["i.", "ii.", "iii.", "iv."]
        );
        assert_eq!(
            list_markers(true, 0, ListTheme::LowerLetter, &[1, 1]),
            ["a.", "b."],
            "start 0 counts from 1"
        );
        assert_eq!(
            list_markers(false, 1, ListTheme::Square, &[1, 3]),
            ["▪", "▪"]
        );
        assert_eq!(
            list_markers(true, 1, ListTheme::ArabicNum, &[0, 1]),
            ["1.", "2."],
            "level 0 is level 1"
        );
    }

    #[test]
    fn letters_and_roman() {
        assert_eq!(letters(1), "a");
        assert_eq!(letters(26), "z");
        assert_eq!(letters(27), "aa");
        assert_eq!(roman(9), "ix");
        assert_eq!(roman(14), "xiv");
        assert_eq!(roman(1994), "mcmxciv");
        assert_eq!(roman(4000), "4000");
    }

    #[test]
    fn pic_width_keeps_column_rule_and_height_cap() {
        assert_eq!(pic_request_width(1.0, 0, 0), 720);
        assert_eq!(pic_request_width(2.0, 1000, 500), 1000);
        assert_eq!(pic_request_width(2.0, 520, 2), 520, "thin divider");
        // 1000×40000 long picture: 16000 × 1000 / 40000 = 400.
        assert_eq!(pic_request_width(2.0, 1000, 40000), 400);
        assert_eq!(pic_request_width(1.0, 1, 100_000), 1, "never 0 (original)");
    }

    #[test]
    fn single_pic_placeholder_skips_thin_dividers_and_unknown_sizes() {
        assert!(single_pic_shows_placeholder(1200, 675));
        assert!(single_pic_shows_placeholder(1000, 500));
        assert!(single_pic_shows_placeholder(48, 48));
        assert!(!single_pic_shows_placeholder(520, 2));
        assert!(!single_pic_shows_placeholder(1200, 20));
        assert!(!single_pic_shows_placeholder(32, 32));
        assert!(!single_pic_shows_placeholder(0, 0));
        assert!(!single_pic_shows_placeholder(800, 0));
    }

    #[test]
    fn card_cover_px_rounds_up() {
        assert_eq!(card_cover_px(1.0), (240, 150));
        assert_eq!(card_cover_px(1.25), (240, 150));
        assert_eq!(card_cover_px(1.5), (300, 188));
        assert_eq!(card_cover_px(2.0), (420, 263));
    }
}
