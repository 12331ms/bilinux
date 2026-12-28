//! Block rules for VOD danmaku, applied before layout. Pure logic: no I/O,
//! no GTK.
//!
//! Matching follows the web player (`judgeWord` / `isBlockDanmaku`):
//! keywords are case-insensitive substrings; a regex rule is `/body/flags`
//! (flags limited to `i`, `m`, `g`) or else the whole string as the
//! pattern, and one that does not compile is ignored; a user rule is the
//! sender's `midHash`. Then the type switches and the weight level.

use std::collections::HashSet;

use regex::{Regex, RegexBuilder};

use crate::{Danmaku, Kind};

/// Compiled size cap for one user regex (the crate default is 10 MiB).
const REGEX_SIZE_LIMIT: usize = 128 * 1024;
/// Maximum enabled regex rules considered per filter.
pub const MAX_REGEX_RULES: usize = 64;
/// Maximum UTF-8 source bytes for one enabled regex rule.
pub const MAX_REGEX_SOURCE_BYTES: usize = 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RuleKind {
    Keyword,
    Regex,
    User,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilterRule {
    pub kind: RuleKind,
    /// Keyword text, regex source (`/body/flags` or bare), or `midHash`.
    pub filter: String,
    /// Disabled rules are kept in the list but never match.
    pub enabled: bool,
}

/// Type switches; `true` hides that type.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BlockTypes {
    pub scroll: bool,
    pub top: bool,
    pub bottom: bool,
    /// Any colour other than white `0xFFFFFF`.
    pub color: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilterRules {
    pub rules: Vec<FilterRule>,
    pub types: BlockTypes,
    /// Hide comments whose `weight` is below this (0 = off).
    pub level: u32,
}

/// Why a comment is hidden: the first test that matched, in [`CompiledFilter::blocks`] order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlockReason {
    Keyword,
    Regex,
    User,
    Scroll,
    Top,
    Bottom,
    Color,
    Level,
}

/// Hidden comments per [`BlockReason`] (counts only; never contents).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FilterCounts {
    pub keyword: usize,
    pub regex: usize,
    pub user: usize,
    pub scroll: usize,
    pub top: usize,
    pub bottom: usize,
    pub color: usize,
    pub level: usize,
}

impl FilterCounts {
    pub fn total(&self) -> usize {
        self.keyword
            + self.regex
            + self.user
            + self.scroll
            + self.top
            + self.bottom
            + self.color
            + self.level
    }

    fn add(&mut self, reason: BlockReason) {
        let slot = match reason {
            BlockReason::Keyword => &mut self.keyword,
            BlockReason::Regex => &mut self.regex,
            BlockReason::User => &mut self.user,
            BlockReason::Scroll => &mut self.scroll,
            BlockReason::Top => &mut self.top,
            BlockReason::Bottom => &mut self.bottom,
            BlockReason::Color => &mut self.color,
            BlockReason::Level => &mut self.level,
        };
        *slot += 1;
    }
}

/// [`FilterRules`] ready to test: lowercased keywords, compiled regexes,
/// a `midHash` set. Built once per rule change; shared read-only.
#[derive(Debug, Clone, Default)]
pub struct CompiledFilter {
    keywords: Vec<String>,
    regexes: Vec<Regex>,
    users: HashSet<String>,
    types: BlockTypes,
    level: u32,
    /// Sources of enabled regex rules that failed compilation or exceeded limits.
    invalid: Vec<String>,
}

impl CompiledFilter {
    pub fn new(rules: &FilterRules) -> Self {
        let mut out = Self {
            types: rules.types,
            level: rules.level,
            ..Self::default()
        };
        let mut regex_rules = 0;
        for rule in rules.rules.iter().filter(|r| r.enabled) {
            match rule.kind {
                RuleKind::Keyword => {
                    if !rule.filter.is_empty() {
                        out.keywords.push(rule.filter.to_lowercase());
                    }
                }
                RuleKind::Regex => {
                    regex_rules += 1;
                    if regex_rules > MAX_REGEX_RULES || rule.filter.len() > MAX_REGEX_SOURCE_BYTES {
                        out.invalid.push(rule.filter.clone());
                    } else {
                        match compile_regex(&rule.filter) {
                            Some(re) => out.regexes.push(re),
                            None => out.invalid.push(rule.filter.clone()),
                        }
                    }
                }
                RuleKind::User => {
                    if !rule.filter.is_empty() {
                        out.users.insert(rule.filter.clone());
                    }
                }
            }
        }
        out
    }

