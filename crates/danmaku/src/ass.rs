//! ASS document from [`crate::Placed`] comments.

use crate::layout::{BorderStyle, LayoutConfig, Placed, font_size, line_height};
use crate::{Kind, OWN_BORDER_RGB};

/// `PlayResX/Y` ASS with a single style. No `\blur` or `\t`. Each own
/// comment ([`Placed::own`]) is followed by a frame event: the same start,
/// end and `\move` / `\pos`, a `\p1` rectangle of the comment's width and
/// line height with a transparent fill and a 1-pixel border in
/// [`OWN_BORDER_RGB`].
pub fn render(placed: &[Placed], cfg: &LayoutConfig) -> String {
    let (outline, shadow) = border_values(cfg);
    let bold = if cfg.bold { -1 } else { 0 };
    let alpha = ass_alpha(cfg.opacity);
    let fs = cfg.base_fs.round().clamp(1.0, 999.0) as i32;
    let play_w = cfg.play_w.round() as i32;
    let play_h = cfg.play_h.round() as i32;
    let mut out = String::with_capacity(256 + placed.len() * 96);
    out.push_str("[Script Info]\n");
    out.push_str("Title: bilinux danmaku\n");
    out.push_str("ScriptType: v4.00+\n");
    out.push_str(&format!("PlayResX: {play_w}\nPlayResY: {play_h}\n"));
    out.push_str("WrapStyle: 2\n");
    out.push_str("ScaledBorderAndShadow: yes\n\n");
    out.push_str("[V4+ Styles]\n");
    out.push_str(
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, \
         OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, \
         ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, \
         Alignment, MarginL, MarginR, MarginV, Encoding\n",
    );
    out.push_str(&format!(
        "Style: Default,sans,{fs},&H{alpha:02X}FFFFFF,&H000000FF,&H00000000,&H00000000,\
         {bold},0,0,0,100,100,0,0,1,{outline:.2},{shadow},7,0,0,0,1\n\n"
    ));
    out.push_str("[Events]\n");
    out.push_str(
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n",
    );
    for p in placed {
        let start = ass_time(p.time_ms);
        let end = ass_time(p.time_ms.saturating_add(p.duration_ms));
        let tags = event_tags(p, cfg, alpha);
        let text = escape(&p.text);
        out.push_str(&format!(
            "Dialogue: 0,{start},{end},Default,,0,0,0,,{tags}{text}\n"
        ));
        if p.own {
            let frame = frame_drawing(p, cfg, alpha);
            out.push_str(&format!(
                "Dialogue: 1,{start},{end},Default,,0,0,0,,{frame}\n"
            ));
        }
    }
    out
}

/// Override tags + drawing for an own comment's frame: positioned like the
/// text (same alignment), fill alpha `FF`, border colour [`OWN_BORDER_RGB`].
/// The path is the text box itself: with a transparent fill libass
/// subtracts the shape from its border, so `\bord1` lands entirely
/// outside the path (measured 2026-11-24 with mpv `--vo=image`: a
/// `m 0 0 l 40 0 40 20 0 20` shape at `\pos(50,30)` covers columns
/// 50..=89 and its ring is columns 49 and 90, rows 29 and 50) — the same
/// "one pixel just outside the box" as the bitmap and dm-compose paths.
fn frame_drawing(p: &Placed, cfg: &LayoutConfig, alpha: u8) -> String {
    let w = p.width.round().max(1.0) as i32;
    let h = line_height(p.fs, cfg) as i32;
    let pos = position_tags(p, cfg);
    let border = ass_bgr(OWN_BORDER_RGB);
    format!(
        "{{{pos}\\p1\\bord1\\shad0\\1a&HFF&\\3c{border}\\3a&H{alpha:02X}&}}\
         m 0 0 l {w} 0 {w} {h} 0 {h}{{\\p0}}"
    )
}

/// `\\move` for scroll, `\\an8\\pos` / `\\an2\\pos` for top / bottom.
fn position_tags(p: &Placed, cfg: &LayoutConfig) -> String {
    let y = p.y.round() as i32;
    match p.kind {
        Kind::Scroll => {
            let x0 = cfg.play_w.round() as i32;
            let x1 = -p.width.round() as i32;
            format!("\\move({x0},{y},{x1},{y})")
        }
        Kind::Top => {
            let x = (cfg.play_w / 2.0).round() as i32;
            format!("\\an8\\pos({x},{y})")
        }
        Kind::Bottom => {
            let x = (cfg.play_w / 2.0).round() as i32;
            format!("\\an2\\pos({x},{y})")
        }
    }
}

/// `(outline, shadow)` in PlayRes pixels, as written into the Style line.
pub fn border_values(cfg: &LayoutConfig) -> (f64, f64) {
    let base = (cfg.base_fs / 25.0).max(1.0);
    match cfg.border {
        BorderStyle::Outline => (base, 0.0),
        BorderStyle::Heavy => (base * 2.0, 0.0),
        BorderStyle::Shadow => (0.0, base),
    }
}

