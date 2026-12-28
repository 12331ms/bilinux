//! Articles (专栏): body, counts, the viewer's state and the article-only
//! writes. Contract: task `11-21-article-reader`,
//! `research/article-api-summary.md`.
//!
//! The body comes from `GET /x/polymer/web-dynamic/v1/opus/detail`
//! (unsigned, anonymous, needs the `buvid3` cookie the client already
//! holds) with the web page's full `features` list ([`OPUS_FEATURES`]):
//! every editor version (old HTML, Quill, new editor) then comes back as
//! the same eight paragraph kinds, mapped here to [`ArticlePara`]. When
//! that endpoint has no item (`fallback {type: 2, id: cv}`) or the cv is
//! known and the opus is missing, `GET /x/article/view` is the fallback:
//! its `opus.content.paragraphs` is a flatter encoding (numeric node
//! types, one paragraph per list item / quote line, grouped by
//! `combine_hash`) mapped to the same model. `view.content` (HTML / Quill
//! JSON / plain text depending on the editor) is never used.
//!
//! Likes and reposts go through the dynamic endpoints with the opus id
//! ([`Client::dyn_like`], [`Client::dyn_repost`]). Coins and the favourite
//! toggle are here; both need login and `csrf` = cookie `bili_jct`, are
//! never retried, and never log csrf, cookies or the URL query.

use serde_json::{Value, json};

use crate::client::Client;
use crate::dynamics::{DynAuthor, DynPic, DynStat, i64_field, str_field, u64_field, value_bool};
use crate::error::{Error, Result};
use crate::feed::https_cover;
use crate::reply::ReplyTarget;
use crate::video_ref::{ParsedInput, VideoId, exact_aid, exact_bvid, parse_input};

/// `features` sent to opus/detail, verbatim from the web page (task
/// research evidence §3.1). `htmlNewStyle` is needed for old HTML
/// articles (else `item: null` + `fallback`), `sunflowerStyle` for
/// headings and nested lists, `eva3Card*` for full video / article cards.
pub const OPUS_FEATURES: &str = "onlyfansVote,onlyfansAssetsV2,onlyfansOpusCard,decorationCard,htmlNewStyle,ugcDelete,editable,opusPrivateVisible,opusTribeeApprovedThread,opusTribeeRejectThread,opusTribeeFeatured,opusTribeeModifyCategory,opusTribeeRemoveThread,opusTribeeCoin,tribeeEdit,avatarAutoTheme,avatarTypeOpus,sunflowerStyle,articleEnhance,cardsEnhance,eva3CardOpus,eva3CardVideo,eva3CardComment,eva3CardVote,eva3CardUser";

/// Reply `type` of article comments; `oid` is the cv number.
pub const ARTICLE_REPLY_KIND: u32 = 12;

/// Coins one viewer can give one article.
pub const ARTICLE_COIN_MAX: u32 = 2;

/// Default maximum height of a picture divider (`line.pic.height`
/// missing), as on the web page.
const LINE_PIC_HEIGHT: u32 = 16;

/// Nesting limit for quotes and lists; deeper children are dropped.
const MAX_DEPTH: u32 = 8;

/// Spmid of the web opus page, sent with the favourite toggle.
const OPUS_SPMID: &str = "333.1369.0.0";

/// How an article is addressed.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ArticleRef {
    /// `cvN`, `read/cvN`, history entries.
    Cv(u64),
    /// Opus (= dynamic) id: feed cards, `opus/N` links. May turn out to be
    /// a plain picture dynamic ([`Error::NotArticle`]).
    Opus(String),
}

/// One article, ready to render.
#[derive(Debug, Clone)]
pub struct ArticleDetail {
    /// Opus (dynamic) id: likes, reposts and the favourite toggle use it.
    /// Empty only for a fallback article whose view has no `dyn_id_str`.
    pub opus_id: String,
    pub cv: u64,
    pub title: String,
    /// `mid`, `name`, `face`, `pub_ts`, `pub_time`.
    pub author: DynAuthor,
    /// Server-formatted publish time (`"2025年04月16日 15:52"`,
    /// `"编辑于 …"`); empty for fallback articles (format `author.pub_ts`).
    pub pub_time: String,
    /// Top image (album picture, or a video top's cover with size 0).
    pub top: Option<DynPic>,
    pub paras: Vec<ArticlePara>,
    /// Like / comment / forward counts and whether the viewer liked it.
    pub stat: DynStat,
    pub coin_count: u64,
    pub fav_count: u64,
    /// `{oid: cv, kind: 12}`; `None` when `comment_id_str` is `"0"` /
    /// missing.
    pub comment: Option<ReplyTarget>,
    /// Collection (文集) it belongs to.
    pub collection: Option<ArticleCollection>,
    /// Copyright line (`"本文为我原创，未经授权禁止转载"`).
    pub copyright: Option<String>,
}

/// Collection (文集) an article belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArticleCollection {
    /// Collection id (`> 0` when known; `0` when missing).
    pub id: i64,
    pub name: String,
    /// Raw count text such as `"5篇"` or `"共 5 篇"`; may be empty.
    pub count: String,
}

/// One article collection (文集) and all of its articles
/// (`GET /x/article/list/articles`).
#[derive(Debug, Clone)]
pub struct ArticleList {
    pub id: i64,
    pub name: String,
    pub summary: String,
    /// https cover URL without a size suffix; empty when missing.
    pub image_url: String,
    pub total: u64,
    pub read: u64,
    pub words: u64,
    /// Last update unix seconds (0 when missing).
    pub update_time: i64,
    pub author: DynAuthor,
    pub articles: Vec<ArticleListItem>,
}

/// One article entry inside an [`ArticleList`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArticleListItem {
    pub cv: u64,
    /// Opus / dynamic id (`dyn_id_str`); empty when missing or `"0"`.
    pub opus_id: String,
    pub title: String,
    pub summary: String,
    /// https cover URL without a size suffix; empty when missing.
    pub cover: String,
    pub publish_time: i64,
    pub words: u64,
}

impl ArticleListItem {
    /// Prefer `Opus` (1 RTT and avoids anonymous `/x/article/view` `-509`
    /// rate-limiting; `opus_article` still falls back to `article_view` on
    /// server `fallback`); fall back to `Cv` only when `opus_id` is empty.
    pub fn article_ref(&self) -> ArticleRef {
        if !self.opus_id.is_empty() {
            ArticleRef::Opus(self.opus_id.clone())
        } else {
            ArticleRef::Cv(self.cv)
        }
    }
}

/// Horizontal alignment of a text / heading paragraph.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// One body paragraph.
#[derive(Debug, Clone, PartialEq)]
pub enum ArticlePara {
    /// `indent` is the left-margin level (22px each on the web page).
    Text {
        nodes: Vec<ArticleSpan>,
        align: Align,
        indent: u8,
    },
    /// `level` 1..=6 (1–3 seen).
    Heading {
        level: u8,
        nodes: Vec<ArticleSpan>,
        align: Align,
    },
    /// `gallery`: `pic.style == 1` (album), else separate pictures.
    Pics {
        pics: Vec<ArticlePic>,
        gallery: bool,
    },
    /// Divider; `pic` is drawn as an image (its `height` is the maximum
    /// height), else a rule.
    Line {
        pic: Option<DynPic>,
    },
    Quote(Vec<ArticlePara>),
    /// `start` is the first ordinal of an ordered list (≥ 1).
    List {
        ordered: bool,
        start: u32,
        theme: ListTheme,
        items: Vec<ListItem>,
    },
    Card(ArticleCard),
    Code {
        lang: String,
        content: String,
    },
}

/// One body picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArticlePic {
    pub pic: DynPic,
    /// Caption (`comment`); may be empty.
    pub caption: String,
    /// Notice such as "该内容疑似人工智能生成"; may be empty.
    pub warning: String,
}

/// List marker style (`list.theme` / `list_format.theme`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ListTheme {
    /// Missing or unknown: disc for bullets, decimal for ordered lists.
    #[default]
    Default,
    Dot,
    Circle,
    Square,
    ArabicNum,
    LowerLetter,
    RomanNum,
}

/// One list item; `level` ≥ 1 is the nesting depth.
#[derive(Debug, Clone, PartialEq)]
pub struct ListItem {
    pub level: u8,
    /// Server ordinal (0 when missing).
    pub order: u32,
    pub paras: Vec<ArticlePara>,
}

/// One inline run of a text / heading paragraph.
#[derive(Debug, Clone, PartialEq)]
pub enum ArticleSpan {
    Word {
        text: String,
        style: WordStyle,
    },
    /// Rich node (topic, @, link, av / BV / cv / opus…). `target` is set
    /// only for videos and articles; the rest are highlighted only.
    Link {
        text: String,
        target: Option<LinkTarget>,
    },
    /// LaTeX source; the web page shows it as an image from
    /// `/x/web-frontend/mathjax/tex?formula=`.
    Formula {
        latex: String,
    },
    /// Shown as its text (`[doge]`), like dynamic bodies.
    Emoji {
        text: String,
    },
}

/// Where a rich link goes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkTarget {
    Video(VideoId),
    /// Opus links may name a plain dynamic; see [`Error::NotArticle`].
    Article(ArticleRef),
}

/// Relative font size (`font_level`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum FontLevel {
    Small,
    #[default]
    Regular,
    Large,
    XLarge,
    XxLarge,
}

/// Parsed `word.color` keeping whether it came from a Bilibili CSS theme
/// variable (so dark mode can treat theme variables without `dark_color` as
/// default foreground + alpha, while leaving hardcoded hex intact).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthorColor {
    /// Hardcoded colour (`#rrggbb` / `rgb(...)` / `rgba(...)`).
    Literal(Rgba),
    /// Theme variable with fallback (`var(--X, #rrggbb)`) or rgb-var alpha
    /// (`rgba(var(--X_rgb), a)`): `light` is the fallback RGB when present,
    /// `alpha` is 0..=255 (255 when opaque).
    Theme { light: Option<Rgba>, alpha: u8 },
}

/// Text style of a word run. Colours are already parsed: `color` preserves
/// whether it was a theme variable vs hardcoded literal and its alpha.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WordStyle {
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub underline: bool,
    pub font_level: FontLevel,
    /// Pixel size on the web page (17 / 20 / 22 / 24 seen); 0 = unset.
    pub font_size: u32,
    pub color: Option<AuthorColor>,
    /// Colour for dark mode; `None` = follow theme / literal rule for `color`.
    pub dark_color: Option<Rgba>,
    /// Highlighter background; an opaque white "highlight" (the web page
    /// colour, stamped on many new-editor runs) is dropped.
    pub background: Option<Rgba>,
    pub dark_background: Option<Rgba>,
}

/// An sRGB colour with alpha.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba {
    /// `#rrggbb` (alpha dropped).
    pub fn hex_rgb(&self) -> String {
        format!("#{:02x}{:02x}{:02x}", self.r, self.g, self.b)
    }

    fn is_opaque_white(&self) -> bool {
        self.r == 255 && self.g == 255 && self.b == 255 && self.a == 255
    }
}

/// Link card of a card paragraph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ArticleCard {
    Video {
        bvid: String,
        title: String,
        /// https cover URL without size suffix; may be empty.
        cover: String,
        desc: String,
        /// Display duration (`MM:SS` or `H:MM:SS`); may be empty.
        duration: String,
        author: String,
        play: String,
        danmaku: String,
    },
    Article {
        opus_id: String,
        title: String,
        cover: Option<String>,
        author: String,
        view: String,
    },
    /// Any other card: its text (`item_null.text` or a title); empty when
    /// there is none.
    Other { text: String },
}

/// The viewer's state on one article (`/x/article/viewinfo`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ArticleRelation {
    pub liked: bool,
    pub faved: bool,
    /// Coins the viewer already gave (0..=2).
    pub coins: u32,
    /// Read count (not in opus/detail).
    pub view: u64,
}

impl Client {
    /// Open an article by either id. `Cv` first reads `/x/article/view`
    /// for the opus id, then opus/detail; when the view has no opus id, or
    /// opus/detail says the opus is missing / not an article, the view's
    /// own paragraphs are used. `Opus` is [`Client::opus_article`].
    pub async fn article(&self, r: &ArticleRef) -> Result<ArticleDetail> {
        match r {
            ArticleRef::Opus(id) => self.opus_article(id).await,
            ArticleRef::Cv(cv) => {
                let view = self.article_view(*cv).await?;
                if view.opus_id.is_empty() {
                    return Ok(view);
                }
                // `opus_detail`, not `opus_article`: its fallback would
                // fetch this same view again.
                match self.opus_detail(&view.opus_id).await {
                    Ok(OpusOutcome::Article(detail)) => Ok(*detail),
                    Ok(OpusOutcome::Fallback(_))
                    | Err(Error::Unsupported { .. } | Error::NotArticle { .. }) => {
                        tracing::debug!(
                            target: "bili_api",
                            op = "article",
                            cv,
                            "opus/detail unusable; using the view paragraphs"
                        );
                        Ok(view)
                    }
                    Err(e) => Err(e),
                }
            }
        }
    }

    /// `GET /x/polymer/web-dynamic/v1/opus/detail` for an article. A plain
    /// picture / text opus is [`Error::NotArticle`]; `item: null` with
    /// `fallback {type: 2, id: cv}` reads [`Client::article_view`]
    /// instead; any other empty answer, an empty-shell id and `4101105`
    /// (missing) are [`Error::Unsupported`].
    pub async fn opus_article(&self, opus_id: &str) -> Result<ArticleDetail> {
        match self.opus_detail(opus_id).await? {
            OpusOutcome::Article(detail) => Ok(*detail),
            OpusOutcome::Fallback(cv) => {
                let mut detail = self.article_view(cv).await?;
                if detail.opus_id.is_empty() {
                    detail.opus_id = opus_id.trim().to_owned();
                }
                Ok(detail)
            }
        }
    }

