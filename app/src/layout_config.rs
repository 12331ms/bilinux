//! Layout file `layout.json`: nav, home columns, detail tree.
//! Pure logic, no GUI toolkit types. Editor preview and real pages share
//! this data; tests run without a display.

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use serde::{Deserialize, Serialize};

pub const LAYOUT_VERSION: u32 = 1;

pub(crate) const RATIO_MIN: f64 = 0.02;
pub(crate) const RATIO_MAX: f64 = 0.98;
const RATIO_DEFAULT: f64 = 0.5;
const FEED_COLUMNS_DEFAULT: u8 = 5;
const FEED_COLUMNS_MAX: u8 = 6;
const DYNAMICS_COLUMNS_DEFAULT: u8 = 1;
const DYNAMICS_COLUMNS_MAX: u8 = 3;

/// Path from the detail root to a node. Each step is `0` = start, `1` = end.
pub type NodePath = Vec<u8>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NavId {
    Home,
    Dynamics,
    Mine,
    Search,
    Messages,
    Settings,
}

impl NavId {
    pub const ALL: [Self; 6] = [
        Self::Home,
        Self::Dynamics,
        Self::Mine,
        Self::Search,
        Self::Messages,
        Self::Settings,
    ];

    pub const CONFIGURABLE: [Self; 4] = [Self::ALL[0], Self::ALL[1], Self::ALL[3], Self::ALL[4]];
    pub const FIXED_TRAILING: [Self; 2] = [Self::ALL[2], Self::ALL[5]];

