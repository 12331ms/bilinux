//! Bilibili HTTP client used by the bilinux app: WBI signing, QR login,
//! cookie refresh and Secret Service persistence. This crate does not depend
//! on GTK or libmpv.

mod article;
mod buvid;
mod client;
mod danmaku;
mod danmu_info;
mod discover;
mod dm_filter;
mod dm_post;
mod dyn_unread;
mod dyn_write;
mod dynamics;
mod emote;
mod error;
mod fav_collected;
mod feed;
mod feedback;
mod heatmap;
mod interact;
mod live;
mod live_discover;
mod live_dm_send;
mod live_sc;
mod login;
mod mention;
mod mine;
mod msgfeed;
mod nav;
mod online;
pub mod pgc;
mod playurl;
mod progress;
mod refresh;
mod related;
mod relation_tags;
mod reply;
mod reply_write;
mod rich_link;
mod search;
mod select;
mod session;
mod space;
mod space_articles;
mod space_seasons;
mod store;
mod storyboard;
mod subtitle;
mod sys_msg;
mod tag;
mod ticket;
mod upload;
mod video_ref;
mod view;
mod wbi;
mod whisper;

pub use article::{
    ARTICLE_COIN_MAX, ARTICLE_REPLY_KIND, Align, ArticleCard, ArticleCollection, ArticleDetail,
    ArticleList, ArticleListItem, ArticlePara, ArticlePic, ArticleRef, ArticleRelation,
    ArticleSpan, AuthorColor, FontLevel, LinkTarget, ListItem, ListTheme, OPUS_FEATURES, Rgba,
    WordStyle, formula_image_url, parse_author_color, parse_css_background, parse_css_color,
};
pub use client::{Client, ClientConfig, DESKTOP_USER_AGENT};
pub use danmaku::DmElem;
pub use danmu_info::{DanmuHost, DanmuInfo};
pub use discover::{
    POPULAR_PS, PopularPage, RANKING_ALL, REGION_FEED_CNT, REGIONS, Region, WeeklyIssue,
    WeeklySeries,
};
pub use dm_filter::{DmFilterKind, DmFilterRule};
pub use dm_post::{DmMode, DmPost, DmPostReply};
pub use dyn_write::{RepostNode, repost_contents};
pub use dynamics::{
    CompactKind, DynAuthor, DynBody, DynCompact, DynContent, DynDetail, DynFeedType, DynForward,
    DynLive, DynLiveUser, DynLiveUsers, DynMedia, DynPic, DynPortal, DynStat, DynTopic, DynUpItem,
    DynVideo, DynamicsEntry, DynamicsPage, MediaKind, RichKind, RichNode, UP_LIST_MAX_PAGES,
};
pub use emote::{Emote, EmotePackage, EmotePanel, PackageKind};
pub use error::{Error, Result};
pub use fav_collected::{COLLECTED_PS, CollectedItem, CollectedKind, CollectedPage};
pub use feed::{DislikeTarget, FeedItem, cover_url, image_url_width, is_gif_url, is_webp_url};
pub use feedback::{DISLIKE_REASON_CONTENT, DISLIKE_REASON_UP};
pub use heatmap::VideoHeatmap;
pub use interact::{ArchiveRelation, CoinResult, FavFolderState, TripleResult};
pub use live::{
    LiveCodec, LiveFormat, LivePlay, LiveProtocol, LiveRoom, LiveRoomRef, LiveStatus, LiveStream,
};
pub use live_discover::{
    LIVE_FOLLOW_PS, LIVE_PAGE_SIZE, LiveArea, LiveAreaSort, LiveRoomBatch, LiveSubArea,
};
pub use live_dm_send::{LiveDmPost, LiveDmReply, LiveDmUserInfo};
pub use live_sc::LiveSuperChatItem;
pub use login::{PollStatus, QrCode, QrKey};
pub use mention::{MENTION_GROUP_FOLLOWING, MentionGroup, MentionUser};
pub use mine::{
    FAV_PS, FavFolder, FavFolderInfo, FavFolderPage, FavOrder, FavResourceItem, FavResourceKey,
    FavResourcePage, HistoryCursor, HistoryItem, HistoryKind, HistoryPage, HistoryPreview,
    HistorySearchPage, NavStat, PREVIEW_PS, PreviewItem, TOVIEW_PS, ToviewItem, ToviewPage,
    ToviewPreview, ToviewWatchState,
};
pub use msgfeed::{
    LikeDetailItem, LikeDetailPage, MsgCounts, MsgCursor, MsgItem, MsgKind, MsgOpen, MsgPage,
    MsgSubject, MsgUser, ThreadAnchor,
};
pub use nav::{LevelInfo, NavInfo, WbiImg};
pub use pgc::{
    Access, BANGUMI_CATEGORIES, CINEMA_CATEGORIES, PGC_FOLLOW_PRIVATE_CODE, PGC_FOLLOW_PS,
    PGC_INDEX_PS, PgcCardItem, PgcCategory, PgcChannel, PgcEpisode, PgcEpisodeCommunity,
    PgcEpisodeStat, PgcEpisodeWebInfo, PgcFollowItem, PgcFollowPage, PgcId, PgcIndexOrder,
    PgcIndexPage, PgcMedia, PgcMediaTarget, PgcPlayback, PgcPlayerInfo, PgcRecommendPage, PgcRef,
    PgcRelatedItem, PgcSeason, PgcSeasonProgress, PgcSeasonStat, PgcSection, PgcSegment,
    PgcSubtitles, PgcUpInfo, PgcWatchProgress, SegmentChoice, SegmentSelection, SelectedMedia,
    UnknownAccess, UnsupportedMedia, select_pgc,
};
pub use playurl::{Dash, DashItem, PlayUrl, SupportFormat};
pub use progress::{Heartbeat, HeartbeatTarget, LastPlay, PlayType, PlayerInfo, VideoChapter};
pub use refresh::{RefreshOutcome, correspond_path};
pub use related::RelatedItem;
pub use relation_tags::{
    FOLLOW_TAG_DEFAULT, FOLLOW_TAG_NAME_MAX, FOLLOW_TAG_SPECIAL, is_custom_follow_tag, tagids_param,
};
pub use reply::{
    REPLY_CHILDREN_PS, Reply, ReplyAction, ReplyAuthor, ReplyChildPage, ReplyPage, ReplySort,
    ReplySpan, ReplyTarget,
};
pub use reply_write::{Posted, ReplyDraft};
pub use rich_link::{
    RichTarget, UrlKind, classify_url, find_bare_urls, find_timestamps, normalize_url,
};
pub use search::{
    AllSearchPage, ArticleItem, ArticleOrder, ArticlePage, DefaultWord, HotWord, LiveRoomItem,
    LiveRoomPage, LiveUserItem, LiveUserPage, PgcSearchItem, PgcSearchPage, SearchDuration,
    SearchItem, SearchOrder, SearchPage, Suggestion, UpVideo, UserOrder, UserSearchItem,
    UserSearchPage, UserType, VideoFilter,
};
pub use select::{
    Codec, DEFAULT_CODECS, HDR_QN_MIN, Preference, Selection, is_hdr_qn, parse_frame_rate, select,
    url_candidates,
};
pub use session::{Secret, Session};
pub use space::{
    FOLLOWINGS_PS, FollowAct, FollowTag, FollowUser, FollowingsPage, OfficialInfo, OfficialKind,
    RelationState, SPACE_ARC_PS, SpaceArcItem, SpaceArcOrder, SpaceArcPage, SpaceCard, SpaceNavNum,
};
pub use space_articles::{
    SPACE_ARTICLE_PS, SpaceArticleItem, SpaceArticleOrder, SpaceArticlesPage,
};
pub use space_seasons::{
    CollectionArchive, CollectionArchivesPage, CollectionKind, CollectionMeta, CollectionSort,
    SEASON_ARCHIVES_PS, SPACE_SEASONS_PS, SpaceCollection, SpaceCollectionsPage,
};
pub use store::{SessionStore, StoredAccount};
pub use storyboard::{StoryboardFrame, VideoStoryboard};
pub use subtitle::{SubtitleLine, SubtitleTrack, lang_key, to_srt};
pub use sys_msg::{SYS_MSG_PAGE_SIZE, SysMsgItem, SysMsgPage, parse_sys_msg_content};
pub use tag::VideoTag;
pub use ticket::hexsign;
pub use upload::{IM_GIF_MAX_BYTES, IM_IMAGE_MAX_BYTES, UploadedPic};
pub use video_ref::{ParsedInput, Resolved, VideoId, VideoRef, parse_input};
pub use view::{Season, SeasonEpisode, SeasonSection, VideoInfo, VideoPage, VideoStat};
pub use wbi::{mixin_key, sign};
pub use whisper::{
    WHISPER_CONTENT_MAX_BYTES, WHISPER_MSG_PAGE_SIZE, WHISPER_SESSION_PAGE_SIZE,
    WhisperAccountInfo, WhisperBody, WhisperEmote, WhisperFetchCursor, WhisperMsg, WhisperMsgPage,
    WhisperNotifyCard, WhisperNotifyLink, WhisperNotifyModule, WhisperSendReceipt, WhisperSession,
    WhisperSessionFilter, WhisperSessionPage, WhisperShareCard, WhisperShareKind, WhisperTipSpan,
    WhisperUnread, WhisperUserCard, parse_whisper_body, whisper_msg_preview,
};