    /// Nothing can be hidden: [`Self::apply`] returns its input unchanged.
    pub fn is_noop(&self) -> bool {
        self.keywords.is_empty()
            && self.regexes.is_empty()
            && self.users.is_empty()
            && self.types == BlockTypes::default()
            && self.level == 0
    }

    /// Enabled regex rules rejected by compilation or resource limits (for the UI).
    pub fn invalid_regexes(&self) -> &[String] {
        &self.invalid
    }

    /// First matching test: keyword → regex → user → type → level.
    pub fn blocks(&self, d: &Danmaku) -> Option<BlockReason> {
        if !self.keywords.is_empty() {
            let lower = d.text.to_lowercase();
            if self.keywords.iter().any(|k| lower.contains(k.as_str())) {
                return Some(BlockReason::Keyword);
            }
        }
        if self.regexes.iter().any(|re| re.is_match(&d.text)) {
            return Some(BlockReason::Regex);
        }
        if !d.mid_hash.is_empty() && self.users.contains(&d.mid_hash) {
            return Some(BlockReason::User);
        }
        let t = self.types;
        match d.kind {
            Kind::Scroll if t.scroll => return Some(BlockReason::Scroll),
            Kind::Top if t.top => return Some(BlockReason::Top),
            Kind::Bottom if t.bottom => return Some(BlockReason::Bottom),
            _ => {}
        }
        if t.color && d.color & 0x00ff_ffff != 0x00ff_ffff {
            return Some(BlockReason::Color);
        }
        if self.level > 0 && i64::from(d.weight) < i64::from(self.level) {
            return Some(BlockReason::Level);
        }
        None
    }

    /// Keeps the comments that are not blocked (order preserved). The
    /// viewer's own comments ([`Danmaku::own`]) are always kept and never
    /// counted.
    pub fn apply(&self, mut items: Vec<Danmaku>) -> (Vec<Danmaku>, FilterCounts) {
        let mut counts = FilterCounts::default();
        if self.is_noop() {
            return (items, counts);
        }
        items.retain(|d| {
            if d.own {
                return true;
            }
            match self.blocks(d) {
                Some(reason) => {
                    counts.add(reason);
                    false
                }
                None => true,
            }
        });
        (items, counts)
    }
}

/// Splits a stored regex rule into `(body, flags)`: `/body/flags` when the
/// text after the last `/` is only `i` / `m` / `g`, else the whole string.
pub fn split_regex(filter: &str) -> (&str, &str) {
    if let Some(rest) = filter.strip_prefix('/')
        && let Some(end) = rest.rfind('/')
    {
        let flags = &rest[end + 1..];
        if flags.chars().all(|c| matches!(c, 'i' | 'm' | 'g')) {
            return (&rest[..end], flags);
        }
    }
    (filter, "")
}