    /// opus/detail alone: the article, or the cv its `fallback` names.
    async fn opus_detail(&self, opus_id: &str) -> Result<OpusOutcome> {
        const OP: &str = "opus_article";
        let opus_id = opus_id.trim();
        if opus_id.is_empty() {
            return Err(Error::decode(OP, "missing opus id"));
        }
        let url = format!(
            "{}/x/polymer/web-dynamic/v1/opus/detail",
            self.config().api_base
        );
        let params = [
            ("id", opus_id.to_owned()),
            ("timezone_offset", "-480".to_owned()),
            ("features", OPUS_FEATURES.to_owned()),
        ];
        let data: Value = match self.get_json(&url, &params).await {
            Ok(data) => data,
            Err(Error::Api {
                code: 4_101_105, ..
            }) => return Err(Error::Unsupported { op: OP }),
            Err(e) => return Err(e),
        };
        if let Some(item) = data.get("item").filter(|v| v.is_object()) {
            let detail = parse_opus_item(item)?;
            tracing::debug!(
                target: "bili_api",
                op = OP,
                cv = detail.cv,
                paras = detail.paras.len(),
                "ok"
            );
            return Ok(OpusOutcome::Article(Box::new(detail)));
        }
        let fallback = data.get("fallback").unwrap_or(&Value::Null);
        let cv = u64::try_from(i64_field(fallback, "id")).unwrap_or(0);
        if i64_field(fallback, "type") == 2 && cv > 0 {
            tracing::debug!(target: "bili_api", op = OP, cv, "fallback to article view");
            return Ok(OpusOutcome::Fallback(cv));
        }
        Err(Error::Unsupported { op: OP })
    }

    /// `GET /x/article/view?id=<cv>`: the article from its flat
    /// `opus.content.paragraphs`, with `opus_id` = `dyn_id_str` (may be
    /// empty). `pub_time` is empty (`author.pub_ts` = `publish_time`); the
    /// copyright line is unknown. Missing articles stay
    /// [`Error::Api`] (`-404`).
    pub async fn article_view(&self, cv: u64) -> Result<ArticleDetail> {
        const OP: &str = "article_view";
        if cv == 0 {
            return Err(Error::decode(OP, "missing cv"));
        }
        let url = format!("{}/x/article/view", self.config().api_base);
        let data: Value = self.get_json(&url, &[("id", cv.to_string())]).await?;
        if !data.is_object() {
            return Err(Error::decode(OP, "missing .data"));
        }
        let detail = parse_view(cv, &data);
        tracing::debug!(
            target: "bili_api",
            op = OP,
            cv,
            paras = detail.paras.len(),
            has_opus = !detail.opus_id.is_empty(),
            "ok"
        );
        Ok(detail)
    }

    /// `GET /x/article/viewinfo`: whether the viewer liked / favourited the
    /// article, how many coins they gave, and the read count. Works
    /// anonymously (all false / 0).
    pub async fn article_viewinfo(&self, cv: u64) -> Result<ArticleRelation> {
        const OP: &str = "article_viewinfo";
        if cv == 0 {
            return Err(Error::decode(OP, "missing cv"));
        }
        let url = format!("{}/x/article/viewinfo", self.config().api_base);
        let params = [
            ("id", cv.to_string()),
            ("mobi_app", "pc".to_owned()),
            ("from", "web".to_owned()),
            ("gaia_source", "main_web".to_owned()),
        ];
        let data: Value = self.get_json(&url, &params).await?;
        let rel = ArticleRelation {
            liked: data.get("like").is_some_and(value_bool),
            faved: data.get("favorite").is_some_and(value_bool),
            coins: u32::try_from(i64_field(&data, "coin").max(0))
                .unwrap_or(0)
                .min(ARTICLE_COIN_MAX),
            view: data.get("stats").map(|s| u64_field(s, "view")).unwrap_or(0),
        };
        tracing::debug!(
            target: "bili_api",
            op = OP,
            cv,
            liked = rel.liked,
            faved = rel.faved,
            coins = rel.coins,
            "ok"
        );
        Ok(rel)
    }

    /// `POST /x/web-interface/coin/add` with `avtype=2`: give `multiply`
    /// (1 or 2) coins to article `cv` by author `upid`. Invalid input is
    /// [`Error::Decode`] and no csrf [`Error::NotLoggedIn`], both without a
    /// request. Coin codes (`-104`, `34002`, `34003`, `34005`) stay
    /// [`Error::Api`].
    pub async fn article_coin(&self, cv: u64, upid: i64, multiply: u8) -> Result<()> {
        const OP: &str = "article_coin";
        if cv == 0 {
            return Err(Error::decode(OP, "missing cv"));
        }
        if upid <= 0 {
            return Err(Error::decode(OP, "missing upid"));
        }
        if !(1..=2).contains(&multiply) {
            return Err(Error::decode(OP, "invalid multiply"));
        }
        let csrf = self.csrf()?;
        let url = format!("{}/x/web-interface/coin/add", self.config().api_base);
        let form = [
            ("aid", cv.to_string()),
            ("upid", upid.to_string()),
            ("multiply", multiply.to_string()),
            ("avtype", "2".to_owned()),
            ("csrf", csrf),
        ];
        self.post_form_with(OP, &url, &form, None, None).await?;
        tracing::debug!(target: "bili_api", op = OP, cv, multiply, "ok");
        Ok(())
    }

    /// `GET /x/article/list/articles?id=<id>&gaia_source=main_web`: fetch a
    /// collection (文集) and all of its articles in one request (unsigned,
    /// works anonymously). `id <= 0` is [`Error::Decode`] without sending a
    /// request; missing collections stay [`Error::Api`] (`-404`); `code == 0`
    /// with a missing `data.list` is [`Error::Unsupported`].
    pub async fn article_list_articles(&self, id: i64) -> Result<ArticleList> {
        const OP: &str = "article_list_articles";
        if id <= 0 {
            return Err(Error::decode(OP, "missing collection id"));
        }
        let url = format!("{}/x/article/list/articles", self.config().api_base);
        let params = [
            ("id", id.to_string()),
            ("gaia_source", "main_web".to_owned()),
        ];
        let data: Value = self.get_json(&url, &params).await?;
        let Some(list) = data.get("list").filter(|v| v.is_object()) else {
            return Err(Error::Unsupported { op: OP });
        };
        let parsed = parse_article_list(id, list, &data);
        tracing::debug!(
            target: "bili_api",
            op = OP,
            id = parsed.id,
            count = parsed.articles.len(),
            "ok"
        );
        Ok(parsed)
    }

    /// `POST /x/community/cosmo/interface/simple_action?csrf=`: favourite
    /// (`add`, action 3) or un-favourite (action 4) the article by its
    /// opus id (`biz: 2`). JSON body, csrf in the query (as the web opus
    /// page). Empty id is [`Error::Decode`], no csrf
    /// [`Error::NotLoggedIn`], both without a request.
    pub async fn article_fav(&self, opus_id: &str, add: bool) -> Result<()> {
        const OP: &str = "article_fav";
        let opus_id = opus_id.trim();
        if opus_id.is_empty() {
            return Err(Error::decode(OP, "missing opus id"));
        }
        let csrf = self.csrf()?;
        let csrf: String = url::form_urlencoded::byte_serialize(csrf.as_bytes()).collect();
        let url = format!(
            "{}/x/community/cosmo/interface/simple_action?csrf={csrf}",
            self.config().api_base
        );
        let body = json!({
            "meta": {"spmid": OPUS_SPMID, "from_spmid": "", "from": "unknown"},
            "entity": {"object_id_str": opus_id, "type": {"biz": 2}},
            "action": if add { 3 } else { 4 },
        });
        self.post_json_data(OP, &url, &body).await?;
        tracing::debug!(target: "bili_api", op = OP, add, "ok");
        Ok(())
    }
}

/// SVG image of a formula, as the web page shows it
/// (`/x/web-frontend/mathjax/tex`; anonymous, `image/svg+xml`). Fetch it
/// with [`Client::fetch_image`]. The query carries the article text, so
/// never log this URL.
pub fn formula_image_url(latex: &str) -> String {
    format!(
        "https://api.bilibili.com/x/web-frontend/mathjax/tex?formula={}",
        crate::wbi::encode_uri_component(latex)
    )
}

// ---- opus/detail ----

enum OpusOutcome {
    Article(Box<ArticleDetail>),
    /// `item: null` + `fallback {type: 2, id: cv}`.
    Fallback(u64),
}

fn parse_opus_item(item: &Value) -> Result<ArticleDetail> {
    const OP: &str = "opus_article";
    let opus_id = str_field(item, "id_str");
    if opus_id.is_empty() || opus_id == "0" {
        return Err(Error::Unsupported { op: OP });
    }
    let basic = item.get("basic").unwrap_or(&Value::Null);
    let comment_kind = u32::try_from(i64_field(basic, "comment_type")).unwrap_or(0);
    // Ids, not counts: no 万/亿 parsing.
    let cv = u64::try_from(i64_field(basic, "rid_str")).unwrap_or(0);
    if comment_kind != ARTICLE_REPLY_KIND || cv == 0 {
        return Err(Error::NotArticle {
            dyn_id: opus_id.to_owned(),
        });
    }
    let comment_oid = u64::try_from(i64_field(basic, "comment_id_str")).unwrap_or(0);
    let comment = (comment_oid > 0).then_some(ReplyTarget {
        oid: comment_oid,
        kind: comment_kind,
    });

    let author_raw = module(item, "module_author").unwrap_or(&Value::Null);
    let author = DynAuthor {
        mid: i64_field(author_raw, "mid"),
        name: str_field(author_raw, "name").to_owned(),
        face: https_cover(str_field(author_raw, "face")),
        pub_ts: i64_field(author_raw, "pub_ts"),
        pub_time: str_field(author_raw, "pub_time").to_owned(),
        pub_action: String::new(),
    };
    let title = module(item, "module_title")
        .and_then(|t| nonblank(str_field(t, "text")))
        .or_else(|| {
            nonblank(
                str_field(basic, "title")
                    .trim()
                    .trim_end_matches("- 哔哩哔哩")
                    .trim_end(),
            )
        })
        .unwrap_or_default();
    let top = module(item, "module_top")
        .and_then(|t| t.get("display"))
        .and_then(top_pic);
    let paras = module(item, "module_content")
        .and_then(|c| c.get("paragraphs"))
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(|p| opus_para(p, 0))
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let stat_raw = module(item, "module_stat").unwrap_or(&Value::Null);
    let count = |key: &str| {
        stat_raw
            .get(key)
            .map(|s| u64_field(s, "count"))
            .unwrap_or(0)
    };
    let stat = DynStat {
        like: count("like"),
        comment: count("comment"),
        forward: count("forward"),
        liked: stat_raw
            .get("like")
            .and_then(|l| l.get("status"))
            .is_some_and(value_bool),
    };
    Ok(ArticleDetail {
        opus_id: opus_id.to_owned(),
        cv,
        title,
        pub_time: author.pub_time.clone(),
        author,
        top,
        paras,
        stat,
        coin_count: count("coin"),
        fav_count: count("favorite"),
        comment,
        collection: module(item, "module_collection").and_then(|c| {
            let name = nonblank(str_field(c, "name"))?;
            let id = match i64_field(c, "id").max(0) {
                0 => i64_field(basic, "collection_id").max(0),
                id => id,
            };
            let count = collection_count(c.get("count"));
            Some(ArticleCollection { id, name, count })
        }),
        copyright: module(item, "module_copyright")
            .and_then(|c| nonblank(str_field(c, "left_text"))),
    })
}

/// `item.modules` is an array of `{module_type, module_<x>: {…}}`; an
/// object keyed by module name is accepted too. Real responses carry every
/// `module_<x>` key on every entry, all but one `null`, so the object check
/// must happen per entry, not after the first hit.
fn module<'a>(item: &'a Value, key: &str) -> Option<&'a Value> {
    match item.get("modules")? {
        Value::Array(list) => list
            .iter()
            .find_map(|m| m.get(key).filter(|v| v.is_object())),
        obj @ Value::Object(_) => obj.get(key).filter(|v| v.is_object()),
        _ => None,
    }
}

/// `module_top.display`: album picture, else the video top's cover.
fn top_pic(display: &Value) -> Option<DynPic> {
    let album = display
        .get("album")
        .and_then(|a| a.get("pics"))
        .and_then(Value::as_array)
        .and_then(|p| p.first())
        .and_then(|p| pic_of(p, "url"));
    album.or_else(|| {
        let video = display.get("video")?;
        let cover = str_field(video, "cover");
        (!cover.is_empty()).then(|| DynPic {
            url: https_cover(cover),
            width: 0,
            height: 0,
        })
    })
}

fn opus_para(p: &Value, depth: u32) -> Option<ArticlePara> {
    if depth > MAX_DEPTH {
        return None;
    }
    match i64_field(p, "para_type") {
        1 => {
            let nodes = opus_spans(p.get("text").and_then(|t| t.get("nodes")));
            (!nodes.is_empty()).then(|| ArticlePara::Text {
                nodes,
                align: para_align(p),
                indent: para_indent(p),
            })
        }
        2 => pics_para(p.get("pic")?),
        3 => Some(line_para(p.get("line").unwrap_or(&Value::Null))),
        4 => {
            let quote = p.get("blockquote")?;
            let children: Vec<ArticlePara> = quote
                .get("children")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|c| opus_para(c, depth + 1))
                .collect();
            let children = if children.is_empty() {
                // Older shape: the quote's own `text`.
                let nodes = opus_spans(quote.get("text").and_then(|t| t.get("nodes")));
                if nodes.is_empty() {
                    return None;
                }
                vec![ArticlePara::Text {
                    nodes,
                    align: Align::Left,
                    indent: 0,
                }]
            } else {
                children
            };
            Some(ArticlePara::Quote(children))
        }
        5 => opus_list(p.get("list")?, depth),
        6 => Some(ArticlePara::Card(opus_card(
            p.get("link_card")
                .and_then(|c| c.get("card"))
                .unwrap_or(&Value::Null),
        ))),
        7 => code_para(p.get("code")?),
        8 => {
            let heading = p.get("heading")?;
            let nodes = opus_spans(heading.get("nodes"));
            (!nodes.is_empty()).then(|| ArticlePara::Heading {
                level: heading_level(i64_field(heading, "level")),
                nodes,
                align: para_align(p),
            })
        }
        _ => None,
    }
}

