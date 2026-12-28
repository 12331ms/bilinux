//! Dynamic body rich-text nodes to the spans the shared rich-text widget
//! (`widgets::reply_text::ReplyText`) shows, the body's copy text, and the
//! markup escaping the article renderer uses. Pure, no GTK, so it stays
//! unit-testable without a display.

use bili_api::{ReplySpan, RichKind, RichNode};

/// Prefix of a video link's title (comments get it from the API layer).
pub const VIDEO_PREFIX: &str = "▶ ";

/// Display spans for `nodes`: text as text, emoji as images (text when the
/// node has no image), @ as a mention (`@` and trailing whitespace split
/// off), video nodes as「▶ 标题」, every other highlight as a link (only
/// colored when it has no target).
pub fn to_spans(nodes: &[RichNode]) -> Vec<ReplySpan> {
    let mut out = Vec::with_capacity(nodes.len());
    for node in nodes {
        match node {
            RichNode::Text(text) => out.push(ReplySpan::Text(text.clone())),
            RichNode::Emoji {
                text,
                url,
                anim_url,
                large,
            } => out.push(ReplySpan::Emote {
                name: text.clone(),
                url: url.clone(),
                anim_url: anim_url.clone(),
                large: *large,
            }),
            RichNode::Highlight {
                kind: RichKind::Mention(mid),
                text,
                target,
                ..
            } => {
                let trimmed = text.trim_end();
                match trimmed.strip_prefix('@').filter(|n| !n.is_empty()) {
                    Some(name) => {
                        out.push(ReplySpan::Mention {
                            name: name.to_owned(),
                            mid: (*mid).max(0),
                        });
                        let tail = &text[trimmed.len()..];
                        if !tail.is_empty() {
                            out.push(ReplySpan::Text(tail.to_owned()));
                        }
                    }
                    None => out.push(ReplySpan::Link {
                        text: text.clone(),
                        target: target.clone(),
                    }),
                }
            }
            RichNode::Highlight {
                kind: RichKind::Video,
                text,
                target,
                ..
            } => out.push(ReplySpan::Link {
                text: format!("{VIDEO_PREFIX}{text}"),
                target: target.clone(),
            }),
            RichNode::Highlight { text, target, .. } => out.push(ReplySpan::Link {
                text: text.clone(),
                target: target.clone(),
            }),
        }
    }
    out
}

/// The body as source text for copying: highlights by their original text
/// (a video node gives its URL, not its title), emoji as `[名字]`.
pub fn copy_text(nodes: &[RichNode]) -> String {
    let mut out = String::new();
    for node in nodes {
        match node {
            RichNode::Text(text) | RichNode::Emoji { text, .. } => out.push_str(text),
            RichNode::Highlight { text, orig, .. } => {
                out.push_str(if orig.is_empty() { text } else { orig });
            }
        }
    }
    out
}