/// Compiles a stored regex rule; `None` when it is empty or invalid.
/// `i` / `m` map to case-insensitive / multi-line, `g` is ignored.
pub fn compile_regex(filter: &str) -> Option<Regex> {
    let (body, flags) = split_regex(filter);
    if body.is_empty() {
        return None;
    }
    RegexBuilder::new(body)
        .case_insensitive(flags.contains('i'))
        .multi_line(flags.contains('m'))
        .size_limit(REGEX_SIZE_LIMIT)
        .build()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dm(text: &str) -> Danmaku {
        Danmaku {
            id: 1,
            time_ms: 0,
            kind: Kind::Scroll,
            color: 0x00ff_ffff,
            size: 25,
            text: text.to_owned(),
            weight: 5,
            mid_hash: "d2b24dbe".to_owned(),
            own: false,
            rich: None,
        }
    }

    fn rule(kind: RuleKind, filter: &str) -> FilterRule {
        FilterRule {
            kind,
            filter: filter.to_owned(),
            enabled: true,
        }
    }

    fn with_rules(rules: Vec<FilterRule>) -> CompiledFilter {
        CompiledFilter::new(&FilterRules {
            rules,
            ..FilterRules::default()
        })
    }

    #[test]
    fn regex_count_limit_reports_excess_enabled_rules() {
        let mut rules = vec![
            FilterRule {
                kind: RuleKind::Regex,
                filter: "disabled".into(),
                enabled: false
            };
            10
        ];
        rules
            .extend((0..MAX_REGEX_RULES + 2).map(|i| rule(RuleKind::Regex, &format!("^rule{i}$"))));
        let filter = with_rules(rules);
        assert_eq!(filter.regexes.len(), MAX_REGEX_RULES);
        assert_eq!(filter.invalid_regexes(), ["^rule64$", "^rule65$"]);
        assert_eq!(filter.blocks(&dm("rule63")), Some(BlockReason::Regex));
        assert_eq!(filter.blocks(&dm("rule64")), None);
        const { assert!(MAX_REGEX_RULES * REGEX_SIZE_LIMIT <= 8 * 1024 * 1024) };
    }

    #[test]
    fn regex_source_limit_counts_utf8_bytes() {
        let at_limit = "a".repeat(MAX_REGEX_SOURCE_BYTES);
        let over_limit = "a".repeat(MAX_REGEX_SOURCE_BYTES + 1);
        let unicode = "哈".repeat(MAX_REGEX_SOURCE_BYTES / 3 + 1);
        let filter = with_rules(vec![
            rule(RuleKind::Regex, &at_limit),
            rule(RuleKind::Regex, &over_limit),
            rule(RuleKind::Regex, &unicode),
            rule(RuleKind::Regex, "^valid$"),
        ]);
        assert_eq!(filter.regexes.len(), 2);
        assert_eq!(filter.invalid_regexes(), [over_limit, unicode]);
        assert_eq!(filter.blocks(&dm(&at_limit)), Some(BlockReason::Regex));
        assert_eq!(filter.blocks(&dm("valid")), Some(BlockReason::Regex));
    }

    #[test]
    fn default_is_noop_and_keeps_everything() {
        let f = CompiledFilter::new(&FilterRules::default());
        assert!(f.is_noop());
        let items = vec![dm("a"), dm("b")];
        let (kept, counts) = f.apply(items.clone());
        assert_eq!(kept, items);
        assert_eq!(counts.total(), 0);
    }

    #[test]
    fn keyword_is_case_insensitive_substring() {
        let f = with_rules(vec![rule(RuleKind::Keyword, "OhH")]);
        assert_eq!(f.blocks(&dm("aaohhbb")), Some(BlockReason::Keyword));
        assert_eq!(f.blocks(&dm("OHH")), Some(BlockReason::Keyword));
        assert_eq!(f.blocks(&dm("oh h")), None);
        let empty = with_rules(vec![rule(RuleKind::Keyword, "")]);
        assert_eq!(empty.blocks(&dm("x")), None);
    }

    #[test]
    fn slash_regex_with_flags() {
        let f = with_rules(vec![rule(RuleKind::Regex, "/^a+b$/i")]);
        assert_eq!(f.blocks(&dm("AAB")), Some(BlockReason::Regex));
        assert_eq!(f.blocks(&dm("xab")), None);
        let no_i = with_rules(vec![rule(RuleKind::Regex, "/^a+b$/g")]);
        assert_eq!(no_i.blocks(&dm("AAB")), None);
        assert_eq!(no_i.blocks(&dm("aab")), Some(BlockReason::Regex));
    }

    #[test]
    fn bare_regex_uses_whole_string() {
        let f = with_rules(vec![rule(RuleKind::Regex, "哈{3,}")]);
        assert_eq!(f.blocks(&dm("哈哈哈哈")), Some(BlockReason::Regex));
        assert_eq!(f.blocks(&dm("哈哈")), None);
        // Bad flags: the slashes are part of the pattern.
        assert_eq!(split_regex("/a/x"), ("/a/x", ""));
        let slashes = with_rules(vec![rule(RuleKind::Regex, "/a/x")]);
        assert_eq!(slashes.blocks(&dm("1/a/x2")), Some(BlockReason::Regex));
        assert_eq!(split_regex("/a/b/im"), ("a/b", "im"));
    }

    #[test]
    fn invalid_regex_is_ignored_and_reported() {
        let f = with_rules(vec![
            rule(RuleKind::Regex, "/(unclosed/"),
            rule(RuleKind::Regex, "//"),
            rule(RuleKind::Regex, "(?<=x)y"),
        ]);
        assert_eq!(f.blocks(&dm("(unclosed")), None);
        assert_eq!(f.blocks(&dm("xy")), None);
        assert_eq!(
            f.invalid_regexes(),
            ["/(unclosed/", "//", "(?<=x)y"].map(str::to_owned)
        );
        assert!(f.is_noop());
    }

    #[test]
    fn user_matches_mid_hash() {
        let f = with_rules(vec![rule(RuleKind::User, "d2b24dbe")]);
        assert_eq!(f.blocks(&dm("x")), Some(BlockReason::User));
        let mut other = dm("x");
        other.mid_hash = "a4e3013e".into();
        assert_eq!(f.blocks(&other), None);
        let mut unknown = dm("x");
        unknown.mid_hash.clear();
        assert_eq!(f.blocks(&unknown), None);
    }

    #[test]
    fn disabled_rules_do_not_match() {
        let mut r = rule(RuleKind::Keyword, "x");
        r.enabled = false;
        let mut u = rule(RuleKind::User, "d2b24dbe");
        u.enabled = false;
        let mut re = rule(RuleKind::Regex, "(bad");
        re.enabled = false;
        let f = with_rules(vec![r, u, re]);
        assert_eq!(f.blocks(&dm("x")), None);
        assert!(f.invalid_regexes().is_empty());
        assert!(f.is_noop());
    }

    #[test]
    fn type_switches() {
        let types = |scroll, top, bottom, color| {
            CompiledFilter::new(&FilterRules {
                types: BlockTypes {
                    scroll,
                    top,
                    bottom,
                    color,
                },
                ..FilterRules::default()
            })
        };
        let kind = |k| Danmaku { kind: k, ..dm("x") };
        let colored = Danmaku {
            color: 0x00ff_0000,
            ..dm("x")
        };
        assert_eq!(
            types(true, false, false, false).blocks(&kind(Kind::Scroll)),
            Some(BlockReason::Scroll)
        );
        assert_eq!(
            types(true, false, false, false).blocks(&kind(Kind::Top)),
            None
        );
        assert_eq!(
            types(false, true, false, false).blocks(&kind(Kind::Top)),
            Some(BlockReason::Top)
        );
        assert_eq!(
            types(false, false, true, false).blocks(&kind(Kind::Bottom)),
            Some(BlockReason::Bottom)
        );
        assert_eq!(
            types(false, false, false, true).blocks(&colored),
            Some(BlockReason::Color)
        );
        assert_eq!(types(false, false, false, true).blocks(&dm("x")), None);
        // Bits above RGB do not make white coloured.
        let white_hi = Danmaku {
            color: 0xff00_0000 | 0x00ff_ffff,
            ..dm("x")
        };
        assert_eq!(types(false, false, false, true).blocks(&white_hi), None);
    }

    #[test]
    fn level_boundary() {
        let level = |n| {
            CompiledFilter::new(&FilterRules {
                level: n,
                ..FilterRules::default()
            })
        };
        let w = |weight| Danmaku { weight, ..dm("x") };
        assert_eq!(level(0).blocks(&w(-3)), None);
        assert_eq!(level(5).blocks(&w(5)), None);
        assert_eq!(level(5).blocks(&w(4)), Some(BlockReason::Level));
        assert_eq!(level(10).blocks(&w(9)), Some(BlockReason::Level));
        assert_eq!(level(10).blocks(&w(11)), None);
    }

    #[test]
    fn order_and_counts() {
        let f = CompiledFilter::new(&FilterRules {
            rules: vec![rule(RuleKind::Keyword, "k"), rule(RuleKind::User, "u1")],
            types: BlockTypes {
                top: true,
                ..BlockTypes::default()
            },
            level: 3,
        });
        let items = vec![
            // Keyword wins over user, type and level.
            Danmaku {
                kind: Kind::Top,
                weight: 0,
                mid_hash: "u1".into(),
                ..dm("k")
            },
            Danmaku {
                mid_hash: "u1".into(),
                ..dm("a")
            },
            Danmaku {
                kind: Kind::Top,
                ..dm("b")
            },
            Danmaku {
                weight: 1,
                ..dm("c")
            },
            dm("zz"),
        ];
        let (kept, counts) = f.apply(items);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text, "zz");
        assert_eq!(
            counts,
            FilterCounts {
                keyword: 1,
                user: 1,
                top: 1,
                level: 1,
                ..FilterCounts::default()
            }
        );
        assert_eq!(counts.total(), 4);
    }

    #[test]
    fn own_comments_pass_every_rule_uncounted() {
        let f = CompiledFilter::new(&FilterRules {
            rules: vec![
                rule(RuleKind::Keyword, "mine"),
                rule(RuleKind::Regex, "^m"),
                rule(RuleKind::User, "d2b24dbe"),
            ],
            types: BlockTypes {
                scroll: true,
                top: true,
                bottom: true,
                color: true,
            },
            level: 10,
        });
        let own = |kind| Danmaku {
            own: true,
            kind,
            color: 0x00ff_0000,
            weight: 0,
            ..dm("mine")
        };
        let items = vec![
            own(Kind::Scroll),
            own(Kind::Top),
            own(Kind::Bottom),
            dm("mine"),
        ];
        let (kept, counts) = f.apply(items);
        assert_eq!(kept.len(), 3);
        assert!(kept.iter().all(|d| d.own));
        assert_eq!(
            counts,
            FilterCounts {
                keyword: 1,
                ..FilterCounts::default()
            }
        );
    }
}