fn opus_list(list: &Value, depth: u32) -> Option<ArticlePara> {
    let children = list.get("children").and_then(Value::as_array);
    let items: Vec<ListItem> = match children.filter(|c| !c.is_empty()) {
        Some(children) => children
            .iter()
            .filter_map(|item| {
                let paras: Vec<ArticlePara> = item
                    .get("children")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|c| opus_para(c, depth + 1))
                    .collect();
                (!paras.is_empty()).then(|| list_item(item, paras))
            })
            .collect(),
        // Flat legacy `items[{level, order, nodes}]`.
        None => list
            .get("items")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|item| {
                let nodes = opus_spans(item.get("nodes"));
                (!nodes.is_empty()).then(|| {
                    list_item(
                        item,
                        vec![ArticlePara::Text {
                            nodes,
                            align: Align::Left,
                            indent: 0,
                        }],
                    )
                })
            })
            .collect(),
    };
    if items.is_empty() {
        return None;
    }
    Some(ArticlePara::List {
        ordered: i64_field(list, "style") == 1,
        start: u32::try_from(i64_field(list, "start")).unwrap_or(0).max(1),
        theme: list_theme(str_field(list, "theme")),
        items,
    })
}

fn list_item(item: &Value, paras: Vec<ArticlePara>) -> ListItem {
    ListItem {
        level: small_u8(i64_field(item, "level")).max(1),
        order: u32::try_from(i64_field(item, "order")).unwrap_or(0),
        paras,
    }
}

fn opus_card(card: &Value) -> ArticleCard {
    let kind = str_field(card, "type");
    match kind {
        "LINK_CARD_TYPE_EVA3_VIDEO" => {
            let info = card
                .get("eva3_video")
                .and_then(|v| v.get("info"))
                .unwrap_or(&Value::Null);
            let mut bvid = str_field(info, "bvid").to_owned();
            if bvid.is_empty()
                && let Some(LinkTarget::Video(VideoId::Bvid(b))) =
                    url_target(str_field(info, "jump_url"))
            {
                bvid = b;
            }
            let title = str_field(info, "title").to_owned();
            if bvid.is_empty() {
                return ArticleCard::Other { text: title };
            }
            let stat = info.get("stat").unwrap_or(&Value::Null);
            ArticleCard::Video {
                bvid,
                title,
                cover: https_cover(str_field(info, "cover")),
                desc: str_field(info, "desc").to_owned(),
                duration: video_card_duration(info),
                author: card_author(info),
                play: first_stat(&[
                    stat.get("play"),
                    stat.get("view"),
                    info.get("play"),
                    info.get("view"),
                ]),
                danmaku: first_stat(&[stat.get("danmaku"), stat.get("dm"), info.get("danmaku")]),
            }
        }
        "LINK_CARD_TYPE_EVA3_OPUS" => {
            let info = card
                .get("eva3_opus")
                .and_then(|v| v.get("info"))
                .unwrap_or(&Value::Null);
            let title = str_field(info, "title").to_owned();
            let opus_id = id_string(info.get("opus_id")).or_else(|| {
                match url_target(str_field(info, "jump_url")) {
                    Some(LinkTarget::Article(ArticleRef::Opus(id))) => Some(id),
                    _ => None,
                }
            });
            let Some(opus_id) = opus_id else {
                return ArticleCard::Other { text: title };
            };
            let cover = info
                .get("pics")
                .and_then(Value::as_array)
                .and_then(|p| p.first())
                .map(|p| str_field(p, "src"))
                .filter(|s| !s.is_empty())
                .map(https_cover);
            ArticleCard::Article {
                opus_id,
                title,
                cover,
                author: card_author(info),
                view: stat_text(info.get("view")),
            }
        }
        "LINK_CARD_TYPE_ITEM_NULL" => ArticleCard::Other {
            text: card
                .get("item_null")
                .map(|n| str_field(n, "text").trim().to_owned())
                .unwrap_or_default(),
        },
        // GOODS, VOTE, UGC, RESERVE, LIVE, MUSIC, EVA3_COMMENT…: the
        // payload sits under the lower-cased type name.
        _ => {
            let key = kind
                .strip_prefix("LINK_CARD_TYPE_")
                .unwrap_or(kind)
                .to_ascii_lowercase();
            let body = card.get(&key).unwrap_or(&Value::Null);
            let info = body.get("info").unwrap_or(&Value::Null);
            let text = [
                str_field(body, "title"),
                str_field(info, "title"),
                str_field(body, "text"),
                str_field(body, "desc"),
            ]
            .into_iter()
            .map(str::trim)
            .find(|s| !s.is_empty())
            .unwrap_or("")
            .to_owned();
            ArticleCard::Other { text }
        }
    }
}

fn opus_spans(nodes: Option<&Value>) -> Vec<ArticleSpan> {
    nodes
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(opus_span)
        .collect()
}

fn opus_span(node: &Value) -> Option<ArticleSpan> {
    match str_field(node, "type") {
        "TEXT_NODE_TYPE_WORD" => word_span(node.get("word")?),
        "TEXT_NODE_TYPE_RICH" => rich_span(node.get("rich")?),
        "TEXT_NODE_TYPE_FORMULA" => {
            let latex = str_field(node.get("formula")?, "latex_content").trim();
            (!latex.is_empty()).then(|| ArticleSpan::Formula {
                latex: latex.to_owned(),
            })
        }
        "TEXT_NODE_TYPE_USER" => {
            let name = str_field(node.get("user")?, "name");
            (!name.is_empty()).then(|| ArticleSpan::Link {
                text: name.to_owned(),
                target: None,
            })
        }
        _ => {
            let word = node.get("word")?;
            word_span(word)
        }
    }
}

fn word_span(word: &Value) -> Option<ArticleSpan> {
    let text = str_field(word, "words");
    if text.is_empty() {
        return None;
    }
    Some(ArticleSpan::Word {
        text: text.to_owned(),
        style: word_style(word),
    })
}

/// Shared by both schemas: opus/detail writes colours as CSS
/// (`var(--Pi7, #D03171)`), the view fallback as plain hex.
fn word_style(word: &Value) -> WordStyle {
    let style = word.get("style").unwrap_or(&Value::Null);
    let flag = |k: &str| style.get(k).is_some_and(value_bool);
    let bg_style = word
        .get("bg_style")
        .and_then(|b| b.get("color"))
        .unwrap_or(&Value::Null);
    let mut background = parse_css_background(str_field(style, "background"));
    let mut dark_background =
        background.and_then(|_| parse_css_color(str_field(bg_style, "dark_color")));
    if background.is_some_and(|c| c.is_opaque_white()) || str_field(bg_style, "bili_theme") == "Wh0"
    {
        background = None;
        dark_background = None;
    }
    WordStyle {
        bold: flag("bold"),
        italic: flag("italic"),
        strikethrough: flag("strikethrough"),
        underline: flag("underline"),
        font_level: font_level(str_field(word, "font_level")),
        font_size: u32::try_from(i64_field(word, "font_size")).unwrap_or(0),
        color: parse_author_color(str_field(word, "color")),
        dark_color: parse_css_color(str_field(word, "dark_color")),
        background,
        dark_background,
    }
}

/// A rich node of opus/detail (same fields as dynamic `rich_text_nodes`).
fn rich_span(rich: &Value) -> Option<ArticleSpan> {
    let mut text = str_field(rich, "text");
    if text.is_empty() {
        text = str_field(rich, "orig_text");
    }
    let kind = str_field(rich, "type");
    if kind == "RICH_TEXT_NODE_TYPE_EMOJI" && text.is_empty() {
        text = rich
            .get("emoji")
            .map(|e| str_field(e, "text"))
            .unwrap_or("");
    }
    if text.is_empty() {
        return None;
    }
    let text = text.to_owned();
    Some(match kind {
        "RICH_TEXT_NODE_TYPE_TEXT" | "" => ArticleSpan::Word {
            text,
            style: WordStyle::default(),
        },
        "RICH_TEXT_NODE_TYPE_EMOJI" => ArticleSpan::Emoji { text },
        _ => {
            let rid = id_string(rich.get("rid")).unwrap_or_default();
            let target = rich_target(kind, str_field(rich, "jump_url"), &rid);
            ArticleSpan::Link { text, target }
        }
    })
}

/// Only av / BV / cv / opus nodes are followable: from `jump_url` when it
/// parses, else from `rid`.
fn rich_target(kind: &str, jump_url: &str, rid: &str) -> Option<LinkTarget> {
    let kind = kind.strip_prefix("RICH_TEXT_NODE_TYPE_").unwrap_or(kind);
    if !matches!(kind, "AV" | "BV" | "CV" | "OPUS") {
        return None;
    }
    if let Some(target) = url_target(jump_url) {
        return Some(target);
    }
    match kind {
        "AV" => rid
            .parse::<u64>()
            .ok()
            .filter(|a| *a > 0)
            .map(|a| LinkTarget::Video(VideoId::Aid(a)))
            .or_else(|| exact_bvid(rid).map(|b| LinkTarget::Video(VideoId::Bvid(b)))),
        "BV" => exact_bvid(rid)
            .map(|b| LinkTarget::Video(VideoId::Bvid(b)))
            .or_else(|| exact_aid(rid).map(|a| LinkTarget::Video(VideoId::Aid(a)))),
        "CV" => rid
            .parse::<u64>()
            .ok()
            .filter(|c| *c > 0)
            .map(|c| LinkTarget::Article(ArticleRef::Cv(c))),
        _ => (!rid.is_empty() && rid.bytes().all(|c| c.is_ascii_digit()) && rid != "0")
            .then(|| LinkTarget::Article(ArticleRef::Opus(rid.to_owned()))),
    }
}

/// A video or article URL (also protocol-relative `//host/…`).
fn url_target(url: &str) -> Option<LinkTarget> {
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let full = match url.strip_prefix("//") {
        Some(rest) => format!("https://{rest}"),
        None => url.to_owned(),
    };
    match parse_input(&full)? {
        ParsedInput::Video(v) => Some(LinkTarget::Video(v.id)),
        ParsedInput::Article(a) => Some(LinkTarget::Article(a)),
        ParsedInput::Live(_) | ParsedInput::Pgc(_) | ParsedInput::ShortLink(_) => None,
    }
}

// ---- /x/article/view fallback ----

fn parse_view(cv: u64, data: &Value) -> ArticleDetail {
    let author_raw = data.get("author").unwrap_or(&Value::Null);
    let author = DynAuthor {
        mid: i64_field(author_raw, "mid"),
        name: str_field(author_raw, "name").to_owned(),
        face: https_cover(str_field(author_raw, "face")),
        pub_ts: i64_field(data, "publish_time"),
        pub_time: String::new(),
        pub_action: String::new(),
    };
    let top = [str_field(data, "banner_url")]
        .into_iter()
        .chain(
            data.get("image_urls")
                .and_then(Value::as_array)
                .and_then(|a| a.first())
                .and_then(Value::as_str),
        )
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(|url| DynPic {
            // `banner_url` may carry a size suffix (`@90p.webp`).
            url: https_cover(url.split_once('@').map_or(url, |(stem, _)| stem)),
            width: 0,
            height: 0,
        });
    let paras = data
        .get("opus")
        .and_then(|o| o.get("content"))
        .and_then(|c| c.get("paragraphs"))
        .and_then(Value::as_array)
        .map(|list| view_paras(list))
        .unwrap_or_default();
    let stats = data.get("stats").unwrap_or(&Value::Null);
    ArticleDetail {
        opus_id: str_field(data, "dyn_id_str").trim().to_owned(),
        cv,
        title: str_field(data, "title").trim().to_owned(),
        author,
        pub_time: String::new(),
        top,
        paras,
        stat: DynStat {
            like: u64_field(stats, "like"),
            comment: u64_field(stats, "reply"),
            // opus/detail's forward count matches `stats.dynamic`, not
            // `share` (cv41358718: forward 1, share 0, dynamic 1).
            forward: u64_field(stats, "dynamic"),
            liked: data.get("is_like").is_some_and(value_bool),
        },
        coin_count: u64_field(stats, "coin"),
        fav_count: u64_field(stats, "favorite"),
        comment: Some(ReplyTarget {
            oid: cv,
            kind: ARTICLE_REPLY_KIND,
        }),
        collection: data.get("list").and_then(|l| {
            let name = nonblank(str_field(l, "name"))?;
            let id = i64_field(l, "id").max(0);
            let n = u64_field(l, "articles_count");
            let count = if n > 0 {
                format!("{n}篇")
            } else {
                collection_count(l.get("count"))
            };
            Some(ArticleCollection { id, name, count })
        }),
        copyright: None,
    }
}

/// Flat schema → paragraph model: quote lines (4) and list items (5
/// ordered / 6 bullet) that follow each other with the same
/// `format.combine_hash` (missing counts as equal) are one quote / list.
fn view_paras(list: &[Value]) -> Vec<ArticlePara> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < list.len() {
        let p = &list[i];
        let kind = i64_field(p, "para_type");
        if matches!(kind, 4..=6) {
            let hash = combine_hash(p);
            let mut end = i + 1;
            while end < list.len()
                && i64_field(&list[end], "para_type") == kind
                && combine_hash(&list[end]) == hash
            {
                end += 1;
            }
            let group = &list[i..end];
            i = end;
            if kind == 4 {
                let lines: Vec<ArticlePara> = group
                    .iter()
                    .filter_map(|g| view_text(g, Align::Left, 0))
                    .collect();
                if !lines.is_empty() {
                    out.push(ArticlePara::Quote(lines));
                }
            } else {
                let fmt = |g: &Value| {
                    g.get("format")
                        .and_then(|f| f.get("list_format"))
                        .cloned()
                        .unwrap_or(Value::Null)
                };
                let items: Vec<ListItem> = group
                    .iter()
                    .filter_map(|g| {
                        let para = view_text(g, Align::Left, 0)?;
                        Some(list_item(&fmt(g), vec![para]))
                    })
                    .collect();
                if let Some(first) = items.first() {
                    let start = first.order.max(1);
                    out.push(ArticlePara::List {
                        ordered: kind == 5,
                        start,
                        theme: list_theme(str_field(&fmt(&group[0]), "theme")),
                        items,
                    });
                }
            }
            continue;
        }
        i += 1;
        let para = match kind {
            1 => {
                let format = p.get("format").unwrap_or(&Value::Null);
                view_text(
                    p,
                    align_of(i64_field(format, "align")),
                    format_indent(format),
                )
            }
            2 => p.get("pic").and_then(pics_para),
            3 => Some(line_para(p.get("line").unwrap_or(&Value::Null))),
            7 => Some(ArticlePara::Card(view_card(p))),
            8 => p.get("code").and_then(code_para),
            9 => {
                let level = p
                    .get("format")
                    .map(|f| i64_field(f, "heading_type"))
                    .unwrap_or(0);
                let nodes = view_spans(p);
                (!nodes.is_empty()).then(|| ArticlePara::Heading {
                    level: heading_level(level),
                    nodes,
                    align: Align::Left,
                })
            }
            _ => None,
        };
        out.extend(para);
    }
    out
}