    pub fn is_configurable(self) -> bool {
        Self::CONFIGURABLE.contains(&self)
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Home => "home",
            Self::Dynamics => "dynamics",
            Self::Mine => "mine",
            Self::Search => "search",
            Self::Messages => "messages",
            Self::Settings => "settings",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        match s {
            "home" => Some(Self::Home),
            "dynamics" => Some(Self::Dynamics),
            "mine" => Some(Self::Mine),
            "search" => Some(Self::Search),
            "messages" => Some(Self::Messages),
            "settings" => Some(Self::Settings),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RailSide {
    Left,
    Right,
    Top,
    Bottom,
}

impl RailSide {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Left => "left",
            Self::Right => "right",
            Self::Top => "top",
            Self::Bottom => "bottom",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        match s {
            "left" => Some(Self::Left),
            "right" => Some(Self::Right),
            "top" => Some(Self::Top),
            "bottom" => Some(Self::Bottom),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NavItem {
    pub id: NavId,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NavLayout {
    pub position: RailSide,
    pub items: Vec<NavItem>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PanelId {
    Video,
    Intro,
    Parts,
    Comments,
    Related,
    LiveInfo,
    LiveChat,
}

impl PanelId {
    pub const ALL: [Self; 7] = [
        Self::Video,
        Self::Intro,
        Self::Parts,
        Self::Comments,
        Self::Related,
        Self::LiveInfo,
        Self::LiveChat,
    ];

    /// Whether this panel may appear in the tree of `slot`: video in every
    /// tree, VOD panels only in detail trees, live panels only in the live
    /// tree.
    pub fn allowed_in(self, slot: TreeSlot) -> bool {
        match self {
            Self::Video => true,
            Self::Intro | Self::Parts | Self::Comments | Self::Related => {
                matches!(slot, TreeSlot::Detail(_))
            }
            Self::LiveInfo | Self::LiveChat => slot == TreeSlot::Live,
        }
    }

    pub fn id(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Intro => "intro",
            Self::Parts => "parts",
            Self::Comments => "comments",
            Self::Related => "related",
            Self::LiveInfo => "live_info",
            Self::LiveChat => "live_chat",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Video => "视频",
            Self::Intro => "简介",
            Self::Parts => "分P",
            Self::Comments => "评论",
            Self::Related => "相关",
            Self::LiveInfo => "直播信息",
            Self::LiveChat => "聊天",
        }
    }

    pub fn from_id(s: &str) -> Option<Self> {
        match s {
            "video" => Some(Self::Video),
            "intro" => Some(Self::Intro),
            "parts" => Some(Self::Parts),
            "comments" => Some(Self::Comments),
            "related" => Some(Self::Related),
            "live_info" => Some(Self::LiveInfo),
            "live_chat" => Some(Self::LiveChat),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Orientation {
    Horizontal,
    Vertical,
}

impl Orientation {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Horizontal => "horizontal",
            Self::Vertical => "vertical",
        }
    }

    fn from_id(s: &str) -> Option<Self> {
        match s {
            "horizontal" => Some(Self::Horizontal),
            "vertical" => Some(Self::Vertical),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Node {
    Split {
        orientation: Orientation,
        ratio: f64,
        start: Box<Node>,
        end: Box<Node>,
    },
    Tabs(Vec<PanelId>),
    Panel(PanelId),
}

/// One page layout tree (detail or live; same node type and edit ops).
#[derive(Debug, Clone, PartialEq)]
pub struct DetailLayout {
    pub root: Node,
}

/// The single live-page tree (`layout.json` key `live`).
pub type LiveLayout = DetailLayout;

/// Which of the two detail trees is in use (editor) or was chosen at
/// construct time (real page).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DetailKind {
    Landscape,
    Portrait,
}

/// One layout tree in `layout.json` that a page writes split ratios back
/// to ([`LayoutStore::save_ratios`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TreeSlot {
    Detail(DetailKind),
    Live,
}

/// Landscape and portrait detail trees stored together in `layout.json`.
#[derive(Debug, Clone, PartialEq)]
pub struct OrientedDetail {
    pub landscape: DetailLayout,
    pub portrait: DetailLayout,
}

impl OrientedDetail {
    pub fn tree(&self, kind: DetailKind) -> &DetailLayout {
        match kind {
            DetailKind::Landscape => &self.landscape,
            DetailKind::Portrait => &self.portrait,
        }
    }

    pub fn tree_mut(&mut self, kind: DetailKind) -> &mut DetailLayout {
        match kind {
            DetailKind::Landscape => &mut self.landscape,
            DetailKind::Portrait => &mut self.portrait,
        }
    }

    pub fn map(
        &self,
        kind: DetailKind,
        f: impl FnOnce(&DetailLayout) -> Result<DetailLayout, EditError>,
    ) -> Result<Self, EditError> {
        let mut out = self.clone();
        match kind {
            DetailKind::Landscape => out.landscape = f(&self.landscape)?,
            DetailKind::Portrait => out.portrait = f(&self.portrait)?,
        }
        Ok(out)
    }
}

/// `width >= height` (and missing dims) → landscape. Decision is made
/// once when constructing a detail page; restream does not re-pick.
pub fn choose_detail_kind(width: u32, height: u32) -> DetailKind {
    if width == 0 || height == 0 || width >= height {
        DetailKind::Landscape
    } else {
        DetailKind::Portrait
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HomeLayout {
    pub feed_columns: u8,
    pub dynamics_columns: u8,
}

#[derive(Debug, Clone, PartialEq)]
pub struct LayoutConfig {
    pub version: u32,
    pub nav: NavLayout,
    pub home: HomeLayout,
    pub detail: OrientedDetail,
    pub live: LiveLayout,
}

impl LayoutConfig {
    pub fn tree(&self, slot: TreeSlot) -> &DetailLayout {
        match slot {
            TreeSlot::Detail(kind) => self.detail.tree(kind),
            TreeSlot::Live => &self.live,
        }
    }

    /// Copy with the tree of `slot` replaced by `f`'s result; other trees,
    /// `nav` and `home` are untouched.
    pub fn map_tree(
        &self,
        slot: TreeSlot,
        f: impl FnOnce(&DetailLayout) -> Result<DetailLayout, EditError>,
    ) -> Result<Self, EditError> {
        let mut out = self.clone();
        match slot {
            TreeSlot::Detail(kind) => out.detail = self.detail.map(kind, f)?,
            TreeSlot::Live => out.live = f(&self.live)?,
        }
        Ok(out)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoadSource {
    Default,
    File,
    Repaired,
    Invalid,
    TooNew,
}

impl LoadSource {
    /// Whether the detail page may write drag ratios back on its own. A
    /// file from a newer version is only overwritten after the editor's
    /// confirmation.
    pub fn allows_autosave(self) -> bool {
        self != Self::TooNew
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Loaded {
    pub config: LayoutConfig,
    pub source: LoadSource,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    Left,
    Right,
    Top,
    Bottom,
    IntoTabs,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditError {
    IndexOutOfRange,
    CannotHideSettings,
    NavItemNotFound,
    CannotRemoveVideo,
    PanelNotFound,
    PanelAlreadyPresent,
    CannotPlaceVideoInTabs,
    InvalidPath,
    NotASplit,
    NotTabs,
    TargetNotFound,
    WouldBreakInvariant,
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::IndexOutOfRange => write!(f, "nav index out of range"),
            Self::CannotHideSettings => write!(f, "fixed navigation items cannot be hidden"),
            Self::NavItemNotFound => write!(f, "nav item not found"),
            Self::CannotRemoveVideo => write!(f, "video panel cannot be removed"),
            Self::PanelNotFound => write!(f, "panel not found"),
            Self::PanelAlreadyPresent => write!(f, "panel already present"),
            Self::CannotPlaceVideoInTabs => write!(f, "video cannot go in tabs"),
            Self::InvalidPath => write!(f, "invalid node path"),
            Self::NotASplit => write!(f, "path does not point to a split"),
            Self::NotTabs => write!(f, "path does not point to tabs"),
            Self::TargetNotFound => write!(f, "target panel not found"),
            Self::WouldBreakInvariant => write!(f, "operation would break layout invariants"),
        }
    }
}

impl std::error::Error for EditError {}

impl Default for NavLayout {
    fn default() -> Self {
        Self {
            position: RailSide::Left,
            items: NavId::CONFIGURABLE
                .into_iter()
                .map(|id| NavItem { id, visible: true })
                .collect(),
        }
    }
}

impl Default for HomeLayout {
    fn default() -> Self {
        Self {
            feed_columns: FEED_COLUMNS_DEFAULT,
            dynamics_columns: DYNAMICS_COLUMNS_DEFAULT,
        }
    }
}

impl Default for DetailLayout {
    /// Full video-plus-tabs tree used by the editor 「默认」preset.
    /// Product defaults for missing files are [`default_landscape`] /
    /// [`default_portrait`].
    fn default() -> Self {
        Self {
            root: default_detail_root(),
        }
    }
}

fn default_detail_root() -> Node {
    Node::Split {
        orientation: Orientation::Horizontal,
        ratio: 0.7,
        start: Box::new(Node::Panel(PanelId::Video)),
        end: Box::new(Node::Tabs(vec![
            PanelId::Intro,
            PanelId::Parts,
            PanelId::Comments,
            PanelId::Related,
        ])),
    }
}

/// Left-column: top-left video, bottom-left intro+related tabs, right comments.
pub fn default_landscape() -> DetailLayout {
    DetailLayout {
        root: Node::Split {
            orientation: Orientation::Horizontal,
            ratio: 0.7,
            start: Box::new(Node::Split {
                orientation: Orientation::Vertical,
                ratio: 0.65,
                start: Box::new(Node::Panel(PanelId::Video)),
                end: Box::new(Node::Tabs(vec![PanelId::Intro, PanelId::Related])),
            }),
            end: Box::new(Node::Panel(PanelId::Comments)),
        },
    }
}

/// Left intro+related, center video, right comments. Parts unused.
pub fn default_portrait() -> DetailLayout {
    DetailLayout {
        root: Node::Split {
            orientation: Orientation::Horizontal,
            ratio: 0.7,
            start: Box::new(Node::Split {
                orientation: Orientation::Horizontal,
                ratio: 0.5,
                start: Box::new(Node::Tabs(vec![PanelId::Intro, PanelId::Related])),
                end: Box::new(Node::Panel(PanelId::Video)),
            }),
            end: Box::new(Node::Panel(PanelId::Comments)),
        },
    }
}

impl Default for OrientedDetail {
    fn default() -> Self {
        Self {
            landscape: default_landscape(),
            portrait: default_portrait(),
        }
    }
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            version: LAYOUT_VERSION,
            nav: NavLayout::default(),
            home: HomeLayout::default(),
            detail: OrientedDetail::default(),
            live: default_live(),
        }
    }
}

/// Product live tree and the editor 「默认」live preset: video top-left,
/// unified live info below it, chat on the right.
pub fn default_live() -> LiveLayout {
    DetailLayout {
        root: Node::Split {
            orientation: Orientation::Horizontal,
            ratio: 0.75,
            start: Box::new(Node::Split {
                orientation: Orientation::Vertical,
                ratio: 0.8,
                start: Box::new(Node::Panel(PanelId::Video)),
                end: Box::new(Node::Panel(PanelId::LiveInfo)),
            }),
            end: Box::new(Node::Panel(PanelId::LiveChat)),
        },
    }
}

/// Live-tree presets for the layout editor. Loading one replaces only the
/// live tree.
pub fn live_presets() -> Vec<(&'static str, LiveLayout)> {
    vec![
        ("默认", default_live()),
        (
            "右侧一栏",
            DetailLayout {
                root: Node::Split {
                    orientation: Orientation::Horizontal,
                    ratio: 0.75,
                    start: Box::new(Node::Panel(PanelId::Video)),
                    end: Box::new(Node::Split {
                        orientation: Orientation::Vertical,
                        ratio: 0.25,
                        start: Box::new(Node::Panel(PanelId::LiveInfo)),
                        end: Box::new(Node::Panel(PanelId::LiveChat)),
                    }),
                },
            },
        ),
    ]
}

/// At least three editor presets. Names are shown in the layout editor.
pub fn presets() -> Vec<(&'static str, DetailLayout)> {
    vec![
        ("默认", DetailLayout::default()),
        (
            "上下",
            DetailLayout {
                root: Node::Split {
                    orientation: Orientation::Vertical,
                    ratio: 0.6,
                    start: Box::new(Node::Panel(PanelId::Video)),
                    end: Box::new(Node::Tabs(vec![
                        PanelId::Intro,
                        PanelId::Parts,
                        PanelId::Comments,
                        PanelId::Related,
                    ])),
                },
            },
        ),
        (
            "三栏",
            DetailLayout {
                root: Node::Split {
                    orientation: Orientation::Horizontal,
                    ratio: 0.7,
                    start: Box::new(Node::Panel(PanelId::Video)),
                    end: Box::new(Node::Split {
                        orientation: Orientation::Vertical,
                        ratio: 0.5,
                        start: Box::new(Node::Tabs(vec![PanelId::Intro, PanelId::Parts])),
                        end: Box::new(Node::Tabs(vec![PanelId::Comments, PanelId::Related])),
                    }),
                },
            },
        ),
        ("左列", default_landscape()),
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RawLayout {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    nav: Option<RawNav>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    home: Option<RawHome>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    detail: Option<RawDetail>,
    /// Optional since v1 files predate it; absent means the default tree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    live: Option<RawTree>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RawNav {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    position: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    items: Option<Vec<RawNavItem>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RawNavItem {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    visible: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RawHome {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    feed_columns: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dynamics_columns: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RawDetail {
    /// Legacy version-1 single tree. Read as landscape when `landscape`
    /// is absent; never written back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root: Option<RawNode>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    landscape: Option<RawTree>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    portrait: Option<RawTree>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct RawTree {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    root: Option<RawNode>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum RawNode {
    Split {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        orientation: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ratio: Option<serde_json::Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        start: Option<Box<RawNode>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end: Option<Box<RawNode>>,
    },
    Tabs {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        children: Option<Vec<RawNode>>,
    },
    Panel {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        panel: Option<String>,
    },
}

impl LayoutConfig {
    fn to_raw(&self) -> RawLayout {
        RawLayout {
            version: Some(self.version),
            nav: Some(self.nav.to_raw()),
            home: Some(self.home.to_raw()),
            detail: Some(RawDetail {
                root: None,
                landscape: Some(RawTree {
                    root: Some(node_to_raw(&self.detail.landscape.root)),
                }),
                portrait: Some(RawTree {
                    root: Some(node_to_raw(&self.detail.portrait.root)),
                }),
            }),
            live: Some(RawTree {
                root: Some(node_to_raw(&self.live.root)),
            }),
        }
    }
}

impl NavLayout {
    fn to_raw(&self) -> RawNav {
        RawNav {
            position: Some(self.position.as_str().to_string()),
            items: Some(
                self.items
                    .iter()
                    .map(|item| RawNavItem {
                        id: Some(item.id.id().to_string()),
                        visible: Some(item.visible),
                    })
                    .collect(),
            ),
        }
    }
}

impl HomeLayout {
    fn to_raw(self) -> RawHome {
        RawHome {
            feed_columns: Some(serde_json::Value::from(u64::from(self.feed_columns))),
            dynamics_columns: Some(serde_json::Value::from(u64::from(self.dynamics_columns))),
        }
    }
}

fn node_to_raw(node: &Node) -> RawNode {
    match node {
        Node::Split {
            orientation,
            ratio,
            start,
            end,
        } => RawNode::Split {
            orientation: Some(orientation.as_str().to_string()),
            ratio: Some(serde_json::json!(ratio)),
            start: Some(Box::new(node_to_raw(start))),
            end: Some(Box::new(node_to_raw(end))),
        },
        Node::Tabs(ids) => RawNode::Tabs {
            children: Some(
                ids.iter()
                    .map(|id| RawNode::Panel {
                        panel: Some(id.id().to_string()),
                    })
                    .collect(),
            ),
        },
        Node::Panel(id) => RawNode::Panel {
            panel: Some(id.id().to_string()),
        },
    }
}

fn json_version(value: &serde_json::Value) -> Option<u32> {
    value
        .get("version")?
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
}

/// Walk `version` up to [`LAYOUT_VERSION`]. Migrations operate on
/// `serde_json::Value` and are not written back until the user saves.
fn migrate(value: serde_json::Value) -> serde_json::Value {
    // LAYOUT_VERSION is 1; add `migrate_vN_to_vN+1` here when bumping.
    let _version = json_version(&value).unwrap_or(1);
    value
}

fn normalize(raw: RawLayout) -> (LayoutConfig, bool) {
    let mut repaired = false;
    let version = match raw.version {
        Some(v) if v == LAYOUT_VERSION => LAYOUT_VERSION,
        Some(v) => {
            repaired = true;
            tracing::warn!("layout.json: version {v}, treating as {LAYOUT_VERSION}");
            LAYOUT_VERSION
        }
        None => {
            repaired = true;
            tracing::warn!("layout.json: missing version, using {LAYOUT_VERSION}");
            LAYOUT_VERSION
        }
    };
    let nav = normalize_nav(raw.nav, &mut repaired);
    let home = normalize_home(raw.home, &mut repaired);
    let detail = normalize_detail(raw.detail, &mut repaired);
    let live = normalize_live(raw.live, &mut repaired);
    (
        LayoutConfig {
            version,
            nav,
            home,
            detail,
            live,
        },
        repaired,
    )
}

fn normalize_nav(raw: Option<RawNav>, repaired: &mut bool) -> NavLayout {
    let Some(raw) = raw else {
        *repaired = true;
        tracing::warn!("layout.json: missing nav, using defaults");
        return NavLayout::default();
    };
    let position = match raw.position.as_deref() {
        Some(s) => match RailSide::from_id(s) {
            Some(side) => side,
            None => {
                *repaired = true;
                tracing::warn!("layout.json: unknown nav position {s}, using left");
                RailSide::Left
            }
        },
        None => {
            *repaired = true;
            tracing::warn!("layout.json: missing nav position, using left");
            RailSide::Left
        }
    };
    let raw_items = match raw.items {
        Some(items) => items,
        None => {
            *repaired = true;
            tracing::warn!("layout.json: missing nav items");
            Vec::new()
        }
    };
    let mut items = Vec::new();
    let mut seen = HashSet::new();
    for item in raw_items {
        let Some(id_str) = item.id.as_deref() else {
            *repaired = true;
            tracing::warn!("layout.json: dropping nav item without id");
            continue;
        };
        let Some(id) = NavId::from_id(id_str) else {
            *repaired = true;
            tracing::warn!("layout.json: dropping unknown nav id {id_str}");
            continue;
        };
        if !id.is_configurable() {
            tracing::info!("layout.json: ignoring fixed nav id {}", id.id());
            continue;
        }
        if !seen.insert(id) {
            *repaired = true;
            tracing::warn!("layout.json: dropping duplicate nav id {id_str}");
            continue;
        }
        let visible = match item.visible {
            Some(v) => v,
            None => {
                *repaired = true;
                tracing::warn!("layout.json: missing visible for {id_str}, using true");
                true
            }
        };
        items.push(NavItem { id, visible });
    }
    // Missing configurable destinations are forward-compatible additions.
    // Legacy fixed entries are ignored without repairs or startup writes.
    for id in NavId::CONFIGURABLE {
        if !seen.insert(id) {
            continue;
        }
        tracing::info!("layout.json: adding new nav id {}", id.id());
        items.push(NavItem { id, visible: true });
    }
    NavLayout { position, items }
}

fn normalize_home(raw: Option<RawHome>, repaired: &mut bool) -> HomeLayout {
    let Some(raw) = raw else {
        *repaired = true;
        tracing::warn!("layout.json: missing home, using defaults");
        return HomeLayout::default();
    };
    HomeLayout {
        feed_columns: parse_column(
            raw.feed_columns.as_ref(),
            FEED_COLUMNS_DEFAULT,
            1,
            FEED_COLUMNS_MAX,
            repaired,
            "feed_columns",
        ),
        dynamics_columns: parse_column(
            raw.dynamics_columns.as_ref(),
            DYNAMICS_COLUMNS_DEFAULT,
            1,
            DYNAMICS_COLUMNS_MAX,
            repaired,
            "dynamics_columns",
        ),
    }
}

fn parse_column(
    value: Option<&serde_json::Value>,
    default: u8,
    min: u8,
    max: u8,
    repaired: &mut bool,
    name: &str,
) -> u8 {
    let Some(v) = value else {
        *repaired = true;
        tracing::warn!("layout.json: missing {name}, using {default}");
        return default;
    };
    let Some(n) = v.as_i64() else {
        *repaired = true;
        tracing::warn!("layout.json: non-integer {name}, using {default}");
        return default;
    };
    let clamped = n.clamp(i64::from(min), i64::from(max)) as u8;
    if i64::from(clamped) != n {
        *repaired = true;
        tracing::warn!("layout.json: clamping {name} {n} to {clamped}");
    }
    clamped
}

fn normalize_detail(raw: Option<RawDetail>, repaired: &mut bool) -> OrientedDetail {
    let Some(raw) = raw else {
        *repaired = true;
        tracing::warn!("layout.json: missing detail, using defaults");
        return OrientedDetail::default();
    };
    let landscape_raw = raw
        .landscape
        .as_ref()
        .and_then(|tree| tree.root.clone())
        .or_else(|| {
            if raw.landscape.is_none() && raw.root.is_some() {
                *repaired = true;
                tracing::warn!("layout.json: legacy detail.root used as landscape");
                raw.root.clone()
            } else {
                None
            }
        });
    let landscape = normalize_one_tree(
        landscape_raw,
        TreeSlot::Detail(DetailKind::Landscape),
        repaired,
    );
    let portrait = normalize_one_tree(
        raw.portrait.as_ref().and_then(|tree| tree.root.clone()),
        TreeSlot::Detail(DetailKind::Portrait),
        repaired,
    );
    OrientedDetail {
        landscape,
        portrait,
    }
}

/// A missing `live` key is the normal state of files written before the
/// live tree existed: default tree, not a repair (no toast every start).
fn normalize_live(raw: Option<RawTree>, repaired: &mut bool) -> LiveLayout {
    let Some(raw) = raw else {
        return default_live();
    };
    normalize_one_tree(raw.root, TreeSlot::Live, repaired)
}

fn slot_name(slot: TreeSlot) -> &'static str {
    match slot {
        TreeSlot::Detail(DetailKind::Landscape) => "detail.landscape",
        TreeSlot::Detail(DetailKind::Portrait) => "detail.portrait",
        TreeSlot::Live => "live",
    }
}

fn slot_default(slot: TreeSlot) -> DetailLayout {
    match slot {
        TreeSlot::Detail(DetailKind::Landscape) => default_landscape(),
        TreeSlot::Detail(DetailKind::Portrait) => default_portrait(),
        TreeSlot::Live => default_live(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DropReason {
    /// Legacy live panel merged into an already-present `PanelId::LiveInfo`.
    Migrated,
    /// Actual repair (missing/unknown/disallowed/duplicate/empty).
    Repaired,
}

fn legacy_live_id(id_str: &str) -> Option<&'static str> {
    match id_str {
        "live_room" => Some("live_room"),
        "live_streamer" => Some("live_streamer"),
        _ => None,
    }
}

fn normalize_one_tree(
    raw_root: Option<RawNode>,
    slot: TreeSlot,
    repaired: &mut bool,
) -> DetailLayout {
    let name = slot_name(slot);
    let Some(raw_root) = raw_root else {
        *repaired = true;
        tracing::warn!("layout.json: missing {name}, using defaults");
        return slot_default(slot);
    };
    let mut seen = HashSet::new();
    let mut seen_legacy = HashSet::new();
    let Ok(root) = normalize_node(raw_root, slot, &mut seen, &mut seen_legacy, repaired) else {
        *repaired = true;
        tracing::warn!("layout.json: empty {name} tree, using defaults");
        return slot_default(slot);
    };
    if !detail_invariant(&root) {
        *repaired = true;
        tracing::warn!(
            "layout.json: {name} invariant failed (video must appear once and not in tabs), using default"
        );
        return slot_default(slot);
    }
    DetailLayout { root }
}

fn normalize_node(
    raw: RawNode,
    slot: TreeSlot,
    seen: &mut HashSet<PanelId>,
    seen_legacy: &mut HashSet<&'static str>,
    repaired: &mut bool,
) -> Result<Node, DropReason> {
    match raw {
        RawNode::Panel { panel } => {
            let Some(id_str) = panel.as_deref() else {
                *repaired = true;
                tracing::warn!("layout.json: dropping panel without id");
                return Err(DropReason::Repaired);
            };
            if let Some(legacy) = legacy_live_id(id_str) {
                if slot != TreeSlot::Live {
                    *repaired = true;
                    tracing::warn!(
                        "layout.json: dropping panel {id_str} not allowed in {}",
                        slot_name(slot)
                    );
                    return Err(DropReason::Repaired);
                }
                if !seen_legacy.insert(legacy) {
                    *repaired = true;
                    tracing::warn!("layout.json: dropping duplicate panel {id_str}");
                    return Err(DropReason::Repaired);
                }
                if !seen.insert(PanelId::LiveInfo) {
                    tracing::info!("layout.json: silently dropping merged legacy panel {id_str}");
                    return Err(DropReason::Migrated);
                }
                tracing::info!(
                    "layout.json: silently migrating legacy panel {id_str} to live_info"
                );
                return Ok(Node::Panel(PanelId::LiveInfo));
            }
            let Some(id) = PanelId::from_id(id_str) else {
                *repaired = true;
                tracing::warn!("layout.json: dropping unknown panel {id_str}");
                return Err(DropReason::Repaired);
            };
            if !id.allowed_in(slot) {
                *repaired = true;
                tracing::warn!(
                    "layout.json: dropping panel {id_str} not allowed in {}",
                    slot_name(slot)
                );
                return Err(DropReason::Repaired);
            }
            if !seen.insert(id) {
                *repaired = true;
                tracing::warn!("layout.json: dropping duplicate panel {id_str}");
                return Err(DropReason::Repaired);
            }
            Ok(Node::Panel(id))
        }
        RawNode::Tabs { children } => {
            let raw_children = children.unwrap_or_else(|| {
                *repaired = true;
                tracing::warn!("layout.json: missing tabs children");
                Vec::new()
            });
            let raw_len = raw_children.len();
            let mut ids = Vec::new();
            let mut migrated_drops = 0usize;
            let mut repaired_drops = 0usize;
            for child in raw_children {
                match child {
                    RawNode::Panel { .. } => {
                        match normalize_node(child, slot, seen, seen_legacy, repaired) {
                            Ok(Node::Panel(id)) => ids.push(id),
                            Ok(_) => {}
                            Err(DropReason::Migrated) => migrated_drops += 1,
                            Err(DropReason::Repaired) => repaired_drops += 1,
                        }
                    }
                    _ => {
                        *repaired = true;
                        repaired_drops += 1;
                        tracing::warn!("layout.json: dropping non-panel tabs child");
                    }
                }
            }
            match ids.len() {
                0 => {
                    if raw_len >= 2 && migrated_drops > 0 && repaired_drops == 0 {
                        tracing::info!(
                            "layout.json: dropping empty tabs after legacy live migration"
                        );
                        Err(DropReason::Migrated)
                    } else {
                        *repaired = true;
                        tracing::warn!("layout.json: dropping empty tabs");
                        Err(DropReason::Repaired)
                    }
                }
                1 => {
                    if migrated_drops > 0 {
                        tracing::info!(
                            "layout.json: collapsing single-child tabs after legacy live migration"
                        );
                    } else {
                        *repaired = true;
                        tracing::warn!("layout.json: collapsing single-child tabs");
                    }
                    Ok(Node::Panel(ids[0]))
                }
                _ => Ok(Node::Tabs(ids)),
            }
        }
        RawNode::Split {
            orientation,
            ratio,
            start,
            end,
        } => {
            let orientation = match orientation.as_deref() {
                Some(s) => match Orientation::from_id(s) {
                    Some(o) => o,
                    None => {
                        *repaired = true;
                        tracing::warn!(
                            "layout.json: unknown split orientation {s}, using horizontal"
                        );
                        Orientation::Horizontal
                    }
                },
                None => {
                    *repaired = true;
                    tracing::warn!("layout.json: missing split orientation, using horizontal");
                    Orientation::Horizontal
                }
            };
            let ratio = parse_ratio(ratio.as_ref(), repaired);
            let start_n = match start {
                Some(n) => normalize_node(*n, slot, seen, seen_legacy, repaired),
                None => Err(DropReason::Repaired),
            };
            let end_n = match end {
                Some(n) => normalize_node(*n, slot, seen, seen_legacy, repaired),
                None => Err(DropReason::Repaired),
            };
            match (start_n, end_n) {
                (Ok(s), Ok(e)) => Ok(Node::Split {
                    orientation,
                    ratio,
                    start: Box::new(s),
                    end: Box::new(e),
                }),
                (Ok(n), Err(DropReason::Migrated)) | (Err(DropReason::Migrated), Ok(n)) => {
                    tracing::info!("layout.json: collapsing split after legacy live migration");
                    Ok(n)
                }
                (Ok(n), Err(DropReason::Repaired)) | (Err(DropReason::Repaired), Ok(n)) => {
                    *repaired = true;
                    tracing::warn!("layout.json: split missing a child, promoting the other");
                    Ok(n)
                }
                (Err(DropReason::Migrated), Err(DropReason::Migrated)) => Err(DropReason::Migrated),
                (Err(_), Err(_)) => {
                    *repaired = true;
                    tracing::warn!("layout.json: split missing both children");
                    Err(DropReason::Repaired)
                }
            }
        }
    }
}

fn parse_ratio(value: Option<&serde_json::Value>, repaired: &mut bool) -> f64 {
    let Some(v) = value else {
        *repaired = true;
        tracing::warn!("layout.json: missing split ratio, using {RATIO_DEFAULT}");
        return RATIO_DEFAULT;
    };
    let Some(n) = v.as_f64() else {
        *repaired = true;
        tracing::warn!("layout.json: non-numeric split ratio, using {RATIO_DEFAULT}");
        return RATIO_DEFAULT;
    };
    if !n.is_finite() {
        *repaired = true;
        tracing::warn!("layout.json: non-finite split ratio, using {RATIO_DEFAULT}");
        return RATIO_DEFAULT;
    }
    let clamped = n.clamp(RATIO_MIN, RATIO_MAX);
    if clamped != n {
        *repaired = true;
        tracing::warn!("layout.json: clamping split ratio {n} to {clamped}");
    }
    clamped
}

fn video_count(node: &Node) -> usize {
    match node {
        Node::Panel(PanelId::Video) => 1,
        Node::Panel(_) => 0,
        Node::Tabs(ids) => ids.iter().filter(|id| **id == PanelId::Video).count(),
        Node::Split { start, end, .. } => video_count(start) + video_count(end),
    }
}

fn video_in_tabs(node: &Node) -> bool {
    match node {
        Node::Panel(_) => false,
        Node::Tabs(ids) => ids.contains(&PanelId::Video),
        Node::Split { start, end, .. } => video_in_tabs(start) || video_in_tabs(end),
    }
}

fn detail_invariant(node: &Node) -> bool {
    video_count(node) == 1 && !video_in_tabs(node)
}

/// Every panel fits one tree family (detail or live). Edits cannot mix VOD
/// and live panels; which family is the editor's concern via
/// [`DetailLayout::unused_panels`].
fn single_family(node: &Node) -> bool {
    let mut ids = Vec::new();
    collect_panels(node, &mut ids);
    [TreeSlot::Detail(DetailKind::Landscape), TreeSlot::Live]
        .into_iter()
        .any(|slot| ids.iter().all(|id| id.allowed_in(slot)))
}

fn invalid_loaded() -> Loaded {
    tracing::warn!("layout.json: invalid, using defaults");
    Loaded {
        config: LayoutConfig::default(),
        source: LoadSource::Invalid,
    }
}

pub fn layout_path() -> PathBuf {
    layout_path_from_env(std::env::var_os("BILINUX_CONFIG_DIR").as_deref())
}

fn layout_path_from_env(dir: Option<&std::ffi::OsStr>) -> PathBuf {
    dir.filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| gtk4::glib::user_config_dir().join("bilinux"))
        .join("layout.json")
}

pub fn load(path: &Path) -> Loaded {
    match std::fs::read_to_string(path) {
        Ok(raw) => match serde_json::from_str::<serde_json::Value>(&raw) {
            Ok(value) => load_from_value(value),
            Err(_) => invalid_loaded(),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Loaded {
            config: LayoutConfig::default(),
            source: LoadSource::Default,
        },
        Err(_) => invalid_loaded(),
    }
}

fn load_from_value(mut value: serde_json::Value) -> Loaded {
    let version = json_version(&value);
    match version {
        Some(v) if v > LAYOUT_VERSION => {
            tracing::warn!("layout.json: version {v} newer than {LAYOUT_VERSION}, using defaults");
            return Loaded {
                config: LayoutConfig::default(),
                source: LoadSource::TooNew,
            };
        }
        Some(v) if v < LAYOUT_VERSION => {
            value = migrate(value);
        }
        Some(_) | None => {}
    }
    match serde_json::from_value::<RawLayout>(value) {
        Ok(raw) => {
            let (config, repaired) = normalize(raw);
            let source = if repaired {
                LoadSource::Repaired
            } else {
                LoadSource::File
            };
            Loaded { config, source }
        }
        Err(_) => invalid_loaded(),
    }
}

pub fn save(path: &Path, config: &LayoutConfig) -> std::io::Result<()> {
    let body = serde_json::to_vec(&config.to_raw()).map_err(std::io::Error::other)?;
    crate::config::write_atomic_private(path, &body)
}

/// Returns false once its owner is gone; the store then drops it.
type LayoutSubscriber = Rc<dyn Fn(&LayoutConfig) -> bool>;

/// In-process layout handle. Main-thread only (`Rc<RefCell<...>>` is enough).
pub struct LayoutStore {
    inner: RefCell<LayoutConfig>,
    path: PathBuf,
    subs: RefCell<Vec<LayoutSubscriber>>,
}

impl LayoutStore {
    pub fn new(path: PathBuf, config: LayoutConfig) -> Self {
        Self {
            inner: RefCell::new(config),
            path,
            subs: RefCell::new(Vec::new()),
        }
    }

    pub fn load() -> (Self, LoadSource) {
        Self::load_from_path(layout_path())
    }

    fn load_from_path(path: PathBuf) -> (Self, LoadSource) {
        let loaded = load(&path);
        (Self::new(path, loaded.config), loaded.source)
    }

    pub fn current(&self) -> LayoutConfig {
        self.inner.borrow().clone()
    }

    pub fn replace_and_save(&self, cfg: LayoutConfig) -> std::io::Result<()> {
        save(&self.path, &cfg)?;
        *self.inner.borrow_mut() = cfg;
        self.notify();
        Ok(())
    }

    /// Replace the in-memory config and notify subscribers without writing
    /// the file. Used by the SIGUSR2 debug reload.
    pub fn replace_in_memory(&self, cfg: LayoutConfig) {
        *self.inner.borrow_mut() = cfg;
        self.notify();
    }

    /// Set the wanted dynamics column count (clamped to 1–3), save and
    /// notify. The single write path for both the settings page and the
    /// dynamics header button; an unchanged value is a no-op (no write, no
    /// notify), so subscribers that write back cannot loop.
    pub fn set_dynamics_columns(&self, n: u8) -> std::io::Result<()> {
        let n = n.clamp(1, DYNAMICS_COLUMNS_MAX);
        let mut next = self.current();
        if next.home.dynamics_columns == n {
            return Ok(());
        }
        next.home.dynamics_columns = n;
        self.replace_and_save(next)
    }

    /// Page drag-end write-back: set the split ratios of one tree (`slot`)
    /// and save. Returns `Ok(false)` without writing when nothing changes.
    /// Does not notify: no subscriber reads the page trees, and each page
    /// reads [`Self::current`] when it is built.
    pub fn save_ratios(&self, slot: TreeSlot, ratios: &[(NodePath, f64)]) -> std::io::Result<bool> {
        let current = self.current();
        let next = current
            .map_tree(slot, |d| d.with_ratios(ratios))
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?;
        if next == current {
            return Ok(false);
        }
        save(&self.path, &next)?;
        *self.inner.borrow_mut() = next;
        Ok(true)
    }

    pub fn subscribe(&self, f: Box<dyn Fn(&LayoutConfig)>) {
        self.subs
            .borrow_mut()
            .push(Rc::new(move |cfg: &LayoutConfig| {
                f(cfg);
                true
            }));
    }

    /// Subscribe a short-lived owner (a pushed page): `f` returns false
    /// once its owner is gone and is removed on that notify, so opening
    /// many pages does not grow the subscriber list without bound.
    pub fn subscribe_while(&self, f: Box<dyn Fn(&LayoutConfig) -> bool>) {
        self.subs.borrow_mut().push(Rc::from(f));
    }

    fn notify(&self) {
        // Clone config and the subscriber list so both RefCell borrows are
        // dropped before callbacks run (a callback may current()/subscribe()).
        let config = self.inner.borrow().clone();
        let subs = self.subs.borrow().clone();
        let dead: Vec<LayoutSubscriber> = subs.into_iter().filter(|sub| !sub(&config)).collect();
        if !dead.is_empty() {
            self.subs
                .borrow_mut()
                .retain(|sub| !dead.iter().any(|d| Rc::ptr_eq(sub, d)));
        }
    }
}

impl NavLayout {
    /// Visible configurable destinations in user order; may be empty.
    pub fn visible_destinations(&self) -> Vec<NavId> {
        self.items
            .iter()
            .filter(|item| item.visible && item.id.is_configurable())
            .map(|item| item.id)
            .collect()
    }

    /// All reachable destinations, including the always-visible trailing pair.
    pub fn visible_ids(&self) -> Vec<NavId> {
        let mut ids = self.visible_destinations();
        ids.extend(NavId::FIXED_TRAILING);
        ids
    }

    pub fn move_item(&self, from: usize, to: usize) -> Result<Self, EditError> {
        if from >= self.items.len() || to >= self.items.len() {
            return Err(EditError::IndexOutOfRange);
        }
        let mut items = self.items.clone();
        let item = items.remove(from);
        items.insert(to, item);
        Ok(Self {
            position: self.position,
            items,
        })
    }

    pub fn set_visible(&self, id: NavId, visible: bool) -> Result<Self, EditError> {
        if !id.is_configurable() {
            return Err(EditError::CannotHideSettings);
        }
        let mut items = self.items.clone();
        let Some(item) = items.iter_mut().find(|item| item.id == id) else {
            return Err(EditError::NavItemNotFound);
        };
        item.visible = visible;
        Ok(Self {
            position: self.position,
            items,
        })
    }

    pub fn set_position(&self, position: RailSide) -> Self {
        Self {
            position,
            items: self.items.clone(),
        }
    }
}

impl DetailLayout {
    pub fn remove_panel(&self, id: PanelId) -> Result<Self, EditError> {
        if id == PanelId::Video {
            return Err(EditError::CannotRemoveVideo);
        }
        if !contains_panel(&self.root, id) {
            return Err(EditError::PanelNotFound);
        }
        let root = remove_from_node(self.root.clone(), id).ok_or(EditError::WouldBreakInvariant)?;
        finalize_detail(root)
    }

    pub fn add_panel(
        &self,
        id: PanelId,
        target: PanelId,
        placement: Placement,
    ) -> Result<Self, EditError> {
        if contains_panel(&self.root, id) {
            return Err(EditError::PanelAlreadyPresent);
        }
        if !contains_panel(&self.root, target) {
            return Err(EditError::TargetNotFound);
        }
        let mut wrap = |host: Node| wrap_placement(host, id, placement);
        let (root, found) = map_host(self.root.clone(), target, &mut wrap)?;
        if !found {
            return Err(EditError::TargetNotFound);
        }
        finalize_detail(root)
    }

    /// Wrap the node at `path` (a split, tabs, or panel) with `id`.
    pub fn add_panel_at(
        &self,
        id: PanelId,
        path: &[u8],
        placement: Placement,
    ) -> Result<Self, EditError> {
        if contains_panel(&self.root, id) {
            return Err(EditError::PanelAlreadyPresent);
        }
        let mut root = self.root.clone();
        let Some(node) = node_at_mut(&mut root, path) else {
            return Err(EditError::InvalidPath);
        };
        *node = wrap_placement(node.clone(), id, placement)?;
        finalize_detail(root)
    }

    pub fn swap_panels(&self, a: PanelId, b: PanelId) -> Result<Self, EditError> {
        if !contains_panel(&self.root, a) || !contains_panel(&self.root, b) {
            return Err(EditError::PanelNotFound);
        }
        if a == b {
            return Ok(self.clone());
        }
        let mut root = self.root.clone();
        swap_in_node(&mut root, a, b);
        finalize_detail(root)
    }

    pub fn set_ratio(&self, path: &[u8], ratio: f64) -> Result<Self, EditError> {
        if !(RATIO_MIN..=RATIO_MAX).contains(&ratio) {
            return Err(EditError::WouldBreakInvariant);
        }
        let mut root = self.root.clone();
        match node_at_mut(&mut root, path) {
            Some(Node::Split { ratio: slot, .. }) => *slot = ratio,
            Some(_) => return Err(EditError::NotASplit),
            None => return Err(EditError::InvalidPath),
        }
        finalize_detail(root)
    }

    /// Batch [`Self::set_ratio`] for the detail page's drag write-back.
    /// Each ratio is clamped to [`RATIO_MIN`]–[`RATIO_MAX`] and kept to
    /// four decimals; any bad path or non-split fails the whole batch.
    pub fn with_ratios(&self, ratios: &[(NodePath, f64)]) -> Result<Self, EditError> {
        let mut out = self.clone();
        for (path, ratio) in ratios {
            if !ratio.is_finite() {
                return Err(EditError::WouldBreakInvariant);
            }
            let ratio = (ratio.clamp(RATIO_MIN, RATIO_MAX) * 10_000.0).round() / 10_000.0;
            out = out.set_ratio(path, ratio)?;
        }
        Ok(out)
    }

    pub fn set_orientation(
        &self,
        path: &[u8],
        orientation: Orientation,
    ) -> Result<Self, EditError> {
        let mut root = self.root.clone();
        match node_at_mut(&mut root, path) {
            Some(Node::Split {
                orientation: slot, ..
            }) => *slot = orientation,
            Some(_) => return Err(EditError::NotASplit),
            None => return Err(EditError::InvalidPath),
        }
        finalize_detail(root)
    }

    pub fn tabs_to_split(&self, path: &[u8]) -> Result<Self, EditError> {
        let mut root = self.root.clone();
        match node_at_mut(&mut root, path) {
            Some(node) => {
                let Node::Tabs(ids) = node else {
                    return Err(EditError::NotTabs);
                };
                if ids.len() < 2 {
                    return Err(EditError::WouldBreakInvariant);
                }
                let first = ids[0];
                let rest = ids[1..].to_vec();
                let end = if rest.len() == 1 {
                    Node::Panel(rest[0])
                } else {
                    Node::Tabs(rest)
                };
                *node = Node::Split {
                    orientation: Orientation::Horizontal,
                    ratio: RATIO_DEFAULT,
                    start: Box::new(Node::Panel(first)),
                    end: Box::new(end),
                };
            }
            None => return Err(EditError::InvalidPath),
        }
        finalize_detail(root)
    }

    pub fn contains(&self, id: PanelId) -> bool {
        contains_panel(&self.root, id)
    }

    pub fn panels(&self) -> Vec<PanelId> {
        let mut out = Vec::new();
        collect_panels(&self.root, &mut out);
        out
    }

    /// Panels allowed in `slot`'s tree that this tree does not use yet.
    pub fn unused_panels(&self, slot: TreeSlot) -> Vec<PanelId> {
        PanelId::ALL
            .into_iter()
            .filter(|id| id.allowed_in(slot) && !contains_panel(&self.root, *id))
            .collect()
    }

    /// Nearest ancestor split of `id`, with that split's path / orientation / ratio.
    pub fn parent_split(&self, id: PanelId) -> Option<(NodePath, Orientation, f64)> {
        find_parent_split(&self.root, id, &mut Vec::new(), None)
    }

    /// The split at `path`, if that node is a split.
    pub fn split_at(&self, path: &[u8]) -> Option<(Orientation, f64)> {
        match node_at(&self.root, path) {
            Some(Node::Split {
                orientation, ratio, ..
            }) => Some((*orientation, *ratio)),
            _ => None,
        }
    }

    pub fn merge_into_tabs(&self, path: &[u8]) -> Result<Self, EditError> {
        let mut root = self.root.clone();
        match node_at_mut(&mut root, path) {
            Some(node) => {
                if !matches!(node, Node::Split { .. }) {
                    return Err(EditError::NotASplit);
                }
                let mut ids = Vec::new();
                collect_panels(node, &mut ids);
                if ids.contains(&PanelId::Video) {
                    return Err(EditError::CannotPlaceVideoInTabs);
                }
                if ids.len() < 2 {
                    return Err(EditError::WouldBreakInvariant);
                }
                *node = Node::Tabs(ids);
            }
            None => return Err(EditError::InvalidPath),
        }
        finalize_detail(root)
    }
}

fn wrap_placement(host: Node, new_id: PanelId, placement: Placement) -> Result<Node, EditError> {
    match placement {
        Placement::IntoTabs => match host {
            Node::Panel(PanelId::Video) => Err(EditError::CannotPlaceVideoInTabs),
            Node::Panel(id) => Ok(Node::Tabs(vec![id, new_id])),
            Node::Tabs(mut ids) => {
                ids.push(new_id);
                Ok(Node::Tabs(ids))
            }
            Node::Split { .. } => Err(EditError::WouldBreakInvariant),
        },
        Placement::Left | Placement::Right | Placement::Top | Placement::Bottom => {
            let orientation = if matches!(placement, Placement::Left | Placement::Right) {
                Orientation::Horizontal
            } else {
                Orientation::Vertical
            };
            let new_panel = Node::Panel(new_id);
            let (start, end) = match placement {
                Placement::Left | Placement::Top => (new_panel, host),
                _ => (host, new_panel),
            };
            Ok(Node::Split {
                orientation,
                ratio: RATIO_DEFAULT,
                start: Box::new(start),
                end: Box::new(end),
            })
        }
    }
}

fn map_host(
    node: Node,
    target: PanelId,
    f: &mut dyn FnMut(Node) -> Result<Node, EditError>,
) -> Result<(Node, bool), EditError> {
    match node {
        Node::Panel(id) if id == target => Ok((f(Node::Panel(id))?, true)),
        Node::Tabs(ids) if ids.contains(&target) => Ok((f(Node::Tabs(ids))?, true)),
        Node::Split {
            orientation,
            ratio,
            start,
            end,
        } => {
            let (new_start, found) = map_host(*start, target, f)?;
            if found {
                return Ok((
                    Node::Split {
                        orientation,
                        ratio,
                        start: Box::new(new_start),
                        end,
                    },
                    true,
                ));
            }
            let (new_end, found) = map_host(*end, target, f)?;
            Ok((
                Node::Split {
                    orientation,
                    ratio,
                    start: Box::new(new_start),
                    end: Box::new(new_end),
                },
                found,
            ))
        }
        other => Ok((other, false)),
    }
}

fn contains_panel(node: &Node, id: PanelId) -> bool {
    match node {
        Node::Panel(p) => *p == id,
        Node::Tabs(ids) => ids.contains(&id),
        Node::Split { start, end, .. } => contains_panel(start, id) || contains_panel(end, id),
    }
}

fn find_parent_split(
    node: &Node,
    id: PanelId,
    path: &mut NodePath,
    ancestor: Option<(NodePath, Orientation, f64)>,
) -> Option<(NodePath, Orientation, f64)> {
    match node {
        Node::Panel(p) if *p == id => ancestor,
        Node::Tabs(ids) if ids.contains(&id) => ancestor,
        Node::Split {
            orientation,
            ratio,
            start,
            end,
        } => {
            let here = Some((path.clone(), *orientation, *ratio));
            path.push(0);
            if let Some(found) = find_parent_split(start, id, path, here.clone()) {
                path.pop();
                return Some(found);
            }
            path.pop();
            path.push(1);
            let found = find_parent_split(end, id, path, here);
            path.pop();
            found
        }
        _ => None,
    }
}

fn collect_panels(node: &Node, out: &mut Vec<PanelId>) {
    match node {
        Node::Panel(id) => out.push(*id),
        Node::Tabs(ids) => out.extend(ids.iter().copied()),
        Node::Split { start, end, .. } => {
            collect_panels(start, out);
            collect_panels(end, out);
        }
    }
}

fn remove_from_node(node: Node, id: PanelId) -> Option<Node> {
    match node {
        Node::Panel(p) if p == id => None,
        Node::Panel(p) => Some(Node::Panel(p)),
        Node::Tabs(ids) => {
            let ids: Vec<_> = ids.into_iter().filter(|p| *p != id).collect();
            match ids.len() {
                0 => None,
                1 => Some(Node::Panel(ids[0])),
                _ => Some(Node::Tabs(ids)),
            }
        }
        Node::Split {
            orientation,
            ratio,
            start,
            end,
        } => match (remove_from_node(*start, id), remove_from_node(*end, id)) {
            (Some(s), Some(e)) => Some(Node::Split {
                orientation,
                ratio,
                start: Box::new(s),
                end: Box::new(e),
            }),
            (Some(n), None) | (None, Some(n)) => Some(n),
            (None, None) => None,
        },
    }
}

fn swap_in_node(node: &mut Node, a: PanelId, b: PanelId) {
    match node {
        Node::Panel(id) => {
            if *id == a {
                *id = b;
            } else if *id == b {
                *id = a;
            }
        }
        Node::Tabs(ids) => {
            for id in ids {
                if *id == a {
                    *id = b;
                } else if *id == b {
                    *id = a;
                }
            }
        }
        Node::Split { start, end, .. } => {
            swap_in_node(start, a, b);
            swap_in_node(end, a, b);
        }
    }
}

fn node_at<'a>(node: &'a Node, path: &[u8]) -> Option<&'a Node> {
    let mut cur = node;
    for &step in path {
        cur = match cur {
            Node::Split { start, end, .. } => match step {
                0 => start.as_ref(),
                1 => end.as_ref(),
                _ => return None,
            },
            _ => return None,
        };
    }
    Some(cur)
}

fn node_at_mut<'a>(node: &'a mut Node, path: &[u8]) -> Option<&'a mut Node> {
    let mut cur = node;
    for &step in path {
        cur = match cur {
            Node::Split { start, end, .. } => match step {
                0 => start.as_mut(),
                1 => end.as_mut(),
                _ => return None,
            },
            _ => return None,
        };
    }
    Some(cur)
}

fn cleanup_node(node: Node) -> Option<Node> {
    match node {
        Node::Panel(id) => Some(Node::Panel(id)),
        Node::Tabs(ids) => {
            let mut seen = HashSet::new();
            let ids: Vec<_> = ids.into_iter().filter(|id| seen.insert(*id)).collect();
            match ids.len() {
                0 => None,
                1 => Some(Node::Panel(ids[0])),
                _ => Some(Node::Tabs(ids)),
            }
        }
        Node::Split {
            orientation,
            ratio,
            start,
            end,
        } => {
            let ratio = if ratio.is_finite() {
                ratio.clamp(RATIO_MIN, RATIO_MAX)
            } else {
                RATIO_DEFAULT
            };
            match (cleanup_node(*start), cleanup_node(*end)) {
                (Some(s), Some(e)) => Some(Node::Split {
                    orientation,
                    ratio,
                    start: Box::new(s),
                    end: Box::new(e),
                }),
                (Some(n), None) | (None, Some(n)) => Some(n),
                (None, None) => None,
            }
        }
    }
}

fn finalize_detail(node: Node) -> Result<DetailLayout, EditError> {
    let Some(root) = cleanup_node(node) else {
        return Err(EditError::WouldBreakInvariant);
    };
    if !detail_invariant(&root) || !single_family(&root) {
        return Err(EditError::WouldBreakInvariant);
    }
    Ok(DetailLayout { root })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::os::unix::fs::PermissionsExt;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    const SPEC_DEFAULT: &str = r#"{
  "version": 1,
  "nav": {
    "position": "left",
    "items": [
      {"id": "home", "visible": true}, {"id": "dynamics", "visible": true},
      {"id": "search", "visible": true}, {"id": "messages", "visible": true}
    ]
  },
  "home": {"feed_columns": 5, "dynamics_columns": 1},
  "detail": {
    "landscape": {"root": {"type": "split", "orientation": "horizontal", "ratio": 0.7,
      "start": {"type": "split", "orientation": "vertical", "ratio": 0.65,
        "start": {"type": "panel", "panel": "video"},
        "end": {"type": "tabs", "children": [
          {"type": "panel", "panel": "intro"}, {"type": "panel", "panel": "related"}]}},
      "end": {"type": "panel", "panel": "comments"}}},
    "portrait": {"root": {"type": "split", "orientation": "horizontal", "ratio": 0.7,
      "start": {"type": "split", "orientation": "horizontal", "ratio": 0.5,
        "start": {"type": "tabs", "children": [
          {"type": "panel", "panel": "intro"}, {"type": "panel", "panel": "related"}]},
        "end": {"type": "panel", "panel": "video"}},
      "end": {"type": "panel", "panel": "comments"}}}
  },
  "live": {"root": {"type": "split", "orientation": "horizontal", "ratio": 0.75,
    "start": {"type": "split", "orientation": "vertical", "ratio": 0.8,
      "start": {"type": "panel", "panel": "video"},
      "end": {"type": "panel", "panel": "live_info"}},
    "end": {"type": "panel", "panel": "live_chat"}}}
}"#;

    fn tmp_dir() -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "bilinux-layout-{}-{nanos}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("temp dir");
        dir
    }

    fn load_str(s: &str) -> Loaded {
        match serde_json::from_str(s) {
            Ok(v) => load_from_value(v),
            Err(_) => invalid_loaded(),
        }
    }

    fn roundtrip(cfg: &LayoutConfig) -> (LayoutConfig, bool) {
        normalize(cfg.to_raw())
    }

    fn with_landscape(landscape: DetailLayout) -> LayoutConfig {
        LayoutConfig {
            detail: OrientedDetail {
                landscape,
                portrait: default_portrait(),
            },
            ..LayoutConfig::default()
        }
    }

    #[test]
    fn default_json_roundtrip() {
        let cfg = LayoutConfig::default();
        let value = serde_json::to_value(cfg.to_raw()).unwrap();
        let spec: serde_json::Value = serde_json::from_str(SPEC_DEFAULT).unwrap();
        assert_eq!(value, spec);
        let loaded = load_from_value(spec);
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(loaded.config, cfg);
    }

    #[test]
    fn default_has_no_credentials() {
        let json = serde_json::to_string(&LayoutConfig::default().to_raw()).unwrap();
        for needle in [
            "sessdata",
            "SESSDATA",
            "bili_jct",
            "refresh_token",
            "DedeUserID",
            "dedeuserid",
            "bili_ticket",
        ] {
            assert!(
                !json.contains(needle),
                "serialized layout must not contain {needle}: {json}"
            );
        }
    }

    #[test]
    fn normalize_rule1_missing_version() {
        let mut spec: serde_json::Value = serde_json::from_str(SPEC_DEFAULT).unwrap();
        spec.as_object_mut().unwrap().remove("version");
        let loaded = load_from_value(spec);
        assert_eq!(loaded.source, LoadSource::Repaired);
        assert_eq!(loaded.config.version, LAYOUT_VERSION);
        assert_eq!(loaded.config.nav, NavLayout::default());
    }

    #[test]
    fn normalize_rule1_too_new_does_not_write() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let body = r#"{"version":999,"nav":{"position":"right","items":[]}}"#;
        std::fs::write(&path, body).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.source, LoadSource::TooNew);
        assert_eq!(loaded.config, LayoutConfig::default());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn repair_does_not_write_file() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let body = r#"{"version":1,"nav":{"position":"sideways"}}"#;
        std::fs::write(&path, body).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.source, LoadSource::Repaired);
        assert_eq!(loaded.config.nav.position, RailSide::Left);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn migrate_v1_is_identity() {
        let v = serde_json::json!({"version": 1, "nav": {"position": "left"}});
        assert_eq!(migrate(v.clone()), v);
    }

    #[test]
    fn normalize_rule2_nav_repairs() {
        let loaded = load_str(
            r#"{
            "version":1,
            "nav":{"position":"sideways","items":[
                {"id":"search","visible":false},
                {"id":"foo","visible":true},
                {"id":"search","visible":true},
                {"id":"settings","visible":false}
            ]},
            "home":{"feed_columns":4,"dynamics_columns":1},
            "detail":{"root":{"type":"panel","panel":"video"}}
        }"#,
        );
        assert_eq!(loaded.source, LoadSource::Repaired);
        assert_eq!(loaded.config.nav.position, RailSide::Left);
        let ids: Vec<_> = loaded.config.nav.items.iter().map(|i| i.id).collect();
        assert_eq!(
            ids,
            vec![NavId::Search, NavId::Home, NavId::Dynamics, NavId::Messages,]
        );
        assert!(
            loaded
                .config
                .nav
                .visible_ids()
                .ends_with(&NavId::FIXED_TRAILING)
        );
        assert_eq!(loaded.config.nav.items[0].id, NavId::Search);
        assert!(!loaded.config.nav.items[0].visible);
    }

    #[test]
    fn normalize_rule3_home_defaults_and_clamp() {
        let clamp = load_str(r#"{"version":1,"home":{"feed_columns":9,"dynamics_columns":0}}"#);
        assert_eq!(clamp.source, LoadSource::Repaired);
        assert_eq!(clamp.config.home.feed_columns, 6);
        assert_eq!(clamp.config.home.dynamics_columns, 1);

        let non_int =
            load_str(r#"{"version":1,"home":{"feed_columns":3.5,"dynamics_columns":"x"}}"#);
        assert_eq!(non_int.source, LoadSource::Repaired);
        assert_eq!(non_int.config.home.feed_columns, 5);
        assert_eq!(non_int.config.home.dynamics_columns, 1);
    }

    #[test]
    fn normalize_rule4_unknown_and_duplicate_panels() {
        let loaded = load_str(
            r#"{
            "version":1,
            "detail":{"root":{
                "type":"split","orientation":"horizontal","ratio":0.7,
                "start":{"type":"panel","panel":"video"},
                "end":{"type":"tabs","children":[
                    {"type":"panel","panel":"intro"},
                    {"type":"panel","panel":"chapters"},
                    {"type":"panel","panel":"intro"},
                    {"type":"panel","panel":"parts"}
                ]}
            }}
        }"#,
        );
        assert_eq!(loaded.source, LoadSource::Repaired);
        assert_eq!(
            loaded.config.detail.landscape.root,
            Node::Split {
                orientation: Orientation::Horizontal,
                ratio: 0.7,
                start: Box::new(Node::Panel(PanelId::Video)),
                end: Box::new(Node::Tabs(vec![PanelId::Intro, PanelId::Parts])),
            }
        );
        assert_eq!(loaded.config.detail.portrait, default_portrait());
    }

    #[test]
    fn normalize_rule4_empty_and_single_tabs_and_missing_split_child() {
        let empty = load_str(
            r#"{
            "version":1,
            "detail":{"root":{
                "type":"split","orientation":"horizontal","ratio":0.7,
                "start":{"type":"panel","panel":"video"},
                "end":{"type":"tabs","children":[]}
            }}
        }"#,
        );
        assert_eq!(empty.source, LoadSource::Repaired);
        assert_eq!(
            empty.config.detail.landscape.root,
            Node::Panel(PanelId::Video)
        );

        let single = load_str(
            r#"{
            "version":1,
            "detail":{"root":{
                "type":"split","orientation":"horizontal","ratio":0.7,
                "start":{"type":"panel","panel":"video"},
                "end":{"type":"tabs","children":[{"type":"panel","panel":"intro"}]}
            }}
        }"#,
        );
        assert_eq!(single.source, LoadSource::Repaired);
        assert_eq!(
            single.config.detail.landscape.root,
            Node::Split {
                orientation: Orientation::Horizontal,
                ratio: 0.7,
                start: Box::new(Node::Panel(PanelId::Video)),
                end: Box::new(Node::Panel(PanelId::Intro)),
            }
        );

        let missing = load_str(
            r#"{
            "version":1,
            "detail":{"root":{
                "type":"split","orientation":"horizontal","ratio":0.7,
                "start":{"type":"panel","panel":"video"}
            }}
        }"#,
        );
        assert_eq!(missing.source, LoadSource::Repaired);
        assert_eq!(
            missing.config.detail.landscape.root,
            Node::Panel(PanelId::Video)
        );
    }

    #[test]
    fn normalize_rule4_ratio_clamp() {
        let loaded = load_str(
            r#"{
            "version":1,
            "detail":{"root":{
                "type":"split","orientation":"horizontal","ratio":0.01,
                "start":{"type":"panel","panel":"video"},
                "end":{"type":"panel","panel":"intro"}
            }}
        }"#,
        );
        assert_eq!(loaded.source, LoadSource::Repaired);
        match loaded.config.detail.landscape.root {
            Node::Split { ratio, .. } => assert_eq!(ratio, RATIO_MIN),
            other => panic!("expected split, got {other:?}"),
        }
    }

    #[test]
    fn normalize_rule5_video_in_tabs_resets_only_detail() {
        let loaded = load_str(
            r#"{
            "version":1,
            "nav":{"position":"right","items":[{"id":"search","visible":true}]},
            "home":{"feed_columns":2,"dynamics_columns":2},
            "detail":{"root":{"type":"tabs","children":[
                {"type":"panel","panel":"video"},
                {"type":"panel","panel":"intro"}
            ]}}
        }"#,
        );
        assert_eq!(loaded.source, LoadSource::Repaired);
        assert_eq!(loaded.config.nav.position, RailSide::Right);
        assert_eq!(loaded.config.home.feed_columns, 2);
        assert_eq!(loaded.config.detail.landscape, default_landscape());
        assert_eq!(loaded.config.detail.portrait, default_portrait());
    }

    #[test]
    fn normalize_rule5_two_videos_keeps_first_if_valid() {
        let loaded = load_str(
            r#"{
            "version":1,
            "detail":{"root":{
                "type":"split","orientation":"horizontal","ratio":0.5,
                "start":{"type":"panel","panel":"video"},
                "end":{"type":"panel","panel":"video"}
            }}
        }"#,
        );
        assert_eq!(loaded.source, LoadSource::Repaired);
        assert_eq!(
            loaded.config.detail.landscape.root,
            Node::Panel(PanelId::Video)
        );
        assert_eq!(loaded.config.detail.portrait, default_portrait());
    }