fn event_tags(p: &Placed, cfg: &LayoutConfig, alpha: u8) -> String {
    let color = ass_bgr(p.color);
    let mut tags = String::from("{");
    tags.push_str(&position_tags(p, cfg));
    tags.push_str(&format!("\\c{color}\\alpha&H{alpha:02X}&"));
    let style_fs = font_size(25, cfg);
    if (p.fs - style_fs).abs() >= 1.0 {
        tags.push_str(&format!("\\fs{:.0}", p.fs.round()));
    }
    tags.push('}');
    tags
}

fn ass_alpha(opacity: f64) -> u8 {
    ((1.0 - opacity.clamp(0.0, 1.0)) * 255.0).round() as u8
}

fn ass_bgr(rgb: u32) -> String {
    let r = (rgb >> 16) & 0xff;
    let g = (rgb >> 8) & 0xff;
    let b = rgb & 0xff;
    format!("&H{b:02X}{g:02X}{r:02X}")
}

fn ass_time(ms: u32) -> String {
    let cs = ms / 10;
    let h = cs / 360_000;
    let m = (cs / 6_000) % 60;
    let s = (cs / 100) % 60;
    let c = cs % 100;
    format!("{h}:{m:02}:{s:02}.{c:02}")
}

fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            // libass does not treat `\\` as an escape, so a following `N`/`n`/`h`
            // would still become a linebreak or hard space. WORD JOINER breaks the tag.
            '\\' => {
                out.push('\\');
                out.push('\u{2060}');
            }
            '{' => out.push_str("\\{"),
            '}' => out.push_str("\\}"),
            '\n' | '\r' => out.push_str("\\N"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{LayoutConfig, TextMeasure, layout};
    use crate::{Danmaku, Kind};

    struct Unit;

    impl TextMeasure for Unit {
        fn width(&self, text: &str, size_px: f64, _bold: bool) -> f64 {
            text.chars().count() as f64 * size_px
        }
    }

    fn style_line(ass: &str) -> &str {
        ass.lines().find(|l| l.starts_with("Style: ")).unwrap_or("")
    }

    fn item(id: u64, kind: Kind, text: &str) -> Danmaku {
        Danmaku {
            id,
            time_ms: 1_230,
            kind,
            color: 0x00ff_6699,
            size: 25,
            text: text.to_owned(),
            weight: 0,
            mid_hash: String::new(),
            own: false,
            rich: None,
        }
    }

    #[test]
    fn header_and_escape_and_move_pos() {
        let cfg = LayoutConfig::default();
        let items = [
            item(1, Kind::Scroll, r"a{b}\c"),
            item(2, Kind::Top, "top\nline"),
            item(3, Kind::Bottom, "bot"),
            item(4, Kind::Scroll, r"\n\N\h"),
        ];
        let placed = layout(&items, &Unit, &cfg);
        let ass = render(&placed, &cfg);
        assert!(ass.contains("PlayResX: 1920"));
        assert!(ass.contains("PlayResY: 1080"));
        assert!(ass.contains("ScaledBorderAndShadow: yes"));
        assert!(ass.contains("Shadow, Alignment"));
        assert!(ass.contains(",0,7,0,0,0,1")); // Alignment 7, Shadow 0 (style tail)
        assert!(ass.contains(r"\move("), "{ass}");
        assert!(ass.contains(r"\an8\pos("), "{ass}");
        assert!(ass.contains(r"\an2\pos("), "{ass}");
        assert!(ass.contains("a\\{b\\}\\\u{2060}c"), "{ass}");
        assert!(ass.contains(r"top\Nline"), "{ass}");
        assert!(
            ass.contains("\\\u{2060}n\\\u{2060}N\\\u{2060}h"),
            "user \\n/\\N/\\h must not become libass tags: {ass}"
        );
        assert!(
            !ass.contains("\\\\c"),
            "backslash must not be doubled: {ass}"
        );
        assert!(!ass.contains(r"\blur"), "{ass}");
        assert!(!ass.contains(r"\t("), "{ass}");
        assert!(ass.contains("0:00:01.23"), "{ass}");
    }

    #[test]
    fn opacity_becomes_ass_alpha() {
        let cfg = LayoutConfig {
            opacity: 0.75,
            ..LayoutConfig::default()
        };
        let placed = layout(&[item(1, Kind::Scroll, "x")], &Unit, &cfg);
        let ass = render(&placed, &cfg);
        // 1-0.75 = 0.25 → 64 = 0x40
        assert!(ass.contains(r"\alpha&H40&"), "{ass}");
    }

    #[test]
    fn border_outline_style_line() {
        let cfg = LayoutConfig {
            border: BorderStyle::Outline,
            ..LayoutConfig::default()
        };
        let placed = layout(&[item(1, Kind::Scroll, "x")], &Unit, &cfg);
        let ass = render(&placed, &cfg);
        let line = style_line(&ass);
        // Bold=0, BorderStyle=1, Outline=max(36/25,1)=1.44, Shadow=0
        assert!(line.contains(",0,0,0,0,100,100,0,0,1,1.44,0,7,"), "{line}");
    }

    #[test]
    fn border_heavy_style_line() {
        let cfg = LayoutConfig {
            border: BorderStyle::Heavy,
            ..LayoutConfig::default()
        };
        let placed = layout(&[item(1, Kind::Scroll, "x")], &Unit, &cfg);
        let ass = render(&placed, &cfg);
        let line = style_line(&ass);
        assert!(line.contains(",0,0,0,0,100,100,0,0,1,2.88,0,7,"), "{line}");
    }

    #[test]
    fn border_shadow_style_line() {
        let cfg = LayoutConfig {
            border: BorderStyle::Shadow,
            ..LayoutConfig::default()
        };
        let placed = layout(&[item(1, Kind::Scroll, "x")], &Unit, &cfg);
        let ass = render(&placed, &cfg);
        let line = style_line(&ass);
        assert!(
            line.contains(",0,0,0,0,100,100,0,0,1,0.00,1.44,7,"),
            "{line}"
        );
    }

    #[test]
    fn bold_style_column_is_minus_one() {
        let cfg = LayoutConfig {
            bold: true,
            ..LayoutConfig::default()
        };
        let placed = layout(&[item(1, Kind::Scroll, "x")], &Unit, &cfg);
        let ass = render(&placed, &cfg);
        let line = style_line(&ass);
        assert!(line.contains(",-1,0,0,0,100,100,0,0,1,1.44,0,7,"), "{line}");
    }

    #[test]
    fn default_matches_m3_byte_for_byte() {
        let cfg = LayoutConfig::default();
        let items = [item(1, Kind::Scroll, "x")];
        let placed = layout(&items, &Unit, &cfg);
        let ass = render(&placed, &cfg);
        let expected = "\
[Script Info]\n\
Title: bilinux danmaku\n\
ScriptType: v4.00+\n\
PlayResX: 1920\n\
PlayResY: 1080\n\
WrapStyle: 2\n\
ScaledBorderAndShadow: yes\n\
\n\
[V4+ Styles]\n\
Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\n\
Style: Default,sans,36,&H40FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,1.44,0,7,0,0,0,1\n\
\n\
[Events]\n\
Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
Dialogue: 0,0:00:01.23,0:00:07.23,Default,,0,0,0,,{\\move(1920,0,-36,0)\\c&H9966FF\\alpha&H40&}x\n";
        assert_eq!(ass, expected);
    }

    #[test]
    fn own_comment_gets_a_frame_event_and_others_are_unchanged() {
        let cfg = LayoutConfig::default();
        let plain = [
            item(1, Kind::Scroll, "x"),
            item(2, Kind::Top, "t"),
            item(3, Kind::Bottom, "b"),
        ];
        let base = render(&layout(&plain, &Unit, &cfg), &cfg);
        assert!(!base.contains(r"\p1"), "{base}");

        let mut flagged = plain.clone();
        for d in &mut flagged {
            d.own = true;
        }
        let ass = render(&layout(&flagged, &Unit, &cfg), &cfg);
        let lines: Vec<&str> = ass.lines().collect();
        let base_lines: Vec<&str> = base.lines().collect();
        // Every original line is still there, in order; frames follow their text.
        let without_frames: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|l| !l.starts_with("Dialogue: 1,"))
            .collect();
        assert_eq!(without_frames, base_lines);
        let frames: Vec<&str> = lines
            .iter()
            .copied()
            .filter(|l| l.starts_with("Dialogue: 1,"))
            .collect();
        assert_eq!(frames.len(), 3);
        assert_eq!(
            frames[0],
            "Dialogue: 1,0:00:01.23,0:00:07.23,Default,,0,0,0,,\
             {\\move(1920,0,-36,0)\\p1\\bord1\\shad0\\1a&HFF&\\3c&HFFCC66\\3a&H40&}\
             m 0 0 l 36 0 36 42 0 42{\\p0}"
        );
        assert!(frames[1].contains(r"\an8\pos(960,0)\p1"), "{}", frames[1]);
        assert!(frames[2].contains(r"\an2\pos("), "{}", frames[2]);
        let layers: Vec<&str> = lines
            .iter()
            .filter_map(|l| l.strip_prefix("Dialogue: "))
            .map(|l| &l[..1])
            .collect();
        assert_eq!(
            layers,
            ["0", "1", "0", "1", "0", "1"],
            "frame after its text"
        );
    }
}