/// Compared as JSON so a numeric hash still groups (missing = `Null`).
fn combine_hash(p: &Value) -> &Value {
    p.get("format")
        .and_then(|f| f.get("combine_hash"))
        .unwrap_or(&Value::Null)
}

fn view_text(p: &Value, align: Align, indent: u8) -> Option<ArticlePara> {
    let nodes = view_spans(p);
    (!nodes.is_empty()).then_some(ArticlePara::Text {
        nodes,
        align,
        indent,
    })
}

fn view_spans(p: &Value) -> Vec<ArticleSpan> {
    p.get("text")
        .and_then(|t| t.get("nodes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(view_span)
        .collect()
}

/// `node_type 1` word, `4` link; unknown types keep their text.
fn view_span(node: &Value) -> Option<ArticleSpan> {
    match i64_field(node, "node_type") {
        4 => {
            let link = node.get("link")?;
            let text = str_field(link, "show_text");
            if text.is_empty() {
                return None;
            }
            let biz_id = id_string(link.get("biz_id")).unwrap_or_default();
            let target = url_target(str_field(link, "link"))
                .or_else(|| link_type_target(i64_field(link, "link_type"), &biz_id));
            Some(ArticleSpan::Link {
                text: text.to_owned(),
                target,
            })
        }
        _ => word_span(node.get("word")?),
    }
}

/// View-schema `link_type`: 41 video (biz id = aid), 39 opus.
fn link_type_target(link_type: i64, biz_id: &str) -> Option<LinkTarget> {
    match link_type {
        41 => biz_id
            .parse::<u64>()
            .ok()
            .filter(|a| *a > 0)
            .map(|a| LinkTarget::Video(VideoId::Aid(a))),
        39 if !biz_id.is_empty() && biz_id != "0" => {
            Some(LinkTarget::Article(ArticleRef::Opus(biz_id.to_owned())))
        }
        _ => None,
    }
}

fn view_card(p: &Value) -> ArticleCard {
    let card = p
        .get("link_card")
        .and_then(|c| c.get("card"))
        .unwrap_or(&Value::Null);
    let show_text = [str_field(card, "show_text"), str_field(p, "default_text")]
        .into_iter()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .unwrap_or("")
        .to_owned();
    let biz_id = id_string(card.get("biz_id")).unwrap_or_default();
    let target = url_target(str_field(card, "link"))
        .or_else(|| link_type_target(i64_field(card, "link_type"), &biz_id));
    match target {
        Some(LinkTarget::Video(VideoId::Bvid(bvid))) => {
            let video = card
                .get("content_card")
                .and_then(|c| c.get("card_info"))
                .and_then(|c| c.get("content_video"))
                .unwrap_or(&Value::Null);
            let title = nonblank(str_field(video, "title")).unwrap_or(show_text);
            let stat = video.get("stat").unwrap_or(&Value::Null);
            ArticleCard::Video {
                bvid,
                title,
                cover: https_cover(str_field(video, "cover")),
                desc: str_field(video, "desc").to_owned(),
                duration: video_card_duration(video),
                author: card_author(video),
                play: first_stat(&[
                    stat.get("play"),
                    stat.get("view"),
                    video.get("play"),
                    video.get("view"),
                ]),
                danmaku: first_stat(&[stat.get("danmaku"), stat.get("dm"), video.get("danmaku")]),
            }
        }
        Some(LinkTarget::Article(ArticleRef::Opus(opus_id))) => ArticleCard::Article {
            opus_id,
            title: show_text,
            cover: None,
            author: String::new(),
            view: String::new(),
        },
        _ => ArticleCard::Other { text: show_text },
    }
}

// ---- /x/article/list/articles ----

fn clean_https_cover(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let stem = trimmed.split_once('@').map_or(trimmed, |(s, _)| s);
    https_cover(stem)
}

fn parse_article_list(requested_id: i64, list: &Value, data: &Value) -> ArticleList {
    let list_id = match i64_field(list, "id").max(0) {
        0 => requested_id,
        id => id,
    };
    let author_raw = data
        .get("author")
        .filter(|v| v.is_object())
        .unwrap_or(&Value::Null);
    let author_mid = match i64_field(author_raw, "mid").max(0) {
        0 => i64_field(list, "mid").max(0),
        mid => mid,
    };
    let author = DynAuthor {
        mid: author_mid,
        name: str_field(author_raw, "name").trim().to_owned(),
        face: clean_https_cover(str_field(author_raw, "face")),
        pub_ts: 0,
        pub_time: String::new(),
        pub_action: String::new(),
    };
    let articles: Vec<ArticleListItem> = data
        .get("articles")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let cv = u64::try_from(i64_field(item, "id")).unwrap_or(0);
            if cv == 0 {
                return None;
            }
            let cover = item
                .get("image_urls")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::trim)
                .find(|s| !s.is_empty())
                .map(clean_https_cover)
                .unwrap_or_default();
            Some(ArticleListItem {
                cv,
                opus_id: id_string(item.get("dyn_id_str")).unwrap_or_default(),
                title: str_field(item, "title").trim().to_owned(),
                summary: str_field(item, "summary").trim().to_owned(),
                cover,
                publish_time: i64_field(item, "publish_time").max(0),
                words: u64_field(item, "words"),
            })
        })
        .collect();
    let total = u64_field(list, "articles_count").max(articles.len() as u64);
    let update_time = [
        i64_field(list, "update_time"),
        i64_field(list, "publish_time"),
        i64_field(list, "ctime"),
    ]
    .into_iter()
    .find(|&ts| ts > 0)
    .unwrap_or(0);
    ArticleList {
        id: list_id,
        name: str_field(list, "name").trim().to_owned(),
        summary: str_field(list, "summary").trim().to_owned(),
        image_url: clean_https_cover(str_field(list, "image_url")),
        total,
        read: u64_field(list, "read"),
        words: u64_field(list, "words"),
        update_time,
        author,
        articles,
    }
}

// ---- shared ----

fn pics_para(pic: &Value) -> Option<ArticlePara> {
    let pics: Vec<ArticlePic> = pic
        .get("pics")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|p| {
            Some(ArticlePic {
                pic: pic_of(p, "url")?,
                caption: str_field(p, "comment").trim().to_owned(),
                warning: p
                    .get("warning")
                    .map(|w| str_field(w, "text").trim().to_owned())
                    .unwrap_or_default(),
            })
        })
        .collect();
    (!pics.is_empty()).then(|| ArticlePara::Pics {
        pics,
        gallery: i64_field(pic, "style") == 1,
    })
}

fn pic_of(p: &Value, url_key: &str) -> Option<DynPic> {
    let url = str_field(p, url_key).trim();
    if url.is_empty() {
        return None;
    }
    Some(DynPic {
        url: https_cover(url),
        width: u32::try_from(i64_field(p, "width")).unwrap_or(0),
        height: u32::try_from(i64_field(p, "height")).unwrap_or(0),
    })
}

fn line_para(line: &Value) -> ArticlePara {
    let pic = line.get("pic").and_then(|p| {
        let url = str_field(p, "url").trim();
        (!url.is_empty()).then(|| DynPic {
            url: https_cover(url),
            width: 0,
            height: u32::try_from(i64_field(p, "height"))
                .ok()
                .filter(|h| *h > 0)
                .unwrap_or(LINE_PIC_HEIGHT),
        })
    });
    ArticlePara::Line { pic }
}

fn code_para(code: &Value) -> Option<ArticlePara> {
    let content = str_field(code, "content");
    (!content.is_empty()).then(|| ArticlePara::Code {
        lang: str_field(code, "lang").trim().to_owned(),
        content: content.to_owned(),
    })
}

/// opus/detail paragraphs carry `align` and `format.align`; prefer the
/// latter.
fn para_align(p: &Value) -> Align {
    let v = p
        .get("format")
        .filter(|f| f.get("align").is_some())
        .map(|f| i64_field(f, "align"))
        .unwrap_or_else(|| i64_field(p, "align"));
    align_of(v)
}

/// As the web page: 2 right, any other non-zero centre.
fn align_of(v: i64) -> Align {
    match v {
        0 => Align::Left,
        2 => Align::Right,
        _ => Align::Center,
    }
}

fn para_indent(p: &Value) -> u8 {
    p.get("format").map(format_indent).unwrap_or(0)
}

fn format_indent(format: &Value) -> u8 {
    format
        .get("indent")
        .map(|i| small_u8(i64_field(i, "indent")))
        .unwrap_or(0)
}

fn heading_level(v: i64) -> u8 {
    small_u8(v).clamp(1, 6)
}

fn small_u8(v: i64) -> u8 {
    u8::try_from(v.clamp(0, i64::from(u8::MAX))).unwrap_or(0)
}

fn font_level(s: &str) -> FontLevel {
    match s {
        "small" => FontLevel::Small,
        "large" => FontLevel::Large,
        "xLarge" => FontLevel::XLarge,
        "xxLarge" => FontLevel::XxLarge,
        _ => FontLevel::Regular,
    }
}

fn collection_count(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.trim().to_owned(),
        Some(Value::Number(n)) => n
            .as_u64()
            .filter(|&k| k > 0)
            .map(|k| format!("{k}篇"))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn video_card_duration(info: &Value) -> String {
    let text = str_field(info, "duration_text").trim();
    if !text.is_empty() {
        return text.to_owned();
    }
    match info.get("duration") {
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.contains(':') {
                t.to_owned()
            } else {
                t.parse::<u64>()
                    .ok()
                    .filter(|&secs| secs > 0)
                    .map(format_duration_secs)
                    .unwrap_or_default()
            }
        }
        Some(Value::Number(n)) => n
            .as_u64()
            .filter(|&secs| secs > 0)
            .map(format_duration_secs)
            .unwrap_or_default(),
        _ => String::new(),
    }
}

/// Format seconds as `MM:SS` under an hour or `H:MM:SS` above it.
fn format_duration_secs(total_secs: u64) -> String {
    let h = total_secs / 3600;
    let m = (total_secs % 3600) / 60;
    let s = total_secs % 60;
    if h > 0 {
        format!("{h}:{m:02}:{s:02}")
    } else {
        format!("{m:02}:{s:02}")
    }
}

fn card_author(info: &Value) -> String {
    nonblank(str_field(info, "author_name"))
        .or_else(|| {
            info.get("owner")
                .and_then(|o| nonblank(str_field(o, "name")))
        })
        .or_else(|| {
            info.get("author")
                .and_then(|a| nonblank(str_field(a, "name")))
        })
        .unwrap_or_default()
}

fn stat_text(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() || t == "0" {
                String::new()
            } else {
                t.to_owned()
            }
        }
        Some(Value::Number(n)) => n
            .as_u64()
            .filter(|&k| k > 0)
            .map(|k| k.to_string())
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn first_stat(candidates: &[Option<&Value>]) -> String {
    candidates
        .iter()
        .map(|c| stat_text(*c))
        .find(|s| !s.is_empty())
        .unwrap_or_default()
}

fn list_theme(s: &str) -> ListTheme {
    match s {
        "dot" => ListTheme::Dot,
        "circle" => ListTheme::Circle,
        "square" => ListTheme::Square,
        "arabic_num" => ListTheme::ArabicNum,
        "lower_letter" => ListTheme::LowerLetter,
        "roman_num" => ListTheme::RomanNum,
        _ => ListTheme::Default,
    }
}

/// A non-empty id given as a string or a number.
fn id_string(v: Option<&Value>) -> Option<String> {
    let s = match v? {
        Value::String(s) => s.trim().to_owned(),
        Value::Number(n) => n.to_string(),
        _ => return None,
    };
    (!s.is_empty() && s != "0").then_some(s)
}

fn nonblank(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_owned())
}