    #[test]
    fn normalize_rule6_invalid_and_not_found() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let body = r#"{"version":1,"nav":{"#;
        std::fs::write(&path, body).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.source, LoadSource::Invalid);
        assert_eq!(loaded.config, LayoutConfig::default());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);

        let missing = dir.join("nope.json");
        let loaded = load(&missing);
        assert_eq!(loaded.source, LoadSource::Default);
        assert!(!missing.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn save_reload_matches() {
        let dir = tmp_dir();
        let path = dir.join("cfg").join("layout.json");
        let cfg = LayoutConfig::default();
        save(&path, &cfg).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(loaded.config, cfg);
        let meta = std::fs::metadata(&path).unwrap();
        assert_eq!(meta.permissions().mode() & 0o777, 0o600);
        let dir_meta = std::fs::metadata(path.parent().unwrap()).unwrap();
        assert_eq!(dir_meta.permissions().mode() & 0o777, 0o700);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn bilinux_config_dir_isolates_layout_json() {
        let dir = tmp_dir();
        let path = layout_path_from_env(Some(dir.as_os_str()));
        let default = gtk4::glib::user_config_dir().join("bilinux/layout.json");
        assert_eq!(layout_path_from_env(None), default);
        assert_eq!(
            layout_path_from_env(Some(std::ffi::OsStr::new(""))),
            default
        );
        assert_eq!(path, dir.join("layout.json"));
        save(&path, &LayoutConfig::default()).unwrap();
        let (store, source) = LayoutStore::load_from_path(path);
        assert_eq!(source, LoadSource::File);
        assert_eq!(store.current(), LayoutConfig::default());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nav_move_item_ok_and_reject() {
        let nav = NavLayout::default();
        let moved = nav.move_item(0, 3).unwrap();
        assert_eq!(moved.items[3].id, NavId::Home);
        assert_eq!(moved.items[0].id, NavId::Dynamics);
        let before = nav.clone();
        assert_eq!(nav.move_item(9, 0), Err(EditError::IndexOutOfRange));
        for fixed_index in [4, 5] {
            assert_eq!(
                nav.move_item(0, fixed_index),
                Err(EditError::IndexOutOfRange)
            );
            assert_eq!(
                nav.move_item(fixed_index, 0),
                Err(EditError::IndexOutOfRange)
            );
        }
        assert_eq!(nav, before);
    }

    #[test]
    fn nav_set_visible_ok_and_reject() {
        let nav = NavLayout::default();
        let hidden = nav.set_visible(NavId::Search, false).unwrap();
        assert!(
            !hidden
                .items
                .iter()
                .find(|i| i.id == NavId::Search)
                .unwrap()
                .visible
        );
        let before = nav.clone();
        for id in NavId::FIXED_TRAILING {
            for visible in [true, false] {
                assert_eq!(
                    nav.set_visible(id, visible),
                    Err(EditError::CannotHideSettings)
                );
            }
        }
        assert_eq!(nav, before);
    }

    #[test]
    fn nav_set_position() {
        let nav = NavLayout::default().set_position(RailSide::Right);
        assert_eq!(nav.position, RailSide::Right);
        assert_eq!(nav.items, NavLayout::default().items);
    }

    #[test]
    fn detail_remove_panel_ok_and_reject() {
        let detail = DetailLayout::default();
        let removed = detail.remove_panel(PanelId::Related).unwrap();
        match &removed.root {
            Node::Split { end, .. } => {
                assert_eq!(
                    **end,
                    Node::Tabs(vec![PanelId::Intro, PanelId::Parts, PanelId::Comments])
                );
            }
            other => panic!("{other:?}"),
        }
        let before = detail.clone();
        assert_eq!(
            detail.remove_panel(PanelId::Video),
            Err(EditError::CannotRemoveVideo)
        );
        assert_eq!(detail, before);
        assert_eq!(
            removed.remove_panel(PanelId::Related),
            Err(EditError::PanelNotFound)
        );
    }

    #[test]
    fn detail_add_panel_ok_and_reject() {
        let detail = DetailLayout::default()
            .remove_panel(PanelId::Related)
            .unwrap();
        let added = detail
            .add_panel(PanelId::Related, PanelId::Intro, Placement::IntoTabs)
            .unwrap();
        match &added.root {
            Node::Split { end, .. } => {
                assert_eq!(
                    **end,
                    Node::Tabs(vec![
                        PanelId::Intro,
                        PanelId::Parts,
                        PanelId::Comments,
                        PanelId::Related,
                    ])
                );
            }
            other => panic!("{other:?}"),
        }
        let before = detail.clone();
        assert_eq!(
            detail.add_panel(PanelId::Intro, PanelId::Parts, Placement::Right),
            Err(EditError::PanelAlreadyPresent)
        );
        assert_eq!(detail, before);
        assert_eq!(
            detail.add_panel(PanelId::Related, PanelId::Video, Placement::IntoTabs),
            Err(EditError::CannotPlaceVideoInTabs)
        );
        assert_eq!(detail, before);
        assert_eq!(
            detail.add_panel(PanelId::Related, PanelId::Related, Placement::Left),
            Err(EditError::TargetNotFound)
        );
        assert_eq!(detail, before);
    }

    #[test]
    fn detail_add_panel_sides_and_into_lone_panel() {
        let detail = DetailLayout::default()
            .remove_panel(PanelId::Related)
            .unwrap();

        fn assert_wrapped_video(root: &Node, placement: Placement) {
            let Node::Split {
                start, end, ratio, ..
            } = root
            else {
                panic!("expected outer split, got {root:?}");
            };
            assert_eq!(*ratio, 0.7);
            assert_eq!(
                **end,
                Node::Tabs(vec![PanelId::Intro, PanelId::Parts, PanelId::Comments])
            );
            let Node::Split {
                orientation,
                ratio,
                start,
                end,
            } = start.as_ref()
            else {
                panic!("expected wrap around video, got {start:?}");
            };
            assert_eq!(*ratio, RATIO_DEFAULT);
            match placement {
                Placement::Left => {
                    assert_eq!(*orientation, Orientation::Horizontal);
                    assert_eq!(**start, Node::Panel(PanelId::Related));
                    assert_eq!(**end, Node::Panel(PanelId::Video));
                }
                Placement::Right => {
                    assert_eq!(*orientation, Orientation::Horizontal);
                    assert_eq!(**start, Node::Panel(PanelId::Video));
                    assert_eq!(**end, Node::Panel(PanelId::Related));
                }
                Placement::Top => {
                    assert_eq!(*orientation, Orientation::Vertical);
                    assert_eq!(**start, Node::Panel(PanelId::Related));
                    assert_eq!(**end, Node::Panel(PanelId::Video));
                }
                Placement::Bottom => {
                    assert_eq!(*orientation, Orientation::Vertical);
                    assert_eq!(**start, Node::Panel(PanelId::Video));
                    assert_eq!(**end, Node::Panel(PanelId::Related));
                }
                Placement::IntoTabs => panic!("sides only"),
            }
        }

        let left = detail
            .add_panel(PanelId::Related, PanelId::Video, Placement::Left)
            .unwrap();
        assert_wrapped_video(&left.root, Placement::Left);

        let right = detail
            .add_panel(PanelId::Related, PanelId::Video, Placement::Right)
            .unwrap();
        assert_wrapped_video(&right.root, Placement::Right);

        let top = detail
            .add_panel(PanelId::Related, PanelId::Video, Placement::Top)
            .unwrap();
        assert_wrapped_video(&top.root, Placement::Top);

        let bottom = detail
            .add_panel(PanelId::Related, PanelId::Video, Placement::Bottom)
            .unwrap();
        assert_wrapped_video(&bottom.root, Placement::Bottom);

        let stripped = DetailLayout::default()
            .remove_panel(PanelId::Related)
            .unwrap()
            .remove_panel(PanelId::Parts)
            .unwrap()
            .remove_panel(PanelId::Comments)
            .unwrap();
        let into = stripped
            .add_panel(PanelId::Parts, PanelId::Intro, Placement::IntoTabs)
            .unwrap();
        match &into.root {
            Node::Split { end, .. } => {
                assert_eq!(**end, Node::Tabs(vec![PanelId::Intro, PanelId::Parts]));
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn detail_swap_panels_ok_and_reject() {
        let detail = DetailLayout::default();
        let swapped = detail.swap_panels(PanelId::Intro, PanelId::Parts).unwrap();
        match &swapped.root {
            Node::Split { end, .. } => {
                assert_eq!(
                    **end,
                    Node::Tabs(vec![
                        PanelId::Parts,
                        PanelId::Intro,
                        PanelId::Comments,
                        PanelId::Related,
                    ])
                );
            }
            other => panic!("{other:?}"),
        }
        let before = detail.clone();
        assert_eq!(
            detail.swap_panels(PanelId::Video, PanelId::Intro),
            Err(EditError::WouldBreakInvariant)
        );
        assert_eq!(detail, before);
    }

    #[test]
    fn detail_set_ratio_ok_and_reject() {
        let detail = DetailLayout::default();
        for ok_ratio in [RATIO_MIN, 0.4, 0.9, RATIO_MAX] {
            let changed = detail.set_ratio(&[], ok_ratio).unwrap();
            match changed.root {
                Node::Split { ratio, .. } => assert_eq!(ratio, ok_ratio),
                other => panic!("{other:?}"),
            }
        }
        let before = detail.clone();
        assert_eq!(
            detail.set_ratio(&[], 0.01),
            Err(EditError::WouldBreakInvariant)
        );
        assert_eq!(
            detail.set_ratio(&[], 0.99),
            Err(EditError::WouldBreakInvariant)
        );
        assert_eq!(detail.set_ratio(&[0], 0.4), Err(EditError::NotASplit));
        assert_eq!(detail.set_ratio(&[2], 0.4), Err(EditError::InvalidPath));
        assert_eq!(detail, before);
    }

    #[test]
    fn normalize_accepts_legacy_and_wide_ratios_without_repair() {
        for r in [RATIO_MIN, 0.07, 15.0 / 100.0, 85.0 / 100.0, 0.93, RATIO_MAX] {
            let mut cfg = LayoutConfig::default();
            cfg.detail.landscape = cfg.detail.landscape.set_ratio(&[], r).unwrap();
            cfg.detail.portrait = cfg.detail.portrait.set_ratio(&[], r).unwrap();
            let json = serde_json::to_string(&cfg.to_raw()).unwrap();
            let loaded = load_str(&json);
            assert_eq!(
                loaded.source,
                LoadSource::File,
                "ratio {r} should load without repair"
            );
            assert_eq!(loaded.config.detail.landscape.split_at(&[]).unwrap().1, r);
            assert_eq!(loaded.config.detail.portrait.split_at(&[]).unwrap().1, r);
        }
    }

    #[test]
    fn detail_set_orientation_ok_and_reject() {
        let detail = DetailLayout::default();
        let changed = detail.set_orientation(&[], Orientation::Vertical).unwrap();
        match changed.root {
            Node::Split { orientation, .. } => {
                assert_eq!(orientation, Orientation::Vertical);
            }
            other => panic!("{other:?}"),
        }
        let before = detail.clone();
        assert_eq!(
            detail.set_orientation(&[0], Orientation::Vertical),
            Err(EditError::NotASplit)
        );
        assert_eq!(detail, before);
    }

    #[test]
    fn detail_tabs_to_split_ok_and_reject() {
        let detail = DetailLayout::default();
        let split = detail.tabs_to_split(&[1]).unwrap();
        match &split.root {
            Node::Split { end, .. } => match end.as_ref() {
                Node::Split {
                    start,
                    end: rest,
                    ratio,
                    orientation,
                } => {
                    assert_eq!(**start, Node::Panel(PanelId::Intro));
                    assert_eq!(
                        **rest,
                        Node::Tabs(vec![PanelId::Parts, PanelId::Comments, PanelId::Related])
                    );
                    assert_eq!(*ratio, RATIO_DEFAULT);
                    assert_eq!(*orientation, Orientation::Horizontal);
                }
                other => panic!("{other:?}"),
            },
            other => panic!("{other:?}"),
        }
        let before = detail.clone();
        assert_eq!(detail.tabs_to_split(&[]), Err(EditError::NotTabs));
        assert_eq!(detail, before);
    }

    #[test]
    fn detail_merge_into_tabs_ok_and_reject() {
        let three = presets()
            .into_iter()
            .find(|(name, _)| *name == "三栏")
            .unwrap()
            .1;
        let merged = three.merge_into_tabs(&[1]).unwrap();
        match &merged.root {
            Node::Split { end, .. } => {
                assert_eq!(
                    **end,
                    Node::Tabs(vec![
                        PanelId::Intro,
                        PanelId::Parts,
                        PanelId::Comments,
                        PanelId::Related,
                    ])
                );
            }
            other => panic!("{other:?}"),
        }
        let before = three.clone();
        assert_eq!(
            three.merge_into_tabs(&[]),
            Err(EditError::CannotPlaceVideoInTabs)
        );
        assert_eq!(three.merge_into_tabs(&[0]), Err(EditError::NotASplit));
        assert_eq!(three, before);
    }

    #[test]
    fn edit_results_normalize_idempotent() {
        let detail = DetailLayout::default();
        let three = presets()
            .into_iter()
            .find(|(name, _)| *name == "三栏")
            .unwrap()
            .1;
        let ops: Vec<DetailLayout> = vec![
            detail.remove_panel(PanelId::Related).unwrap(),
            detail
                .remove_panel(PanelId::Related)
                .unwrap()
                .add_panel(PanelId::Related, PanelId::Intro, Placement::IntoTabs)
                .unwrap(),
            detail
                .remove_panel(PanelId::Related)
                .unwrap()
                .add_panel(PanelId::Related, PanelId::Video, Placement::Right)
                .unwrap(),
            detail
                .swap_panels(PanelId::Intro, PanelId::Comments)
                .unwrap(),
            detail.set_ratio(&[], 0.4).unwrap(),
            detail.set_orientation(&[], Orientation::Vertical).unwrap(),
            detail.tabs_to_split(&[1]).unwrap(),
            three.merge_into_tabs(&[1]).unwrap(),
        ];
        for after in ops {
            let cfg = with_landscape(after.clone());
            let (again, repaired) = roundtrip(&cfg);
            assert!(!repaired, "{after:?}");
            assert_eq!(again.detail.landscape, after);
            assert_eq!(again.detail.portrait, default_portrait());
        }
    }

    #[test]
    fn presets_pass_normalize_unmodified() {
        for (name, detail) in presets() {
            assert!(detail_invariant(&detail.root), "{name}");
            let cfg = with_landscape(detail.clone());
            let (again, repaired) = roundtrip(&cfg);
            assert!(!repaired, "{name}");
            assert_eq!(again.detail.landscape, detail, "{name}");
        }
    }

    #[test]
    fn old_nav_without_messages_gains_it_visible() {
        // A valid legacy file with settings first and search hidden.
        let mut v = serde_json::to_value(LayoutConfig::default().to_raw()).unwrap();
        v["nav"]["items"] = serde_json::json!([
            {"id":"settings","visible":true},
            {"id":"home","visible":true},
            {"id":"dynamics","visible":true},
            {"id":"mine","visible":true},
            {"id":"search","visible":false}
        ]);
        let loaded = load_from_value(v);
        assert_eq!(
            loaded.source,
            LoadSource::File,
            "a new destination is not a repair"
        );
        let nav = &loaded.config.nav;
        let ids: Vec<NavId> = nav.items.iter().map(|i| i.id).collect();
        assert_eq!(
            ids,
            vec![NavId::Home, NavId::Dynamics, NavId::Search, NavId::Messages,],
            "new destinations append after configurable items"
        );
        assert!(nav.visible_ids().contains(&NavId::Messages));
        let search = nav.items.iter().find(|i| i.id == NavId::Search).unwrap();
        assert!(!search.visible, "existing items keep their state");
    }

    #[test]
    fn nav_missing_fixed_items_is_not_a_repair() {
        let mut v = serde_json::to_value(LayoutConfig::default().to_raw()).unwrap();
        v["nav"]["items"] = serde_json::json!([
            {"id":"home","visible":true},
            {"id":"dynamics","visible":true},
            {"id":"mine","visible":true},
            {"id":"search","visible":true},
            {"id":"messages","visible":true}
        ]);
        let loaded = load_from_value(v);
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(loaded.config.nav.items.len(), NavId::CONFIGURABLE.len());
        assert!(
            loaded
                .config
                .nav
                .visible_ids()
                .ends_with(&NavId::FIXED_TRAILING)
        );
    }

    #[test]
    fn nav_visible_ids_skips_hidden() {
        let nav = NavLayout::default()
            .set_visible(NavId::Dynamics, false)
            .unwrap();
        assert_eq!(
            nav.visible_ids(),
            vec![
                NavId::Home,
                NavId::Search,
                NavId::Messages,
                NavId::Mine,
                NavId::Settings,
            ]
        );
        assert_eq!(
            nav.visible_destinations(),
            vec![NavId::Home, NavId::Search, NavId::Messages]
        );
    }

    #[test]
    fn old_fixed_nav_entries_migrate_silently_without_writing() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let mut value = serde_json::to_value(LayoutConfig::default().to_raw()).unwrap();
        value["nav"]["items"] = serde_json::json!([
            {"id":"settings","visible":false},
            {"id":"search","visible":false},
            {"id":"mine"},
            {"id":"settings"},
            {"id":"home","visible":true},
            {"id":"mine","visible":false},
            {"id":"messages","visible":true},
            {"id":"dynamics","visible":true}
        ]);
        let body = serde_json::to_string(&value).unwrap();
        std::fs::write(&path, &body).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        assert_eq!(
            loaded
                .config
                .nav
                .items
                .iter()
                .map(|item| item.id)
                .collect::<Vec<_>>(),
            vec![NavId::Search, NavId::Home, NavId::Messages, NavId::Dynamics]
        );
        assert_eq!(
            loaded.config.nav.visible_ids(),
            vec![
                NavId::Home,
                NavId::Messages,
                NavId::Dynamics,
                NavId::Mine,
                NavId::Settings
            ]
        );
        save(&path, &loaded.config).unwrap();
        let saved: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            saved["nav"]["items"]
                .as_array()
                .unwrap()
                .iter()
                .all(|item| {
                    NavId::from_id(item["id"].as_str().unwrap())
                        .unwrap()
                        .is_configurable()
                })
        );
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn all_configurable_nav_hidden_falls_back_to_mine() {
        let mut nav = NavLayout::default();
        for id in NavId::CONFIGURABLE {
            assert!(id.is_configurable());
            nav = nav.set_visible(id, false).unwrap();
        }
        assert!(nav.visible_destinations().is_empty());
        assert_eq!(nav.visible_ids(), NavId::FIXED_TRAILING);
        assert_eq!(nav.visible_ids()[0], NavId::Mine);
        for id in NavId::FIXED_TRAILING {
            assert!(!id.is_configurable());
        }
        let cfg = LayoutConfig {
            nav,
            ..LayoutConfig::default()
        };
        let (again, repaired) = roundtrip(&cfg);
        assert!(!repaired);
        assert_eq!(again, cfg);
    }

    #[test]
    fn store_replace_in_memory_does_not_write() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let original = LayoutConfig::default();
        save(&path, &original).unwrap();
        let store = Rc::new(LayoutStore::new(path.clone(), original.clone()));
        let seen = Rc::new(RefCell::new(None));
        let seen2 = Rc::clone(&seen);
        store.subscribe(Box::new(move |cfg| {
            seen2.replace(Some(cfg.clone()));
        }));
        let mut next = LayoutConfig::default();
        next.nav.position = RailSide::Top;
        store.replace_in_memory(next.clone());
        assert_eq!(store.current(), next);
        assert_eq!(seen.borrow().as_ref(), Some(&next));
        let on_disk = load(&path);
        assert_eq!(on_disk.config, original);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn store_replace_and_save_and_subscribe() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let store = Rc::new(LayoutStore::new(path.clone(), LayoutConfig::default()));
        let seen = Rc::new(RefCell::new(None));
        let seen2 = Rc::clone(&seen);
        let store_cb = Rc::clone(&store);
        store.subscribe(Box::new(move |cfg| {
            assert_eq!(store_cb.current(), *cfg);
            seen2.replace(Some(cfg.clone()));
        }));
        let mut next = LayoutConfig::default();
        next.home.feed_columns = 3;
        store.replace_and_save(next.clone()).unwrap();
        assert_eq!(store.current(), next);
        assert_eq!(seen.borrow().as_ref(), Some(&next));
        let loaded = load(&path);
        assert_eq!(loaded.config, next);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn store_notify_drops_borrow_before_callbacks() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let store = Rc::new(LayoutStore::new(path, LayoutConfig::default()));
        let extra = Rc::clone(&store);
        store.subscribe(Box::new(move |_| {
            extra.subscribe(Box::new(|_| {}));
            let _ = extra.current();
        }));
        let mut next = LayoutConfig::default();
        next.home.feed_columns = 5;
        store.replace_and_save(next).unwrap();
        assert_eq!(store.subs.borrow().len(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn store_set_dynamics_columns_clamps_and_skips_unchanged() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let store = LayoutStore::new(path.clone(), LayoutConfig::default());
        let calls = Rc::new(Cell::new(0u32));
        let calls2 = Rc::clone(&calls);
        store.subscribe(Box::new(move |_| calls2.set(calls2.get() + 1)));
        // Default is 1: unchanged, nothing written or notified.
        store.set_dynamics_columns(1).unwrap();
        assert_eq!(calls.get(), 0);
        assert!(!path.exists());
        store.set_dynamics_columns(9).unwrap();
        assert_eq!(store.current().home.dynamics_columns, 3);
        assert_eq!(calls.get(), 1);
        assert_eq!(load(&path).config.home.dynamics_columns, 3);
        store.set_dynamics_columns(3).unwrap();
        assert_eq!(calls.get(), 1);
        store.set_dynamics_columns(0).unwrap();
        assert_eq!(store.current().home.dynamics_columns, 1);
        assert_eq!(calls.get(), 2);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn store_subscribe_while_drops_dead_subscribers() {
        let dir = tmp_dir();
        let store = LayoutStore::new(dir.join("layout.json"), LayoutConfig::default());
        let alive = Rc::new(Cell::new(true));
        let calls = Rc::new(Cell::new(0u32));
        {
            let alive = Rc::clone(&alive);
            let calls = Rc::clone(&calls);
            store.subscribe_while(Box::new(move |_| {
                if !alive.get() {
                    return false;
                }
                calls.set(calls.get() + 1);
                true
            }));
        }
        store.replace_in_memory(LayoutConfig::default());
        assert_eq!(calls.get(), 1);
        assert_eq!(store.subs.borrow().len(), 1);
        alive.set(false);
        store.replace_in_memory(LayoutConfig::default());
        assert_eq!(store.subs.borrow().len(), 0);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn store_save_failure_keeps_memory() {
        let dir = tmp_dir();
        let blocker = dir.join("not-a-dir");
        std::fs::write(&blocker, "x").unwrap();
        let store = LayoutStore::new(blocker.join("layout.json"), LayoutConfig::default());
        let original = store.current();
        let mut next = LayoutConfig::default();
        next.home.feed_columns = 2;
        assert!(store.replace_and_save(next).is_err());
        assert_eq!(store.current(), original);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn store_save_ratios_only_touches_target_tree() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let store = LayoutStore::new(path.clone(), LayoutConfig::default());
        let calls = Rc::new(Cell::new(0u32));
        let calls2 = Rc::clone(&calls);
        store.subscribe(Box::new(move |_| calls2.set(calls2.get() + 1)));
        let before = store.current();
        let wrote = store
            .save_ratios(
                TreeSlot::Detail(DetailKind::Landscape),
                &[(vec![], 0.612_345), (vec![0], 0.99)],
            )
            .unwrap();
        assert!(wrote);
        // Not notified: subscribers do not read `detail`.
        assert_eq!(calls.get(), 0);
        let after = store.current();
        assert_eq!(after.detail.landscape.split_at(&[]).unwrap().1, 0.6123);
        assert_eq!(after.detail.landscape.split_at(&[0]).unwrap().1, RATIO_MAX);
        assert_eq!(after.detail.portrait, before.detail.portrait);
        assert_eq!(after.nav, before.nav);
        assert_eq!(after.home, before.home);
        assert_eq!(load(&path).config, after);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn store_save_ratios_skips_unchanged() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let store = LayoutStore::new(path.clone(), LayoutConfig::default());
        let current = store.current().detail.portrait;
        let same: Vec<(NodePath, f64)> = [vec![], vec![0]]
            .into_iter()
            .map(|p| {
                let ratio = current.split_at(&p).unwrap().1;
                (p, ratio)
            })
            .collect();
        assert!(
            !store
                .save_ratios(TreeSlot::Detail(DetailKind::Portrait), &same)
                .unwrap()
        );
        assert!(!path.exists());
        assert!(
            store
                .save_ratios(TreeSlot::Detail(DetailKind::Portrait), &[(vec![], 0.6)])
                .unwrap()
        );
        let mtime = std::fs::metadata(&path).unwrap().modified().unwrap();
        // Rounds to the same stored value: no second write.
        assert!(
            !store
                .save_ratios(
                    TreeSlot::Detail(DetailKind::Portrait),
                    &[(vec![], 0.600_001)]
                )
                .unwrap()
        );
        assert_eq!(std::fs::metadata(&path).unwrap().modified().unwrap(), mtime);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn too_new_file_disallows_autosave() {
        assert!(!LoadSource::TooNew.allows_autosave());
        for source in [
            LoadSource::Default,
            LoadSource::File,
            LoadSource::Repaired,
            LoadSource::Invalid,
        ] {
            assert!(source.allows_autosave());
        }
    }

    #[test]
    fn store_save_ratios_rejects_bad_path_without_writing() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let store = LayoutStore::new(path.clone(), LayoutConfig::default());
        let before = store.current();
        // [0, 0] is the video panel, [5] does not exist, NaN is rejected.
        for bad in [
            vec![(vec![0, 0], 0.5)],
            vec![(vec![], 0.5), (vec![5], 0.5)],
            vec![(vec![], f64::NAN)],
        ] {
            let err = store
                .save_ratios(TreeSlot::Detail(DetailKind::Landscape), &bad)
                .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        }
        assert_eq!(store.current(), before);
        assert!(!path.exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn unused_panels_empty_on_default() {
        let detail = DetailLayout::default();
        assert!(
            detail
                .unused_panels(TreeSlot::Detail(DetailKind::Landscape))
                .is_empty()
        );
        assert_eq!(detail.panels().len(), 5);
        assert!(detail.contains(PanelId::Video));
    }

    #[test]
    fn parent_split_of_default_tabs() {
        let detail = DetailLayout::default();
        let (path, orientation, ratio) = detail.parent_split(PanelId::Comments).unwrap();
        assert!(path.is_empty());
        assert_eq!(orientation, Orientation::Horizontal);
        assert_eq!(ratio, 0.7);
        let (vpath, _, _) = detail.parent_split(PanelId::Video).unwrap();
        assert!(vpath.is_empty());
    }

    #[test]
    fn unused_and_parent_after_remove() {
        let detail = DetailLayout::default()
            .remove_panel(PanelId::Related)
            .unwrap();
        assert_eq!(
            detail.unused_panels(TreeSlot::Detail(DetailKind::Landscape)),
            vec![PanelId::Related]
        );
        assert!(!detail.contains(PanelId::Related));
    }

    #[test]
    fn left_column_preset_nests_intro_under_video() {
        let detail = presets()
            .into_iter()
            .find(|(name, _)| *name == "左列")
            .unwrap()
            .1;
        match &detail.root {
            Node::Split {
                orientation: Orientation::Horizontal,
                start,
                end,
                ..
            } => {
                assert_eq!(**end, Node::Panel(PanelId::Comments));
                match start.as_ref() {
                    Node::Split {
                        orientation: Orientation::Vertical,
                        start,
                        end,
                        ..
                    } => {
                        assert_eq!(**start, Node::Panel(PanelId::Video));
                        assert_eq!(**end, Node::Tabs(vec![PanelId::Intro, PanelId::Related]));
                    }
                    other => panic!("{other:?}"),
                }
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            detail.unused_panels(TreeSlot::Detail(DetailKind::Landscape)),
            vec![PanelId::Parts]
        );
    }

    #[test]
    fn add_panel_at_wraps_root_split() {
        let detail = DetailLayout::default()
            .remove_panel(PanelId::Related)
            .unwrap();
        let added = detail
            .add_panel_at(PanelId::Related, &[], Placement::Right)
            .unwrap();
        match &added.root {
            Node::Split {
                orientation: Orientation::Horizontal,
                end,
                start,
                ..
            } => {
                assert_eq!(**end, Node::Panel(PanelId::Related));
                assert!(matches!(start.as_ref(), Node::Split { .. }));
            }
            other => panic!("{other:?}"),
        }
        assert!(added.split_at(&[]).is_some());
        assert!(added.split_at(&[0]).is_some());
    }

    #[test]
    fn add_panel_at_rejects_into_tabs_on_split() {
        let detail = DetailLayout::default()
            .remove_panel(PanelId::Related)
            .unwrap();
        assert_eq!(
            detail.add_panel_at(PanelId::Related, &[], Placement::IntoTabs),
            Err(EditError::WouldBreakInvariant)
        );
        assert_eq!(
            detail,
            DetailLayout::default()
                .remove_panel(PanelId::Related)
                .unwrap()
        );
    }

    #[test]
    fn choose_detail_kind_uses_width_height() {
        assert_eq!(choose_detail_kind(1920, 1080), DetailKind::Landscape);
        assert_eq!(choose_detail_kind(1080, 1080), DetailKind::Landscape);
        assert_eq!(choose_detail_kind(1080, 1920), DetailKind::Portrait);
        assert_eq!(choose_detail_kind(0, 1080), DetailKind::Landscape);
        assert_eq!(choose_detail_kind(1920, 0), DetailKind::Landscape);
        assert_eq!(choose_detail_kind(0, 0), DetailKind::Landscape);
    }

    #[test]
    fn default_oriented_trees_match_product() {
        let cfg = LayoutConfig::default();
        assert_eq!(cfg.detail.landscape, default_landscape());
        assert_eq!(cfg.detail.portrait, default_portrait());
        assert!(detail_invariant(&cfg.detail.landscape.root));
        assert!(detail_invariant(&cfg.detail.portrait.root));
        assert_eq!(
            cfg.detail
                .landscape
                .unused_panels(TreeSlot::Detail(DetailKind::Landscape)),
            vec![PanelId::Parts]
        );
        assert_eq!(
            cfg.detail
                .portrait
                .unused_panels(TreeSlot::Detail(DetailKind::Portrait)),
            vec![PanelId::Parts]
        );
    }

    #[test]
    fn legacy_detail_root_becomes_landscape_and_does_not_write() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let body = r#"{
            "version":1,
            "nav":{"position":"left","items":[
                {"id":"home","visible":true},{"id":"dynamics","visible":true},
                {"id":"mine","visible":true},{"id":"search","visible":true},
                {"id":"settings","visible":true}
            ]},
            "home":{"feed_columns":4,"dynamics_columns":1},
            "detail":{"root":{"type":"split","orientation":"horizontal","ratio":0.7,
                "start":{"type":"panel","panel":"video"},
                "end":{"type":"tabs","children":[
                    {"type":"panel","panel":"intro"},{"type":"panel","panel":"parts"},
                    {"type":"panel","panel":"comments"},{"type":"panel","panel":"related"}]}}}
        }"#;
        std::fs::write(&path, body).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.source, LoadSource::Repaired);
        assert_eq!(loaded.config.detail.landscape, DetailLayout::default());
        assert_eq!(loaded.config.detail.portrait, default_portrait());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn dual_trees_valid_file_is_not_repaired() {
        let cfg = LayoutConfig::default();
        let value = serde_json::to_value(cfg.to_raw()).unwrap();
        let loaded = load_from_value(value);
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(loaded.config, cfg);
    }

    #[test]
    fn portrait_invariant_failure_keeps_landscape() {
        let loaded = load_str(
            r#"{
            "version":1,
            "detail":{
                "landscape":{"root":{"type":"panel","panel":"video"}},
                "portrait":{"root":{"type":"tabs","children":[
                    {"type":"panel","panel":"video"},
                    {"type":"panel","panel":"intro"}
                ]}}
            }
        }"#,
        );
        assert_eq!(loaded.source, LoadSource::Repaired);
        assert_eq!(
            loaded.config.detail.landscape.root,
            Node::Panel(PanelId::Video)
        );
        assert_eq!(loaded.config.detail.portrait, default_portrait());
    }

    fn live_tree(cfg: &LayoutConfig) -> &Node {
        &cfg.live.root
    }

    #[test]
    fn missing_live_key_is_default_and_not_repaired() {
        let mut spec: serde_json::Value = serde_json::from_str(SPEC_DEFAULT).unwrap();
        spec.as_object_mut().unwrap().remove("live");
        let loaded = load_from_value(spec);
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(loaded.config.live, default_live());
        assert_eq!(loaded.config, LayoutConfig::default());
    }

    #[test]
    fn live_key_without_root_is_repaired_to_default() {
        let mut spec: serde_json::Value = serde_json::from_str(SPEC_DEFAULT).unwrap();
        spec["live"] = serde_json::json!({});
        let loaded = load_from_value(spec);
        assert_eq!(loaded.source, LoadSource::Repaired);
        assert_eq!(loaded.config.live, default_live());
    }

    #[test]
    fn default_live_matches_product_layout() {
        let live = default_live();
        assert!(detail_invariant(&live.root));
        assert!(live.unused_panels(TreeSlot::Live).is_empty());
        assert_eq!(
            live.panels(),
            vec![PanelId::Video, PanelId::LiveInfo, PanelId::LiveChat]
        );
        assert_eq!(live.split_at(&[]), Some((Orientation::Horizontal, 0.75)));
        assert_eq!(live.split_at(&[0]), Some((Orientation::Vertical, 0.8)));
        assert_eq!(live.split_at(&[0, 1]), None);
        assert_eq!(LayoutConfig::default().live, live);
        assert_eq!(live_presets()[0], ("默认", default_live()));
    }

    #[test]
    fn panel_allowed_sets_by_slot() {
        for slot in [L_SLOT, P_SLOT, TreeSlot::Live] {
            assert!(PanelId::Video.allowed_in(slot));
        }
        for id in [
            PanelId::Intro,
            PanelId::Parts,
            PanelId::Comments,
            PanelId::Related,
        ] {
            assert!(id.allowed_in(L_SLOT) && id.allowed_in(P_SLOT));
            assert!(!id.allowed_in(TreeSlot::Live));
        }
        for id in [PanelId::LiveInfo, PanelId::LiveChat] {
            assert!(id.allowed_in(TreeSlot::Live));
            assert!(!id.allowed_in(L_SLOT) && !id.allowed_in(P_SLOT));
        }
        assert_eq!(PanelId::ALL.len(), 7);
        for id in PanelId::ALL {
            assert_eq!(PanelId::from_id(id.id()), Some(id));
        }
        assert_eq!(PanelId::from_id("live_room"), None);
        assert_eq!(PanelId::from_id("live_streamer"), None);
    }

    #[test]
    fn cross_family_panels_are_dropped_on_load() {
        let loaded = load_str(
            r#"{
            "version":1,
            "detail":{
                "landscape":{"root":{"type":"split","orientation":"horizontal","ratio":0.7,
                    "start":{"type":"panel","panel":"video"},
                    "end":{"type":"tabs","children":[
                        {"type":"panel","panel":"comments"},
                        {"type":"panel","panel":"live_chat"}]}}},
                "portrait":{"root":{"type":"split","orientation":"horizontal","ratio":0.5,
                    "start":{"type":"panel","panel":"live_info"},
                    "end":{"type":"panel","panel":"video"}}}
            },
            "live":{"root":{"type":"split","orientation":"horizontal","ratio":0.7,
                "start":{"type":"panel","panel":"video"},
                "end":{"type":"tabs","children":[
                    {"type":"panel","panel":"live_chat"},
                    {"type":"panel","panel":"comments"},
                    {"type":"panel","panel":"live_info"}]}}}
        }"#,
        );
        assert_eq!(loaded.source, LoadSource::Repaired);
        assert_eq!(
            loaded.config.detail.landscape.root,
            Node::Split {
                orientation: Orientation::Horizontal,
                ratio: 0.7,
                start: Box::new(Node::Panel(PanelId::Video)),
                end: Box::new(Node::Panel(PanelId::Comments)),
            }
        );
        assert_eq!(
            loaded.config.detail.portrait.root,
            Node::Panel(PanelId::Video)
        );
        assert_eq!(
            *live_tree(&loaded.config),
            Node::Split {
                orientation: Orientation::Horizontal,
                ratio: 0.7,
                start: Box::new(Node::Panel(PanelId::Video)),
                end: Box::new(Node::Tabs(vec![PanelId::LiveChat, PanelId::LiveInfo])),
            }
        );
    }

    #[test]
    fn live_invariant_failure_resets_only_live() {
        let mut spec: serde_json::Value = serde_json::from_str(SPEC_DEFAULT).unwrap();
        spec["live"] = serde_json::json!({"root": {"type": "tabs", "children": [
            {"type": "panel", "panel": "video"},
            {"type": "panel", "panel": "live_chat"}
        ]}});
        spec["home"]["feed_columns"] = serde_json::json!(3);
        let loaded = load_from_value(spec);
        assert_eq!(loaded.source, LoadSource::Repaired);
        assert_eq!(loaded.config.live, default_live());
        assert_eq!(loaded.config.home.feed_columns, 3);
        assert_eq!(loaded.config.detail, OrientedDetail::default());
    }

    #[test]
    fn live_presets_pass_normalize_unmodified() {
        let names: Vec<_> = live_presets().iter().map(|(n, _)| *n).collect();
        assert_eq!(names, vec!["默认", "右侧一栏"]);
        for (name, live) in live_presets() {
            assert!(detail_invariant(&live.root), "{name}");
            assert!(live.unused_panels(TreeSlot::Live).is_empty(), "{name}");
            let cfg = LayoutConfig {
                live: live.clone(),
                ..LayoutConfig::default()
            };
            let (again, repaired) = roundtrip(&cfg);
            assert!(!repaired, "{name}");
            assert_eq!(again.live, live, "{name}");
        }
    }

    #[test]
    fn live_tree_save_reload_roundtrip() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let live = live_presets()
            .into_iter()
            .find(|(n, _)| *n == "右侧一栏")
            .unwrap()
            .1
            .remove_panel(PanelId::LiveInfo)
            .unwrap();
        let cfg = LayoutConfig {
            live,
            ..LayoutConfig::default()
        };
        save(&path, &cfg).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(loaded.config, cfg);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn edits_cannot_mix_tree_families() {
        let detail = default_landscape();
        assert_eq!(
            detail.add_panel(PanelId::LiveChat, PanelId::Intro, Placement::Right),
            Err(EditError::WouldBreakInvariant)
        );
        assert_eq!(
            detail.add_panel_at(PanelId::LiveInfo, &[], Placement::Bottom),
            Err(EditError::WouldBreakInvariant)
        );
        let live = default_live().remove_panel(PanelId::LiveChat).unwrap();
        assert_eq!(
            live.add_panel(PanelId::Comments, PanelId::Video, Placement::Right),
            Err(EditError::WouldBreakInvariant)
        );
        assert_eq!(live.unused_panels(TreeSlot::Live), vec![PanelId::LiveChat]);
        let back = live
            .add_panel(PanelId::LiveChat, PanelId::LiveInfo, Placement::IntoTabs)
            .unwrap();
        assert!(back.contains(PanelId::LiveChat));
        assert_eq!(
            default_landscape().unused_panels(L_SLOT),
            vec![PanelId::Parts]
        );
    }

    #[test]
    fn store_save_ratios_live_only_touches_live_tree() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let store = LayoutStore::new(path.clone(), LayoutConfig::default());
        let before = store.current();
        assert!(
            store
                .save_ratios(TreeSlot::Live, &[(vec![], 0.7), (vec![0], 0.712_34)])
                .unwrap()
        );
        let after = store.current();
        assert_eq!(after.live.split_at(&[]).unwrap().1, 0.7);
        assert_eq!(after.live.split_at(&[0]).unwrap().1, 0.7123);
        assert_eq!(after.detail, before.detail);
        assert_eq!(after.nav, before.nav);
        assert_eq!(after.home, before.home);
        assert_eq!(load(&path).config, after);
        // [0, 0] is the video panel: whole batch rejected, nothing changes.
        let err = store
            .save_ratios(TreeSlot::Live, &[(vec![], 0.6), (vec![0, 0], 0.5)])
            .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
        assert_eq!(store.current(), after);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_live_default_tree_migrates_silently_without_writing() {
        let dir = tmp_dir();
        let path = dir.join("layout.json");
        let mut spec: serde_json::Value = serde_json::from_str(SPEC_DEFAULT).unwrap();
        spec["live"] = serde_json::json!({
            "root": {
                "type": "split", "orientation": "horizontal", "ratio": 0.75,
                "start": {
                    "type": "split", "orientation": "vertical", "ratio": 0.8,
                    "start": {"type": "panel", "panel": "video"},
                    "end": {
                        "type": "split", "orientation": "horizontal", "ratio": 0.6,
                        "start": {"type": "panel", "panel": "live_room"},
                        "end": {"type": "panel", "panel": "live_streamer"}
                    }
                },
                "end": {"type": "panel", "panel": "live_chat"}
            }
        });
        let body = serde_json::to_string(&spec).unwrap();
        std::fs::write(&path, &body).unwrap();
        let loaded = load(&path);
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(loaded.config.live, default_live());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), body);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn legacy_live_right_column_preset_migrates_silently() {
        let mut spec: serde_json::Value = serde_json::from_str(SPEC_DEFAULT).unwrap();
        spec["live"] = serde_json::json!({
            "root": {
                "type": "split", "orientation": "horizontal", "ratio": 0.75,
                "start": {"type": "panel", "panel": "video"},
                "end": {
                    "type": "split", "orientation": "vertical", "ratio": 0.2,
                    "start": {"type": "panel", "panel": "live_room"},
                    "end": {
                        "type": "split", "orientation": "vertical", "ratio": 0.25,
                        "start": {"type": "panel", "panel": "live_streamer"},
                        "end": {"type": "panel", "panel": "live_chat"}
                    }
                }
            }
        });
        let loaded = load_from_value(spec);
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(
            *live_tree(&loaded.config),
            Node::Split {
                orientation: Orientation::Horizontal,
                ratio: 0.75,
                start: Box::new(Node::Panel(PanelId::Video)),
                end: Box::new(Node::Split {
                    orientation: Orientation::Vertical,
                    ratio: 0.2,
                    start: Box::new(Node::Panel(PanelId::LiveInfo)),
                    end: Box::new(Node::Panel(PanelId::LiveChat)),
                }),
            }
        );
    }

    #[test]
    fn legacy_live_only_streamer_migrates_silently() {
        let mut spec: serde_json::Value = serde_json::from_str(SPEC_DEFAULT).unwrap();
        spec["live"] = serde_json::json!({
            "root": {
                "type": "split", "orientation": "horizontal", "ratio": 0.75,
                "start": {
                    "type": "split", "orientation": "vertical", "ratio": 0.8,
                    "start": {"type": "panel", "panel": "video"},
                    "end": {"type": "panel", "panel": "live_streamer"}
                },
                "end": {"type": "panel", "panel": "live_chat"}
            }
        });
        let loaded = load_from_value(spec);
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(loaded.config.live, default_live());
    }

    #[test]
    fn legacy_live_tabs_migrate_and_collapse_silently() {
        // Two legacy ids alone in tabs collapse to a single LiveInfo panel.
        let mut spec: serde_json::Value = serde_json::from_str(SPEC_DEFAULT).unwrap();
        spec["live"] = serde_json::json!({
            "root": {
                "type": "split", "orientation": "horizontal", "ratio": 0.75,
                "start": {"type": "panel", "panel": "video"},
                "end": {"type": "tabs", "children": [
                    {"type": "panel", "panel": "live_room"},
                    {"type": "panel", "panel": "live_streamer"}
                ]}
            }
        });
        let loaded = load_from_value(spec.clone());
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(
            *live_tree(&loaded.config),
            Node::Split {
                orientation: Orientation::Horizontal,
                ratio: 0.75,
                start: Box::new(Node::Panel(PanelId::Video)),
                end: Box::new(Node::Panel(PanelId::LiveInfo)),
            }
        );

        // Two legacy ids plus chat stay a 2-tab group [LiveInfo, LiveChat].
        spec["live"] = serde_json::json!({
            "root": {
                "type": "split", "orientation": "horizontal", "ratio": 0.75,
                "start": {"type": "panel", "panel": "video"},
                "end": {"type": "tabs", "children": [
                    {"type": "panel", "panel": "live_streamer"},
                    {"type": "panel", "panel": "live_room"},
                    {"type": "panel", "panel": "live_chat"}
                ]}
            }
        });
        let loaded = load_from_value(spec.clone());
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(
            *live_tree(&loaded.config),
            Node::Split {
                orientation: Orientation::Horizontal,
                ratio: 0.75,
                start: Box::new(Node::Panel(PanelId::Video)),
                end: Box::new(Node::Tabs(vec![PanelId::LiveInfo, PanelId::LiveChat])),
            }
        );

        // Empty tabs after both legacy ids were merged into an earlier live_info
        // collapse the parent split silently too.
        spec["live"] = serde_json::json!({
            "root": {
                "type": "split", "orientation": "horizontal", "ratio": 0.75,
                "start": {
                    "type": "split", "orientation": "vertical", "ratio": 0.8,
                    "start": {"type": "panel", "panel": "video"},
                    "end": {"type": "panel", "panel": "live_info"}
                },
                "end": {"type": "tabs", "children": [
                    {"type": "panel", "panel": "live_room"},
                    {"type": "panel", "panel": "live_streamer"}
                ]}
            }
        });
        let loaded = load_from_value(spec);
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(
            *live_tree(&loaded.config),
            Node::Split {
                orientation: Orientation::Vertical,
                ratio: 0.8,
                start: Box::new(Node::Panel(PanelId::Video)),
                end: Box::new(Node::Panel(PanelId::LiveInfo)),
            }
        );
    }

    #[test]
    fn legacy_live_ids_in_detail_tree_still_repair() {
        let mut spec: serde_json::Value = serde_json::from_str(SPEC_DEFAULT).unwrap();
        spec["detail"]["portrait"] = serde_json::json!({
            "root": {
                "type": "split", "orientation": "horizontal", "ratio": 0.5,
                "start": {"type": "panel", "panel": "live_room"},
                "end": {"type": "panel", "panel": "video"}
            }
        });
        let loaded = load_from_value(spec.clone());
        assert_eq!(loaded.source, LoadSource::Repaired);
        assert_eq!(
            loaded.config.detail.portrait.root,
            Node::Panel(PanelId::Video)
        );

        spec["detail"]["portrait"] = serde_json::json!({
            "root": {
                "type": "split", "orientation": "horizontal", "ratio": 0.5,
                "start": {"type": "panel", "panel": "live_streamer"},
                "end": {"type": "panel", "panel": "video"}
            }
        });
        let loaded = load_from_value(spec);
        assert_eq!(loaded.source, LoadSource::Repaired);
        assert_eq!(
            loaded.config.detail.portrait.root,
            Node::Panel(PanelId::Video)
        );
    }

    #[test]
    fn existing_landscape_tree_on_disk_is_not_migrated() {
        // D1: an existing layout.json whose landscape tree has Panel(intro)
        // must keep Panel(intro) untouched without migrating to Tabs[intro, related].
        let mut spec: serde_json::Value = serde_json::from_str(SPEC_DEFAULT).unwrap();
        spec["detail"]["landscape"] = serde_json::json!({
            "root": {
                "type": "split", "orientation": "horizontal", "ratio": 0.7,
                "start": {
                    "type": "split", "orientation": "vertical", "ratio": 0.65,
                    "start": {"type": "panel", "panel": "video"},
                    "end": {"type": "panel", "panel": "intro"}
                },
                "end": {"type": "panel", "panel": "comments"}
            }
        });
        let loaded = load_from_value(spec);
        assert_eq!(loaded.source, LoadSource::File);
        assert_eq!(
            loaded.config.detail.landscape.root,
            Node::Split {
                orientation: Orientation::Horizontal,
                ratio: 0.7,
                start: Box::new(Node::Split {
                    orientation: Orientation::Vertical,
                    ratio: 0.65,
                    start: Box::new(Node::Panel(PanelId::Video)),
                    end: Box::new(Node::Panel(PanelId::Intro)),
                }),
                end: Box::new(Node::Panel(PanelId::Comments)),
            }
        );
    }

    const L_SLOT: TreeSlot = TreeSlot::Detail(DetailKind::Landscape);
    const P_SLOT: TreeSlot = TreeSlot::Detail(DetailKind::Portrait);
}