/// Escapes the five markup characters. Control characters other than
/// whitespace are dropped: a NUL would cut the string at the C boundary.
pub(crate) fn push_escaped(out: &mut String, text: &str) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\n' | '\t' | '\r' => out.push(c),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bili_api::RichTarget;

    fn highlight(kind: RichKind, text: &str, target: Option<RichTarget>) -> RichNode {
        RichNode::Highlight {
            kind,
            text: text.to_owned(),
            orig: text.to_owned(),
            target,
        }
    }

    fn escaped(text: &str) -> String {
        let mut out = String::new();
        push_escaped(&mut out, text);
        out
    }

    #[test]
    fn mention_splits_at_sign_and_trailing_space() {
        let user = Some(RichTarget::User(30003));
        assert_eq!(
            to_spans(&[highlight(RichKind::Mention(30003), "@甲 ", user.clone())]),
            vec![
                ReplySpan::Mention {
                    name: "甲".into(),
                    mid: 30003
                },
                ReplySpan::Text(" ".into()),
            ]
        );
        assert_eq!(
            to_spans(&[highlight(RichKind::Mention(0), "@乙", None)]),
            vec![ReplySpan::Mention {
                name: "乙".into(),
                mid: 0
            }]
        );
        // No leading @: shown as is (a link to the user).
        assert_eq!(
            to_spans(&[highlight(RichKind::Mention(5), "丙", user.clone())]),
            vec![ReplySpan::Link {
                text: "丙".into(),
                target: user
            }]
        );
    }

    #[test]
    fn video_gets_the_play_prefix_and_others_keep_text() {
        let video = Some(RichTarget::Url("https://www.bilibili.com/video/BV1".into()));
        let search = Some(RichTarget::Search("话题".into()));
        assert_eq!(
            to_spans(&[
                highlight(RichKind::Video, "标题", video.clone()),
                highlight(RichKind::Topic, "#话题#", search.clone()),
                highlight(RichKind::Other, "投票", None),
            ]),
            vec![
                ReplySpan::Link {
                    text: "▶ 标题".into(),
                    target: video
                },
                ReplySpan::Link {
                    text: "#话题#".into(),
                    target: search
                },
                ReplySpan::Link {
                    text: "投票".into(),
                    target: None
                },
            ]
        );
    }

    #[test]
    fn emoji_becomes_an_emote_with_text_fallback() {
        let spans = to_spans(&[
            RichNode::Emoji {
                text: "[doge]".into(),
                url: "https://i0.hdslb.com/bfs/emote/d.png".into(),
                anim_url: Some("https://i0.hdslb.com/bfs/emote/d.webp".into()),
                large: true,
            },
            RichNode::Emoji {
                text: "[笑]".into(),
                url: String::new(),
                anim_url: None,
                large: false,
            },
            RichNode::Text("文字".into()),
        ]);
        assert_eq!(
            spans,
            vec![
                ReplySpan::Emote {
                    name: "[doge]".into(),
                    url: "https://i0.hdslb.com/bfs/emote/d.png".into(),
                    anim_url: Some("https://i0.hdslb.com/bfs/emote/d.webp".into()),
                    large: true
                },
                // An empty URL makes `ReplyText` show the name.
                ReplySpan::Emote {
                    name: "[笑]".into(),
                    url: String::new(),
                    anim_url: None,
                    large: false
                },
                ReplySpan::Text("文字".into()),
            ]
        );
    }

    #[test]
    fn copy_text_uses_original_text() {
        let nodes = [
            RichNode::Text("看".into()),
            RichNode::Highlight {
                kind: RichKind::Video,
                text: "标题".into(),
                orig: "https://b23.tv/x".into(),
                target: None,
            },
            RichNode::Emoji {
                text: "[doge]".into(),
                url: "u".into(),
                anim_url: None,
                large: false,
            },
            RichNode::Highlight {
                kind: RichKind::Topic,
                text: "#t#".into(),
                orig: String::new(),
                target: None,
            },
        ];
        assert_eq!(copy_text(&nodes), "看https://b23.tv/x[doge]#t#");
    }

    #[test]
    fn escapes_all_markup_characters_once() {
        assert_eq!(
            escaped("<b>&\"'</b>"),
            "&lt;b&gt;&amp;&quot;&apos;&lt;/b&gt;"
        );
        assert_eq!(escaped("&amp;"), "&amp;amp;", "the source text is literal");
    }

    #[test]
    fn whitespace_is_kept_and_other_controls_dropped() {
        assert_eq!(escaped("一\n二\t三\r\0四\u{1}"), "一\n二\t三\r四");
    }

    /// Text a server could send that is hostile to the markup parser, with
    /// what the parser must give back.
    const HOSTILE: &[(&str, &str)] = &[
        ("", ""),
        ("<", "<"),
        ("</a>", "</a>"),
        ("<markup>", "<markup>"),
        ("&", "&"),
        ("&amp;", "&amp;"),
        ("&#x1;", "&#x1;"),
        ("&bogus;", "&bogus;"),
        ("<![CDATA[x]]>", "<![CDATA[x]]>"),
        ("<!-- x -->", "<!-- x -->"),
        ("\"'", "\"'"),
        ("a\0b\u{1}c\u{7f}d\u{85}e", "abcde"),
        ("一\n二\t三", "一\n二\t三"),
        ("a\r\nb\rc", "a\nb\nc"),
        ("\u{fffe}\u{ffff}\u{10ffff}", "\u{fffe}\u{ffff}\u{10ffff}"),
        ("\u{200d}\u{202e}\u{2028}", "\u{200d}\u{202e}\u{2028}"),
    ];

    /// Against the real parser, not a copy of its rules.
    #[test]
    fn pango_parses_escaped_text_back_to_the_source() {
        for (input, expected) in HOSTILE {
            let markup = escaped(input);
            let (_, text, _) = pango::parse_markup(&markup, '\0')
                .unwrap_or_else(|e| panic!("{input:?} -> {markup:?}: {e}"));
            assert_eq!(text.as_str(), *expected, "{input:?}");
        }
    }
}