/// Parse `word.color` while preserving whether it came from a Bilibili CSS
/// theme variable and its alpha channel:
/// - `#...` / `rgb(r, g, b)` / `rgba(r, g, b, a)` → [`AuthorColor::Literal`]
/// - `var(--name, <fallback>)` / `var(--name)` → [`AuthorColor::Theme`]
/// - `rgba(var(--name), a)` / `rgb(var(--name))` → [`AuthorColor::Theme`]
/// - empty / `transparent` / unparseable → `None`
pub fn parse_author_color(raw: &str) -> Option<AuthorColor> {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("transparent") {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex(hex).map(AuthorColor::Literal);
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("var(") {
        let inner = s[4..].strip_suffix(')')?.trim();
        let (name, fallback) = match inner.split_once(',') {
            Some((name, fb)) => (name.trim(), Some(fb.trim())),
            None => (inner, None),
        };
        if !is_css_var_name(name) {
            return None;
        }
        let light = fallback.and_then(parse_css_color);
        let alpha = light.map_or(255, |c| c.a);
        return Some(AuthorColor::Theme { light, alpha });
    }
    if let Some(prefix_len) = if lower.starts_with("rgba(") {
        Some(5)
    } else if lower.starts_with("rgb(") {
        Some(4)
    } else {
        None
    } {
        let inner = s[prefix_len..].strip_suffix(')')?.trim();
        if inner.to_ascii_lowercase().starts_with("var(") {
            return parse_rgb_var(inner);
        }
        return parse_rgb_args(inner).map(AuthorColor::Literal);
    }
    None
}

fn is_css_var_name(name: &str) -> bool {
    name.starts_with("--")
        && name.len() > 2
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// Parse `var(--X_rgb[, r, g, b])[, alpha]` inside `rgb(...)` / `rgba(...)`.
fn parse_rgb_var(inner: &str) -> Option<AuthorColor> {
    let close = matching_paren(&inner[3..])? + 3;
    let var_inner = inner[4..close].trim();
    let (name, var_fb) = match var_inner.split_once(',') {
        Some((name, fb)) => (name.trim(), Some(fb.trim())),
        None => (var_inner, None),
    };
    if !is_css_var_name(name) {
        return None;
    }
    let rest = inner[close + 1..].trim();
    let alpha = if rest.is_empty() {
        255
    } else {
        let a_str = rest
            .strip_prefix(',')
            .or_else(|| rest.strip_prefix('/'))?
            .trim();
        parse_alpha(a_str)?
    };
    let light = var_fb
        .and_then(parse_rgb_args)
        .map(|c| Rgba { a: alpha, ..c });
    Some(AuthorColor::Theme { light, alpha })
}

fn matching_paren(s: &str) -> Option<usize> {
    let mut depth = 0u32;
    for (i, b) in s.bytes().enumerate() {
        match b {
            b'(' => depth += 1,
            b')' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i);
                }
            }
            _ => {}
        }
    }
    None
}

fn parse_alpha(s: &str) -> Option<u8> {
    let v = s.parse::<f64>().ok().filter(|v| (0.0..=1.0).contains(v))?;
    Some((v * 255.0).round() as u8)
}

/// Parse a CSS colour as written by the article editor: `#rgb`, `#rgba`,
/// `#rrggbb`, `#rrggbbaa`, `rgb(r, g, b)`, `rgba(r, g, b, a)`, and
/// `var(--name, <fallback>)` (the fallback). Anything that needs a theme
/// variable without a fallback (`rgba(var(--Ga9_rgb), 0.6)`),
/// `transparent` and empty strings are `None`.
pub fn parse_css_color(raw: &str) -> Option<Rgba> {
    let s = raw.trim();
    if s.is_empty() || s.eq_ignore_ascii_case("transparent") {
        return None;
    }
    if let Some(hex) = s.strip_prefix('#') {
        return parse_hex(hex);
    }
    let lower = s.to_ascii_lowercase();
    if lower.starts_with("var(") {
        let inner = s[4..].strip_suffix(')')?;
        let (_, fallback) = inner.split_once(',')?;
        return parse_css_color(fallback);
    }
    if let Some(inner) = lower
        .strip_prefix("rgba(")
        .or_else(|| lower.strip_prefix("rgb("))
    {
        return parse_rgb_args(inner.strip_suffix(')')?);
    }
    None
}

/// The highlighter colour of a CSS `background`: a plain colour, or the
/// last colour inside a gradient (`linear-gradient(transparent 50%,
/// var(--Pi7, #D03171) 50%)` → `#D03171`). `None` when there is none.
pub fn parse_css_background(raw: &str) -> Option<Rgba> {
    let s = raw.trim();
    if let Some(c) = parse_css_color(s) {
        return Some(c);
    }
    let mut last: Option<(usize, Rgba)> = None;
    let mut consider = |pos: usize, c: Option<Rgba>| {
        if let Some(c) = c
            && last.is_none_or(|(p, _)| pos >= p)
        {
            last = Some((pos, c));
        }
    };
    for (pos, _) in s.match_indices('#') {
        let hex: String = s[pos + 1..]
            .chars()
            .take_while(char::is_ascii_hexdigit)
            .collect();
        consider(pos, parse_hex(&hex));
    }
    let lower = s.to_ascii_lowercase();
    for (pos, _) in lower.match_indices("rgb") {
        let rest = &lower[pos..];
        let Some(open) = rest.find('(') else {
            continue;
        };
        let Some(close) = rest.find(')') else {
            continue;
        };
        if close > open && matches!(&rest[..open], "rgb" | "rgba") {
            consider(pos, parse_rgb_args(&rest[open + 1..close]));
        }
    }
    last.map(|(_, c)| c)
}

fn parse_hex(hex: &str) -> Option<Rgba> {
    if !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let digit = |i: usize| u8::from_str_radix(&hex[i..=i], 16).ok();
    let pair = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
    match hex.len() {
        3 | 4 => {
            let d = |i| digit(i).map(|v| v * 17);
            Some(Rgba {
                r: d(0)?,
                g: d(1)?,
                b: d(2)?,
                a: if hex.len() == 4 { d(3)? } else { 255 },
            })
        }
        6 | 8 => Some(Rgba {
            r: pair(0)?,
            g: pair(2)?,
            b: pair(4)?,
            a: if hex.len() == 8 { pair(6)? } else { 255 },
        }),
        _ => None,
    }
}

/// `r, g, b[, a]` with 0–255 channels and alpha 0–1.
fn parse_rgb_args(args: &str) -> Option<Rgba> {
    let parts: Vec<&str> = args.split(',').map(str::trim).collect();
    if !(3..=4).contains(&parts.len()) {
        return None;
    }
    let channel = |s: &str| {
        s.parse::<f64>()
            .ok()
            .filter(|v| (0.0..=255.0).contains(v))
            .map(|v| v.round() as u8)
    };
    let a = match parts.get(3) {
        Some(s) => parse_alpha(s)?,
        None => 255,
    };
    Some(Rgba {
        r: channel(parts[0])?,
        g: channel(parts[1])?,
        b: channel(parts[2])?,
        a,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, Request, ResponseTemplate};

    #[test]
    fn formula_url_encodes_like_encode_uri_component() {
        assert_eq!(
            formula_image_url("a+b = \\frac{1}{2}&x"),
            "https://api.bilibili.com/x/web-frontend/mathjax/tex?formula=a%2Bb%20%3D%20%5Cfrac%7B1%7D%7B2%7D%26x"
        );
    }

    const OPUS_FIXTURE: &str = include_str!("../tests/fixtures/opus_article.json");
    const VIEW_FIXTURE: &str = include_str!("../tests/fixtures/article_view.json");
    const OPUS: &str = "1100000000000000101";
    const CV: u64 = 41_000_001;
    const OPUS_PATH: &str = "/x/polymer/web-dynamic/v1/opus/detail";
    const VIEW_PATH: &str = "/x/article/view";

    fn fixture(raw: &str) -> Value {
        serde_json::from_str(raw).expect("fixture json")
    }

    /// Real `opus/detail` entries carry every `module_<x>` key, all but one
    /// `null` (2026-11-21 live probe). Padding the fixture that way must not
    /// change what is parsed.
    #[test]
    fn modules_with_null_sibling_keys_parse_the_same() {
        let item = fixture(OPUS_FIXTURE)["data"]["item"].clone();
        let plain = parse_opus_item(&item).expect("plain fixture parses");

        let mut padded = item.clone();
        let list = padded["modules"].as_array_mut().expect("modules array");
        let keys: Vec<String> = list
            .iter()
            .flat_map(|m| m.as_object().into_iter().flat_map(|o| o.keys().cloned()))
            .filter(|k| k.starts_with("module_") && k != "module_type")
            .collect();
        for m in list.iter_mut() {
            let obj = m.as_object_mut().expect("module object");
            for k in &keys {
                obj.entry(k.clone()).or_insert(Value::Null);
            }
        }
        let got = parse_opus_item(&padded).expect("padded fixture parses");

        assert!(!plain.paras.is_empty());
        assert_eq!(got.paras.len(), plain.paras.len());
        assert_eq!(got.title, plain.title);
        assert_eq!(got.pub_time, plain.pub_time);
        assert_eq!(got.stat.like, plain.stat.like);
        assert_eq!(got.fav_count, plain.fav_count);
        assert_eq!(got.comment, plain.comment);
        assert_eq!(got.collection, plain.collection);
        assert_eq!(got.copyright, plain.copyright);
    }

    async fn mount_get(server: &MockServer, p: &str, body: Value) {
        Mock::given(method("GET"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    async fn mount_post(server: &MockServer, p: &str, body: Value) {
        Mock::given(method("POST"))
            .and(path(p))
            .respond_with(ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    async fn logged_in(server: &MockServer) -> Client {
        let client = mock_client(server).await;
        client.load_session(&crate::session::Session::new(
            crate::session::Secret::new("test-sessdata"),
            crate::session::Secret::new("test-bili-jct"),
            "2222".into(),
            "test-ckmd5".into(),
            None,
            crate::session::Secret::new("test-refresh-token"),
        ));
        client
    }

    async fn requests(server: &MockServer) -> Vec<Request> {
        server.received_requests().await.expect("recorded")
    }

    fn query(req: &Request) -> Vec<(String, String)> {
        req.url
            .query_pairs()
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    fn form(req: &Request) -> Vec<(String, String)> {
        url::form_urlencoded::parse(&req.body)
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect()
    }

    fn word(text: &str) -> ArticleSpan {
        ArticleSpan::Word {
            text: text.into(),
            style: WordStyle::default(),
        }
    }

    fn rgb(r: u8, g: u8, b: u8) -> Rgba {
        Rgba { r, g, b, a: 255 }
    }

    fn text_para(nodes: Vec<ArticleSpan>) -> ArticlePara {
        ArticlePara::Text {
            nodes,
            align: Align::Left,
            indent: 0,
        }
    }

    async fn fixture_article() -> ArticleDetail {
        let server = MockServer::start().await;
        mount_get(&server, OPUS_PATH, fixture(OPUS_FIXTURE)).await;
        mock_client(&server)
            .await
            .opus_article(OPUS)
            .await
            .expect("article")
    }

    // ---- opus/detail ----

    #[tokio::test]
    async fn opus_article_sends_id_timezone_and_full_features_unsigned() {
        let server = MockServer::start().await;
        mount_get(&server, OPUS_PATH, fixture(OPUS_FIXTURE)).await;
        mock_client(&server)
            .await
            .opus_article(&format!(" {OPUS} "))
            .await
            .expect("article");
        let reqs = requests(&server).await;
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            query(&reqs[0]),
            vec![
                ("id".to_owned(), OPUS.to_owned()),
                ("timezone_offset".to_owned(), "-480".to_owned()),
                ("features".to_owned(), OPUS_FEATURES.to_owned()),
            ]
        );
        for f in [
            "htmlNewStyle",
            "sunflowerStyle",
            "eva3CardOpus",
            "eva3CardVideo",
        ] {
            assert!(OPUS_FEATURES.split(',').any(|x| x == f), "{f}");
        }
    }

    #[tokio::test]
    async fn opus_article_reads_header_modules() {
        let a = fixture_article().await;
        assert_eq!(a.opus_id, OPUS);
        assert_eq!(a.cv, CV);
        assert_eq!(a.title, "测试专栏标题");
        assert_eq!(a.author.mid, 1000);
        assert_eq!(a.author.name, "测试作者");
        assert_eq!(
            a.author.face,
            "https://i2.hdslb.com/bfs/face/fixture-face.jpg"
        );
        assert_eq!(a.author.pub_ts, 1_744_789_924, "string pub_ts");
        assert_eq!(a.pub_time, "2025年04月16日 15:52");
        assert_eq!(
            a.top,
            Some(DynPic {
                url: "https://i0.hdslb.com/bfs/article/fixture-top.jpg".into(),
                width: 768,
                height: 430,
            })
        );
        assert_eq!(
            a.collection,
            Some(ArticleCollection {
                id: 300_001,
                name: "测试文集".into(),
                count: "5篇".into(),
            })
        );
        assert_eq!(
            a.copyright.as_deref(),
            Some("本文为我原创，未经授权禁止转载")
        );
        assert_eq!(
            a.stat,
            DynStat {
                like: 9,
                comment: 2,
                forward: 1,
                liked: true,
            }
        );
        assert_eq!(a.coin_count, 3);
        assert_eq!(a.fav_count, 12_000, "万 shorthand");
        assert_eq!(
            a.comment,
            Some(ReplyTarget {
                oid: CV,
                kind: ARTICLE_REPLY_KIND,
            })
        );
    }

    #[tokio::test]
    async fn opus_article_parses_every_paragraph_kind() {
        let a = fixture_article().await;
        let p = &a.paras;
        // 16 fixture paragraphs minus the unknown para_type 99.
        assert_eq!(p.len(), 15, "{p:#?}");

        // 8 heading.
        let ArticlePara::Heading {
            level,
            nodes,
            align,
        } = &p[0]
        else {
            panic!("heading: {:?}", p[0]);
        };
        assert_eq!((*level, *align), (2, Align::Left));
        assert_eq!(
            nodes,
            &vec![ArticleSpan::Word {
                text: "测试标题".into(),
                style: WordStyle {
                    bold: true,
                    font_level: FontLevel::XLarge,
                    font_size: 22,
                    color: Some(AuthorColor::Theme {
                        light: Some(rgb(0xF8, 0x5A, 0x54)),
                        alpha: 255,
                    }),
                    dark_color: Some(rgb(0xD1, 0x40, 0x3E)),
                    ..WordStyle::default()
                },
            }]
        );

        // 1 text: styles, links, emoji, formula; the empty word is dropped.
        let ArticlePara::Text {
            nodes,
            align,
            indent,
        } = &p[1]
        else {
            panic!("text: {:?}", p[1]);
        };
        assert_eq!((*align, *indent), (Align::Center, 1));
        assert_eq!(nodes.len(), 9, "{nodes:#?}");
        assert_eq!(
            nodes[0],
            ArticleSpan::Word {
                text: "样式".into(),
                style: WordStyle {
                    bold: true,
                    italic: true,
                    strikethrough: true,
                    underline: true,
                    font_size: 17,
                    ..WordStyle::default()
                },
            }
        );
        let ArticleSpan::Word { style, .. } = &nodes[1] else {
            panic!("highlight word");
        };
        assert_eq!(style.font_level, FontLevel::Large);
        assert_eq!(
            style.color,
            Some(AuthorColor::Theme {
                light: Some(rgb(0x48, 0x4C, 0x53)),
                alpha: 255,
            })
        );
        assert_eq!(style.background, Some(rgb(0xFF, 0xDC, 0x40)));
        assert_eq!(style.dark_background, Some(rgb(0xC9, 0xA9, 0x12)));
        let ArticleSpan::Word { style, .. } = &nodes[2] else {
            panic!("white word");
        };
        assert_eq!(
            (style.background, style.dark_background),
            (None, None),
            "page-white highlight dropped"
        );
        assert_eq!(
            nodes[3],
            ArticleSpan::Link {
                text: "（相关专栏）".into(),
                target: Some(LinkTarget::Article(ArticleRef::Opus(
                    "1100000000000000202".into()
                ))),
            }
        );
        assert_eq!(
            nodes[4],
            ArticleSpan::Link {
                text: "#测试话题#".into(),
                target: None,
            }
        );
        assert_eq!(
            nodes[5],
            ArticleSpan::Link {
                text: "测试视频".into(),
                target: Some(LinkTarget::Video(VideoId::Bvid("BV1GJ411x7h7".into()))),
            }
        );
        assert_eq!(
            nodes[6],
            ArticleSpan::Link {
                text: "cv41000002".into(),
                target: Some(LinkTarget::Article(ArticleRef::Cv(41_000_002))),
            },
            "protocol-relative read link"
        );
        assert_eq!(
            nodes[7],
            ArticleSpan::Emoji {
                text: "[doge]".into()
            }
        );
        assert_eq!(
            nodes[8],
            ArticleSpan::Formula {
                latex: "E=mc^2".into()
            }
        );

        // 2 picture: single, caption, AI warning, https.
        assert_eq!(
            p[2],
            ArticlePara::Pics {
                pics: vec![ArticlePic {
                    pic: DynPic {
                        url: "https://i0.hdslb.com/bfs/new_dyn/fixture-pic1.png".into(),
                        width: 1122,
                        height: 1402,
                    },
                    caption: "测试图注".into(),
                    warning: "该内容疑似人工智能生成".into(),
                }],
                gallery: false,
            }
        );
        // 2 gallery: string sizes, empty url dropped.
        let ArticlePara::Pics { pics, gallery } = &p[3] else {
            panic!("gallery: {:?}", p[3]);
        };
        assert!(*gallery);
        assert_eq!(pics.len(), 2);
        assert_eq!((pics[0].pic.width, pics[0].pic.height), (800, 400));

        // 3 dividers: rule, then picture with the default max height.
        assert_eq!(p[4], ArticlePara::Line { pic: None });
        assert_eq!(
            p[5],
            ArticlePara::Line {
                pic: Some(DynPic {
                    url: "https://i0.hdslb.com/bfs/article/fixture-cutoff.png".into(),
                    width: 0,
                    height: 16,
                }),
            }
        );

        // 4 quote: theme-variable rgba preserves theme marker and alpha.
        let ArticlePara::Quote(children) = &p[6] else {
            panic!("quote: {:?}", p[6]);
        };
        let [
            ArticlePara::Text {
                nodes: quote_nodes, ..
            },
        ] = children.as_slice()
        else {
            panic!("quote children: {children:?}");
        };
        let ArticleSpan::Word { text, style } = &quote_nodes[0] else {
            panic!("quote word");
        };
        assert_eq!(
            (text.as_str(), style.color),
            (
                "引用行",
                Some(AuthorColor::Theme {
                    light: None,
                    alpha: 153,
                })
            )
        );

        // 5 lists: nested children, then the flat legacy items.
        let ArticlePara::List {
            ordered,
            start,
            theme,
            items,
        } = &p[7]
        else {
            panic!("list: {:?}", p[7]);
        };
        assert_eq!((*ordered, *start, *theme), (true, 1, ListTheme::ArabicNum));
        assert_eq!(
            items,
            &vec![
                ListItem {
                    level: 1,
                    order: 1,
                    paras: vec![text_para(vec![ArticleSpan::Word {
                        text: "第一项".into(),
                        style: WordStyle {
                            font_size: 17,
                            ..WordStyle::default()
                        },
                    }])],
                },
                ListItem {
                    level: 2,
                    order: 1,
                    paras: vec![text_para(vec![ArticleSpan::Word {
                        text: "嵌套项".into(),
                        style: WordStyle {
                            font_size: 17,
                            ..WordStyle::default()
                        },
                    }])],
                },
            ]
        );
        let ArticlePara::List {
            ordered,
            start,
            theme,
            items,
        } = &p[8]
        else {
            panic!("legacy list: {:?}", p[8]);
        };
        assert_eq!((*ordered, *start, *theme), (false, 1, ListTheme::Dot));
        assert_eq!(items.len(), 1);

        // 6 cards.
        assert_eq!(
            p[9],
            ArticlePara::Card(ArticleCard::Video {
                bvid: "BV1GJ411x7h7".into(),
                title: "测试视频卡".into(),
                cover: "https://i1.hdslb.com/bfs/archive/fixture-cover.jpg".into(),
                desc: "测试简介".into(),
                duration: String::new(),
                author: String::new(),
                play: String::new(),
                danmaku: String::new(),
            })
        );
        assert_eq!(
            p[10],
            ArticlePara::Card(ArticleCard::Article {
                opus_id: "1100000000000000303".into(),
                title: "测试专栏卡".into(),
                cover: Some("https://i0.hdslb.com/bfs/article/fixture-card.png".into()),
                author: "测试作者".into(),
                view: String::new(),
            })
        );
        assert_eq!(
            p[11],
            ArticlePara::Card(ArticleCard::Other {
                text: "视频".into()
            })
        );
        assert_eq!(
            p[12],
            ArticlePara::Card(ArticleCard::Other {
                text: "测试商品".into()
            })
        );
        assert_eq!(
            p[13],
            ArticlePara::Card(ArticleCard::Other {
                text: String::new()
            }),
            "unknown card without text"
        );

        // 7 code.
        assert_eq!(
            p[14],
            ArticlePara::Code {
                lang: "rust".into(),
                content: "fn main() {}\n".into(),
            }
        );
    }

    #[tokio::test]
    async fn opus_article_quote_without_children_uses_its_text() {
        let server = MockServer::start().await;
        let mut body = fixture(OPUS_FIXTURE);
        body["data"]["item"]["modules"][4]["module_content"]["paragraphs"] = json!([
            {"para_type": 4, "blockquote": {"text": {"nodes": [
                {"type": "TEXT_NODE_TYPE_WORD", "word": {"words": "旧引用"}}
            ]}}}
        ]);
        mount_get(&server, OPUS_PATH, body).await;
        let a = mock_client(&server)
            .await
            .opus_article(OPUS)
            .await
            .expect("article");
        assert_eq!(
            a.paras,
            vec![ArticlePara::Quote(vec![text_para(vec![word("旧引用")])])]
        );
    }

    #[tokio::test]
    async fn opus_article_zero_comment_id_has_no_comment_target() {
        let server = MockServer::start().await;
        let mut body = fixture(OPUS_FIXTURE);
        body["data"]["item"]["basic"]["comment_id_str"] = json!("0");
        mount_get(&server, OPUS_PATH, body).await;
        let a = mock_client(&server)
            .await
            .opus_article(OPUS)
            .await
            .expect("article");
        assert_eq!(a.cv, CV, "still an article");
        assert_eq!(a.comment, None);
    }

    #[tokio::test]
    async fn opus_article_video_top_uses_the_cover() {
        let server = MockServer::start().await;
        let mut body = fixture(OPUS_FIXTURE);
        body["data"]["item"]["modules"][0]["module_top"] = json!({"display": {
            "type": 2, "album": null,
            "video": {"cover": "http://i0.hdslb.com/bfs/archive/fixture-top.jpg", "aid": "1", "bvid": "BV1GJ411x7h7"}
        }});
        mount_get(&server, OPUS_PATH, body).await;
        let a = mock_client(&server)
            .await
            .opus_article(OPUS)
            .await
            .expect("article");
        assert_eq!(
            a.top.map(|t| t.url),
            Some("https://i0.hdslb.com/bfs/archive/fixture-top.jpg".to_owned())
        );
    }

    #[tokio::test]
    async fn opus_article_plain_dynamic_is_not_article() {
        let server = MockServer::start().await;
        let mut body = fixture(OPUS_FIXTURE);
        body["data"]["item"]["type"] = json!(2);
        body["data"]["item"]["basic"] = json!({
            "comment_type": 11, "comment_id_str": "330000001", "rid_str": "330000001"
        });
        mount_get(&server, OPUS_PATH, body).await;
        let err = mock_client(&server)
            .await
            .opus_article(OPUS)
            .await
            .expect_err("plain dynamic");
        let Error::NotArticle { dyn_id } = &err else {
            panic!("{err:?}");
        };
        assert_eq!(dyn_id, OPUS);
    }

    #[tokio::test]
    async fn opus_article_missing_and_empty_shells_are_unsupported() {
        for body in [
            json!({"code": 4_101_105, "message": "动态不存在"}),
            json!({"code": 0, "message": "0", "data": {"item": null}}),
            json!({"code": 0, "message": "0", "data": {"item": {"id_str": "0"}}}),
            json!({"code": 0, "message": "0", "data": {"item": null, "fallback": {"type": 1, "id": "41000001"}}}),
        ] {
            let server = MockServer::start().await;
            mount_get(&server, OPUS_PATH, body.clone()).await;
            let err = mock_client(&server)
                .await
                .opus_article(OPUS)
                .await
                .expect_err("unsupported");
            assert!(
                matches!(err, Error::Unsupported { op: "opus_article" }),
                "{body}: {err:?}"
            );
        }
    }

    #[tokio::test]
    async fn opus_article_fallback_reads_the_view() {
        let server = MockServer::start().await;
        mount_get(
            &server,
            OPUS_PATH,
            json!({"code": 0, "message": "0", "data": {"item": null, "fallback": {"type": 2, "id": "41000001"}}}),
        )
        .await;
        Mock::given(method("GET"))
            .and(path(VIEW_PATH))
            .and(query_param("id", "41000001"))
            .respond_with(ResponseTemplate::new(200).set_body_json(fixture(VIEW_FIXTURE)))
            .expect(1)
            .mount(&server)
            .await;
        let a = mock_client(&server)
            .await
            .opus_article(OPUS)
            .await
            .expect("fallback");
        assert_eq!(a.cv, CV);
        assert_eq!(a.title, "测试旧专栏");
        assert_eq!(
            a.opus_id, OPUS,
            "view without dyn_id_str keeps the asked id"
        );
        assert!(!a.paras.is_empty());
    }

    #[tokio::test]
    async fn opus_article_empty_id_sends_nothing() {
        let server = MockServer::start().await;
        let err = mock_client(&server)
            .await
            .opus_article("  ")
            .await
            .expect_err("empty");
        assert!(matches!(err, Error::Decode { .. }), "{err:?}");
        assert!(requests(&server).await.is_empty());
    }

    // ---- /x/article/view ----

    #[tokio::test]
    async fn article_view_maps_the_flat_schema() {
        let server = MockServer::start().await;
        mount_get(&server, VIEW_PATH, fixture(VIEW_FIXTURE)).await;
        let a = mock_client(&server)
            .await
            .article_view(CV)
            .await
            .expect("view");
        assert_eq!(a.opus_id, "");
        assert_eq!(a.cv, CV);
        assert_eq!(a.author.mid, 1000);
        assert_eq!(
            a.author.face,
            "https://i2.hdslb.com/bfs/face/fixture-face.jpg"
        );
        assert_eq!(a.author.pub_ts, 1_509_517_123);
        assert_eq!(a.pub_time, "");
        assert_eq!(
            a.top.map(|t| t.url),
            Some("https://i0.hdslb.com/bfs/article/fixture-banner.jpg".to_owned()),
            "banner without size suffix"
        );
        assert_eq!(
            a.stat,
            DynStat {
                like: 9,
                comment: 1,
                forward: 1,
                liked: false,
            }
        );
        assert_eq!((a.coin_count, a.fav_count), (3, 5));
        assert_eq!(
            a.comment,
            Some(ReplyTarget {
                oid: CV,
                kind: ARTICLE_REPLY_KIND,
            })
        );
        assert_eq!(
            a.collection,
            Some(ArticleCollection {
                id: 300_001,
                name: "测试文集".into(),
                count: String::new(),
            })
        );
        assert_eq!(a.copyright, None);

        let p = &a.paras;
        // 16 fixture paragraphs: 2 quote lines and 1 list item merged,
        // the unknown para_type 42 dropped.
        assert_eq!(p.len(), 12, "{p:#?}");
        let ArticlePara::Heading { level, nodes, .. } = &p[0] else {
            panic!("heading: {:?}", p[0]);
        };
        assert_eq!(*level, 1);
        let ArticleSpan::Word { style, .. } = &nodes[0] else {
            panic!("heading word");
        };
        assert!(style.bold);
        assert_eq!(style.font_level, FontLevel::XxLarge);

        let ArticlePara::Text { nodes, align, .. } = &p[1] else {
            panic!("text: {:?}", p[1]);
        };
        assert_eq!(*align, Align::Right);
        let ArticleSpan::Word { style, .. } = &nodes[0] else {
            panic!("word");
        };
        assert_eq!(
            style.color,
            Some(AuthorColor::Literal(rgb(0xF8, 0x5A, 0x54))),
            "plain hex"
        );
        assert_eq!(style.dark_color, Some(rgb(0xD1, 0x40, 0x3E)));
        assert_eq!(
            nodes[1],
            ArticleSpan::Link {
                text: "#测试话题#".into(),
                target: None,
            }
        );
        assert_eq!(
            nodes[2],
            ArticleSpan::Link {
                text: "测试动态链接".into(),
                target: Some(LinkTarget::Article(ArticleRef::Opus(
                    "1100000000000000202".into()
                ))),
            }
        );
        let ArticleSpan::Word { text, .. } = &nodes[3] else {
            panic!("unknown node keeps its words");
        };
        assert_eq!(text, "未知节点");

        assert!(matches!(&p[2], ArticlePara::Pics { pics, gallery: false } if pics.len() == 1));
        assert_eq!(p[3], ArticlePara::Line { pic: None });
        assert_eq!(
            p[4],
            ArticlePara::Quote(vec![
                text_para(vec![word("引用一")]),
                text_para(vec![word("引用二")]),
            ]),
            "same combine_hash → one quote"
        );
        assert_eq!(
            p[5],
            ArticlePara::Quote(vec![text_para(vec![word("另一段引用")])])
        );
        assert_eq!(
            p[6],
            ArticlePara::List {
                ordered: true,
                start: 3,
                theme: ListTheme::ArabicNum,
                items: vec![
                    ListItem {
                        level: 1,
                        order: 3,
                        paras: vec![text_para(vec![word("有序三")])],
                    },
                    ListItem {
                        level: 2,
                        order: 1,
                        paras: vec![text_para(vec![word("有序嵌套")])],
                    },
                ],
            }
        );
        let ArticlePara::List {
            ordered,
            items,
            theme,
            ..
        } = &p[7]
        else {
            panic!("bullets: {:?}", p[7]);
        };
        assert_eq!(
            (*ordered, items.len(), *theme),
            (false, 2, ListTheme::Default)
        );
        assert_eq!(
            p[8],
            ArticlePara::Card(ArticleCard::Video {
                bvid: "BV1GJ411x7h7".into(),
                title: "测试视频卡".into(),
                cover: String::new(),
                desc: String::new(),
                duration: String::new(),
                author: String::new(),
                play: String::new(),
                danmaku: String::new(),
            })
        );
        assert_eq!(
            p[9],
            ArticlePara::Card(ArticleCard::Article {
                opus_id: "1100000000000000303".into(),
                title: "测试专栏卡".into(),
                cover: None,
                author: String::new(),
                view: String::new(),
            })
        );
        assert_eq!(
            p[10],
            ArticlePara::Card(ArticleCard::Other {
                text: "默认文字".into()
            })
        );
        assert_eq!(
            p[11],
            ArticlePara::Code {
                lang: "plaintext".into(),
                content: "x = 1".into(),
            },
            "view code is para_type 8"
        );
    }

    #[tokio::test]
    async fn article_view_missing_is_api_error() {
        let server = MockServer::start().await;
        mount_get(
            &server,
            VIEW_PATH,
            json!({"code": -404, "message": "啥都木有"}),
        )
        .await;
        let err = mock_client(&server)
            .await
            .article_view(CV)
            .await
            .expect_err("missing");
        assert!(matches!(err, Error::Api { code: -404, .. }), "{err:?}");
    }

    // ---- Client::article ----

    #[tokio::test]
    async fn article_by_cv_goes_through_the_opus_id() {
        let server = MockServer::start().await;
        let mut view = fixture(VIEW_FIXTURE);
        view["data"]["dyn_id_str"] = json!(OPUS);
        mount_get(&server, VIEW_PATH, view).await;
        mount_get(&server, OPUS_PATH, fixture(OPUS_FIXTURE)).await;
        let a = mock_client(&server)
            .await
            .article(&ArticleRef::Cv(CV))
            .await
            .expect("article");
        assert_eq!(a.title, "测试专栏标题", "opus/detail body");
        assert_eq!(a.opus_id, OPUS);
    }

    #[tokio::test]
    async fn article_by_cv_with_opus_fallback_reads_the_view_once() {
        let server = MockServer::start().await;
        let mut view = fixture(VIEW_FIXTURE);
        view["data"]["dyn_id_str"] = json!(OPUS);
        Mock::given(method("GET"))
            .and(path(VIEW_PATH))
            .respond_with(ResponseTemplate::new(200).set_body_json(view))
            .expect(1)
            .mount(&server)
            .await;
        mount_get(
            &server,
            OPUS_PATH,
            json!({"code": 0, "message": "0", "data": {"item": null, "fallback": {"type": 2, "id": CV}}}),
        )
        .await;
        let a = mock_client(&server)
            .await
            .article(&ArticleRef::Cv(CV))
            .await
            .expect("fallback");
        assert_eq!(a.title, "测试旧专栏");
        assert_eq!(a.opus_id, OPUS);
    }

    #[tokio::test]
    async fn article_by_cv_falls_back_to_view_paragraphs() {
        // Missing opus (4101105) with a known cv.
        let server = MockServer::start().await;
        let mut view = fixture(VIEW_FIXTURE);
        view["data"]["dyn_id_str"] = json!(OPUS);
        mount_get(&server, VIEW_PATH, view).await;
        mount_get(
            &server,
            OPUS_PATH,
            json!({"code": 4_101_105, "message": "动态不存在"}),
        )
        .await;
        let a = mock_client(&server)
            .await
            .article(&ArticleRef::Cv(CV))
            .await
            .expect("fallback");
        assert_eq!(a.title, "测试旧专栏");
        assert_eq!(a.opus_id, OPUS);

        // No opus id at all: opus/detail is not asked.
        let server = MockServer::start().await;
        mount_get(&server, VIEW_PATH, fixture(VIEW_FIXTURE)).await;
        let a = mock_client(&server)
            .await
            .article(&ArticleRef::Cv(CV))
            .await
            .expect("view only");
        assert_eq!(a.title, "测试旧专栏");
        let reqs = requests(&server).await;
        assert!(reqs.iter().all(|r| r.url.path() == VIEW_PATH), "view only");
    }

    // ---- viewinfo ----

    #[tokio::test]
    async fn article_viewinfo_reads_state() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/article/viewinfo"))
            .and(query_param("id", "41000001"))
            .and(query_param("mobi_app", "pc"))
            .and(query_param("from", "web"))
            .and(query_param("gaia_source", "main_web"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "message": "0",
                "data": {"like": 1, "favorite": true, "coin": "1", "attention": false,
                         "stats": {"view": 242, "favorite": 5, "like": 9}}
            })))
            .expect(1)
            .mount(&server)
            .await;
        let rel = mock_client(&server)
            .await
            .article_viewinfo(CV)
            .await
            .expect("viewinfo");
        assert_eq!(
            rel,
            ArticleRelation {
                liked: true,
                faved: true,
                coins: 1,
                view: 242,
            }
        );
        let reqs = requests(&server).await;
        assert!(
            query(&reqs[0]).iter().all(|(k, _)| k != "w_rid"),
            "unsigned"
        );
    }

    #[tokio::test]
    async fn article_viewinfo_anonymous_and_clamped() {
        let server = MockServer::start().await;
        mount_get(
            &server,
            "/x/article/viewinfo",
            json!({"code": 0, "message": "0", "data": {"like": 0, "favorite": false, "coin": 7}}),
        )
        .await;
        let rel = mock_client(&server)
            .await
            .article_viewinfo(CV)
            .await
            .expect("viewinfo");
        assert_eq!(
            rel,
            ArticleRelation {
                coins: ARTICLE_COIN_MAX,
                ..ArticleRelation::default()
            }
        );
    }

    // ---- coin ----

    #[tokio::test]
    async fn article_coin_sends_avtype_2_form() {
        let server = MockServer::start().await;
        mount_post(
            &server,
            "/x/web-interface/coin/add",
            json!({"code": 0, "message": "0", "data": {"like": false}}),
        )
        .await;
        logged_in(&server)
            .await
            .article_coin(CV, 1000, 2)
            .await
            .expect("coin");
        let reqs = requests(&server).await;
        assert_eq!(reqs.len(), 1);
        assert!(query(&reqs[0]).is_empty(), "nothing in the query");
        assert_eq!(
            form(&reqs[0]),
            vec![
                ("aid".to_owned(), "41000001".to_owned()),
                ("upid".to_owned(), "1000".to_owned()),
                ("multiply".to_owned(), "2".to_owned()),
                ("avtype".to_owned(), "2".to_owned()),
                ("csrf".to_owned(), "test-bili-jct".to_owned()),
            ]
        );
    }

    #[tokio::test]
    async fn article_coin_invalid_input_or_no_csrf_sends_nothing() {
        let server = MockServer::start().await;
        let client = logged_in(&server).await;
        for (cv, upid, multiply) in [(CV, 1000, 0), (CV, 1000, 3), (0, 1000, 1), (CV, 0, 1)] {
            let err = client
                .article_coin(cv, upid, multiply)
                .await
                .expect_err("invalid");
            assert!(matches!(err, Error::Decode { .. }), "{err:?}");
        }
        let err = mock_client(&server)
            .await
            .article_coin(CV, 1000, 1)
            .await
            .expect_err("anon");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        assert!(requests(&server).await.is_empty());
    }

    #[tokio::test]
    async fn article_coin_maps_error_codes() {
        for code in [-104, 34_002, 34_003, 34_005] {
            let server = MockServer::start().await;
            mount_post(
                &server,
                "/x/web-interface/coin/add",
                json!({"code": code, "message": "测试错误"}),
            )
            .await;
            let err = logged_in(&server)
                .await
                .article_coin(CV, 1000, 1)
                .await
                .expect_err("error");
            assert!(
                matches!(err, Error::Api { op: "article_coin", code: c, .. } if c == code),
                "{code}: {err:?}"
            );
        }
        for (code, check) in [
            (
                -101,
                (|e: &Error| matches!(e, Error::NotLoggedIn)) as fn(&Error) -> bool,
            ),
            (-111, |e| {
                matches!(e, Error::CsrfInvalid { op: "article_coin" })
            }),
        ] {
            let server = MockServer::start().await;
            mount_post(
                &server,
                "/x/web-interface/coin/add",
                json!({"code": code, "message": "测试错误"}),
            )
            .await;
            let err = logged_in(&server)
                .await
                .article_coin(CV, 1000, 1)
                .await
                .expect_err("error");
            assert!(check(&err), "{code}: {err:?}");
        }
    }

    // ---- favourite ----

    #[tokio::test]
    async fn article_fav_sends_simple_action_json_with_csrf_query() {
        for (add, action) in [(true, 3), (false, 4)] {
            let server = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/x/community/cosmo/interface/simple_action"))
                .and(query_param("csrf", "test-bili-jct"))
                .respond_with(
                    ResponseTemplate::new(200).set_body_json(json!({"code": 0, "message": "0"})),
                )
                .expect(1)
                .mount(&server)
                .await;
            logged_in(&server)
                .await
                .article_fav(OPUS, add)
                .await
                .expect("fav");
            let reqs = requests(&server).await;
            assert_eq!(
                query(&reqs[0]),
                vec![("csrf".to_owned(), "test-bili-jct".to_owned())]
            );
            assert!(
                reqs[0]
                    .headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.starts_with("application/json"))
            );
            let body: Value = serde_json::from_slice(&reqs[0].body).expect("json");
            assert_eq!(
                body,
                json!({
                    "meta": {"spmid": "333.1369.0.0", "from_spmid": "", "from": "unknown"},
                    "entity": {"object_id_str": OPUS, "type": {"biz": 2}},
                    "action": action,
                })
            );
            assert!(
                !String::from_utf8_lossy(&reqs[0].body).contains("csrf"),
                "csrf only in the query"
            );
        }
    }

    #[tokio::test]
    async fn article_fav_maps_errors_and_sends_nothing_without_login() {
        let server = MockServer::start().await;
        let err = mock_client(&server)
            .await
            .article_fav(OPUS, true)
            .await
            .expect_err("anon");
        assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
        let err = logged_in(&server)
            .await
            .article_fav(" ", true)
            .await
            .expect_err("empty id");
        assert!(matches!(err, Error::Decode { .. }), "{err:?}");
        assert!(requests(&server).await.is_empty());

        mount_post(
            &server,
            "/x/community/cosmo/interface/simple_action",
            json!({"code": -111, "message": "csrf 校验失败"}),
        )
        .await;
        let err = logged_in(&server)
            .await
            .article_fav(OPUS, false)
            .await
            .expect_err("csrf");
        assert!(
            matches!(err, Error::CsrfInvalid { op: "article_fav" }),
            "{err:?}"
        );
    }

    // ---- colours ----

    #[test]
    fn css_colors() {
        let cases: &[(&str, Option<Rgba>)] = &[
            ("", None),
            ("transparent", None),
            ("#D03171", Some(rgb(0xD0, 0x31, 0x71))),
            ("#d03171", Some(rgb(0xD0, 0x31, 0x71))),
            ("#fff", Some(rgb(255, 255, 255))),
            (
                "#11223380",
                Some(Rgba {
                    r: 0x11,
                    g: 0x22,
                    b: 0x33,
                    a: 0x80,
                }),
            ),
            (
                "#1238",
                Some(Rgba {
                    r: 0x11,
                    g: 0x22,
                    b: 0x33,
                    a: 0x88,
                }),
            ),
            ("var(--Pi7, #D03171)", Some(rgb(0xD0, 0x31, 0x71))),
            ("  var(--Lb6,#008AC5) ", Some(rgb(0x00, 0x8A, 0xC5))),
            ("var(--Pi7)", None),
            ("rgba(var(--Ga9_rgb), 0.6)", None),
            ("rgb(1, 2, 3)", Some(rgb(1, 2, 3))),
            (
                "RGBA(10, 20, 30, 0.5)",
                Some(Rgba {
                    r: 10,
                    g: 20,
                    b: 30,
                    a: 128,
                }),
            ),
            ("rgb(300, 0, 0)", None),
            ("#12345", None),
            ("#ggg", None),
            ("red", None),
        ];
        for (raw, want) in cases {
            assert_eq!(&parse_css_color(raw), want, "{raw:?}");
        }
        assert_eq!(rgb(0xD0, 0x31, 0x71).hex_rgb(), "#d03171");
    }

    #[test]
    fn css_backgrounds() {
        let cases: &[(&str, Option<Rgba>)] = &[
            ("", None),
            ("#FFDC40", Some(rgb(0xFF, 0xDC, 0x40))),
            (
                "linear-gradient(transparent 50%, var(--Pi7, #D03171) 50%)",
                Some(rgb(0xD0, 0x31, 0x71)),
            ),
            (
                "linear-gradient(#000 0%, rgba(1, 2, 3, 1) 50%)",
                Some(rgb(1, 2, 3)),
            ),
            (
                "linear-gradient(rgb(1, 2, 3) 0%, #abc 50%)",
                Some(rgb(0xAA, 0xBB, 0xCC)),
            ),
            ("linear-gradient(transparent 50%, var(--X) 50%)", None),
            ("rgba(var(--Ga9_rgb), 0.6)", None),
        ];
        for (raw, want) in cases {
            assert_eq!(&parse_css_background(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn author_colors_preserve_theme_and_alpha() {
        let cases: &[(&str, Option<AuthorColor>)] = &[
            ("", None),
            ("transparent", None),
            ("#1A237E", Some(AuthorColor::Literal(rgb(0x1A, 0x23, 0x7E)))),
            ("rgb(1, 2, 3)", Some(AuthorColor::Literal(rgb(1, 2, 3)))),
            (
                "rgba(10, 20, 30, 0.5)",
                Some(AuthorColor::Literal(Rgba {
                    r: 10,
                    g: 20,
                    b: 30,
                    a: 128,
                })),
            ),
            (
                "var(--Pi7, #D03171)",
                Some(AuthorColor::Theme {
                    light: Some(rgb(0xD0, 0x31, 0x71)),
                    alpha: 255,
                }),
            ),
            (
                "var(--Ga9, rgba(47, 50, 56, 0.5))",
                Some(AuthorColor::Theme {
                    light: Some(Rgba {
                        r: 47,
                        g: 50,
                        b: 56,
                        a: 128,
                    }),
                    alpha: 128,
                }),
            ),
            (
                "var(--Ga9)",
                Some(AuthorColor::Theme {
                    light: None,
                    alpha: 255,
                }),
            ),
            (
                "rgba(var(--Ga9_rgb), 0.6)",
                Some(AuthorColor::Theme {
                    light: None,
                    alpha: 153,
                }),
            ),
            (
                "rgb(var(--Ga9_rgb))",
                Some(AuthorColor::Theme {
                    light: None,
                    alpha: 255,
                }),
            ),
            (
                "RGBA(var(--Ga9_rgb, 47, 50, 56), 0.5)",
                Some(AuthorColor::Theme {
                    light: Some(Rgba {
                        r: 47,
                        g: 50,
                        b: 56,
                        a: 128,
                    }),
                    alpha: 128,
                }),
            ),
            ("rgba(var(--Ga9_rgb), 1.5)", None),
            ("var(not-a-var, #fff)", None),
            ("red", None),
        ];
        for (raw, want) in cases {
            assert_eq!(&parse_author_color(raw), want, "{raw:?}");
        }
    }

    #[test]
    fn font_level_small_and_known_variants() {
        assert_eq!(font_level("small"), FontLevel::Small);
        assert_eq!(font_level("regular"), FontLevel::Regular);
        assert_eq!(font_level("large"), FontLevel::Large);
        assert_eq!(font_level("xLarge"), FontLevel::XLarge);
        assert_eq!(font_level("xxLarge"), FontLevel::XxLarge);
        assert_eq!(font_level(""), FontLevel::Regular);
        let span = word_span(&json!({
            "words": "小号字",
            "font_level": "small",
            "color": "#112233",
        }))
        .expect("word");
        let ArticleSpan::Word { style, .. } = span else {
            panic!("word span");
        };
        assert_eq!(style.font_level, FontLevel::Small);
        assert_eq!(
            style.color,
            Some(AuthorColor::Literal(rgb(0x11, 0x22, 0x33)))
        );
    }

    #[test]
    fn view_collection_formats_articles_count() {
        let mut raw = fixture(VIEW_FIXTURE);
        raw["data"]["list"] = json!({"id": 300001, "name": "合集甲", "articles_count": 12});
        let a = parse_view(CV, &raw["data"]);
        assert_eq!(
            a.collection,
            Some(ArticleCollection {
                id: 300_001,
                name: "合集甲".into(),
                count: "12篇".into(),
            })
        );
    }

    #[test]
    fn opus_card_parses_extended_video_and_article_metadata() {
        let video_num = opus_card(&json!({
            "type": "LINK_CARD_TYPE_EVA3_VIDEO",
            "eva3_video": {
                "info": {
                    "bvid": "BV1GJ411x7h7",
                    "title": "演示视频",
                    "cover": "http://i0.hdslb.com/bfs/archive/v.jpg",
                    "desc": "简介",
                    "duration": 3725,
                    "owner": {"name": "演示UP"},
                    "stat": {"play": "1.2万", "danmaku": 88}
                }
            }
        }));
        assert_eq!(
            video_num,
            ArticleCard::Video {
                bvid: "BV1GJ411x7h7".into(),
                title: "演示视频".into(),
                cover: "https://i0.hdslb.com/bfs/archive/v.jpg".into(),
                desc: "简介".into(),
                duration: "1:02:05".into(),
                author: "演示UP".into(),
                play: "1.2万".into(),
                danmaku: "88".into(),
            }
        );

        let video_text = opus_card(&json!({
            "type": "LINK_CARD_TYPE_EVA3_VIDEO",
            "eva3_video": {
                "info": {
                    "bvid": "BV1GJ411x7h7",
                    "title": "短片",
                    "duration_text": "04:09",
                    "author_name": "另一UP",
                    "stat": {"view": 500, "danmaku": "0"}
                }
            }
        }));
        assert_eq!(
            video_text,
            ArticleCard::Video {
                bvid: "BV1GJ411x7h7".into(),
                title: "短片".into(),
                cover: String::new(),
                desc: String::new(),
                duration: "04:09".into(),
                author: "另一UP".into(),
                play: "500".into(),
                danmaku: String::new(),
            }
        );

        let video_mmss = opus_card(&json!({
            "type": "LINK_CARD_TYPE_EVA3_VIDEO",
            "eva3_video": {
                "info": {
                    "bvid": "BV1GJ411x7h7",
                    "title": "分秒视频",
                    "duration": 65
                }
            }
        }));
        let ArticleCard::Video { duration, .. } = video_mmss else {
            panic!("video");
        };
        assert_eq!(duration, "01:05");

        let opus = opus_card(&json!({
            "type": "LINK_CARD_TYPE_EVA3_OPUS",
            "eva3_opus": {
                "info": {
                    "opus_id": "1100000000000000303",
                    "title": "相关专栏",
                    "author_name": "专栏作者",
                    "view": "3.7万阅读",
                    "pics": [{"src": "//i0.hdslb.com/bfs/article/c.png"}]
                }
            }
        }));
        assert_eq!(
            opus,
            ArticleCard::Article {
                opus_id: "1100000000000000303".into(),
                title: "相关专栏".into(),
                cover: Some("https://i0.hdslb.com/bfs/article/c.png".into()),
                author: "专栏作者".into(),
                view: "3.7万阅读".into(),
            }
        );
    }

    #[test]
    fn deep_nesting_is_cut_off() {
        let mut p = json!({"para_type": 1, "text": {"nodes": [
            {"type": "TEXT_NODE_TYPE_WORD", "word": {"words": "底"}}
        ]}});
        for _ in 0..20 {
            p = json!({"para_type": 4, "blockquote": {"children": [p]}});
        }
        // Too deep: the innermost text is dropped, so every quote level
        // collapses (no children, no text) and nothing panics.
        assert_eq!(opus_para(&p, 0), None);
    }

    #[test]
    fn opus_collection_id_falls_back_to_basic_collection_id() {
        let mut body = fixture(OPUS_FIXTURE);
        let item = &mut body["data"]["item"];
        // Remove `id` on module_collection; fallback to `basic.collection_id` ("300001").
        for m in item["modules"].as_array_mut().unwrap() {
            if let Some(c) = m
                .get_mut("module_collection")
                .and_then(Value::as_object_mut)
            {
                c.insert("id".into(), json!("0"));
            }
        }
        let parsed = parse_opus_item(item).expect("opus");
        assert_eq!(parsed.collection.as_ref().map(|c| c.id), Some(300_001));

        // When both are missing / zero, id is 0.
        item["basic"]["collection_id"] = json!("0");
        let parsed = parse_opus_item(item).expect("opus");
        assert_eq!(parsed.collection.as_ref().map(|c| c.id), Some(0));
    }

    const ARTICLE_LIST_PATH: &str = "/x/article/list/articles";

    #[tokio::test]
    async fn article_list_articles_parses_full_response_and_article_refs() {
        let server = MockServer::start().await;
        mount_get(
            &server,
            ARTICLE_LIST_PATH,
            json!({
                "code": 0,
                "message": "0",
                "data": {
                    "list": {
                        "id": 326286,
                        "mid": 3_546_900_999_441_153_i64,
                        "name": "  系统工程文集  ",
                        "summary": "  一些笔记  ",
                        "image_url": "http://i0.hdslb.com/bfs/article/list-cover.jpg@200w.webp",
                        "articles_count": 3,
                        "read": 45_678,
                        "words": 12_345,
                        "update_time": 1_744_800_000,
                        "publish_time": 1_744_700_000,
                        "ctime": 1_744_600_000
                    },
                    "author": {
                        "mid": 3_546_900_999_441_153_i64,
                        "name": "  文集作者  ",
                        "face": "//i1.hdslb.com/bfs/face/u.jpg@96w.jpg"
                    },
                    "articles": [
                        {
                            "id": 41000001,
                            "dyn_id_str": "1100000000000000101",
                            "title": " 第一篇 ",
                            "summary": " 摘要一 ",
                            "publish_time": 1_744_789_924,
                            "words": 1200,
                            "image_urls": ["", "http://i0.hdslb.com/bfs/article/a1.jpg@100w.jpg", "https://i0.hdslb.com/bfs/article/a2.jpg"]
                        },
                        {
                            "id": 41000002,
                            "dyn_id_str": "0",
                            "title": "第二篇无opus",
                            "summary": "",
                            "publish_time": 1_744_789_000,
                            "words": 800,
                            "image_urls": []
                        },
                        {
                            "id": 0,
                            "dyn_id_str": "999",
                            "title": "坏条目无cv"
                        }
                    ]
                }
            }),
        )
        .await;

        let list = mock_client(&server)
            .await
            .article_list_articles(326_286)
            .await
            .expect("article list");

        let reqs = requests(&server).await;
        assert_eq!(reqs.len(), 1);
        assert_eq!(
            query(&reqs[0]),
            vec![
                ("id".to_owned(), "326286".to_owned()),
                ("gaia_source".to_owned(), "main_web".to_owned()),
            ]
        );
        assert_eq!(list.id, 326_286);
        assert_eq!(list.name, "系统工程文集");
        assert_eq!(list.summary, "一些笔记");
        assert_eq!(
            list.image_url,
            "https://i0.hdslb.com/bfs/article/list-cover.jpg"
        );
        assert_eq!(list.total, 3);
        assert_eq!(list.read, 45_678);
        assert_eq!(list.words, 12_345);
        assert_eq!(list.update_time, 1_744_800_000);
        assert_eq!(list.author.mid, 3_546_900_999_441_153);
        assert_eq!(list.author.name, "文集作者");
        assert_eq!(list.author.face, "https://i1.hdslb.com/bfs/face/u.jpg");
        assert_eq!(list.articles.len(), 2, "bad entry with cv == 0 skipped");
        assert_eq!(
            list.articles[0],
            ArticleListItem {
                cv: 41_000_001,
                opus_id: "1100000000000000101".into(),
                title: "第一篇".into(),
                summary: "摘要一".into(),
                cover: "https://i0.hdslb.com/bfs/article/a1.jpg".into(),
                publish_time: 1_744_789_924,
                words: 1200,
            }
        );
        assert_eq!(
            list.articles[0].article_ref(),
            ArticleRef::Opus("1100000000000000101".into())
        );
        assert_eq!(list.articles[1].opus_id, "");
        assert_eq!(list.articles[1].article_ref(), ArticleRef::Cv(41_000_002));
    }

    #[tokio::test]
    async fn article_list_articles_handles_null_articles_errors_and_invalid_id() {
        let server = MockServer::start().await;
        let client = mock_client(&server).await;

        // id <= 0 sends no request.
        for bad_id in [0, -10] {
            let err = client
                .article_list_articles(bad_id)
                .await
                .expect_err("bad id");
            assert!(
                matches!(
                    err,
                    Error::Decode {
                        op: "article_list_articles",
                        ..
                    }
                ),
                "{err:?}"
            );
        }
        assert!(requests(&server).await.is_empty());

        // code == 0 with null articles & author -> empty list.
        let server_empty = MockServer::start().await;
        mount_get(
            &server_empty,
            ARTICLE_LIST_PATH,
            json!({
                "code": 0,
                "message": "0",
                "data": {
                    "list": {
                        "id": 792709,
                        "mid": 42,
                        "name": "空文集",
                        "summary": "",
                        "image_url": "",
                        "articles_count": 0,
                        "read": 0,
                        "words": 0
                    },
                    "author": null,
                    "articles": null
                }
            }),
        )
        .await;
        let empty = mock_client(&server_empty)
            .await
            .article_list_articles(792_709)
            .await
            .expect("empty list");
        assert!(empty.articles.is_empty());
        assert_eq!(empty.author.mid, 42, "falls back to list.mid");

        // code == 0 with missing data.list -> Unsupported.
        let server_shell = MockServer::start().await;
        mount_get(
            &server_shell,
            ARTICLE_LIST_PATH,
            json!({"code": 0, "message": "0", "data": {"list": null, "articles": null}}),
        )
        .await;
        let err = mock_client(&server_shell)
            .await
            .article_list_articles(792_709)
            .await
            .expect_err("missing list");
        assert!(
            matches!(
                err,
                Error::Unsupported {
                    op: "article_list_articles"
                }
            ),
            "{err:?}"
        );

        // code == -404 stays Error::Api.
        let server_404 = MockServer::start().await;
        mount_get(
            &server_404,
            ARTICLE_LIST_PATH,
            json!({"code": -404, "message": "啥都木有", "data": {"list": null, "author": null, "articles": null}}),
        )
        .await;
        let err = mock_client(&server_404)
            .await
            .article_list_articles(999_999_999)
            .await
            .expect_err("-404");
        assert!(matches!(err, Error::Api { code: -404, .. }), "{err:?}");
    }
}
