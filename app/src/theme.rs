//! Ordinary-UI design tokens. One CssProvider for semantic colors so
//! menus, dialogs, and filled buttons cannot drift apart.
//!
//! Also owns the two palette-related layers (widget-style layer and design
//! colour layer) and the provider priorities every bilinux stylesheet uses.
//! Contract: `docs/ui/palette-mode.md`.

use std::cell::RefCell;

use gtk4::prelude::*;
use libadwaita as adw;

use crate::appearance::{ColorScheme, PaletteMode, UiStyle};

/// Widget-style layer and design colour layer: above the user gtk.css
/// (`USER`), below bilinux's own layers.
pub const PALETTE_STYLE_PRIORITY: u32 = gtk4::STYLE_PROVIDER_PRIORITY_USER + 1;
/// Every bilinux-owned provider (tokens here, `home.rs`, `player.rs`,
/// `rail.rs`): above the palette layers so OSD, badges and
/// destructive rules win under all three modes.
pub const APP_STYLE_PRIORITY: u32 = gtk4::STYLE_PROVIDER_PRIORITY_USER + 2;

/// Flat 32 px header icon control.
pub const ICON_BTN: &str = "bilinux-icon-btn";
/// Neutral selected fill for grouped page chips.
pub const CHIP_BTN: &str = "bilinux-chip";
/// Unread 18 px count capsule for page chips.
pub const CHIP_BADGE: &str = "bilinux-chip-badge";
/// Settings page card geometry, reorder controls and row values.
pub const ABOUT_HERO: &str = "bilinux-about-hero";
pub const ABOUT_ICON: &str = "bilinux-about-icon";
pub const ABOUT_NAME: &str = "bilinux-about-name";
pub const ABOUT_VERSION: &str = "bilinux-about-version";
pub const SETTINGS_COLUMN: &str = "bilinux-settings-column";
pub const SETTINGS_SORT_BTN: &str = "bilinux-settings-sort-btn";
pub const SETTINGS_PILL_BTN: &str = "bilinux-settings-pill";
pub const SETTINGS_ROW_VALUE: &str = "bilinux-settings-row-value";
pub const SETTINGS_MONO_ROW: &str = "bilinux-settings-mono-row";
/// Keyboard shortcuts sub-page keycaps, row reset slot and capture modal.
pub const SHORTCUT_KEYCAP: &str = "bilinux-shortcut-keycap";
pub const SHORTCUT_UNBOUND: &str = "bilinux-shortcut-unbound";
pub const SHORTCUT_RESET_BTN: &str = "bilinux-shortcut-reset-btn";
pub const SHORTCUT_CAPTURE_BOX: &str = "bilinux-shortcut-capture-box";
pub const SHORTCUT_CAPTURE_CONFLICT: &str = "bilinux-shortcut-capture-conflict";
pub const SHORTCUT_REPLACE_BTN: &str = "bilinux-shortcut-replace-btn";
/// Message-center lists, recycled rows and liker detail popover.
pub const MSG_LIST: &str = "bilinux-msg-list";
pub const MSG_ROW: &str = "bilinux-msg-row";
pub const MSG_ROW_POPOVER_OPEN: &str = "bilinux-msg-row-popover-open";
pub const MSG_UNREAD_DOT: &str = "bilinux-msg-unread-dot";
pub const MSG_AVATAR: &str = "bilinux-msg-avatar";
pub const MSG_NAME: &str = "bilinux-msg-name";
pub const MSG_LIKERS_BTN: &str = "bilinux-msg-likers-btn";
pub const MSG_LIKERS_PRESSED: &str = "bilinux-msg-likers-pressed";
pub const MSG_CONTENT: &str = "bilinux-msg-content";
pub const MSG_SUMMARY_TEXT: &str = "bilinux-msg-summary-text";
pub const MSG_LIKE_POPOVER: &str = "bilinux-msg-like-popover";
pub const MSG_LIKE_TITLE: &str = "bilinux-msg-like-title";
pub const MSG_LIKE_LIST: &str = "bilinux-msg-like-list";
pub const MSG_LIKE_ROW: &str = "bilinux-msg-like-row";
pub const MSG_LOGIN_BTN: &str = "bilinux-msg-login-btn";
pub const MSG_SYS_TITLE: &str = "bilinux-msg-sys-title";
/// Private-message (whisper) split-view sidebar, session rows and chat bubbles.
pub const WHISPER_SIDEBAR: &str = "bilinux-whisper-sidebar";
pub const WHISPER_FILTER_BAR: &str = "bilinux-whisper-filter-bar";
pub const WHISPER_SESSION_LIST: &str = "bilinux-whisper-session-list";
pub const WHISPER_SESSION_ROW: &str = "bilinux-whisper-session-row";
pub const WHISPER_SESSION_SELECTED: &str = "bilinux-whisper-session-selected";
pub const WHISPER_SESSION_NAME: &str = "bilinux-whisper-session-name";
pub const WHISPER_SESSION_PREVIEW: &str = "bilinux-whisper-session-preview";
pub const WHISPER_SESSION_TIME: &str = "bilinux-whisper-session-time";
pub const WHISPER_SESSION_MENU_BTN: &str = "bilinux-whisper-session-menu-btn";
pub const WHISPER_UNREAD_BADGE: &str = "bilinux-whisper-unread-badge";
pub const WHISPER_BIZ_DOT: &str = "bilinux-whisper-biz-dot";
pub const WHISPER_PIN_TAG: &str = "bilinux-whisper-pin-tag";
pub const WHISPER_CHAT_HEADER: &str = "bilinux-whisper-chat-header";
pub const WHISPER_CHAT_TITLE: &str = "bilinux-whisper-chat-title";
pub const WHISPER_MSG_LIST: &str = "bilinux-whisper-msg-list";
pub const WHISPER_MSG_ROW: &str = "bilinux-whisper-msg-row";
pub const WHISPER_TIME_DIVIDER: &str = "bilinux-whisper-time-divider";
pub const WHISPER_BUBBLE: &str = "bilinux-whisper-bubble";
pub const WHISPER_BUBBLE_PEER: &str = "bilinux-whisper-bubble-peer";
pub const WHISPER_BUBBLE_SELF: &str = "bilinux-whisper-bubble-self";
pub const WHISPER_BUBBLE_TEXT: &str = "bilinux-whisper-bubble-text";
pub const WHISPER_IMAGE_BOX: &str = "bilinux-whisper-image-box";
pub const WHISPER_IMAGE_EXPIRED: &str = "bilinux-whisper-image-expired";
pub const WHISPER_SHARE_CARD: &str = "bilinux-whisper-share-card";
pub const WHISPER_SHARE_TITLE: &str = "bilinux-whisper-share-title";
pub const WHISPER_SHARE_BADGE: &str = "bilinux-whisper-share-badge";
pub const WHISPER_NOTIFY_CARD: &str = "bilinux-whisper-notify-card";
pub const WHISPER_NOTIFY_TITLE: &str = "bilinux-whisper-notify-title";
pub const WHISPER_NOTIFY_LINK: &str = "bilinux-whisper-notify-link";
pub const WHISPER_SYSTEM_TIP: &str = "bilinux-whisper-system-tip";
pub const WHISPER_OLDER_BAR: &str = "bilinux-whisper-older-bar";
pub const WHISPER_COMPOSER: &str = "bilinux-whisper-composer";
pub const WHISPER_COMPOSER_READONLY: &str = "bilinux-whisper-composer-readonly";
pub const WHISPER_COMPOSER_INPUT: &str = "bilinux-whisper-composer-input";
pub const WHISPER_COMPOSER_PLACEHOLDER: &str = "bilinux-whisper-composer-placeholder";
pub const WHISPER_DROP_ACTIVE: &str = "bilinux-whisper-drop-active";
pub const WHISPER_BYTE_COUNT: &str = "bilinux-whisper-byte-count";
pub const WHISPER_BYTE_OVER: &str = "bilinux-whisper-byte-over";
pub const UNREAD_MULTI: &str = "bilinux-unread-multi";
pub const UNREAD_WIDE: &str = "bilinux-unread-wide";
/// Outer shell container side classes (`AppWindow` and `LayoutEditor` preview).
pub const SHELL_LEFT: &str = "bilinux-shell-left";
pub const SHELL_RIGHT: &str = "bilinux-shell-right";
pub const SHELL_TOP: &str = "bilinux-shell-top";
pub const SHELL_BOTTOM: &str = "bilinux-shell-bottom";
/// Unified page chrome (`widgets/page_chrome.rs`).
pub const PAGE_TOOLBAR: &str = "bilinux-page-toolbar";
pub const PAGE_HEADER: &str = "bilinux-page-header";
pub const PAGE_SURFACE: &str = "bilinux-page-surface";
/// Unclipped video-page surface (`widgets/page_chrome.rs`, `DetailPage` / `LivePage`).
pub const PLAYER_SURFACE: &str = "bilinux-player-surface";
pub const PLAYER_SURFACE_FULLSCREEN: &str = "bilinux-player-surface-fullscreen";
/// Collapsible browser-style vertical tab bar (`widgets/vertical_tab_bar.rs`).
pub const PLAYER_TABS: &str = "bilinux-player-tabs";
pub const PLAYER_TABS_SPLITTER: &str = "bilinux-player-tabs-splitter";
pub const PLAYER_TABS_COLLAPSED: &str = "bilinux-player-tabs-collapsed";
pub const PLAYER_TABS_ROW: &str = "bilinux-player-tabs-row";
pub const PLAYER_TABS_ROW_ACTIVE: &str = "bilinux-player-tabs-row-active";
pub const PLAYER_TABS_INDICATOR: &str = "bilinux-player-tabs-indicator";
pub const PLAYER_TABS_THUMB: &str = "bilinux-player-tabs-thumb";
pub const PLAYER_TABS_LIVE_BADGE: &str = "bilinux-player-tabs-live-badge";
pub const PLAYER_TABS_LIVE_DOT: &str = "bilinux-player-tabs-live-dot";
pub const PLAYER_TABS_ROW_TITLE: &str = "bilinux-player-tabs-row-title";
pub const PLAYER_TABS_ROW_SUB: &str = "bilinux-player-tabs-row-sub";
pub const PLAYER_TABS_CLOSE: &str = "bilinux-player-tabs-close";
pub const PLAYER_TABS_HEADER: &str = "bilinux-player-tabs-header";
pub const PLAYER_TABS_BOTTOM: &str = "bilinux-player-tabs-bottom";
pub const PLAYER_TABS_ACTION: &str = "bilinux-player-tabs-action";
/// Detail and live panel framework (`layout_build.rs`, `panels/mod.rs`, `panels/mock.rs`).
pub const PANEL_PANED: &str = "bilinux-panel-paned";
pub const PANEL_SURFACE: &str = "bilinux-panel-surface";
pub const PANEL_HEADER: &str = "bilinux-panel-header";
pub const PANEL_HEADER_COMPACT: &str = "bilinux-panel-header-compact";
pub const PANEL_TITLE: &str = "bilinux-panel-title";
pub const PANEL_COUNT: &str = "bilinux-panel-count";
pub const PANEL_TABS: &str = "bilinux-panel-tabs";
/// Segmented sort switcher (`panels/comments.rs`).
pub const SEGMENTED: &str = "bilinux-segmented";
pub const SEGMENTED_BTN: &str = "bilinux-segmented-btn";
/// Marker class added by `layout_build` on each child of `Node::Tabs`.
pub const IN_TABS: &str = "bilinux-in-tabs";
/// Detail intro panel (`panels/intro.rs`).
pub const DETAIL_OWNER: &str = "bilinux-detail-owner";
pub const DETAIL_OWNER_NAME: &str = "bilinux-detail-owner-name";
pub const DETAIL_NOTICE_ICON: &str = "bilinux-detail-notice-icon";
pub const DETAIL_STATS: &str = "bilinux-detail-stats";
pub const DETAIL_TAG: &str = "bilinux-detail-tag";
pub const DETAIL_DESC: &str = "bilinux-detail-desc";
pub const DETAIL_EXPAND: &str = "bilinux-detail-expand";
pub const DETAIL_FOLLOW_BTN: &str = "bilinux-detail-follow";
pub const DETAIL_PGC_FOLLOW: &str = "bilinux-detail-pgc-follow";
/// Detail interaction bar (`widgets/interact_bar.rs`, `panels/intro.rs`).
pub const DETAIL_INTERACT_BTN: &str = "bilinux-detail-interact-btn";
pub const DETAIL_INTERACT_CIRCLE: &str = "bilinux-detail-interact-circle";
pub const DETAIL_CHARGE_RING: &str = "bilinux-interact-ring";
/// Detail parts / episodes panel (`panels/parts.rs`).
pub const PARTS_LOCATE: &str = "bilinux-parts-locate";
pub const PARTS_LIST: &str = "bilinux-parts-list";
pub const PARTS_GROUP_HEAD: &str = "bilinux-parts-group-head";
pub const PARTS_GROUP_FIRST: &str = "bilinux-parts-group-first";
pub const PARTS_GROUP_TITLE: &str = "bilinux-parts-group-title";
pub const PARTS_GROUP_COUNT: &str = "bilinux-parts-group-count";
pub const PARTS_ROW: &str = "bilinux-parts-row";
pub const PARTS_ROW_FIRST: &str = "bilinux-parts-row-first";
pub const PARTS_ROW_LAST: &str = "bilinux-parts-row-last";
pub const PARTS_ROW_TITLE: &str = "bilinux-parts-row-title";
pub const PARTS_ROW_DUR: &str = "bilinux-parts-row-dur";
pub const PARTS_CURRENT: &str = "bilinux-parts-current";
/// Detail related recommendations panel (`panels/related.rs`, `widgets/related_row.rs`).
pub const RELATED_LIST: &str = "bilinux-related-list";
pub const RELATED_ROW: &str = "bilinux-related-row";
pub const RELATED_COVER_WRAP: &str = "bilinux-related-cover-wrap";
pub const RELATED_TITLE: &str = "bilinux-related-title";
pub const RELATED_META: &str = "bilinux-related-meta";
/// Live room + streamer info panel (`panels/live_info.rs`).
pub const LIVE_INFO: &str = "bilinux-live-info";
pub const LIVE_TITLE: &str = "bilinux-live-title";
pub const LIVE_BADGE: &str = "bilinux-live-badge";
pub const LIVE_BADGE_LIVE: &str = "bilinux-live-badge-live";
pub const LIVE_META: &str = "bilinux-live-meta";
pub const LIVE_RETRY: &str = "bilinux-live-retry";
pub const LIVE_STREAMER_LINK: &str = "bilinux-live-streamer-link";
pub const LIVE_STREAMER_CLICKABLE: &str = "bilinux-live-streamer-clickable";
pub const LIVE_STREAMER_NAME: &str = "bilinux-live-streamer-name";
/// Concentric neutral avatar hover/press ring shared by detail UP row and live streamer row.
pub const AVATAR_RING: &str = "bilinux-avatar-ring";
/// Live chat panel (`panels/live_chat.rs`).
pub const LIVE_CHAT_SCROLL: &str = "bilinux-live-chat-scroll";
pub const LIVE_CHAT_LIST: &str = "bilinux-live-chat-list";
pub const LIVE_CHAT_ROW: &str = "bilinux-live-chat-row";
pub const LIVE_CHAT_TEXT: &str = "bilinux-live-chat-text";
pub const LIVE_CHAT_PROBE: &str = "bilinux-live-chat-probe";
pub const LIVE_JUMP_BTN: &str = "bilinux-live-jump-btn";

/// Red text (overflow 删除, confirm warning). `--bilinux-destructive-color`.
pub const DESTRUCTIVE_LABEL: &str = "bilinux-destructive-label";
/// Flat menu row that contains a [`DESTRUCTIVE_LABEL`] child.
pub const DESTRUCTIVE_ITEM: &str = "bilinux-destructive-item";
/// Filled button using `--bilinux-destructive-fill` (same hue as the
/// label, mixed paler). Not Adwaita `destructive-action`.
pub const DESTRUCTIVE_FILL: &str = "bilinux-destructive-fill";
/// Confirm dialog destructive response rendered as red text (no red fill).
pub const DESTRUCTIVE_TEXT: &str = "bilinux-destructive-text";
/// Compact neutral pill button (retry in dialogs/emote picker, dislike undo).
pub const NEUTRAL_PILL: &str = "bilinux-neutral-pill";
/// Coin dialog selectable card (`ToggleButton`).
pub const COIN_OPTION: &str = "bilinux-coin-option";
pub const COIN_OPTION_ICON: &str = "bilinux-coin-option-icon";
pub const COIN_OPTION_LABEL: &str = "bilinux-coin-option-label";
/// Inline error row inside dialogs (warning icon + destructive text).
pub const DIALOG_ERROR_ROW: &str = "bilinux-dialog-error-row";
/// Single-selection boxed-list (copy/move target folder picker) and trailing checkmark.
pub const DIALOG_SINGLE_LIST: &str = "bilinux-dialog-single-list";
pub const DIALOG_CHECK: &str = "bilinux-dialog-check";
/// Static loading skeleton placeholders in the favourite dialog.
pub const FAV_SKELETON_CHECK: &str = "bilinux-fav-skeleton-check";
pub const FAV_SKELETON_BAR: &str = "bilinux-fav-skeleton-bar";
pub const FAV_SKELETON_SUB: &str = "bilinux-fav-skeleton-sub";
/// Secondary irreversible-action note below confirm dialog body.
pub const CONFIRM_WARN: &str = "bilinux-confirm-warn";
/// Focus ring overlay on the dynamic repost input container (stacked with [`REPLY_INPUT`]).
pub const REPOST_INPUT: &str = "bilinux-repost-input";
/// @-mention popover section header.
pub const MENTION_GROUP: &str = "bilinux-mention-group";
/// Full-page image viewer backdrop (`widgets/image_viewer.rs`).
pub const IMAGE_VIEWER: &str = "bilinux-image-viewer";
/// Dynamics feed: forward block background (faint `currentColor` tint).
pub const DYN_FORWARD: &str = "bilinux-dyn-forward";
pub const DYN_FORWARD_CLICKABLE: &str = "bilinux-dyn-forward-clickable";
/// Dynamics feed: forwarded original's text, one step smaller.
pub const DYN_NESTED: &str = "bilinux-dyn-nested";
/// Dynamics feed:「置顶」outlined tag in the accent color.
pub const DYN_PINNED: &str = "bilinux-dyn-pinned";
/// Dynamics feed: accent-colored text ("@orig author").
pub const DYN_ACCENT: &str = "bilinux-dyn-at";
/// Dynamics feed: top-left badge over a media cover (with the
/// `bilinux-duration` over-media pill); spacing only.
pub const DYN_BADGE: &str = "bilinux-dyn-badge";
/// Dynamics feed: the badge of a room that is live now (accent fill).
pub const DYN_BADGE_LIVE: &str = "bilinux-dyn-badge-live";
/// Dynamics feed: compact strip (courses / music / medialist / common),
/// tinted like the forward block; no tint inside a forward block.
pub const DYN_COMPACT: &str = "bilinux-dyn-compact";
/// Dynamics feed: compact strip cover placeholder (tint + corners).
pub const DYN_COMPACT_COVER: &str = "bilinux-dyn-compact-cover";
/// Dynamics feed: compact strip's outlined badge.
pub const DYN_TAG: &str = "bilinux-dyn-tag";
/// Frameless media card modifier (`.bilinux-feed-card.bilinux-media-card`):
/// rounded cover directly on the window background without outer box fill/padding.
pub const MEDIA_CARD: &str = "bilinux-media-card";
/// Dynamics card inner padded body above the full-bleed action bar.
pub const DYN_CARD_BODY: &str = "bilinux-dyn-card-body";
/// Compact author name / time lines aligned to the 36px DynCard avatar.
pub const DYN_AUTHOR_NAME: &str = "bilinux-dyn-author-name";
pub const DYN_AUTHOR_TIME: &str = "bilinux-dyn-author-time";
/// Dynamics card full-bleed bottom action bar (top hairline + 3×1/3 40px cells).
pub const DYN_ACTION_BAR: &str = "bilinux-dyn-action-bar";
/// Dynamics card / detail action row: flat forward / like buttons without
/// padding, so the row keeps the read-only stat row's height; the liked
/// state reuses [`INTERACT_DONE`].
pub const DYN_ACTION: &str = "bilinux-dyn-action";
pub const DYN_MORE: &str = "bilinux-dyn-more";
pub const DYN_ACTION_DETAIL: &str = "bilinux-dyn-action-detail";
pub const DYN_ACTION_COMMENT: &str = "bilinux-dyn-action-comment";
pub const DYN_UP_TITLE: &str = "bilinux-dyn-up-title";
pub const UP_STRIP: &str = "bilinux-up-strip";
/// Native horizontal undershoot fades on both edges of the dynamics UP strip.
pub const UP_STRIP_SCROLL: &str = "bilinux-up-strip-scroll";
pub const UP_SLOT: &str = "bilinux-up-slot";
/// Flat neutral avatar circle for the 「全部」 slot of the dynamics UP strip.
pub const UP_ALL_AVATAR: &str = "bilinux-up-all-avatar";
pub const UP_AVATAR_RING: &str = "bilinux-up-avatar-ring";
pub const UP_SLOT_NAME: &str = "bilinux-up-slot-name";
/// Dynamics page left live-following sidebar card (`widgets/dyn_live_sidebar.rs`).
pub const DYN_LIVE_SIDEBAR: &str = "bilinux-dyn-live-sidebar";
pub const DYN_LIVE_CARD: &str = "bilinux-dyn-live-card";
pub const DYN_LIVE_HEAD: &str = "bilinux-dyn-live-head";
pub const DYN_LIVE_TITLE: &str = "bilinux-dyn-live-title";
pub const DYN_LIVE_COUNT: &str = "bilinux-dyn-live-count";
pub const DYN_LIVE_ROW: &str = "bilinux-dyn-live-row";
pub const DYN_LIVE_NAME: &str = "bilinux-dyn-live-name";
pub const DYN_LIVE_SUB: &str = "bilinux-dyn-live-sub";
pub const DYN_CARD_NARROW: &str = "bilinux-dyn-card-narrow";
pub const DYN_MASONRY: &str = "bilinux-dyn-masonry";
pub const FEED_GRID_ITEM: &str = "bilinux-feed-grid-item";
pub const STATS_ROW: &str = "bilinux-stats-row";
pub const DYN_MASONRY_ITEM: &str = "bilinux-masonry-item";
pub const DYN_TITLE: &str = "bilinux-dyn-title";
pub const DYN_TOPIC: &str = "bilinux-dyn-topic";
pub const DYN_BODY: &str = "bilinux-dyn-body";
pub const DYN_DETAIL: &str = "bilinux-dyn-detail";
pub const DYN_DETAIL_TITLE: &str = "bilinux-dyn-detail-title";
pub const DYN_DETAIL_BODY: &str = "bilinux-dyn-detail-body";
pub const DYN_PICS_GRID: &str = "bilinux-dyn-pics-grid";
pub const DYN_PIC: &str = "bilinux-dyn-pic";
pub const DYN_PIC_SINGLE: &str = "bilinux-dyn-pic-single";
pub const DYN_PANED: &str = "bilinux-dyn-paned";
/// Article reader (`pages/article.rs`, `article_render.rs`, `widgets/article_bar.rs`,
/// `widgets/article_embed_card.rs`).
pub const ARTICLE_TITLE: &str = "bilinux-article-title";
pub const ARTICLE_AUTHOR: &str = "bilinux-article-author";
pub const ARTICLE_AUTHOR_NAME: &str = "bilinux-article-author-name";
pub const ARTICLE_FOLLOW_BTN: &str = "bilinux-article-follow-btn";
pub const ARTICLE_COLLECTION: &str = "bilinux-article-collection";
pub const ARTICLE_COLLECTION_CLICKABLE: &str = "bilinux-article-collection-clickable";
/// Article collection list page (`pages/article_list.rs`).
pub const ARTICLE_LIST_HEADER_WRAP: &str = "bilinux-article-list-header-wrap";
pub const ARTICLE_LIST_HEADER: &str = "bilinux-article-list-header";
pub const ARTICLE_LIST_COVER: &str = "bilinux-article-list-cover";
pub const ARTICLE_LIST_TITLE: &str = "bilinux-article-list-title";
pub const ARTICLE_LIST_LIST: &str = "bilinux-article-list";
pub const ARTICLE_LIST_ROW: &str = "bilinux-article-list-row";
pub const ARTICLE_LIST_ROW_TITLE: &str = "bilinux-article-list-row-title";
pub const ARTICLE_LIST_ROW_CURRENT: &str = "bilinux-article-list-row-current";
pub const ARTICLE_LIST_THUMB: &str = "bilinux-article-list-thumb";
pub const ARTICLE_BODY: &str = "bilinux-article-body";
pub const ARTICLE_H1: &str = "bilinux-article-h1";
pub const ARTICLE_H2: &str = "bilinux-article-h2";
pub const ARTICLE_H3: &str = "bilinux-article-h3";
pub const ARTICLE_QUOTE: &str = "bilinux-article-quote";
pub const ARTICLE_QUOTE_TEXT: &str = "bilinux-article-quote-text";
pub const ARTICLE_CODE: &str = "bilinux-article-code";
pub const ARTICLE_CODE_HEAD: &str = "bilinux-article-code-head";
pub const ARTICLE_CODE_BODY: &str = "bilinux-article-code-body";
pub const ARTICLE_FORMULA_INVERT: &str = "bilinux-article-formula-invert";
pub const ARTICLE_FORMULA_COLORED: &str = "bilinux-article-formula-colored";
pub const ARTICLE_PIC: &str = "bilinux-article-pic";
pub const ARTICLE_PIC_PH: &str = "bilinux-article-pic-ph";
pub const ARTICLE_PIC_HOVER: &str = "bilinux-article-pic-hover";
pub const ARTICLE_GALLERY: &str = "bilinux-article-gallery";
pub const ARTICLE_EMBED: &str = "bilinux-article-embed";
pub const ARTICLE_EMBED_KIND: &str = "bilinux-article-embed-kind";
pub const ARTICLE_ACTIONS: &str = "bilinux-article-actions";
pub const ARTICLE_ACT_BTN: &str = "bilinux-article-act-btn";
/// Comment lists (`ListView`): rows without padding so tree guides join.
pub const REPLY_LIST: &str = "bilinux-reply-list";
/// Focusable comment-area overlay (`panels/comments.rs`) with no focus ring.
pub const REPLY_OVERLAY: &str = "bilinux-reply-overlay";
/// Comment row parts (`widgets/reply_row.rs`).
pub const REPLY_NAME: &str = "bilinux-reply-name";
pub const REPLY_META: &str = "bilinux-reply-meta";
pub const REPLY_BODY: &str = "bilinux-reply-body";
/// `UP` tag: accent fill.
pub const REPLY_UP: &str = "bilinux-reply-up";
/// `TOP` tag: accent outline.
pub const REPLY_TOP: &str = "bilinux-reply-top";
/// Child-reply preview block: faint `currentColor` tint, radius 6.
pub const REPLY_PREVIEW: &str = "bilinux-reply-preview";
/// 「UP主等人 共 N 条回复」 line under the preview.
pub const REPLY_FOOTER: &str = "bilinux-reply-footer";
/// Tree node collapse control (`widgets/reply_toggle.rs`): `SIZE` px circle /
/// capsule; the glyph is stroked in code over a tonal CSS fill.
pub const REPLY_TOGGLE: &str = "bilinux-reply-toggle";
/// Focused reply in the thread panel (static, no animation).
pub const REPLY_HIGHLIGHT: &str = "bilinux-reply-highlight";
/// Compact flat buttons of a comment's action row (like / dislike /
/// 回复); the voted state reuses [`INTERACT_DONE`].
pub const REPLY_ACTION: &str = "bilinux-reply-action";
/// Comment composer outer bar (`widgets/reply_composer.rs`): card background
/// with a 1 px top line and 12 / 16 padding.
pub const REPLY_COMPOSER: &str = "bilinux-reply-composer";
/// Elevated state while `ReplyComposer` expands above the comments bottom edge.
pub const REPLY_COMPOSER_EXPANDED: &str = "bilinux-reply-composer-expanded";
/// Comment composer input box (`widgets/reply_composer.rs`): hover fill,
/// radius 10, transparent text view inside.
pub const REPLY_INPUT: &str = "bilinux-reply-input";
/// Comment composer input box while dragged image files hover over it.
pub const REPLY_DROP_ACTIVE: &str = "bilinux-reply-drop-active";
/// Comment composer send pill button (`widgets/reply_composer.rs`).
pub const REPLY_SEND: &str = "bilinux-reply-send";
/// Composer toolbar buttons (emote `MenuButton`, @ `Button`, image `Button`).
pub const REPLY_TOOL: &str = "bilinux-reply-tool";
/// Composer thumbnail strip (`widgets/reply_pictures.rs`).
pub const REPLY_PICS: &str = "bilinux-reply-pics";
/// One thumbnail: radius 6, faint `currentColor` tint until it draws.
pub const REPLY_PIC: &str = "bilinux-reply-pic";
/// Dark veil over an uploading / failed thumbnail (image overlay: fixed
/// colour, like the duration badge).
pub const REPLY_PIC_VEIL: &str = "bilinux-reply-pic-veil";
/// Retry / remove buttons on a thumbnail: white glyph (image overlay).
pub const REPLY_PIC_BUTTON: &str = "bilinux-reply-pic-button";
/// The remove × in the corner: small dark disc.
pub const REPLY_PIC_REMOVE: &str = "bilinux-reply-pic-remove";
/// @-mention suggestion popover (`widgets/mention_popup.rs`); the selected
/// row reuses [`REPLY_HIGHLIGHT`].
pub const MENTION_POPUP: &str = "bilinux-mention-popup";
/// One suggested user: avatar + name.
pub const MENTION_ROW: &str = "bilinux-mention-row";
/// Search page history word (`pages/search/home.rs`): faint `currentColor`
/// pill; the search suggestion list reuses [`MENTION_POPUP`] /
/// [`MENTION_ROW`] / [`REPLY_HIGHLIGHT`].
pub const SEARCH_WORD: &str = "bilinux-search-word";
pub const SEARCH_WORD_REMOVE: &str = "bilinux-search-word-remove";
pub const SEARCH_HOT_ROW: &str = "bilinux-search-hot-row";
pub const SEARCH_HOT_RANK: &str = "bilinux-search-hot-rank";
/// Search page trending rank of the top three: bold accent text.
pub const SEARCH_HOT_TOP: &str = "bilinux-search-hot-top";
pub const SEARCH_HOT_WORD: &str = "bilinux-search-hot-word";
pub const USER_CARD: &str = "bilinux-user-card";
pub const UP_CARD: &str = "bilinux-up-card";
pub const UP_VIDEO: &str = "bilinux-up-video";
/// Accent ring around a followed streamer's avatar in the 直播 tab
/// (`widgets/live_follow_strip.rs`).
pub const LIVE_RING: &str = "bilinux-live-ring";
pub const FILTER_BAR: &str = "bilinux-filter-bar";
pub const FILTER_BAR_NARROW: &str = "bilinux-filter-bar-narrow";
pub const FILTER_DROP: &str = "bilinux-filter-drop";
pub const FILTER_SET: &str = "bilinux-filter-set";
pub const WEEKLY_DROP: &str = "bilinux-weekly-drop";
pub const LIVE_FOLLOW: &str = "bilinux-live-follow";
pub const LIVE_FOLLOW_HEAD: &str = "bilinux-live-follow-head";
pub const LIVE_FOLLOW_TITLE: &str = "bilinux-live-follow-title";
pub const LIVE_FOLLOW_COUNT: &str = "bilinux-live-follow-count";
pub const LIVE_FOLLOW_BTN: &str = "bilinux-live-follow-btn";
pub const LIVE_SLOT: &str = "bilinux-live-slot";
pub const LIVE_SLOT_NAME: &str = "bilinux-live-slot-name";
pub const LIVE_MORE_DOT: &str = "bilinux-live-more-dot";
pub const LIST_END: &str = "bilinux-list-end";
pub const LIST_END_RESERVE: &str = "bilinux-list-end-reserve";
pub const STATUS_PAGE: &str = "bilinux-status-page";
pub const STATUS_PILL: &str = "bilinux-status-pill";
/// "Has new dynamics" dot on a UP avatar of the dynamics UP strip
/// (`widgets/dyn_up_strip.rs`).
pub const UP_DOT: &str = "bilinux-up-dot";
/// Unread count badge on a rail destination button (`widgets/rail.rs`).
pub const RAIL_BADGE: &str = "bilinux-rail-badge";
/// "有 N 条新动态" banner above the dynamics lists (`pages/dyn_home.rs`).
pub const DYN_NEW_BANNER: &str = "bilinux-dyn-new-banner";
/// Emote picker popover (`widgets/emote_picker.rs`).
pub const EMOTE_PICKER: &str = "bilinux-emote-picker";
/// Emote picker grid (`FlowBox`): children without padding.
pub const EMOTE_GRID: &str = "bilinux-emote-grid";
/// Image emote cell: no padding / minimum size (sized in code).
pub const EMOTE_CELL: &str = "bilinux-emote-cell";
/// Kaomoji text button.
pub const EMOTE_TEXT: &str = "bilinux-emote-text";
/// Separator between the emote grid and the package tab strip.
pub const EMOTE_SEP: &str = "bilinux-emote-sep";
/// Horizontal package tab strip container.
pub const EMOTE_TABS: &str = "bilinux-emote-tabs";
/// Package tab of the picker's tab strip.
pub const EMOTE_TAB: &str = "bilinux-emote-tab";
/// Text-only package tab (wider horizontal padding).
pub const EMOTE_TAB_TEXT: &str = "bilinux-emote-tab-text";

/// Live Super Chat floating card over the chat list (`panels/live_chat.rs`):
/// price-tier fill (one of `live_sc::TIER_CLASSES`), white text.
pub const SC_STRIP: &str = "bilinux-sc-strip";
pub const SC_BODY: &str = "bilinux-sc-body";
pub const SC_PAGER: &str = "bilinux-sc-pager";
pub const SC_NAV: &str = "bilinux-sc-nav";
pub const SC_CARD: &str = "bilinux-sc-card";
pub const SC_NAME: &str = "bilinux-sc-name";
pub const SC_AMOUNT: &str = "bilinux-sc-amount";
pub const SC_MSG: &str = "bilinux-sc-msg";
/// Price chip (「¥30」) on a Super Chat chat row: same tier fill.
pub const SC_PRICE: &str = "bilinux-sc-price";

/// Shared base class for interaction buttons toggling [`INTERACT_DONE`]
/// (`InteractBar`, `ArticleBar`, `DynActionRow`, `ReplyRow`, `IntroPanel`):
/// smooth hover `background-color` transition with instant `:active` and
/// child color/glyph updates (overriding user `gtk.css` `* { transition }`).
pub const INTERACT_BTN: &str = "bilinux-interact-btn";
/// Done state (liked / coined / favourited): accent text and glyph.
pub const INTERACT_DONE: &str = "bilinux-interact-done";

/// UP space header (`widgets/space_header.rs`).
pub const SPACE_HEADER: &str = "bilinux-space-header";
pub const SPACE_HEADER_NARROW: &str = "bilinux-space-header-narrow";
pub const SPACE_BANNER: &str = "bilinux-space-banner";
pub const SPACE_AVATAR_RING: &str = "bilinux-space-avatar-ring";
pub const SPACE_NAME: &str = "bilinux-space-name";
pub const SPACE_BADGE: &str = "bilinux-space-badge";
pub const SPACE_VIP: &str = "bilinux-space-vip";
pub const SPACE_SIGN_TOGGLE: &str = "bilinux-space-sign-toggle";
pub const SPACE_FOLLOW: &str = "bilinux-space-follow";
pub const SPACE_WHISPER: &str = "bilinux-space-whisper";
pub const SPACE_STAT_SEP: &str = "bilinux-space-stat-sep";
pub const SPACE_BAR: &str = "bilinux-space-bar";
pub const SPACE_BAR_NARROW: &str = "bilinux-space-bar-narrow";
pub const SPACE_BAR_STUCK: &str = "bilinux-space-bar-stuck";
pub const CHIP_COUNT: &str = "bilinux-chip-count";
/// Season / series type pill in `pages/season.rs` header.
pub const COLLECTION_TAG: &str = "bilinux-collection-tag";
pub const COLLECTION_TAG_SERIES: &str = "bilinux-collection-tag-series";
/// Library list pages (106 px unified rows, SearchBar 520, fav header/batch bar).
pub const LIBRARY_LIST: &str = "bilinux-library-list";
pub const LIBRARY_ROW: &str = "bilinux-library-row";
pub const LIBRARY_ROW_SELECTED: &str = "bilinux-library-row-selected";
pub const LIBRARY_ROW_INVALID: &str = "bilinux-library-row-invalid";
pub const LIBRARY_TITLE: &str = "bilinux-library-title";
/// Trailing 32×32 row control: the built-in icon `Button`, or a
/// `MenuButton` attached with `LibraryRow::set_custom_tail`.
pub const LIBRARY_ACTION: &str = "bilinux-library-action";
pub const LIBRARY_SEARCH: &str = "bilinux-library-search";
pub const LIBRARY_COVER_WRAP: &str = "bilinux-library-cover-wrap";
pub const LIBRARY_PROGRESS: &str = "bilinux-library-progress";
pub const LIBRARY_TYPE_BADGE: &str = "bilinux-library-type-badge";
pub const LIBRARY_SEARCHBAR: &str = "bilinux-library-searchbar";
pub const LIBRARY_BANNER: &str = "bilinux-library-banner";
pub const LIBRARY_CHIP_BAR: &str = "bilinux-library-chip-bar";
pub const LIBRARY_SECTION_HEADER: &str = "bilinux-library-section-header";
pub const LIBRARY_SECTION_FIRST: &str = "bilinux-library-section-first";
pub const HISTORY_SLOT: &str = "bilinux-history-slot";
pub const FAV_HEADER_TITLE: &str = "bilinux-fav-header-title";
pub const FAV_BATCH_BAR: &str = "bilinux-fav-batch-bar";
pub const FAV_CARD_SELECTED: &str = "bilinux-fav-card-selected";
pub const FAV_CARD_INVALID: &str = "bilinux-fav-card-invalid";
pub const FAV_CARD_CHECK: &str = "bilinux-fav-card-check";
pub const FAV_CARD_ACTION: &str = "bilinux-fav-card-action";
pub const FAV_SIDEBAR: &str = "bilinux-fav-sidebar";
pub const FAV_SIDEBAR_TOP: &str = "bilinux-fav-sidebar-top";
pub const FAV_SIDEBAR_LIST: &str = "bilinux-fav-sidebar-list";
pub const FAV_SIDEBAR_ROW: &str = "bilinux-fav-sidebar-row";
pub const FAV_SIDEBAR_SELECTED: &str = "bilinux-fav-sidebar-selected";
pub const FAV_SIDEBAR_TITLE: &str = "bilinux-fav-sidebar-title";
pub const FAV_SIDEBAR_ACTION: &str = "bilinux-fav-sidebar-action";
pub const FAV_SIDEBAR_DIVIDER: &str = "bilinux-fav-sidebar-divider";
/// Account login / error / guest / overview pages (`pages/account.rs`).
pub const QR_BOX: &str = "bilinux-qr-box";
pub const QR_PLACEHOLDER: &str = "bilinux-qr-ph";
pub const QR_COVER: &str = "bilinux-qr-cover";
pub const QR_COVER_LABEL: &str = "bilinux-qr-cover-label";
pub const QR_TITLE: &str = "bilinux-qr-title";
pub const QR_DESC: &str = "bilinux-qr-desc";
pub const QR_FOOT: &str = "bilinux-qr-foot";
pub const ACCOUNT_STATUS: &str = "bilinux-account-status";
pub const ERROR_DETAILS_BTN: &str = "bilinux-error-details-btn";
pub const ERROR_CHEVRON: &str = "bilinux-error-chevron";
pub const ERROR_CHEVRON_OPEN: &str = "bilinux-error-chevron-open";
pub const ERROR_RAW: &str = "bilinux-error-raw";
pub const ACCOUNT_CARD: &str = "bilinux-account-card";
pub const ACCOUNT_ID_BTN: &str = "bilinux-account-id";
pub const ACCOUNT_NAME: &str = "bilinux-account-name";
pub const ACCOUNT_EXP_BAR: &str = "bilinux-account-exp-bar";
pub const ACCOUNT_VSEP: &str = "bilinux-account-vsep";
pub const ACCOUNT_HSEP: &str = "bilinux-account-hsep";
pub const ACCOUNT_STAT_BTN: &str = "bilinux-account-stat";
pub const ACCOUNT_STAT_NUM: &str = "bilinux-account-stat-num";
/// Custom action menus matching the native feed-card context menu.
pub const POPUP_MENU: &str = "bilinux-popup-menu";
pub const MENU_BODY: &str = "bilinux-menu-body";
pub const MENU_ROW: &str = "bilinux-menu-row";
/// Avatar rows keep the leading, top and bottom insets equal.
pub const MENU_AVATAR_ROW: &str = "bilinux-menu-avatar-row";
/// Symmetric icon actions sharing the 44px outer height of avatar rows.
pub const MENU_AVATAR_ACTION_ROW: &str = "bilinux-menu-avatar-action-row";
pub const ACCOUNT_SHELF_LINK: &str = "bilinux-shelf-link";
pub const ACCOUNT_SHELF_SCROLL: &str = "bilinux-shelf-scroll";
pub const OVERVIEW_TILE: &str = "bilinux-overview-tile";
/// Follow / fans list and season / series detail redesign (`follow_season_css`).
pub const FOLLOW_CHIP_SCROLL: &str = "bilinux-follow-chip-scroll";
pub const USER_ROW: &str = "bilinux-user-row";
pub const USER_ROW_MENU_OPEN: &str = "bilinux-user-row-menu-open";
pub const USER_ROW_NAME: &str = "bilinux-user-row-name";
pub const USER_ROW_STAR: &str = "bilinux-user-row-star";
pub const USER_ROW_GROUP_ICON: &str = "bilinux-user-row-group-icon";
pub const FOLLOW_DIALOG_ERROR: &str = "bilinux-follow-dialog-error";
pub const FOLLOW_DIALOG_ADD_ROW: &str = "bilinux-follow-dialog-add-row";
pub const FOLLOW_DIALOG_TRASH: &str = "bilinux-follow-dialog-trash";
pub const CREATOR_BTN: &str = "bilinux-creator-btn";

/// Scheme-dependent semantic colors, independent of the palette mode.
pub(crate) fn derived_tokens_css(dark: bool) -> &'static str {
    if dark {
        r":root, window {
  --bilinux-line: color-mix(in srgb, var(--window-fg-color) 10%, transparent);
  --bilinux-fill-hover: color-mix(in srgb, var(--window-fg-color) 7%, transparent);
  --bilinux-fill-press: color-mix(in srgb, var(--window-fg-color) 13%, transparent);
  --bilinux-fill-select: color-mix(in srgb, var(--window-fg-color) 10%, transparent);
  --bilinux-fill-strong: color-mix(in srgb, var(--window-fg-color) 20%, transparent);
  --bilinux-accent-tint: color-mix(in srgb, var(--accent-bg-color) 18%, transparent);
  --bilinux-rail-active-bg: color-mix(in srgb, var(--accent-bg-color) 24%, transparent);
  --bilinux-focus-ring: color-mix(in srgb, var(--accent-bg-color) 70%, transparent);
  --bilinux-scroll-thumb: color-mix(in srgb, var(--window-fg-color) 28%, transparent);
  --bilinux-avatar-ring-hover: color-mix(in srgb, var(--window-fg-color) 42%, transparent);
  --bilinux-avatar-ring-press: color-mix(in srgb, var(--window-fg-color) 55%, transparent);
}
.bilinux-article-formula-invert {
  filter: invert(1) brightness(0.95);
}
.bilinux-article-formula-colored {
  background-color: var(--card-bg-color);
}"
    } else {
        r":root, window {
  --bilinux-line: color-mix(in srgb, var(--window-fg-color) 12%, transparent);
  --bilinux-fill-hover: color-mix(in srgb, var(--window-fg-color) 6%, transparent);
  --bilinux-fill-press: color-mix(in srgb, var(--window-fg-color) 12%, transparent);
  --bilinux-fill-select: color-mix(in srgb, var(--window-fg-color) 9%, transparent);
  --bilinux-fill-strong: color-mix(in srgb, var(--window-fg-color) 18%, transparent);
  --bilinux-accent-tint: color-mix(in srgb, var(--accent-bg-color) 12%, transparent);
  --bilinux-rail-active-bg: color-mix(in srgb, var(--accent-bg-color) 18%, transparent);
  --bilinux-focus-ring: color-mix(in srgb, var(--accent-bg-color) 70%, transparent);
  --bilinux-scroll-thumb: color-mix(in srgb, var(--window-fg-color) 30%, transparent);
  --bilinux-avatar-ring-hover: color-mix(in srgb, var(--window-fg-color) 35%, transparent);
  --bilinux-avatar-ring-press: color-mix(in srgb, var(--window-fg-color) 48%, transparent);
}
.bilinux-article-formula-invert {
  filter: none;
}
.bilinux-article-formula-colored {
  background-color: transparent;
}"
    }
}

thread_local! {
    static DERIVED_TOKENS: RefCell<Option<gtk4::CssProvider>> = const { RefCell::new(None) };
}

fn common_buttons_css() -> String {
    format!(
        r"button.{ICON_BTN} {{
  min-width: 32px;
  min-height: 32px;
  padding: 0;
  border: 0;
  border-radius: var(--bilinux-radius-md);
  background: transparent;
  box-shadow: none;
  transition: background-color 140ms ease-in;
}}
button.{ICON_BTN}:hover {{
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}}
button.{ICON_BTN}:active {{
  background-color: var(--bilinux-fill-press);
  transition: none;
}}
menubutton.{ICON_BTN} > button {{
  min-width: 32px;
  min-height: 32px;
  padding: 0;
  border: 0;
  border-radius: var(--bilinux-radius-md);
  background: transparent;
  box-shadow: none;
  transition: background-color 140ms ease-in;
}}
menubutton.{ICON_BTN} > button:hover {{
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}}
menubutton.{ICON_BTN} > button:active {{
  background-color: var(--bilinux-fill-press);
  transition: none;
}}
button.{CHIP_BTN} {{
  min-height: 32px;
  padding: 0 12px;
  border: 0;
  border-radius: var(--bilinux-radius-pill);
  font-size: 14px;
  font-weight: 600;
  color: var(--window-fg-color);
  background: transparent;
  box-shadow: none;
  transition: background-color 140ms ease-in;
}}
button.{CHIP_BTN} label:not(.{CHIP_BADGE}) {{ color: inherit; }}
button.{CHIP_BTN}:hover {{
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}}
button.{CHIP_BTN}:checked {{ background-color: var(--bilinux-fill-select); }}
button.{CHIP_BTN}:checked:hover,
button.{CHIP_BTN}:active {{ background-color: var(--bilinux-fill-press); }}
button.{CHIP_BTN}:active {{ transition: none; }}
.{CHIP_BADGE},
.{RAIL_BADGE},
.{WHISPER_UNREAD_BADGE} {{
  background-color: var(--error-bg-color);
  color: var(--error-fg-color);
  font-size: 11px;
  font-weight: 600;
  font-feature-settings: 'tnum';
  line-height: 1;
  min-width: 18px;
  min-height: 18px;
  border-radius: var(--bilinux-radius-pill);
  border: 0;
  padding: 0;
  box-shadow: none;
}}
label.{UNREAD_MULTI} {{
  min-width: 8px;
  padding: 0 5px;
}}
label.{UNREAD_WIDE} {{
  min-width: 10px;
  padding: 0 4px;
}}
button.{INTERACT_BTN} {{
  transition: background-color 140ms ease-in;
}}
button.{INTERACT_BTN}:hover {{
  transition: background-color 150ms ease-out;
}}
button.{INTERACT_BTN}:active {{
  transition: none;
}}
button.{INTERACT_BTN} * {{
  transition: none;
}}"
    )
}

fn shell_chrome_css() -> String {
    format!(
        r":root, window {{
  --bilinux-shell-radius: var(--bilinux-radius-2xl);
}}
.{SHELL_LEFT} {{
  --bilinux-surface-bl-w: 1px;
  --bilinux-surface-br-w: 0px;
  --bilinux-surface-tl-r: var(--bilinux-shell-radius);
  --bilinux-surface-tr-r: 0px;
}}
.{SHELL_RIGHT} {{
  --bilinux-surface-bl-w: 0px;
  --bilinux-surface-br-w: 1px;
  --bilinux-surface-tl-r: 0px;
  --bilinux-surface-tr-r: var(--bilinux-shell-radius);
}}
.{SHELL_TOP},
.{SHELL_BOTTOM} {{
  --bilinux-surface-bl-w: 0px;
  --bilinux-surface-br-w: 0px;
  --bilinux-surface-tl-r: 0px;
  --bilinux-surface-tr-r: 0px;
}}
.{SHELL_LEFT},
.{SHELL_RIGHT},
.{SHELL_TOP},
.{SHELL_BOTTOM},
.{PAGE_TOOLBAR},
.{PAGE_TOOLBAR}:backdrop,
headerbar.{PAGE_HEADER},
headerbar.{PAGE_HEADER}:backdrop,
.{PLAYER_TABS} {{
  background-color: var(--window-bg-color);
  background-image: none;
  border: 0;
  border-radius: 0;
  box-shadow: none;
}}
headerbar,
toolbarview > .top-bar,
toolbarview > .bottom-bar {{
  box-shadow: none;
  border: 0;
}}
headerbar.{PAGE_HEADER},
headerbar.{PAGE_HEADER}:backdrop {{
  /* Adwaita extends each side by 1px for its inset shadow. */
  margin-left: 0;
  margin-right: 0;
}}
.{PAGE_SURFACE} {{
  background-color: var(--window-bg-color);
  background-image: none;
  box-shadow: none;
  border-style: solid;
  border-color: var(--bilinux-line);
  border-top-width: 1px;
  border-bottom-width: 0px;
  border-left-width: var(--bilinux-surface-bl-w, 0px);
  border-right-width: var(--bilinux-surface-br-w, 0px);
  border-top-left-radius: var(--bilinux-surface-tl-r, 0px);
  border-top-right-radius: var(--bilinux-surface-tr-r, 0px);
}}
.{PLAYER_SURFACE} {{
  background-color: var(--window-bg-color);
  background-image: none;
  box-shadow: none;
  border-style: solid;
  border-color: var(--bilinux-line);
  border-top-width: 1px;
  border-bottom-width: 0px;
  border-left-width: var(--bilinux-surface-bl-w, 0px);
  border-right-width: var(--bilinux-surface-br-w, 0px);
  border-radius: 0;
}}
.{PLAYER_SURFACE}.{PLAYER_SURFACE_FULLSCREEN} {{
  border-width: 0;
}}
scrolledwindow > overshoot.top,
scrolledwindow > overshoot.bottom,
scrolledwindow > overshoot.left,
scrolledwindow > overshoot.right,
scrolledwindow > undershoot.top,
scrolledwindow > undershoot.bottom,
scrolledwindow.undershoot-top > undershoot.top,
scrolledwindow.undershoot-bottom > undershoot.bottom,
toolbarview.undershoot-top scrolledwindow > undershoot.top,
toolbarview.undershoot-bottom scrolledwindow > undershoot.bottom {{
  background: none;
  background-image: none;
  box-shadow: none;
  border: none;
}}
.{PLAYER_TABS} {{
  transition: none;
  animation: none;
}}
.{PLAYER_TABS} * {{
  transition: none;
  animation: none;
}}
.{PLAYER_TABS_SPLITTER} {{
  background: transparent;
}}
.{PLAYER_TABS_ROW} {{
  min-height: 0;
  padding: 4px 6px 4px 4px;
  border-radius: var(--bilinux-radius-lg);
  background-color: transparent;
}}
.{PLAYER_TABS}.{PLAYER_TABS_COLLAPSED} .{PLAYER_TABS_ROW} {{
  padding: 4px;
}}
.{PLAYER_TABS_ROW}:hover {{
  background-color: var(--bilinux-fill-hover);
}}
.{PLAYER_TABS_ROW}.{PLAYER_TABS_ROW_ACTIVE} {{
  background-color: var(--bilinux-fill-select);
}}
.{PLAYER_TABS_ROW}.{PLAYER_TABS_ROW_ACTIVE}:hover {{
  background-color: var(--bilinux-fill-press);
}}
.{PLAYER_TABS_INDICATOR} {{
  min-width: 3px;
  min-height: 20px;
  border-radius: var(--bilinux-radius-pill);
  background-color: transparent;
}}
.{PLAYER_TABS_INDICATOR}.{PLAYER_TABS_ROW_ACTIVE} {{
  background-color: var(--accent-bg-color);
}}
.{PLAYER_TABS_THUMB} {{
  border-radius: var(--bilinux-radius-sm);
  background-color: var(--bilinux-fill-hover);
}}
.{PLAYER_TABS_LIVE_BADGE} {{
  background-color: var(--accent-bg-color);
  color: var(--accent-fg-color);
  border-radius: var(--bilinux-radius-xs);
  font-size: 9px;
  font-weight: 700;
  padding: 1px 4px;
  margin: 2px;
}}
.{PLAYER_TABS_LIVE_DOT} {{
  min-width: 8px;
  min-height: 8px;
  border-radius: var(--bilinux-radius-pill);
  background-color: var(--accent-bg-color);
  margin: 2px;
}}
.{PLAYER_TABS_ROW_TITLE} {{
  font-size: 12px;
  font-weight: 500;
  line-height: 15px;
}}
.{PLAYER_TABS_ROW}.{PLAYER_TABS_ROW_ACTIVE} .{PLAYER_TABS_ROW_TITLE} {{
  font-weight: 600;
}}
.{PLAYER_TABS_ROW_SUB} {{
  font-size: 11px;
  line-height: 14px;
  opacity: 0.65;
}}
button.{PLAYER_TABS_CLOSE} {{
  min-width: 24px;
  min-height: 24px;
  padding: 0;
  border-radius: var(--bilinux-radius-sm);
  opacity: 0;
  background-color: transparent;
  background-image: none;
  box-shadow: none;
}}
.{PLAYER_TABS_ROW}:hover button.{PLAYER_TABS_CLOSE},
.{PLAYER_TABS_ROW}:focus-within button.{PLAYER_TABS_CLOSE},
.{PLAYER_TABS_ROW}.{PLAYER_TABS_ROW_ACTIVE} button.{PLAYER_TABS_CLOSE} {{
  opacity: 0.72;
}}
button.{PLAYER_TABS_CLOSE}:hover {{
  opacity: 1;
  background-color: var(--bilinux-fill-press);
}}
headerbar.{PLAYER_TABS_HEADER} {{
  min-height: 52px;
}}
headerbar.{PLAYER_TABS_HEADER} > windowhandle {{
  padding: 0;
}}
headerbar.{PLAYER_TABS_HEADER} > windowhandle > box {{
  padding: 8px;
}}
headerbar.{PLAYER_TABS_HEADER} windowcontrols > button {{
  margin-top: 0;
  margin-bottom: 0;
}}
.{PLAYER_TABS_BOTTOM} {{
  padding: 8px;
  border: 0;
}}
button.{PLAYER_TABS_ACTION} {{
  min-width: 0;
  min-height: 36px;
  margin: 0;
  padding: 0 8px;
  border: 0;
  border-radius: var(--bilinux-radius-md);
  background-color: transparent;
  background-image: none;
  box-shadow: none;
  color: var(--window-fg-color);
  font-size: 13px;
  font-weight: 500;
  transition: none;
  animation: none;
}}
button.{PLAYER_TABS_ACTION} * {{
  transition: none;
  animation: none;
}}
button.{PLAYER_TABS_ACTION}:hover {{
  background-color: var(--bilinux-fill-hover);
}}
button.{PLAYER_TABS_ACTION}:active {{
  background-color: var(--bilinux-fill-press);
}}
button.{PLAYER_TABS_ACTION}:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}"
    )
}

pub(crate) fn settings_css() -> String {
    format!(
        r"list.boxed-list,
.boxed-list,
list.content,
list.boxed-list-separate > row,
.card {{
  border: 0;
  box-shadow: none;
  background-color: var(--card-bg-color);
}}
.{SETTINGS_COLUMN} .boxed-list {{
  border-radius: var(--bilinux-radius-xl);
}}
.{SETTINGS_COLUMN} .boxed-list > row {{
  min-height: 50px;
}}
button.{SETTINGS_SORT_BTN} {{ opacity: 0.7; }}
row:hover button.{SETTINGS_SORT_BTN},
row:focus-within button.{SETTINGS_SORT_BTN},
button.{SETTINGS_SORT_BTN}:hover,
button.{SETTINGS_SORT_BTN}:focus {{ opacity: 1; }}
button.{SETTINGS_SORT_BTN}:disabled,
row:hover button.{SETTINGS_SORT_BTN}:disabled,
row:focus-within button.{SETTINGS_SORT_BTN}:disabled {{ opacity: 0.35; filter: none; }}
button.{SETTINGS_PILL_BTN} {{
  min-height: 34px;
  padding: 0 16px;
  border-radius: var(--bilinux-radius-pill);
  border: 0;
  font-size: 14px;
  font-weight: 600;
  color: var(--window-fg-color);
  background-color: var(--bilinux-fill-select);
  background-image: none;
  box-shadow: none;
}}
button.{SETTINGS_PILL_BTN}:hover {{ background-color: var(--bilinux-fill-press); }}
button.{SETTINGS_PILL_BTN}:active {{ background-color: var(--bilinux-fill-strong); }}
button.{SETTINGS_PILL_BTN}:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}
label.{SETTINGS_ROW_VALUE} {{ font-size: 14px; font-weight: 400; }}
row.{SETTINGS_MONO_ROW} .subtitle {{ font-family: monospace; font-size: 12px; }}
.{ABOUT_HERO} {{ padding: 12px 0 24px; }}
.{ABOUT_ICON} {{ color: var(--window-fg-color); }}
label.{ABOUT_NAME} {{ font-size: 28px; font-weight: 700; color: var(--window-fg-color); }}
button.{ABOUT_VERSION} {{
  min-height: 32px;
  padding: 0 14px;
  border-radius: var(--bilinux-radius-pill);
  color: var(--window-fg-color);
  background-color: var(--bilinux-fill-select);
  box-shadow: none;
}}
button.{ABOUT_VERSION}:hover {{ background-color: var(--bilinux-fill-press); }}
button.{ABOUT_VERSION}:active {{ background-color: var(--bilinux-fill-strong); }}

label.{SHORTCUT_KEYCAP} {{
  min-width: 26px;
  min-height: 26px;
  padding: 2px 8px;
  border-radius: var(--bilinux-radius-sm);
  border: 0;
  background-color: var(--bilinux-fill-hover);
  color: var(--window-fg-color);
  font-size: 12px;
  font-weight: 600;
}}
label.{SHORTCUT_UNBOUND} {{
  font-size: 13px;
  padding: 0 4px;
}}
button.{SHORTCUT_RESET_BTN}:disabled {{
  opacity: 0;
  filter: none;
}}
.{SHORTCUT_CAPTURE_BOX} {{
  min-height: 76px;
  padding: 16px;
  border-radius: var(--bilinux-radius-xl);
  border: 0;
  background-color: var(--card-bg-color);
}}
label.{SHORTCUT_CAPTURE_CONFLICT} {{
  font-size: 13px;
  color: var(--bilinux-destructive-color);
}}
button.{SHORTCUT_REPLACE_BTN} {{
  min-height: 34px;
  padding: 0 16px;
  border-radius: var(--bilinux-radius-pill);
  border: 0;
  font-size: 14px;
  font-weight: 600;
  color: var(--accent-fg-color);
  background-color: var(--accent-bg-color);
  background-image: none;
  box-shadow: none;
}}
button.{SHORTCUT_REPLACE_BTN}:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}"
    )
}

pub fn install() {
    crate::icons::install();
    use std::cell::Cell;
    thread_local! {
        static INSTALLED: Cell<bool> = const { Cell::new(false) };
    }
    INSTALLED.with(|installed| {
        if installed.get() {
            return;
        }
        let Some(display) = gtk4::gdk::Display::default() else {
            return;
        };
        let manager = adw::StyleManager::default();
        let derived = new_provider("derived-tokens");
        derived.load_from_string(derived_tokens_css(manager.is_dark()));
        gtk4::style_context_add_provider_for_display(&display, &derived, APP_STYLE_PRIORITY);
        DERIVED_TOKENS.with(|cell| cell.replace(Some(derived.clone())));
        manager.connect_dark_notify(move |manager| {
            derived.load_from_string(derived_tokens_css(manager.is_dark()));
        });
        let provider = new_provider("tokens");
        provider.load_from_string(&format!(
            "{CSS}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}\n{}",
            common_buttons_css(),
            shell_chrome_css(),
            discover_and_filter_css(),
            dynamics_css(),
            article_css(),
            search_css(),
            account_css(),
            follow_season_css(),
            messages_css(),
            detail_live_css(),
            settings_css(),
            overlays_css()
        ));
        gtk4::style_context_add_provider_for_display(&display, &provider, APP_STYLE_PRIORITY);
        installed.set(true);
    });
}

pub(crate) fn detail_live_css() -> String {
    format!(
        r"paned.{PANEL_PANED} > separator {{
  min-width: 1px;
  min-height: 1px;
  margin: 0;
  padding: 0;
  border: 0;
  box-shadow: none;
  background-image: none;
  background-color: var(--bilinux-line);
  transition: none;
}}
.{PANEL_SURFACE} {{
  background-color: var(--window-bg-color);
}}
.{PANEL_HEADER} {{
  min-height: 48px;
  padding: 0 16px;
  border: 0;
}}
.{PANEL_HEADER}.{PANEL_HEADER_COMPACT} {{
  min-height: 40px;
}}
.{SEGMENTED} {{
  padding: 2px;
  border-radius: var(--bilinux-radius-md);
  background-color: var(--bilinux-fill-hover);
}}
button.{SEGMENTED_BTN} {{
  min-height: 28px;
  min-width: 0;
  padding: 0 10px;
  border: 0;
  border-radius: var(--bilinux-radius-sm);
  background-color: transparent;
  background-image: none;
  box-shadow: none;
  color: color-mix(in srgb, var(--window-fg-color) 65%, transparent);
  font-size: 12px;
  font-weight: 600;
  transition: none;
}}
button.{SEGMENTED_BTN}:hover {{
  color: var(--window-fg-color);
}}
button.{SEGMENTED_BTN}:checked {{
  background-color: var(--card-bg-color);
  color: var(--window-fg-color);
}}
button.{SEGMENTED_BTN}:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}
.{REPLY_COMPOSER} {{
  background-color: var(--window-bg-color);
  border-top: 1px solid var(--bilinux-line);
  padding: 12px 16px;
  box-shadow: none;
}}
.{REPLY_COMPOSER}.{REPLY_COMPOSER_EXPANDED} {{
  border-top-color: var(--bilinux-fill-strong);
  box-shadow: 0 -6px 16px -4px var(--card-shade-color);
}}
button.{REPLY_SEND} {{
  min-height: 36px;
  padding: 0 16px;
  font-size: 14px;
  font-weight: 600;
  border-radius: var(--bilinux-radius-pill);
}}
.{PANEL_TITLE} {{
  font-size: 15px;
  font-weight: 700;
  line-height: 20px;
}}
.{PANEL_COUNT} {{
  font-size: 15px;
  font-weight: 400;
  line-height: 20px;
}}
.{PANEL_TABS} {{
  min-height: 48px;
  padding: 0 16px;
  background-color: var(--window-bg-color);
  border: 0;
}}
.{PANEL_TABS} viewswitcher {{
  min-height: 32px;
  border-spacing: 4px;
}}
.{PANEL_TABS} viewswitcher button.toggle {{
  min-height: 32px;
  min-width: 0;
  padding: 0;
  border: 0;
  border-radius: var(--bilinux-radius-sm);
  box-shadow: none;
  background: transparent;
  color: color-mix(in srgb, var(--window-fg-color) 65%, transparent);
  font-size: 14px;
  font-weight: 600;
  transition: background-color 140ms ease-in;
}}
.{PANEL_TABS} viewswitcher button.toggle > stack > box.wide {{
  padding: 0 8px;
  border-spacing: 6px;
}}
.{PANEL_TABS} viewswitcher button.toggle label {{
  font-size: 14px;
  font-weight: 600;
}}
.{PANEL_TABS} viewswitcher button.toggle:hover {{
  background-color: var(--bilinux-fill-hover);
  color: var(--window-fg-color);
  transition: background-color 150ms ease-out;
}}
.{PANEL_TABS} viewswitcher button.toggle:active {{
  background-color: var(--bilinux-fill-press);
  color: var(--window-fg-color);
  transition: none;
}}
.{PANEL_TABS} viewswitcher button.toggle:checked {{
  background-color: var(--bilinux-fill-select);
  color: var(--window-fg-color);
}}
.{PANEL_TABS} viewswitcher button.toggle:checked:hover {{
  background-color: var(--bilinux-fill-press);
}}
.{PANEL_TABS} viewswitcher button.toggle:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}
.{AVATAR_RING} {{
  padding: 2px;
  border: 2px solid transparent;
  border-radius: var(--bilinux-radius-pill);
  transition: border-color 140ms ease-in;
}}
.{AVATAR_RING} * {{
  transition: none;
}}
.{DETAIL_OWNER} {{
  background-color: transparent;
  transition: none;
}}
.{DETAIL_OWNER}:hover .{AVATAR_RING} {{
  border-color: var(--bilinux-avatar-ring-hover);
  transition: border-color 150ms ease-out;
}}
.{DETAIL_OWNER}:active .{AVATAR_RING} {{
  border-color: var(--bilinux-avatar-ring-press);
  transition: none;
}}
.{DETAIL_OWNER_NAME} {{
  font-size: 14px;
  font-weight: 600;
  line-height: 20px;
  transition: none;
}}
button.{DETAIL_FOLLOW_BTN},
button.{DETAIL_PGC_FOLLOW} {{
  min-height: 32px;
  padding: 0 14px;
  border-radius: var(--bilinux-radius-pill);
  font-size: 13px;
  font-weight: 600;
  transition: background-color 140ms ease-in;
}}
button.{DETAIL_FOLLOW_BTN}:not(.suggested-action),
button.{DETAIL_PGC_FOLLOW}:not(.suggested-action) {{
  background-color: var(--bilinux-fill-select);
  color: var(--window-fg-color);
}}
button.{DETAIL_FOLLOW_BTN}:not(.suggested-action):hover,
button.{DETAIL_PGC_FOLLOW}:not(.suggested-action):hover {{
  background-color: var(--bilinux-fill-press);
  transition: background-color 150ms ease-out;
}}
button.{DETAIL_FOLLOW_BTN}:not(.suggested-action):active,
button.{DETAIL_PGC_FOLLOW}:not(.suggested-action):active {{
  background-color: var(--bilinux-fill-strong);
  transition: none;
}}
.{DETAIL_STATS} {{
  font-feature-settings: 'tnum';
  font-size: 14px;
  font-weight: 400;
  line-height: 20px;
}}
/* Dim the individual glyphs and labels, never the notice icons or their ancestors. */
.{DETAIL_STATS}.dim-label:not(label) {{
  opacity: 1;
}}
.{DETAIL_STATS} > box > :not(.{DETAIL_NOTICE_ICON}) {{
  opacity: var(--dim-opacity);
}}
image.{DETAIL_NOTICE_ICON} {{
  color: var(--bilinux-destructive-color);
}}
menubutton.{DETAIL_INTERACT_CIRCLE} > button * {{
  transition: none;
}}
button.{DETAIL_INTERACT_BTN} {{
  min-height: 48px;
  min-width: 0;
  padding: 0;
  border: 0;
  border-radius: var(--bilinux-radius-pill);
  color: var(--window-fg-color);
  font-size: 16px;
  font-weight: 500;
}}
button.{DETAIL_INTERACT_BTN}:first-child {{
  margin-left: -4px;
}}
button.{DETAIL_INTERACT_BTN},
button.{DETAIL_INTERACT_BTN}:hover,
button.{DETAIL_INTERACT_BTN}:active,
button.{DETAIL_INTERACT_BTN}.keyboard-activating,
button.{DETAIL_INTERACT_BTN}.{INTERACT_DONE},
button.{DETAIL_INTERACT_BTN}.{INTERACT_DONE}:hover,
button.{DETAIL_INTERACT_BTN}.{INTERACT_DONE}:active {{
  background-color: transparent;
  background-image: none;
  box-shadow: none;
}}
button.{DETAIL_INTERACT_BTN} label {{
  font-size: 16px;
  font-weight: 500;
  color: color-mix(in srgb, var(--window-fg-color) 65%, transparent);
}}
button.{DETAIL_INTERACT_BTN}:hover,
button.{DETAIL_INTERACT_BTN}:active,
button.{DETAIL_INTERACT_BTN}.keyboard-activating,
button.{DETAIL_INTERACT_BTN}.{INTERACT_DONE},
button.{DETAIL_INTERACT_BTN}:hover label,
button.{DETAIL_INTERACT_BTN}:active label,
button.{DETAIL_INTERACT_BTN}.keyboard-activating label,
button.{DETAIL_INTERACT_BTN}.{INTERACT_DONE} label {{
  color: var(--accent-color);
}}
button.{DETAIL_INTERACT_BTN}:active,
button.{DETAIL_INTERACT_BTN}.keyboard-activating,
button.{DETAIL_INTERACT_BTN}.{INTERACT_DONE}:hover {{
  opacity: 0.8;
}}
button.{DETAIL_INTERACT_BTN}:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}
.{DETAIL_CHARGE_RING} {{
  color: var(--accent-color);
}}
button.{DETAIL_INTERACT_CIRCLE},
menubutton.{DETAIL_INTERACT_CIRCLE} > button {{
  min-width: 48px;
  min-height: 48px;
  -gtk-icon-size: 24px;
  padding: 0;
  border: 0;
  border-radius: var(--bilinux-radius-pill);
  background-color: transparent;
  box-shadow: none;
}}
menubutton.{DETAIL_INTERACT_CIRCLE} > button {{
  transition: background-color 140ms ease-in;
}}
button.{DETAIL_INTERACT_CIRCLE}:hover,
menubutton.{DETAIL_INTERACT_CIRCLE} > button:hover {{
  background-color: var(--bilinux-fill-hover);
}}
menubutton.{DETAIL_INTERACT_CIRCLE} > button:hover {{
  transition: background-color 150ms ease-out;
}}
button.{DETAIL_INTERACT_CIRCLE}:active,
menubutton.{DETAIL_INTERACT_CIRCLE} > button:active,
menubutton.{DETAIL_INTERACT_CIRCLE} > button:checked {{
  background-color: var(--bilinux-fill-press);
}}
menubutton.{DETAIL_INTERACT_CIRCLE} > button:active,
menubutton.{DETAIL_INTERACT_CIRCLE} > button:checked {{
  transition: none;
}}
button.{DETAIL_INTERACT_CIRCLE}.{INTERACT_DONE} {{
  background-color: var(--bilinux-accent-tint);
  color: var(--accent-color);
}}
button.{DETAIL_INTERACT_CIRCLE}:focus:focus-visible,
menubutton.{DETAIL_INTERACT_CIRCLE} > button:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}
button.{DETAIL_TAG} {{
  min-height: 28px;
  min-width: 0;
  padding: 0 10px;
  border: 0;
  border-radius: var(--bilinux-radius-sm);
  background-color: var(--bilinux-fill-select);
  color: var(--window-fg-color);
  font-size: 12px;
  font-weight: 400;
  box-shadow: none;
  transition: background-color 140ms ease-in;
}}
button.{DETAIL_TAG}:hover {{
  background-color: var(--bilinux-fill-press);
  transition: background-color 150ms ease-out;
}}
button.{DETAIL_TAG}:active {{
  background-color: var(--bilinux-fill-strong);
  transition: none;
}}
button.{DETAIL_TAG}:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}
.{DETAIL_DESC} {{
  font-size: 14px;
  font-weight: 400;
  line-height: 22px;
}}
button.{DETAIL_EXPAND} {{
  min-height: 0;
  min-width: 0;
  padding: 2px 0;
  border: 0;
  background: transparent;
  box-shadow: none;
  color: var(--accent-color);
  font-size: 14px;
  font-weight: 600;
}}
button.{DETAIL_EXPAND}:hover {{
  background: transparent;
  text-decoration: underline;
}}
button.{DETAIL_EXPAND}:active {{
  background: transparent;
  opacity: 0.8;
}}
button.{PARTS_LOCATE} {{
  min-width: 36px;
  min-height: 36px;
  padding: 0;
  border-radius: var(--bilinux-radius-pill);
  background-color: var(--card-bg-color);
  background-image: none;
  border: 0;
  box-shadow: none;
}}
button.{PARTS_LOCATE}:hover {{
  background-color: var(--card-bg-color);
  background-image: image(var(--bilinux-fill-hover));
}}
button.{PARTS_LOCATE}:active {{
  background-color: var(--card-bg-color);
  background-image: image(var(--bilinux-fill-press));
}}
listview.{PARTS_LIST} {{
  background: transparent;
  padding: 12px 16px 16px;
}}
listview.{PARTS_LIST} > row {{
  padding: 0;
  margin: 0;
  background: transparent;
  border-radius: 0;
  box-shadow: none;
}}
.{PARTS_GROUP_HEAD} {{
  margin-top: 16px;
  padding: 4px 0 8px;
}}
.{PARTS_GROUP_HEAD}.{PARTS_GROUP_FIRST} {{
  margin-top: 0;
}}
.{PARTS_GROUP_TITLE} {{
  font-size: 14px;
  font-weight: 600;
  line-height: 20px;
}}
.{PARTS_GROUP_COUNT} {{
  font-size: 12px;
  font-weight: 400;
  font-feature-settings: 'tnum';
}}
.{PARTS_ROW} {{
  min-height: 44px;
  padding: 6px 12px;
  background-color: var(--card-bg-color);
  border: 0;
  border-radius: 0;
  transition: background-color 140ms ease-in;
}}
.{PARTS_ROW}.{PARTS_ROW_FIRST} {{
  border-top-left-radius: var(--bilinux-radius-lg);
  border-top-right-radius: var(--bilinux-radius-lg);
}}
.{PARTS_ROW}.{PARTS_ROW_LAST} {{
  border-bottom-left-radius: var(--bilinux-radius-lg);
  border-bottom-right-radius: var(--bilinux-radius-lg);
}}
listview.{PARTS_LIST} > row:hover .{PARTS_ROW} {{
  background-color: color-mix(in srgb, var(--window-fg-color) 7%, var(--card-bg-color));
  transition: background-color 150ms ease-out;
}}
listview.{PARTS_LIST} > row:active .{PARTS_ROW} {{
  background-color: color-mix(in srgb, var(--window-fg-color) 13%, var(--card-bg-color));
  transition: none;
}}
listview.{PARTS_LIST} > row:focus:focus-visible .{PARTS_ROW} {{
  box-shadow: inset 0 0 0 2px var(--bilinux-focus-ring);
}}
.{PARTS_ROW}.{PARTS_CURRENT},
listview.{PARTS_LIST} > row:hover .{PARTS_ROW}.{PARTS_CURRENT} {{
  background-color: var(--bilinux-accent-tint);
  color: var(--accent-color);
}}
.{PARTS_ROW}.{PARTS_CURRENT} .{PARTS_ROW_TITLE} {{
  color: var(--accent-color);
  font-weight: 600;
}}
.{PARTS_ROW_TITLE} {{
  font-size: 14px;
  font-weight: 400;
  line-height: 20px;
}}
.{PARTS_ROW_DUR} {{
  font-size: 12px;
  font-weight: 400;
  font-feature-settings: 'tnum';
}}
listview.{RELATED_LIST} {{
  background: transparent;
  padding: 8px;
}}
listview.{RELATED_LIST} > row {{
  padding: 0;
  margin: 0;
  background: transparent;
  border-radius: var(--bilinux-radius-2xl);
  box-shadow: none;
}}
.{RELATED_ROW} {{
  padding: 8px;
  border-radius: var(--bilinux-radius-2xl);
  background: transparent;
  transition: background-color 140ms ease-in;
}}
listview.{RELATED_LIST} > row:hover .{RELATED_ROW},
.{RELATED_ROW}:hover {{
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}}
listview.{RELATED_LIST} > row:active .{RELATED_ROW},
.{RELATED_ROW}:active {{
  background-color: var(--bilinux-fill-press);
  transition: none;
}}
listview.{RELATED_LIST} > row:focus:focus-visible .{RELATED_ROW} {{
  box-shadow: inset 0 0 0 2px var(--bilinux-focus-ring);
}}
.{RELATED_COVER_WRAP} {{
  border-radius: var(--bilinux-radius-lg);
}}
.{RELATED_TITLE} {{
  font-size: 14px;
  font-weight: 600;
  line-height: 20px;
}}
.{RELATED_META} {{
  font-size: 12px;
  font-weight: 400;
  line-height: 16px;
}}
.{LIVE_INFO} {{
  padding: 16px;
}}
.{LIVE_TITLE} {{
  font-size: 15px;
  font-weight: 700;
  line-height: 1.4;
}}
.{LIVE_BADGE} {{
  min-height: 18px;
  padding: 0 8px;
  border-radius: var(--bilinux-radius-pill);
  font-size: 11px;
  font-weight: 600;
  background-color: var(--bilinux-fill-select);
  color: var(--window-fg-color);
}}
.{LIVE_BADGE} image {{
  -gtk-icon-size: 12px;
}}
.{LIVE_BADGE}.{LIVE_BADGE_LIVE} {{
  background-color: var(--accent-bg-color);
  color: var(--accent-fg-color);
}}
.{LIVE_META} {{
  font-feature-settings: 'tnum';
  font-size: 12px;
  font-weight: 400;
  line-height: 16px;
}}
button.{LIVE_RETRY} {{
  min-height: 24px;
  min-width: 0;
  padding: 0 10px;
  border-radius: var(--bilinux-radius-pill);
  font-size: 12px;
  font-weight: 600;
}}
.{LIVE_STREAMER_LINK} {{
  background-color: transparent;
  transition: none;
}}
.{LIVE_STREAMER_NAME} {{
  font-size: 14px;
  font-weight: 600;
  line-height: 20px;
  transition: none;
}}
.{LIVE_STREAMER_LINK}.{LIVE_STREAMER_CLICKABLE}:hover .{AVATAR_RING} {{
  border-color: var(--bilinux-avatar-ring-hover);
  transition: border-color 150ms ease-out;
}}
.{LIVE_STREAMER_LINK}.{LIVE_STREAMER_CLICKABLE}:active .{AVATAR_RING} {{
  border-color: var(--bilinux-avatar-ring-press);
  transition: none;
}}
.{SC_STRIP} {{
  background: transparent;
  border: 0;
  padding: 0;
  transition: none;
}}
.{SC_BODY} {{
  padding: 7px 10px 8px 10px;
}}
.{SC_PAGER} {{
  font-size: 11px;
  line-height: 16px;
  font-feature-settings: 'tnum';
}}
button.{SC_NAV} {{
  min-width: 22px;
  min-height: 22px;
  padding: 0;
  border: 0;
  border-radius: var(--bilinux-radius-sm);
  background: transparent;
  box-shadow: none;
  color: inherit;
  transition: none;
}}
button.{SC_NAV}:hover {{
  background-color: var(--bilinux-sc-avatar-bg);
}}
button.{SC_NAV}:active {{
  opacity: 0.8;
}}
button.{SC_NAV}:disabled {{
  opacity: 0.45;
}}
.{SC_NAME} {{
  font-size: 12px;
  font-weight: 600;
  line-height: 16px;
}}
.{SC_AMOUNT} {{
  font-size: 14px;
  font-weight: 700;
  line-height: 18px;
  font-feature-settings: 'tnum';
}}
.{SC_MSG} {{
  font-size: 14px;
  font-weight: 400;
  line-height: 20px;
  min-height: 40px;
}}
scrolledwindow.{LIVE_CHAT_SCROLL} scrollbar,
scrolledwindow.{LIVE_CHAT_SCROLL} scrollbar * {{
  transition: none;
}}
scrolledwindow.{LIVE_CHAT_SCROLL} scrollbar slider {{
  min-width: 8px;
  border-radius: var(--bilinux-radius-xs);
  background-color: var(--bilinux-scroll-thumb);
  transition: none;
}}
listview.{LIVE_CHAT_LIST} {{
  background: transparent;
}}
listview.{LIVE_CHAT_LIST} > row {{
  padding: 0;
  margin: 0;
  background: transparent;
  border-radius: 0;
  box-shadow: none;
}}
.{LIVE_CHAT_ROW} {{
  padding: 2px 12px;
  min-height: 24px;
}}
.{LIVE_CHAT_TEXT} {{
  font-size: 14px;
  font-weight: 400;
  line-height: 20px;
}}
.{LIVE_CHAT_PROBE} {{
  color: var(--accent-color);
  transition: none;
}}
button.{LIVE_JUMP_BTN},
button.{LIVE_JUMP_BTN} * {{
  transition: none;
}}
button.{LIVE_JUMP_BTN} {{
  min-height: 32px;
  padding: 0 12px;
  border-radius: var(--bilinux-radius-pill);
  background-color: var(--card-bg-color);
  color: var(--window-fg-color);
  border: 0;
  font-size: 12px;
  font-weight: 600;
  box-shadow: none;
}}
button.{LIVE_JUMP_BTN}:hover {{
  background-color: color-mix(in srgb, var(--window-fg-color) 7%, var(--card-bg-color));
}}
button.{LIVE_JUMP_BTN}:active {{
  background-color: color-mix(in srgb, var(--window-fg-color) 13%, var(--card-bg-color));
}}"
    )
}

pub(crate) fn article_css() -> String {
    format!(
        r".{ARTICLE_TITLE} {{
  font-size: 24px;
  font-weight: 700;
  line-height: 32px;
}}
.{ARTICLE_AUTHOR} {{
  padding: 4px 6px;
  margin-left: -6px;
  border-radius: var(--bilinux-radius-lg);
}}
.{ARTICLE_AUTHOR}:hover {{
  background-color: var(--bilinux-fill-hover);
}}
.{ARTICLE_AUTHOR}:active {{
  background-color: var(--bilinux-fill-press);
}}
.{ARTICLE_AUTHOR_NAME} {{
  font-size: 14px;
  font-weight: 600;
  line-height: 20px;
}}
button.{ARTICLE_FOLLOW_BTN} {{
  min-height: 32px;
  padding: 0 14px;
  border-radius: var(--bilinux-radius-pill);
  font-size: 13px;
  font-weight: 600;
}}
button.{ARTICLE_FOLLOW_BTN}:not(.suggested-action) {{
  background-color: var(--bilinux-fill-select);
}}
button.{ARTICLE_FOLLOW_BTN}:not(.suggested-action):hover {{
  background-color: var(--bilinux-fill-press);
}}
button.{ARTICLE_FOLLOW_BTN}:not(.suggested-action):active {{
  background-color: var(--bilinux-fill-strong);
}}
.{ARTICLE_COLLECTION} {{
  background-color: var(--bilinux-fill-hover);
  border-radius: var(--bilinux-radius-lg);
  padding: 8px 12px;
  font-size: 12px;
  line-height: 16px;
}}
button.{ARTICLE_COLLECTION}.{ARTICLE_COLLECTION_CLICKABLE} {{
  min-height: 0;
  min-width: 0;
  border: 0;
  background-color: var(--bilinux-fill-hover);
  border-radius: var(--bilinux-radius-lg);
  padding: 8px 12px;
  font-size: 12px;
  font-weight: 400;
  line-height: 16px;
  color: var(--window-fg-color);
}}
button.{ARTICLE_COLLECTION}.{ARTICLE_COLLECTION_CLICKABLE}:hover {{
  background-color: var(--bilinux-fill-select);
}}
button.{ARTICLE_COLLECTION}.{ARTICLE_COLLECTION_CLICKABLE}:active {{
  background-color: var(--bilinux-fill-press);
}}
button.{ARTICLE_COLLECTION}.{ARTICLE_COLLECTION_CLICKABLE}:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}
.{ARTICLE_LIST_HEADER_WRAP} {{
  background-color: var(--window-bg-color);
  border: 0;
}}
.{ARTICLE_LIST_HEADER} {{
  padding: 20px 24px;
}}
.{ARTICLE_LIST_COVER} {{
  background-color: var(--bilinux-fill-select);
  border-radius: var(--bilinux-radius-lg);
}}
.{ARTICLE_LIST_TITLE} {{
  font-size: 20px;
  font-weight: 700;
  line-height: 28px;
}}
listview.{ARTICLE_LIST_LIST} {{
  background: transparent;
  padding: 8px 16px 24px;
}}
listview.{ARTICLE_LIST_LIST} > row {{
  padding: 0;
  margin-bottom: 4px;
  background: transparent;
  border-radius: var(--bilinux-radius-2xl);
}}
.{ARTICLE_LIST_ROW} {{
  min-height: 56px;
  padding: 12px 16px;
  border-radius: var(--bilinux-radius-2xl);
  background: transparent;
}}
listview.{ARTICLE_LIST_LIST} > row:hover .{ARTICLE_LIST_ROW} {{
  background-color: var(--bilinux-fill-hover);
}}
listview.{ARTICLE_LIST_LIST} > row:active .{ARTICLE_LIST_ROW} {{
  background-color: var(--bilinux-fill-press);
}}
listview.{ARTICLE_LIST_LIST} > row:focus:focus-visible .{ARTICLE_LIST_ROW} {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: -2px;
}}
.{ARTICLE_LIST_ROW_TITLE} {{
  font-size: 15px;
  font-weight: 600;
  line-height: 22px;
}}
.{ARTICLE_LIST_ROW_CURRENT} {{
  background-color: var(--bilinux-accent-tint);
  color: var(--accent-color);
  font-size: 11px;
  font-weight: 600;
  min-height: 18px;
  padding: 0 6px;
  border-radius: var(--bilinux-radius-pill);
}}
.{ARTICLE_LIST_THUMB} {{
  background-color: var(--bilinux-fill-select);
  border-radius: var(--bilinux-radius-md);
}}
.{ARTICLE_BODY} {{
  font-size: 16px;
  line-height: 28px;
}}
label.{ARTICLE_BODY} link {{
  color: var(--accent-color);
  text-decoration: none;
}}
label.{ARTICLE_BODY} link:hover {{
  text-decoration: underline;
}}
.{ARTICLE_H1} {{
  font-size: 20px;
  font-weight: 700;
  line-height: 28px;
}}
.{ARTICLE_H2} {{
  font-size: 17px;
  font-weight: 700;
  line-height: 24px;
}}
.{ARTICLE_H3} {{
  font-size: 15px;
  font-weight: 700;
  line-height: 22px;
}}
label.{ARTICLE_H1} link,
label.{ARTICLE_H2} link,
label.{ARTICLE_H3} link {{
  color: var(--accent-color);
  text-decoration: none;
}}
label.{ARTICLE_H1} link:hover,
label.{ARTICLE_H2} link:hover,
label.{ARTICLE_H3} link:hover {{
  text-decoration: underline;
}}
.{ARTICLE_QUOTE} {{
  background-color: var(--bilinux-fill-hover);
  border-radius: var(--bilinux-radius-lg);
  padding: 12px 16px;
}}
.{ARTICLE_QUOTE_TEXT} {{
  font-size: 15px;
  line-height: 26px;
}}
.{ARTICLE_CODE} {{
  background-color: var(--bilinux-fill-hover);
  border-radius: var(--bilinux-radius-lg);
  padding: 0;
}}
.{ARTICLE_CODE_HEAD} {{
  min-height: 36px;
  padding: 0 16px;
  border-bottom: 1px solid var(--bilinux-line);
  font-size: 11px;
  font-weight: 600;
}}
.{ARTICLE_CODE_BODY} {{
  font-size: 13px;
  line-height: 20px;
  padding: 12px 16px;
}}
.{ARTICLE_FORMULA_COLORED} {{
  border-radius: var(--bilinux-radius-md);
  padding: 6px 10px;
}}
.{ARTICLE_PIC} {{
  background-color: var(--bilinux-fill-select);
  border-radius: var(--bilinux-radius-lg);
}}
.{ARTICLE_PIC_PH} {{
  opacity: 0.6;
}}
.{ARTICLE_PIC_HOVER}:hover {{
  opacity: 0.92;
}}
.{ARTICLE_GALLERY} {{
  border-radius: var(--bilinux-radius-sm);
}}
.{ARTICLE_GALLERY} .{DYN_PIC} {{
  background-color: var(--bilinux-fill-select);
  border-radius: var(--bilinux-radius-sm);
}}
.bilinux-feed-card.{ARTICLE_EMBED} {{
  padding: 4px;
}}
.{ARTICLE_EMBED_KIND} {{
  background-color: var(--bilinux-accent-tint);
  color: var(--accent-color);
  font-size: 11px;
  font-weight: 600;
  min-height: 18px;
  padding: 0 6px;
  border-radius: var(--bilinux-radius-sm);
}}
.{ARTICLE_ACTIONS} {{
  margin-top: 16px;
  padding-top: 16px;
  border-top: 1px solid var(--bilinux-line);
}}
button.{ARTICLE_ACT_BTN} {{
  min-height: 36px;
  min-width: 0;
  border-radius: var(--bilinux-radius-pill);
  padding: 0 12px;
  font-size: 14px;
  font-weight: 400;
  color: color-mix(in srgb, var(--window-fg-color) 65%, transparent);
}}
button.{ARTICLE_ACT_BTN}:hover {{
  background-color: var(--bilinux-fill-hover);
}}
button.{ARTICLE_ACT_BTN}:active {{
  background-color: var(--bilinux-fill-press);
}}
button.{ARTICLE_ACT_BTN}.{INTERACT_DONE} {{
  background-color: var(--bilinux-accent-tint);
  color: var(--accent-color);
}}
button.{ARTICLE_ACT_BTN}.{INTERACT_DONE} label {{
  color: var(--accent-color);
}}"
    )
}

pub(crate) fn messages_css() -> String {
    format!(
        r".{MSG_LIST} {{
  background: transparent;
  padding: 12px 12px 24px;
}}
.{MSG_LIST} > .bilinux-vlist-row {{ margin-bottom: 4px; }}
listview.{MSG_LIST} > row {{
  padding: 0;
  margin-bottom: 4px;
  background: transparent;
  border-radius: var(--bilinux-radius-2xl);
  box-shadow: none;
}}
.{MSG_ROW} {{
  min-height: 40px;
  padding: 12px;
  border-radius: var(--bilinux-radius-2xl);
  background: transparent;
}}
.{MSG_LIST} > .bilinux-vlist-row:hover,
listview.{MSG_LIST} > row:hover .{MSG_ROW},
.{MSG_ROW}.{MSG_ROW_POPOVER_OPEN} {{
  background-color: var(--bilinux-fill-hover);
}}
.{MSG_LIST} > .bilinux-vlist-row:active,
listview.{MSG_LIST} > row:active .{MSG_ROW} {{
  background-color: var(--bilinux-fill-press);
}}
.{MSG_LIST} > .bilinux-vlist-row:focus:focus-visible,
listview.{MSG_LIST} > row:focus:focus-visible .{MSG_ROW} {{
  box-shadow: inset 0 0 0 2px var(--bilinux-focus-ring);
}}
.{MSG_UNREAD_DOT} {{
  min-width: 6px;
  min-height: 6px;
  border-radius: var(--bilinux-radius-pill);
  background-color: var(--error-bg-color);
}}
.{MSG_AVATAR} {{ border-radius: var(--bilinux-radius-pill); }}
.{MSG_AVATAR}:hover {{ box-shadow: 0 0 0 2px var(--bilinux-fill-strong); }}
.{MSG_NAME} {{ font-size: 14px; font-weight: 600; color: var(--window-fg-color); }}
.{MSG_NAME}:hover {{ text-decoration: underline; }}
.{MSG_LIKERS_BTN} {{
  padding: 0 4px;
  border-radius: var(--bilinux-radius-sm);
  font-size: 14px;
  font-weight: 600;
  color: var(--window-fg-color);
}}
.{MSG_LIKERS_BTN}:hover {{ background-color: var(--bilinux-fill-hover); }}
.{MSG_LIKERS_BTN}:active, .{MSG_LIKERS_BTN}.{MSG_LIKERS_PRESSED} {{
  background-color: var(--bilinux-fill-press);
}}
.{MSG_ROW} label {{ font-size: 14px; }}
.{MSG_SYS_TITLE} {{ font-size: 14px; font-weight: 600; line-height: 20px; color: var(--window-fg-color); }}
.{MSG_CONTENT} {{ font-size: 14px; line-height: 22px; color: var(--window-fg-color); }}
.{MSG_ROW} label.caption, .{MSG_LIKE_ROW} label.caption {{
  font-size: 12px;
  line-height: 16px;
}}
.{MSG_SUMMARY_TEXT} {{
  background-color: var(--bilinux-fill-select);
  border-radius: var(--bilinux-radius-lg);
  padding: 8px;
}}
popover.{MSG_LIKE_POPOVER} > contents {{ padding: 0; border-radius: var(--bilinux-radius-xl); }}
.{MSG_LIKE_TITLE} {{ font-size: 14px; font-weight: 600; padding: 12px 12px 8px; }}
popover.{MSG_LIKE_POPOVER} separator {{ min-height: 1px; background-color: var(--bilinux-line); }}
listview.{MSG_LIKE_LIST} {{ background: transparent; padding: 4px 8px 12px; }}
listview.{MSG_LIKE_LIST} > row {{
  padding: 0;
  background: transparent;
  border-radius: var(--bilinux-radius-sm);
  box-shadow: none;
}}
.{MSG_LIKE_ROW} {{ min-height: 36px; padding: 6px 8px; border-radius: var(--bilinux-radius-sm); }}
.{MSG_LIKE_ROW} label.heading {{ font-size: 14px; font-weight: 600; }}
listview.{MSG_LIKE_LIST} > row:hover .{MSG_LIKE_ROW} {{
  background-color: var(--bilinux-fill-hover);
}}
listview.{MSG_LIKE_LIST} > row:active .{MSG_LIKE_ROW} {{
  background-color: var(--bilinux-fill-press);
}}
listview.{MSG_LIKE_LIST} > row:focus:focus-visible .{MSG_LIKE_ROW} {{
  box-shadow: inset 0 0 0 2px var(--bilinux-focus-ring);
}}
.{WHISPER_SIDEBAR} {{
  background-color: var(--window-bg-color);
}}
.{WHISPER_FILTER_BAR} {{
  min-height: 36px;
  padding: 6px 12px;
  border: 0;
}}
.{WHISPER_SESSION_LIST} {{
  background: transparent;
  padding: 6px 8px 16px;
}}
.{WHISPER_SESSION_LIST} > .bilinux-vlist-row {{ margin-bottom: 2px; }}
listview.{WHISPER_SESSION_LIST} > row {{
  padding: 0;
  margin-bottom: 2px;
  background: transparent;
  border-radius: var(--bilinux-radius-xl);
  box-shadow: none;
}}
.{WHISPER_SESSION_ROW} {{
  min-height: 60px;
  padding: 8px 10px;
  border-radius: var(--bilinux-radius-xl);
  background: transparent;
}}
.{WHISPER_SESSION_LIST} > .bilinux-vlist-row:hover,
listview.{WHISPER_SESSION_LIST} > row:hover .{WHISPER_SESSION_ROW} {{
  background-color: var(--bilinux-fill-hover);
}}
.{WHISPER_SESSION_LIST} > .bilinux-vlist-row:active,
listview.{WHISPER_SESSION_LIST} > row:active .{WHISPER_SESSION_ROW} {{
  background-color: var(--bilinux-fill-press);
}}
.{WHISPER_SESSION_LIST} > .bilinux-vlist-row:focus:focus-visible,
listview.{WHISPER_SESSION_LIST} > row:focus:focus-visible .{WHISPER_SESSION_ROW} {{
  box-shadow: inset 0 0 0 2px var(--bilinux-focus-ring);
}}
.{WHISPER_SESSION_ROW}.{WHISPER_SESSION_SELECTED},
.{WHISPER_SESSION_LIST} > .bilinux-vlist-row:hover.{WHISPER_SESSION_SELECTED},
listview.{WHISPER_SESSION_LIST} > row:hover .{WHISPER_SESSION_ROW}.{WHISPER_SESSION_SELECTED} {{
  background-color: var(--bilinux-fill-select);
}}
.{WHISPER_SESSION_NAME} {{
  font-size: 14px;
  font-weight: 600;
  line-height: 20px;
  color: var(--window-fg-color);
}}
.{WHISPER_SESSION_PREVIEW} {{
  font-size: 12px;
  font-weight: 400;
  line-height: 16px;
}}
.{WHISPER_SESSION_TIME} {{
  font-size: 11px;
  font-weight: 400;
  line-height: 16px;
  font-feature-settings: 'tnum';
}}
button.{WHISPER_SESSION_MENU_BTN} {{
  min-width: 28px;
  min-height: 28px;
  padding: 0;
  border-radius: var(--bilinux-radius-md);
  color: color-mix(in srgb, var(--window-fg-color) 65%, transparent);
}}
.{WHISPER_SESSION_LIST} > .bilinux-vlist-row:hover button.{WHISPER_SESSION_MENU_BTN},
listview.{WHISPER_SESSION_LIST} > row:hover button.{WHISPER_SESSION_MENU_BTN},
.{WHISPER_SESSION_LIST} > .bilinux-vlist-row:focus-within button.{WHISPER_SESSION_MENU_BTN},
listview.{WHISPER_SESSION_LIST} > row:focus-within button.{WHISPER_SESSION_MENU_BTN},
button.{WHISPER_SESSION_MENU_BTN}:hover,
button.{WHISPER_SESSION_MENU_BTN}:focus:focus-visible {{
  color: var(--window-fg-color);
}}
.{WHISPER_BIZ_DOT} {{
  min-width: 8px;
  min-height: 8px;
  border-radius: var(--bilinux-radius-pill);
  background-color: var(--error-bg-color);
}}
.{WHISPER_PIN_TAG} {{
  font-size: 10px;
  font-weight: 600;
  min-height: 16px;
  padding: 0 4px;
  border-radius: var(--bilinux-radius-xs);
  background-color: var(--bilinux-accent-tint);
  color: var(--accent-color);
}}
.{WHISPER_CHAT_HEADER} {{
  min-height: 36px;
  padding: 6px 12px;
  border: 0;
  background-color: var(--window-bg-color);
}}
.{WHISPER_CHAT_TITLE} {{
  font-size: 15px;
  font-weight: 700;
  line-height: 20px;
  color: var(--window-fg-color);
}}
.{WHISPER_MSG_LIST} {{
  background: transparent;
  padding: 12px 16px 20px;
}}
listview.{WHISPER_MSG_LIST} > row {{
  padding: 0;
  margin: 0;
  background: transparent;
  border-radius: 0;
  box-shadow: none;
}}
.{WHISPER_MSG_ROW} {{
  padding: 4px 0;
}}
.{WHISPER_TIME_DIVIDER} {{
  font-size: 11px;
  font-weight: 400;
  line-height: 16px;
  padding: 6px 0 4px;
  font-feature-settings: 'tnum';
}}
.{WHISPER_BUBBLE} {{
  padding: 8px 12px;
  border-radius: var(--bilinux-radius-xl);
}}
.{WHISPER_BUBBLE_PEER} {{
  background-color: var(--card-bg-color);
  border: 0;
  color: var(--window-fg-color);
}}
.{WHISPER_BUBBLE_SELF} {{
  background-color: var(--bilinux-fill-select);
  border: 0;
  color: var(--window-fg-color);
}}
.{WHISPER_BUBBLE_TEXT} {{
  font-size: 14px;
  line-height: 22px;
  color: var(--window-fg-color);
}}
.{WHISPER_IMAGE_BOX} {{
  border-radius: var(--bilinux-radius-lg);
  background-color: var(--bilinux-fill-select);
}}
.{WHISPER_IMAGE_EXPIRED} {{
  padding: 10px 14px;
  border-radius: var(--bilinux-radius-lg);
  background-color: var(--bilinux-fill-hover);
  font-size: 13px;
}}
.{WHISPER_SHARE_CARD} {{
  padding: 10px 12px;
  border-radius: var(--bilinux-radius-xl);
  background-color: var(--card-bg-color);
  border: 0;
}}
.{WHISPER_SHARE_CARD}:hover {{
  background-color: var(--bilinux-fill-hover);
}}
.{WHISPER_SHARE_CARD}:active {{
  background-color: var(--bilinux-fill-press);
}}
.{WHISPER_SHARE_TITLE} {{
  font-size: 14px;
  font-weight: 600;
  line-height: 20px;
  color: var(--window-fg-color);
}}
.{WHISPER_SHARE_BADGE} {{
  font-size: 11px;
  font-weight: 600;
  min-height: 18px;
  padding: 0 6px;
  border-radius: var(--bilinux-radius-xs);
  background-color: var(--bilinux-fill-select);
  color: var(--window-fg-color);
}}
.{WHISPER_NOTIFY_CARD} {{
  padding: 12px 14px;
  border-radius: var(--bilinux-radius-xl);
  background-color: var(--card-bg-color);
  border: 0;
}}
.{WHISPER_NOTIFY_TITLE} {{
  font-size: 14px;
  font-weight: 700;
  line-height: 20px;
  color: var(--window-fg-color);
}}
button.{WHISPER_NOTIFY_LINK} {{
  min-height: 28px;
  min-width: 0;
  padding: 2px 10px;
  border: 0;
  border-radius: var(--bilinux-radius-pill);
  background-color: var(--bilinux-accent-tint);
  color: var(--accent-color);
  font-size: 12px;
  font-weight: 600;
  box-shadow: none;
}}
button.{WHISPER_NOTIFY_LINK}:hover {{
  background-color: var(--bilinux-fill-hover);
}}
.{WHISPER_SYSTEM_TIP}:not(label) {{
  color: color-mix(in srgb, currentColor var(--dim-opacity), transparent);
}}
.{WHISPER_SYSTEM_TIP} {{
  font-size: 12px;
  line-height: 18px;
  padding: 4px 12px;
}}
.{WHISPER_OLDER_BAR} {{
  min-height: 28px;
  padding: 4px 12px;
  font-size: 12px;
}}
.{WHISPER_COMPOSER} {{
  padding: 8px 16px 12px;
  border-top: 1px solid var(--bilinux-line);
  background-color: var(--window-bg-color);
}}
.{WHISPER_COMPOSER_READONLY} {{
  min-height: 36px;
  padding: 8px 12px;
  border-radius: var(--bilinux-radius-lg);
  background-color: var(--bilinux-fill-hover);
  font-size: 13px;
}}
.{WHISPER_COMPOSER_INPUT} {{
  background-color: var(--bilinux-fill-hover);
  border-radius: var(--bilinux-radius-lg);
  padding: 8px 10px;
}}
.{WHISPER_COMPOSER_INPUT}:focus-within {{
  box-shadow: inset 0 0 0 2px var(--bilinux-focus-ring);
}}
.{WHISPER_COMPOSER_INPUT} textview,
.{WHISPER_COMPOSER_INPUT} textview text {{
  background-color: transparent;
}}
.{WHISPER_COMPOSER_PLACEHOLDER} {{
  font-size: 14px;
}}
.{WHISPER_BYTE_COUNT} {{
  font-size: 12px;
  font-feature-settings: 'tnum';
  color: color-mix(in srgb, var(--window-fg-color) 60%, transparent);
}}
.{WHISPER_BYTE_COUNT}.{WHISPER_BYTE_OVER} {{
  color: var(--destructive-color);
  font-weight: 600;
}}"
    )
}

pub(crate) fn dynamics_css() -> String {
    format!(
        r".{DYN_UP_TITLE} {{ font-size: 15px; font-weight: 700; }}
.{UP_STRIP} {{
  background-color: var(--window-bg-color);
}}
scrolledwindow.{UP_STRIP_SCROLL} > undershoot.left {{
  min-width: 32px;
  background-image: linear-gradient(to left, transparent, var(--window-bg-color));
  background-color: transparent;
  border: none;
  box-shadow: none;
}}
scrolledwindow.{UP_STRIP_SCROLL} > undershoot.right {{
  min-width: 32px;
  background-image: linear-gradient(to right, transparent, var(--window-bg-color));
  background-color: transparent;
  border: none;
  box-shadow: none;
}}
button.{UP_SLOT} {{
  min-width: 0;
  min-height: 0;
  padding: 6px 4px 4px;
  border-radius: var(--bilinux-radius-lg);
  background-color: transparent;
  box-shadow: none;
  transition: background-color 140ms ease-in;
}}
button.{UP_SLOT}:hover {{
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}}
button.{UP_SLOT}:active {{
  background-color: var(--bilinux-fill-press);
  transition: none;
}}
button.{UP_SLOT}:checked {{ background-color: transparent; }}
button.{UP_SLOT}:checked:hover {{
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}}
button.{UP_SLOT}:checked:active {{
  background-color: var(--bilinux-fill-press);
  transition: none;
}}
.{UP_AVATAR_RING} {{
  padding: 2px;
  border: 2px solid transparent;
  border-radius: var(--bilinux-radius-pill);
}}
.{UP_SLOT} .{UP_ALL_AVATAR} avatar {{
  background-image: none;
  background-color: var(--bilinux-fill-select);
  color: var(--window-fg-color);
}}
button.{UP_SLOT}:checked .{UP_AVATAR_RING} {{ border-color: var(--window-fg-color); }}
.{UP_SLOT_NAME} {{
  font-size: 12px;
  font-weight: 400;
  line-height: 16px;
  color: color-mix(in srgb, var(--window-fg-color) 62%, transparent);
}}
button.{UP_SLOT}:checked .{UP_SLOT_NAME} {{ color: var(--window-fg-color); }}
.{UP_DOT} {{
  min-width: 10px;
  min-height: 10px;
  border-radius: var(--bilinux-radius-pill);
  background-color: var(--error-bg-color);
  box-shadow: 0 0 0 2px var(--window-bg-color);
}}
button.{DYN_NEW_BANNER} {{
  min-height: 32px;
  padding: 0 14px 0 10px;
  border: 0;
  border-radius: var(--bilinux-radius-pill);
  color: var(--window-fg-color);
  background-color: var(--bilinux-accent-tint);
  font-size: 13px;
  font-weight: 600;
  transition: background-color 140ms ease-in;
}}
button.{DYN_NEW_BANNER}:hover {{
  background-color: color-mix(in srgb, var(--accent-bg-color) 24%, transparent);
  transition: background-color 150ms ease-out;
}}
button.{DYN_NEW_BANNER}:active {{
  background-color: color-mix(in srgb, var(--accent-bg-color) 32%, transparent);
  transition: none;
}}
button.{DYN_NEW_BANNER} image {{ color: var(--accent-color); }}
.bilinux-feed-card.bilinux-dyn-card {{ padding: 0; }}
.bilinux-feed-card.bilinux-dyn-card .{DYN_CARD_BODY} {{ padding: 16px 16px 12px; }}
.bilinux-feed-card.bilinux-dyn-card.{DYN_CARD_NARROW} .{DYN_CARD_BODY} {{ padding: 12px 12px 10px; }}
.{DYN_AUTHOR_NAME} {{ font-size: 14px; font-weight: 600; line-height: 18px; }}
.{DYN_AUTHOR_TIME} {{ font-size: 12px; font-weight: 400; line-height: 15px; }}
.{DYN_TITLE} {{ font-size: 14px; font-weight: 600; line-height: 20px; }}
button.{DYN_TOPIC} {{
  min-height: 26px;
  min-width: 0;
  padding: 2px 10px;
  border: 0;
  border-radius: var(--bilinux-radius-pill);
  background-color: var(--bilinux-accent-tint);
  color: var(--accent-color);
  font-size: 12px;
  font-weight: 600;
  line-height: 16px;
  box-shadow: none;
  transition: none;
}}
button.{DYN_TOPIC} label,
button.{DYN_TOPIC} image {{
  color: var(--accent-color);
}}
button.{DYN_TOPIC}:hover {{
  background-color: color-mix(in srgb, var(--accent-color) 18%, transparent);
}}
button.{DYN_TOPIC}:active {{
  background-color: color-mix(in srgb, var(--accent-color) 26%, transparent);
}}
button.{DYN_TOPIC}:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}
.{DYN_BODY} {{ font-size: 14px; }}
.{DYN_DETAIL} {{ background-color: var(--window-bg-color); }}
.{DYN_DETAIL_TITLE} {{ font-size: 17px; font-weight: 700; line-height: 24px; }}
.{DYN_DETAIL_BODY} {{ font-size: 15px; }}
.{DYN_PICS_GRID} {{ border-radius: var(--bilinux-radius-lg); }}
.{DYN_PIC} {{ background-color: color-mix(in srgb, currentColor 8%, transparent); border-radius: var(--bilinux-radius-xs); }}
.{DYN_PIC_SINGLE} {{ border-radius: var(--bilinux-radius-lg); }}
paned.{DYN_PANED} > separator {{
  background-image: image(var(--bilinux-line));
  background-size: 1px 1px;
}}
.{DYN_FORWARD} {{
  background-color: var(--bilinux-fill-hover);
  border-radius: var(--bilinux-radius-lg);
  padding: 12px;
}}
.{DYN_DETAIL} .{DYN_FORWARD} {{ padding: 16px; }}
.{DYN_FORWARD_CLICKABLE}:hover {{ background-color: var(--bilinux-fill-select); }}
.{DYN_COMPACT} {{
  background-color: var(--bilinux-fill-hover);
  border-radius: var(--bilinux-radius-lg);
  padding: 8px;
}}
.{DYN_COMPACT}:hover {{ background-color: var(--bilinux-fill-select); }}
.{DYN_ACTION_BAR} {{
  border-top: 1px solid var(--bilinux-line);
  margin: 0;
  padding: 0;
}}
.{DYN_ACTION_BAR} button.{DYN_ACTION},
.{DYN_ACTION_BAR} .{DYN_ACTION_COMMENT} {{
  color: color-mix(in srgb, var(--card-fg-color) var(--dim-opacity), transparent);
}}
.{DYN_ACTION_BAR} button.{DYN_ACTION}.{INTERACT_DONE} {{
  color: var(--accent-color);
}}
.{DYN_ACTION_BAR} button.{DYN_ACTION} {{
  min-height: 40px;
  min-width: 0;
  margin: 0;
  border: 0;
  border-radius: 0;
  padding: 0 8px;
  box-shadow: none;
  font-weight: normal;
}}
.{DYN_ACTION_BAR} button.{DYN_ACTION}:hover {{
  background-color: var(--bilinux-fill-hover);
}}
.{DYN_ACTION_BAR} button.{DYN_ACTION}:active {{
  background-color: var(--bilinux-fill-press);
}}
.{DYN_ACTION_BAR} > box:first-child > button.{DYN_ACTION} {{
  border-bottom-left-radius: var(--bilinux-radius-2xl);
}}
.{DYN_ACTION_BAR} > box:last-child > button.{DYN_ACTION} {{
  border-bottom-right-radius: var(--bilinux-radius-2xl);
}}
.{DYN_ACTION_BAR} .{DYN_ACTION_COMMENT} {{
  min-height: 40px;
  margin: 0;
  border: 0;
  border-radius: 0;
  padding: 0 8px;
}}
.{DYN_ACTION_BAR} .{DYN_ACTION_COMMENT}:hover {{
  background-color: var(--bilinux-fill-hover);
}}
button.{DYN_ACTION_DETAIL} {{
  min-height: 36px;
  min-width: 0;
  border-radius: var(--bilinux-radius-pill);
  padding: 0 14px 0 12px;
  font-weight: normal;
  color: var(--window-fg-color);
}}
button.{DYN_ACTION_DETAIL}.{INTERACT_DONE},
button.{DYN_ACTION_DETAIL}.{INTERACT_DONE} label {{
  color: var(--accent-color);
}}
.{DYN_ACTION_COMMENT}.{DYN_ACTION_DETAIL} {{
  min-height: 36px;
  border-radius: var(--bilinux-radius-pill);
  padding: 0 14px 0 12px;
  color: var(--window-fg-color);
}}
.{DYN_MORE} {{ color: var(--accent-color); font-size: 14px; font-weight: 600; }}
.{DYN_LIVE_SIDEBAR} {{
  min-width: 0;
}}
.{DYN_LIVE_CARD} {{
  background-color: var(--card-bg-color);
  color: var(--card-fg-color);
  border-radius: var(--bilinux-radius-2xl);
  padding: 12px 8px 8px;
}}
.{DYN_LIVE_HEAD} {{
  padding: 0 8px 8px;
}}
.{DYN_LIVE_TITLE} {{
  font-size: 14px;
  font-weight: 700;
  line-height: 20px;
  color: var(--window-fg-color);
}}
.{DYN_LIVE_COUNT} {{
  font-size: 13px;
  font-weight: 400;
  line-height: 20px;
  font-feature-settings: 'tnum';
  color: color-mix(in srgb, var(--window-fg-color) 55%, transparent);
}}
button.{DYN_LIVE_ROW} {{
  min-width: 0;
  min-height: 52px;
  padding: 6px 8px;
  border-radius: var(--bilinux-radius-lg);
  background-color: transparent;
  box-shadow: none;
  transition: background-color 140ms ease-in;
}}
button.{DYN_LIVE_ROW}:hover {{
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}}
button.{DYN_LIVE_ROW}:active {{
  background-color: var(--bilinux-fill-press);
  transition: none;
}}
button.{DYN_LIVE_ROW}:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: -2px;
}}
.{DYN_LIVE_NAME} {{
  font-size: 13px;
  font-weight: 600;
  line-height: 18px;
  color: var(--window-fg-color);
}}
.{DYN_LIVE_SUB} {{
  font-size: 12px;
  font-weight: 400;
  line-height: 16px;
  color: color-mix(in srgb, var(--window-fg-color) 58%, transparent);
}}",
    )
}

pub(crate) fn discover_and_filter_css() -> String {
    format!(
        r".{FILTER_BAR} {{
  min-height: 44px;
  padding: 6px 8px;
  background-color: var(--window-bg-color);
  border: 0;
}}
.{FILTER_BAR_NARROW} {{
  min-height: 0;
}}
dropdown.{FILTER_DROP} > button {{
  min-height: 32px;
  padding: 0 8px 0 12px;
  border: 0;
  border-radius: var(--bilinux-radius-md);
  box-shadow: none;
  font-size: 14px;
  font-weight: 400;
  color: var(--window-fg-color);
  background-color: transparent;
  transition: background-color 140ms ease-in;
}}
dropdown.{FILTER_DROP} > button:disabled {{
  filter: none;
  color: color-mix(in srgb, var(--window-fg-color) var(--disabled-opacity), transparent);
}}
dropdown.{FILTER_DROP} > button image {{
  color: color-mix(in srgb, currentColor 55%, transparent);
}}
dropdown.{FILTER_DROP} > button:hover {{
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}}
dropdown.{FILTER_DROP} > button:active,
dropdown.{FILTER_DROP} > button:checked {{
  background-color: var(--bilinux-fill-press);
  transition: none;
}}
dropdown.{FILTER_DROP} > button:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}
dropdown.{FILTER_DROP}.{FILTER_SET} > button {{
  background-color: var(--bilinux-fill-select);
  font-weight: 600;
}}
dropdown.{FILTER_DROP}.{FILTER_SET} > button:hover,
dropdown.{FILTER_DROP}.{FILTER_SET} > button:active,
dropdown.{FILTER_DROP}.{FILTER_SET} > button:checked {{
  background-color: var(--bilinux-fill-press);
}}
.{WEEKLY_DROP} popover > contents {{
  min-width: 248px;
  padding: 6px;
  border-radius: var(--bilinux-radius-xl);
}}
.{WEEKLY_DROP} popover entry {{
  min-height: 34px;
  border-radius: var(--bilinux-radius-md);
  background-color: var(--bilinux-fill-select);
}}
.{WEEKLY_DROP} popover listview > row {{
  min-height: 34px;
  padding: 0 12px;
  border-radius: var(--bilinux-radius-sm);
}}
.{LIVE_FOLLOW} {{
  padding: 0 8px;
  background: transparent;
  box-shadow: none;
  border: 0;
}}
.{LIVE_FOLLOW_HEAD} {{
  min-height: 44px;
  padding-left: 12px;
}}
.{LIVE_FOLLOW_TITLE} {{ font-size: 15px; font-weight: 700; line-height: 20px; }}
.{LIVE_FOLLOW_COUNT} {{ font-size: 14px; font-weight: 400; line-height: 20px; color: color-mix(in srgb, currentColor 65%, transparent); }}
button.{LIVE_FOLLOW_BTN} {{
  min-height: 32px;
  padding: 0 12px;
  border-radius: var(--bilinux-radius-md);
  font-size: 14px;
  font-weight: 400;
  transition: background-color 140ms ease-in;
}}
button.{LIVE_FOLLOW_BTN}:hover {{
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}}
button.{LIVE_FOLLOW_BTN}:active {{
  background-color: var(--bilinux-fill-press);
  transition: none;
}}
button.{LIVE_SLOT} {{
  min-width: 0;
  min-height: 0;
  padding: 4px;
  border-radius: var(--bilinux-radius-lg);
  transition: background-color 140ms ease-in;
}}
button.{LIVE_SLOT}:hover {{
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}}
button.{LIVE_SLOT}:active {{
  background-color: var(--bilinux-fill-press);
  transition: none;
}}
.{LIVE_SLOT_NAME} {{ font-size: 12px; font-weight: 400; line-height: 16px; }}
.{LIVE_MORE_DOT} {{
  min-width: 56px;
  min-height: 56px;
  border-radius: var(--bilinux-radius-pill);
  background-color: var(--bilinux-fill-select);
}}
.{LIST_END} {{
  font-size: 14px;
  line-height: 22px;
  padding: 16px 0 24px;
  color: color-mix(in srgb, currentColor 65%, transparent);
}}
.{LIST_END_RESERVE},
listview.{LIST_END_RESERVE},
gridview.{LIST_END_RESERVE} {{
  padding-bottom: 54px;
}}
listview.{LIBRARY_LIST}.{LIST_END_RESERVE} {{
  padding-bottom: 62px;
}}
listview.{MSG_LIKE_LIST}.{LIST_END_RESERVE} {{
  padding-bottom: 66px;
}}
statuspage.{STATUS_PAGE} > scrolledwindow > viewport > box > clamp > box > .icon {{
  -gtk-icon-size: 64px;
}}
statuspage.{STATUS_PAGE} .title {{
  font-size: 17px;
  font-weight: 700;
  line-height: 24px;
}}
statuspage.{STATUS_PAGE} .description {{
  font-size: 14px;
  line-height: 22px;
}}
button.{STATUS_PILL} {{
  min-height: 40px;
  padding: 0 32px;
  border: 0;
  border-radius: var(--bilinux-radius-pill);
  box-shadow: none;
  color: var(--window-fg-color);
  background-color: var(--bilinux-fill-select);
  font-size: 14px;
  font-weight: 600;
  transition: background-color 140ms ease-in;
}}
button.{STATUS_PILL}:hover {{
  background-color: var(--bilinux-fill-press);
  transition: background-color 150ms ease-out;
}}
button.{STATUS_PILL}:active {{
  background-color: var(--bilinux-fill-strong);
  transition: none;
}}
button.{STATUS_PILL}:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}"
    )
}

// Text and fill share `--destructive-color` as the hue; fill is mixed
// paler. Selectors stay on bilinux-* / fav-delete-dialog (not logout).
const CSS: &str = "\
/* Avoid grouping the animated overlay thumb with a second outline node. */
@media (prefers-contrast: no-preference) {
  scrollbar.overlay-indicator:not(.hovering) slider {
    outline: none;
    box-shadow: none;
    border-color: transparent;
  }
}
button.suggested-action.bilinux-fav-play:disabled,
.bilinux-whisper-composer button.suggested-action.bilinux-reply-send:disabled {
  filter: none;
  opacity: 1;
  background-color: color-mix(in srgb, var(--accent-bg-color) var(--disabled-opacity), var(--window-bg-color));
  color: color-mix(in srgb, var(--accent-fg-color) var(--disabled-opacity), var(--window-bg-color));
}
label.dim-label,
label.dimmed,
image.dim-label,
image.dimmed {
  opacity: 1;
  color: color-mix(in srgb, currentColor var(--dim-opacity), transparent);
}
.bilinux-destructive-label,
button.bilinux-destructive-item,
button.bilinux-destructive-item label {
  --bilinux-destructive-color: var(--destructive-color);
  color: var(--bilinux-destructive-color);
}
button.bilinux-destructive-fill,
.fav-delete-dialog .response-area > button.destructive,
.fav-delete-dialog .response-area > button.destructive-action {
  --bilinux-destructive-color: var(--destructive-color);
  --bilinux-destructive-fill: color-mix(in srgb, var(--bilinux-destructive-color) 70%, var(--window-bg-color));
  background-color: var(--bilinux-destructive-fill);
  color: var(--window-bg-color);
}
.bilinux-mock-video {
  --bilinux-mock-video-bg: color-mix(in srgb, var(--window-fg-color) 12%, var(--window-bg-color));
  background-color: var(--bilinux-mock-video-bg);
}
.bilinux-mock-selected {
  --bilinux-mock-selected: var(--accent-color);
  outline: 2px solid var(--bilinux-mock-selected);
  outline-offset: -2px;
}
.bilinux-mock-panel {
  min-width: 80px;
  min-height: 80px;
}
.bilinux-mock-window {
  background-color: var(--window-bg-color);
}
/* Semantic radius scale shared by ordinary UI and OSD stylesheets. */
:root, window {
  --bilinux-radius-xs: 4px;
  --bilinux-radius-sm: 6px;
  --bilinux-radius-md: 8px;
  --bilinux-radius-lg: 10px;
  --bilinux-radius-xl: 12px;
  --bilinux-radius-2xl: 14px;
  --bilinux-radius-pill: 9999px;
}
/* Fixed-color exceptions here: dynamics over-media scrim and constant white/black QR tokens. */
:root, window {
  --bilinux-scrim-bar: rgb(0 0 0 / 0.65);
  --bilinux-qr-bg: #ffffff;
  --bilinux-qr-fg: #000000;
}
.bilinux-dyn-at {
  color: var(--accent-color);
}
.bilinux-dyn-pinned {
  color: var(--accent-color);
  border: 1px solid var(--accent-color);
  border-radius: var(--bilinux-radius-xs);
  padding: 0 4px;
}
.bilinux-dyn-nested label {
  font-size: 0.93em;
}
.bilinux-dyn-video-cover {
  border-radius: var(--bilinux-radius-lg);
}
.bilinux-dyn-badge {
  margin: 8px;
}
.bilinux-duration.bilinux-dyn-badge-live {
  background-color: var(--accent-bg-color);
  color: var(--accent-fg-color);
}
.bilinux-dyn-compact-cover {
  background-color: color-mix(in srgb, currentColor 8%, transparent);
  border-radius: var(--bilinux-radius-md);
}
.bilinux-dyn-tag {
  background-color: var(--bilinux-fill-select);
  border-radius: var(--bilinux-radius-xs);
  padding: 0 4px;
}
/* Comments (PiliPlus layout). */
listview.bilinux-reply-list > row {
  padding: 0;
  margin: 0;
  border-radius: 0;
}
overlay.bilinux-reply-overlay:focus {
  outline: none;
}
.bilinux-reply-name {
  font-size: 14px;
  font-weight: 600;
}
.bilinux-reply-meta {
  font-size: 12px;
}
.bilinux-reply-body {
  font-size: 14px;
  line-height: 22px;
}
/* Live Super Chat price tiers: fixed bilibili web colours; white text reads on all six in both themes. */
.bilinux-sc-tier-1 { --bilinux-sc-bg: #2A60B2; }
.bilinux-sc-tier-2 { --bilinux-sc-bg: #427D9E; }
.bilinux-sc-tier-3 { --bilinux-sc-bg: #E2B52B; }
.bilinux-sc-tier-4 { --bilinux-sc-bg: #E09443; }
.bilinux-sc-tier-5 { --bilinux-sc-bg: #E54D4D; }
.bilinux-sc-tier-6 { --bilinux-sc-bg: #AB1A32; }
.bilinux-sc-card,
.bilinux-sc-price {
  background-color: var(--bilinux-sc-bg);
}
.bilinux-sc-card,
.bilinux-sc-card label,
.bilinux-sc-price {
  color: #FFFFFF;
}
.bilinux-sc-card {
  --bilinux-sc-avatar-bg: rgb(255 255 255 / 0.22);
  border-radius: var(--bilinux-radius-md);
  box-shadow: 0 6px 18px -2px var(--card-shade-color), 0 2px 6px var(--card-shade-color);
}
.bilinux-sc-card avatar {
  background-color: var(--bilinux-sc-avatar-bg);
}
.bilinux-sc-price {
  min-height: 18px;
  border-radius: var(--bilinux-radius-xs);
  padding: 0 5px;
  font-size: 12px;
  font-weight: 700;
}
/* The two light tiers: a faint shadow keeps white text legible. */
.bilinux-sc-tier-3 label,
.bilinux-sc-tier-4 label,
label.bilinux-sc-tier-3,
label.bilinux-sc-tier-4 {
  text-shadow: 0 1px 1px rgba(0, 0, 0, 0.35);
}
/* No transitions anywhere in the strip or card: changing the tier class
   otherwise runs ~14 frames of CSS transition (Xvfb probe, 2026-11-25);
   a card change must cost one frame. The list's price chip too: a recycled
   row that changes tier would otherwise fade (user gtk.css `* { transition }`). */
.bilinux-sc-strip,
.bilinux-sc-strip *,
.bilinux-sc-card,
.bilinux-sc-card *,
.bilinux-sc-price {
  transition: none;
}
.bilinux-reply-up {
  background-color: var(--accent-bg-color);
  color: var(--accent-fg-color);
  font-size: 11px;
  font-weight: 600;
  min-height: 18px;
  padding: 0 6px;
  border-radius: var(--bilinux-radius-sm);
}
.bilinux-reply-top {
  background-color: var(--bilinux-accent-tint);
  color: var(--accent-color);
  font-size: 11px;
  font-weight: 600;
  min-height: 18px;
  padding: 0 6px;
  border-radius: var(--bilinux-radius-sm);
}
.bilinux-reply-preview {
  background-color: color-mix(in srgb, currentColor 6%, transparent);
  border-radius: var(--bilinux-radius-sm);
  padding: 6px 8px;
}
.bilinux-reply-footer {
  font-size: 12px;
}
button.bilinux-reply-toggle {
  /* Size comes from the widget's size request (reply_toggle::SIZE). */
  min-height: 0;
  min-width: 0;
  padding: 0;
  margin: 0;
  border: none;
  border-radius: var(--bilinux-radius-pill);
  box-shadow: none;
  outline-offset: 0;
  background-color: var(--bilinux-fill-select);
}
button.bilinux-reply-toggle:hover { background-color: var(--bilinux-fill-press); }
button.bilinux-reply-toggle:active { background-color: var(--bilinux-fill-strong); }
button.bilinux-reply-toggle label {
  font-size: 11px;
}
.bilinux-reply-highlight {
  background-color: color-mix(in srgb, var(--accent-color) 12%, transparent);
}
button.bilinux-reply-action {
  min-height: 28px;
  min-width: 28px;
  padding: 0 8px;
}
button.circular.bilinux-reply-action {
  padding: 0;
}
button.bilinux-reply-action label {
  font-size: 12px;
}
.bilinux-reply-input {
  background-color: var(--bilinux-fill-hover);
  border-radius: var(--bilinux-radius-lg);
  padding: 8px 10px;
}
.bilinux-reply-input.bilinux-reply-drop-active,
.bilinux-whisper-composer-input.bilinux-whisper-drop-active {
  background-color: var(--bilinux-accent-tint);
  box-shadow: inset 0 0 0 2px var(--accent-color);
  transition: none;
}
.bilinux-reply-input textview,
.bilinux-reply-input textview text {
  background-color: transparent;
}
menubutton.bilinux-reply-tool > button,
button.bilinux-reply-tool {
  min-height: 32px;
  min-width: 32px;
  padding: 0;
  border: 0;
  border-radius: var(--bilinux-radius-pill);
  background-color: transparent;
  box-shadow: none;
  transition: background-color 140ms ease-in;
}
menubutton.bilinux-reply-tool > button:hover,
button.bilinux-reply-tool:hover {
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}
menubutton.bilinux-reply-tool > button:active,
menubutton.bilinux-reply-tool > button:checked,
button.bilinux-reply-tool:active {
  background-color: var(--bilinux-fill-press);
  transition: none;
}
/* Composer thumbnails. The veil and the buttons sit on top of a photo,
   so (like the duration badge) they use fixed dark / white colours. */
.bilinux-reply-pic {
  border-radius: var(--bilinux-radius-sm);
  background-color: color-mix(in srgb, currentColor 8%, transparent);
}
.bilinux-reply-pic-veil {
  background-color: rgba(0, 0, 0, 0.4);
}
button.bilinux-reply-pic-button {
  color: #fff;
  min-height: 24px;
  min-width: 24px;
  padding: 2px;
}
button.bilinux-reply-pic-button.bilinux-reply-pic-remove {
  min-height: 16px;
  min-width: 16px;
  padding: 1px;
  border-radius: var(--bilinux-radius-pill);
  background-color: rgba(0, 0, 0, 0.6);
}
button.bilinux-reply-pic-remove image {
  -gtk-icon-size: 10px;
}
/* Detail / dynamics / comment interaction done state (accent only). */
button.bilinux-interact-done,
button.bilinux-interact-done label {
  color: var(--accent-color);
}
/* Image viewer backdrop: a fixed black like the video OSD (the one
   hardcoded-color exception); photos must not sit on a themed tint. */
.bilinux-image-viewer {
  background-color: #000;
}
.bilinux-live-ring {
  border: 2px solid var(--accent-color);
  border-radius: var(--bilinux-radius-pill);
  padding: 2px;
}
/* UP space page header & second top bar (`widgets/space_header.rs`,
   `pages/space.rs`). */
.bilinux-space-header {
  padding: 16px 32px 0 32px;
}
.bilinux-space-header.bilinux-space-header-narrow {
  padding: 12px 16px 0 16px;
}
.bilinux-space-banner {
  border-radius: var(--bilinux-radius-2xl);
}
.bilinux-space-avatar-ring {
  background-color: var(--window-bg-color);
  border-radius: var(--bilinux-radius-pill);
  padding: 4px;
}
.bilinux-space-name {
  font-size: 17px;
  font-weight: 700;
  line-height: 24px;
}
.bilinux-space-badge {
  font-size: 11px;
  font-weight: 600;
  min-height: 18px;
  border-radius: var(--bilinux-radius-pill);
  padding: 0 6px;
  font-feature-settings: \"tnum\";
}
.bilinux-space-vip {
  background-color: var(--accent-bg-color);
  color: var(--accent-fg-color);
}
button.bilinux-space-sign-toggle {
  min-height: 0;
  min-width: 0;
  padding: 0;
  color: var(--accent-color);
  font-size: 12px;
  font-weight: 600;
}
button.bilinux-space-follow {
  min-height: 36px;
  min-width: 52px;
  padding: 0 18px;
  border: 0;
  border-radius: var(--bilinux-radius-pill);
  box-shadow: none;
  font-size: 14px;
  font-weight: 600;
  transition: background-color 140ms ease-in;
}
button.bilinux-space-follow label {
  font-size: 14px;
  font-weight: 600;
}
button.bilinux-space-follow:not(.suggested-action) {
  background-color: var(--bilinux-fill-select);
  color: var(--window-fg-color);
}
button.bilinux-space-follow:not(.suggested-action):hover {
  background-color: var(--bilinux-fill-press);
  transition: background-color 150ms ease-out;
}
button.bilinux-space-follow:not(.suggested-action):active {
  background-color: var(--bilinux-fill-strong);
  transition: none;
}
button.bilinux-space-follow:focus:focus-visible {
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}
button.bilinux-space-whisper {
  min-width: 36px;
  min-height: 36px;
  padding: 0;
  border: 0;
  border-radius: var(--bilinux-radius-pill);
  background-color: var(--card-bg-color);
  background-image: none;
  box-shadow: none;
  color: var(--window-fg-color);
  -gtk-icon-size: 16px;
  transition: background-color 140ms ease-in;
}
button.bilinux-space-whisper:hover {
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}
button.bilinux-space-whisper:active {
  background-color: var(--bilinux-fill-press);
  transition: none;
}
button.bilinux-space-whisper:focus:focus-visible {
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}
separator.bilinux-space-stat-sep {
  min-width: 1px;
  min-height: 20px;
  margin: 0;
  padding: 0;
  background-color: var(--bilinux-line);
}
.bilinux-space-bar {
  padding: 6px 32px;
  margin-top: 12px;
}
.bilinux-space-bar.bilinux-space-bar-narrow {
  padding: 6px 12px;
  margin-top: 8px;
}
.bilinux-space-bar.bilinux-space-bar-stuck {
  border: 0;
}
.bilinux-chip-count {
  font-size: 12px;
  font-weight: 400;
  font-feature-settings: \"tnum\";
}
.bilinux-collection-tag {
  font-size: 11px;
  font-weight: 600;
  min-height: 18px;
  border-radius: var(--bilinux-radius-pill);
  padding: 0 6px;
  background-color: var(--accent-bg-color);
  color: var(--accent-fg-color);
}
.bilinux-collection-tag.bilinux-collection-tag-series {
  background-color: var(--bilinux-fill-select);
  color: var(--window-fg-color);
}
.bilinux-library-list {
  background: transparent;
  padding: 8px;
}
listview.bilinux-library-list > row {
  padding: 0;
  background: transparent;
  border-radius: var(--bilinux-radius-2xl);
}
.bilinux-library-row {
  min-height: 90px;
  padding: 8px;
  border-radius: var(--bilinux-radius-2xl);
}
.bilinux-library-list > .bilinux-vlist-row:not(.bilinux-history-slot):hover,
.bilinux-library-list > .bilinux-history-slot > .bilinux-library-row:hover,
listview.bilinux-library-list > row:hover .bilinux-library-row {
  background-color: var(--bilinux-fill-hover);
}
.bilinux-library-list > .bilinux-vlist-row:not(.bilinux-history-slot):active,
.bilinux-library-list > .bilinux-history-slot > .bilinux-library-row:active,
listview.bilinux-library-list > row:active .bilinux-library-row {
  background-color: var(--bilinux-fill-press);
}
.bilinux-library-list > .bilinux-vlist-row:not(.bilinux-history-slot):focus:focus-visible,
.bilinux-library-list > .bilinux-history-slot:focus:focus-visible > .bilinux-library-row,
listview.bilinux-library-list > row:focus:focus-visible .bilinux-library-row {
  box-shadow: inset 0 0 0 2px var(--bilinux-focus-ring);
}
.bilinux-library-row.bilinux-library-row-selected {
  background-color: var(--bilinux-accent-tint);
}
.bilinux-library-row.bilinux-library-row-invalid .bilinux-cover,
.bilinux-fav-card-invalid .bilinux-cover {
  opacity: 0.55;
}
.bilinux-library-row.bilinux-library-row-invalid .bilinux-library-title,
.bilinux-fav-card-invalid .bilinux-feed-title {
  color: color-mix(in srgb, currentColor 55%, transparent);
}
.bilinux-library-title {
  font-size: 14px;
  font-weight: 600;
  line-height: 1.4;
}
.bilinux-library-row.bilinux-library-row-invalid .bilinux-library-title {
  font-weight: 400;
}
button.bilinux-library-action,
menubutton.bilinux-library-action > button {
  min-width: 32px;
  min-height: 32px;
  padding: 0;
  border-radius: var(--bilinux-radius-md);
  color: color-mix(in srgb, var(--window-fg-color) 70%, transparent);
}
.bilinux-library-list > .bilinux-vlist-row:not(.bilinux-history-slot):hover button.bilinux-library-action,
.bilinux-library-list > .bilinux-history-slot > .bilinux-library-row:hover button.bilinux-library-action,
listview.bilinux-library-list > row:hover button.bilinux-library-action,
.bilinux-library-list > .bilinux-vlist-row:not(.bilinux-history-slot):focus-within button.bilinux-library-action,
.bilinux-library-list > .bilinux-history-slot > .bilinux-library-row:focus-within button.bilinux-library-action,
listview.bilinux-library-list > row:focus-within button.bilinux-library-action,
.bilinux-library-list > .bilinux-vlist-row:not(.bilinux-history-slot):hover menubutton.bilinux-library-action > button,
.bilinux-library-list > .bilinux-history-slot > .bilinux-library-row:hover menubutton.bilinux-library-action > button,
listview.bilinux-library-list > row:hover menubutton.bilinux-library-action > button,
.bilinux-library-list > .bilinux-vlist-row:not(.bilinux-history-slot):focus-within menubutton.bilinux-library-action > button,
.bilinux-library-list > .bilinux-history-slot > .bilinux-library-row:focus-within menubutton.bilinux-library-action > button,
listview.bilinux-library-list > row:focus-within menubutton.bilinux-library-action > button,
button.bilinux-library-action:hover,
button.bilinux-library-action:focus:focus-visible,
menubutton.bilinux-library-action > button:hover,
menubutton.bilinux-library-action > button:focus:focus-visible,
menubutton.bilinux-library-action > button:checked {
  color: var(--window-fg-color);
}
entry.bilinux-library-search {
  min-height: 34px;
  padding: 0 4px 0 10px;
  border-radius: var(--bilinux-radius-md);
  background-color: var(--bilinux-fill-select);
  box-shadow: none;
  font-size: 14px;
  font-weight: 400;
}
entry.bilinux-library-search image.left {
  margin-right: 8px;
  opacity: 0.65;
  -gtk-icon-size: 16px;
}
entry.bilinux-library-search button,
entry.bilinux-library-search image.right {
  min-width: 24px;
  min-height: 24px;
  padding: 0;
  border-radius: var(--bilinux-radius-pill);
}
entry.bilinux-library-search image.right {
  -gtk-icon-size: 16px;
  margin: 0;
  margin-left: 6px;
  margin-right: 1px;
  background: transparent;
  border: none;
  box-shadow: none;
  transition: background-color 140ms ease-in;
}
entry.bilinux-library-search image.right:dir(rtl) {
  margin-left: 1px;
  margin-right: 6px;
}
entry.bilinux-library-search image.right:hover {
  background-color: var(--bilinux-fill-hover);
  transition: background-color 150ms ease-out;
}
entry.bilinux-library-search image.right:active {
  background-color: var(--bilinux-fill-press);
  transition: none;
}
entry.bilinux-library-search:focus-within {
  box-shadow: inset 0 0 0 2px var(--bilinux-focus-ring);
  outline: none;
}
.bilinux-library-cover-wrap { border-radius: var(--bilinux-radius-lg); }
progressbar.bilinux-library-progress,
progressbar.bilinux-library-progress trough,
progressbar.bilinux-library-progress progress {
  min-height: 3px;
  border-radius: 0;
}
progressbar.bilinux-library-progress trough {
  background-color: var(--bilinux-fill-strong);
}
progressbar.bilinux-library-progress progress {
  background-color: var(--accent-bg-color);
}
.bilinux-library-type-badge { padding: 0 6px 0 4px; }
searchbar.bilinux-library-searchbar > revealer > box {
  min-height: 47px;
  background-color: var(--window-bg-color);
  border: 0;
}
banner.bilinux-library-banner > revealer > widget {
  background-color: var(--bilinux-accent-tint);
  color: var(--window-fg-color);
  border: 0;
}
.bilinux-library-chip-bar {
  min-height: 48px;
  border: 0;
}
listview.bilinux-library-list > header { padding: 0; }
.bilinux-library-section-header {
  padding: 16px 8px 4px;
  font-size: 15px;
  font-weight: 700;
}
.bilinux-library-section-first { padding-top: 8px; }
.bilinux-fav-header-title {
  font-size: 17px;
  font-weight: 700;
}
.bilinux-fav-batch-bar {
  padding: 6px 12px;
}
.bilinux-feed-card.bilinux-fav-card-selected {
  outline: 2px solid var(--accent-color);
  outline-offset: 4px;
}
.bilinux-fav-card-invalid .bilinux-feed-caption {
  color: color-mix(in srgb, currentColor calc(var(--dim-opacity) * 0.55), transparent);
}
.bilinux-fav-card-check {
  padding: 2px;
  border-radius: var(--bilinux-radius-md);
  background-color: color-mix(in srgb, var(--window-bg-color) 86%, transparent);
}
button.bilinux-fav-card-action {
  min-width: 28px;
  min-height: 28px;
  padding: 0;
  border-radius: var(--bilinux-radius-md);
  background-color: color-mix(in srgb, var(--window-bg-color) 82%, transparent);
  color: var(--window-fg-color);
}
button.bilinux-fav-card-action:hover {
  background-color: var(--window-bg-color);
}
.bilinux-fav-sidebar {
  background-color: var(--window-bg-color);
}
.bilinux-fav-sidebar-divider {
  min-width: 1px;
  background-color: var(--bilinux-line);
}
.bilinux-fav-sidebar-top {
  min-height: 44px;
  padding: 0;
  border: 0;
}
listview.bilinux-fav-sidebar-list {
  background: transparent;
  padding: 8px;
}
listview.bilinux-fav-sidebar-list > row {
  padding: 0;
  margin-bottom: 2px;
  background: transparent;
  border-radius: var(--bilinux-radius-xl);
  box-shadow: none;
}
.bilinux-fav-sidebar-row {
  min-height: 56px;
  padding: 6px 8px;
  border-radius: var(--bilinux-radius-xl);
  background: transparent;
}
listview.bilinux-fav-sidebar-list > row:hover .bilinux-fav-sidebar-row {
  background-color: var(--bilinux-fill-hover);
}
listview.bilinux-fav-sidebar-list > row:active .bilinux-fav-sidebar-row {
  background-color: var(--bilinux-fill-press);
}
listview.bilinux-fav-sidebar-list > row:focus:focus-visible .bilinux-fav-sidebar-row {
  box-shadow: inset 0 0 0 2px var(--bilinux-focus-ring);
}
.bilinux-fav-sidebar-row.bilinux-fav-sidebar-selected,
listview.bilinux-fav-sidebar-list > row:hover .bilinux-fav-sidebar-row.bilinux-fav-sidebar-selected {
  background-color: var(--bilinux-fill-select);
}
.bilinux-fav-sidebar-row.bilinux-library-row-invalid .bilinux-cover,
.bilinux-fav-sidebar-row.bilinux-library-row-invalid .bilinux-fav-sidebar-title {
  opacity: 0.55;
}
.bilinux-fav-sidebar-row.bilinux-library-row-invalid .bilinux-fav-sidebar-title {
  font-weight: 400;
}
.bilinux-fav-sidebar-title {
  font-size: 14px;
  font-weight: 600;
  line-height: 1.35;
  color: var(--window-fg-color);
}
button.bilinux-fav-sidebar-action,
menubutton.bilinux-fav-sidebar-action > button {
  min-width: 32px;
  min-height: 32px;
  padding: 0;
  border-radius: var(--bilinux-radius-md);
  color: color-mix(in srgb, var(--window-fg-color) 70%, transparent);
}
listview.bilinux-fav-sidebar-list > row:hover button.bilinux-fav-sidebar-action,
listview.bilinux-fav-sidebar-list > row:focus-within button.bilinux-fav-sidebar-action,
listview.bilinux-fav-sidebar-list > row:hover menubutton.bilinux-fav-sidebar-action > button,
listview.bilinux-fav-sidebar-list > row:focus-within menubutton.bilinux-fav-sidebar-action > button,
button.bilinux-fav-sidebar-action:hover,
button.bilinux-fav-sidebar-action:focus:focus-visible,
menubutton.bilinux-fav-sidebar-action > button:hover,
menubutton.bilinux-fav-sidebar-action > button:focus:focus-visible,
menubutton.bilinux-fav-sidebar-action > button:checked {
  color: var(--window-fg-color);
}
";

pub(crate) fn search_css() -> &'static str {
    r#"
flowboxchild.bilinux-search-word {
  min-height: 40px;
  padding: 0 4px 0 12px;
  border-radius: var(--bilinux-radius-md);
  background-color: transparent;
  transition: background-color 140ms ease-in;
}
flowboxchild.bilinux-search-word:hover {
  background-color: var(--bilinux-fill-press);
  transition: background-color 150ms ease-out;
}
flowboxchild.bilinux-search-word:active {
  background-color: var(--bilinux-fill-strong);
  transition: none;
}
button.bilinux-search-word-remove {
  min-width: 24px;
  min-height: 24px;
  padding: 0;
  border-radius: var(--bilinux-radius-pill);
}
button.bilinux-search-hot-row {
  min-height: 40px;
  padding: 0 12px 0 8px;
  border-radius: var(--bilinux-radius-md);
}
.bilinux-search-hot-rank {
  min-width: 20px;
  font-size: 14px;
  font-weight: 600;
  font-feature-settings: "tnum";
}
.bilinux-search-hot-top {
  color: var(--accent-color);
  font-weight: 700;
}
.bilinux-search-hot-word {
  font-size: 14px;
  font-weight: 400;
  color: var(--window-fg-color);
}
popover.bilinux-mention-popup > contents {
  padding: 6px;
  border-radius: var(--bilinux-radius-xl);
}
.bilinux-mention-row {
  min-height: 32px;
  padding: 0 12px;
  border-radius: var(--bilinux-radius-sm);
}
.bilinux-mention-row:hover { background-color: var(--bilinux-fill-hover); }
.bilinux-mention-row.bilinux-reply-highlight,
.bilinux-mention-row.bilinux-reply-highlight:hover {
  background-color: var(--bilinux-fill-select);
  box-shadow: inset 3px 0 0 0 var(--accent-bg-color);
}
.bilinux-feed-card.bilinux-user-card { padding: 12px 16px 12px 12px; }
.bilinux-feed-card.bilinux-up-card { padding: 12px; }
button.bilinux-up-video {
  min-width: 0;
  min-height: 0;
  padding: 4px;
  border-radius: var(--bilinux-radius-lg);
}
"#
}

pub(crate) fn account_css() -> String {
    format!(
        r".{QR_BOX} {{
  background-color: var(--bilinux-qr-bg);
  border-radius: var(--bilinux-radius-xl);
  box-shadow: none;
}}
.{QR_PLACEHOLDER} {{
  background-color: var(--bilinux-fill-select);
  border-radius: var(--bilinux-radius-xl);
}}
.{QR_COVER} {{
  background-color: color-mix(in srgb, var(--card-bg-color) 90%, transparent);
  border-radius: var(--bilinux-radius-xl);
  padding: 16px;
}}
.{QR_COVER_LABEL} {{
  font-size: 14px;
  font-weight: 700;
  color: var(--card-fg-color);
}}
.{QR_TITLE} {{
  font-size: 17px;
  font-weight: 700;
  color: var(--window-fg-color);
}}
.{QR_DESC} {{ font-size: 14px; }}
.{QR_FOOT} {{ font-size: 12px; }}
statuspage.{ACCOUNT_STATUS} > scrolledwindow > viewport > box > clamp > box > .icon {{
  opacity: 0.55;
}}
button.{ERROR_DETAILS_BTN} {{
  font-size: 14px;
  font-weight: 700;
  color: color-mix(in srgb, var(--window-fg-color) 62%, transparent);
}}
.{ERROR_CHEVRON} {{
  transition: transform 200ms ease-out;
}}
.{ERROR_CHEVRON}.{ERROR_CHEVRON_OPEN} {{
  transform: rotate(90deg);
}}
.{ERROR_RAW} {{
  font-family: monospace;
  font-size: 12px;
  padding: 8px 12px;
  border-radius: var(--bilinux-radius-sm);
  background-color: var(--bilinux-fill-select);
}}
.card.{ACCOUNT_CARD} {{
  border-radius: var(--bilinux-radius-2xl);
  padding: 8px;
}}
button.{ACCOUNT_ID_BTN} {{
  padding: 8px;
  border-radius: var(--bilinux-radius-lg);
}}
.{ACCOUNT_NAME} {{
  font-size: 20px;
  font-weight: 700;
}}
progressbar.{ACCOUNT_EXP_BAR},
progressbar.{ACCOUNT_EXP_BAR} trough,
progressbar.{ACCOUNT_EXP_BAR} progress {{
  min-height: 4px;
  border-radius: 2px;
}}
progressbar.{ACCOUNT_EXP_BAR} trough {{
  background-color: var(--bilinux-fill-strong);
}}
progressbar.{ACCOUNT_EXP_BAR} progress {{
  background-color: var(--accent-bg-color);
}}
separator.{ACCOUNT_VSEP} {{
  min-width: 1px;
  background-color: var(--bilinux-line);
  margin: 12px 0;
}}
separator.{ACCOUNT_HSEP} {{
  min-height: 1px;
  background-color: var(--bilinux-line);
  margin: 4px 8px;
}}
button.{ACCOUNT_STAT_BTN} {{
  min-width: 88px;
  min-height: 64px;
  padding: 4px;
  border-radius: var(--bilinux-radius-lg);
}}
.{ACCOUNT_STAT_NUM} {{
  font-size: 17px;
  font-weight: 700;
  font-feature-settings: 'tnum';
}}

button.{ACCOUNT_SHELF_LINK} {{
  min-height: 32px;
  padding: 0 6px 0 8px;
  margin-left: -8px;
  border-radius: var(--bilinux-radius-md);
  font-size: 15px;
  font-weight: 700;
}}
scrolledwindow.{ACCOUNT_SHELF_SCROLL} {{
  margin-left: -10px;
  margin-right: -10px;
}}
scrolledwindow.{ACCOUNT_SHELF_SCROLL} > undershoot.right {{
  min-width: 32px;
  background-image: linear-gradient(to right, transparent, var(--window-bg-color));
}}
scrolledwindow.{ACCOUNT_SHELF_SCROLL} > undershoot.left {{
  min-width: 0;
  background-image: none;
}}

.{OVERVIEW_TILE}:focus:focus-visible .bilinux-feed-card {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 6px;
}}"
    )
}

pub(crate) fn follow_season_css() -> String {
    format!(
        r"button.{ICON_BTN}:checked {{
  background-color: var(--bilinux-fill-select);
}}
button.{ICON_BTN}:checked:hover {{
  background-color: var(--bilinux-fill-press);
}}
button.{ICON_BTN}:disabled {{
  opacity: 0.5;
}}
scrolledwindow.{FOLLOW_CHIP_SCROLL} > undershoot.left {{
  min-width: 32px;
  background-image: linear-gradient(to left, transparent, var(--window-bg-color));
  background-color: transparent;
  border: none;
  box-shadow: none;
}}
scrolledwindow.{FOLLOW_CHIP_SCROLL} > undershoot.right {{
  min-width: 32px;
  background-image: linear-gradient(to right, transparent, var(--window-bg-color));
  background-color: transparent;
  border: none;
  box-shadow: none;
}}
scrolledwindow.{FOLLOW_CHIP_SCROLL}:disabled {{
  opacity: 0.5;
}}
.{USER_ROW} {{
  min-height: 48px;
  padding: 12px 8px;
  border-radius: var(--bilinux-radius-2xl);
}}
listview.{LIBRARY_LIST} > row:hover .{USER_ROW},
listview.{LIBRARY_LIST} > row .{USER_ROW}.{USER_ROW_MENU_OPEN} {{
  background-color: var(--bilinux-fill-hover);
}}
listview.{LIBRARY_LIST} > row:active .{USER_ROW} {{
  background-color: var(--bilinux-fill-press);
}}
listview.{LIBRARY_LIST} > row:focus:focus-visible .{USER_ROW} {{
  box-shadow: inset 0 0 0 2px var(--bilinux-focus-ring);
}}
.{USER_ROW_NAME} {{
  font-size: 14px;
  font-weight: 600;
  line-height: 20px;
}}
.{USER_ROW_STAR} {{
  color: var(--accent-color);
}}
.{USER_ROW_GROUP_ICON} {{
  opacity: 0.7;
}}
menubutton.{LIBRARY_ACTION} > button:checked {{
  background-color: var(--bilinux-fill-press);
}}
.{FOLLOW_DIALOG_ERROR} {{
  color: var(--bilinux-destructive-color);
  font-size: 12px;
  font-weight: 400;
}}
row.{FOLLOW_DIALOG_ADD_ROW} {{
  min-height: 50px;
  font-size: 14px;
  font-weight: 600;
  color: var(--window-fg-color);
}}
button.{FOLLOW_DIALOG_TRASH} {{
  color: var(--bilinux-destructive-color);
}}
button.{CREATOR_BTN} {{
  min-height: 24px;
  padding: 0 6px 0 2px;
  border-radius: var(--bilinux-radius-pill);
  font-size: 12px;
  font-weight: 400;
  color: var(--window-fg-color);
}}
button.{CREATOR_BTN}:hover {{
  background-color: var(--bilinux-fill-hover);
}}
button.{CREATOR_BTN}:active {{
  background-color: var(--bilinux-fill-press);
}}"
    )
}

pub(crate) fn overlays_css() -> String {
    format!(
        r":root, window {{
  --bilinux-destructive-color: var(--destructive-color);
  --bilinux-destructive-fill: color-mix(in srgb, var(--destructive-color) 70%, var(--window-bg-color));
}}
button.{NEUTRAL_PILL} {{
  min-height: 32px;
  padding: 0 16px;
  border-radius: var(--bilinux-radius-pill);
  border: 0;
  box-shadow: none;
  background-image: none;
  font-size: 14px;
  font-weight: 600;
  color: var(--window-fg-color);
  background-color: var(--bilinux-fill-select);
  transition: background-color 140ms ease-in;
}}
button.{NEUTRAL_PILL}:hover {{
  background-color: var(--bilinux-fill-strong);
  transition: background-color 150ms ease-out;
}}
button.{NEUTRAL_PILL}:active {{
  background-color: var(--bilinux-fill-strong);
  transition: none;
}}
button.{NEUTRAL_PILL}:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}
button.{COIN_OPTION} {{
  min-height: 72px;
  padding: 10px 12px;
  border-radius: var(--bilinux-radius-xl);
  border: 0;
  background-color: var(--card-bg-color);
  background-image: none;
  color: var(--window-fg-color);
  box-shadow: 0 1px 3px 0 var(--card-shade-color);
  transition: background-color 140ms ease-in;
}}
button.{COIN_OPTION}:hover:not(:checked) {{
  background-color: color-mix(in srgb, var(--window-fg-color) 7%, var(--card-bg-color));
  transition: background-color 150ms ease-out;
}}
button.{COIN_OPTION}:active {{
  transition: none;
}}
button.{COIN_OPTION}:checked {{
  background-color: var(--bilinux-accent-tint);
  box-shadow: inset 0 0 0 2px var(--accent-bg-color);
}}
button.{COIN_OPTION}:checked .{COIN_OPTION_ICON} {{
  color: var(--accent-color);
}}
button.{COIN_OPTION} .{COIN_OPTION_LABEL} {{
  font-size: 14px;
  font-weight: 600;
}}
button.{COIN_OPTION}:focus:focus-visible {{
  outline: 2px solid var(--bilinux-focus-ring);
  outline-offset: 2px;
}}
.{DIALOG_ERROR_ROW} {{
  color: var(--bilinux-destructive-color);
  font-size: 14px;
}}
list.{DIALOG_SINGLE_LIST} > row {{
  min-height: 50px;
}}
list.{DIALOG_SINGLE_LIST} > row:selected,
list.{DIALOG_SINGLE_LIST} > row:selected:hover {{
  background-color: var(--bilinux-fill-select);
  color: var(--window-fg-color);
}}
.{DIALOG_CHECK} {{
  color: var(--accent-color);
}}
.{FAV_SKELETON_CHECK} {{
  border-radius: var(--bilinux-radius-sm);
  background-color: var(--bilinux-fill-select);
}}
.{FAV_SKELETON_BAR} {{
  border-radius: var(--bilinux-radius-xs);
  background-color: var(--bilinux-fill-select);
}}
.{FAV_SKELETON_SUB} {{
  border-radius: var(--bilinux-radius-xs);
  background-color: var(--bilinux-fill-hover);
}}
label.{CONFIRM_WARN} {{
  font-size: 12px;
  line-height: 16px;
  margin-top: 4px;
}}
button.{DESTRUCTIVE_TEXT} {{
  color: var(--bilinux-destructive-color);
}}
.{REPOST_INPUT}:focus-within {{
  box-shadow: inset 0 0 0 2px var(--bilinux-focus-ring);
}}
label.{MENTION_GROUP} {{
  min-height: 24px;
  padding: 0 12px;
  font-size: 12px;
  font-weight: 600;
}}
.{MENTION_ROW} avatar:not(.image) {{
  background-image: none;
  background-color: var(--bilinux-fill-select);
  color: var(--window-fg-color);
  font-size: 12px;
  font-weight: 600;
}}
popover,
popover *:not(spinner) {{
  transition: none;
}}
tooltip.background,
.solid-csd popover,
frame,
.frame,
calendar,
popover.menu box.circular-buttons button.circular.image-button.model {{
  border: 0;
  box-shadow: none;
}}
floating-sheet > sheet,
bottom-sheet > sheet,
popover > contents,
popover.menu > contents {{
  border: 0;
  box-shadow: 0 2px 6px var(--card-shade-color), 0 6px 18px var(--card-shade-color);
}}
popover.menu > contents,
popover.{POPUP_MENU} > contents {{
  border-radius: var(--bilinux-radius-xl);
}}
popover.menu > contents > stack > box,
popover.menu > contents > scrolledwindow > viewport > stack > box,
popover.menu .{MENU_BODY} {{
  padding: 6px;
}}
popover.menu modelbutton.flat,
popover.menu .{MENU_ROW} {{
  font-size: inherit;
  font-weight: inherit;
  min-height: 34px;
  min-width: 160px;
  padding: 0 12px;
  border-radius: var(--bilinux-radius-sm);
  margin: 0;
  border: 0;
  box-shadow: none;
  background-color: transparent;
}}
popover.menu .{MENU_ROW}.{MENU_AVATAR_ROW} {{
  min-height: 32px;
  padding: 6px 12px 6px 6px;
}}
popover.menu .{MENU_ROW}.{MENU_AVATAR_ACTION_ROW} {{
  min-height: 44px;
}}
popover.menu modelbutton.flat:hover,
popover.menu modelbutton.flat:selected,
popover.menu modelbutton.flat:focus:focus-visible,
popover.menu .{MENU_ROW}:hover,
popover.menu .{MENU_ROW}:focus:focus-visible {{
  background-color: var(--bilinux-fill-hover);
}}
popover.menu modelbutton.flat:active,
popover.menu .{MENU_ROW}:active {{
  background-color: var(--bilinux-fill-press);
}}
popover.menu .{MENU_ROW} image {{ -gtk-icon-size: 16px; }}
popover.menu separator {{
  min-height: 1px;
  margin: 6px 0;
  background-color: var(--bilinux-line);
}}
popover.menu list separator {{
  margin: 0;
}}
row.combo popover.menu > contents {{
  min-width: 172px;
}}
row.combo popover.menu scrolledwindow > listview {{
  padding: 6px;
}}
row.combo popover.menu scrolledwindow > listview > row {{
  min-height: 34px;
  margin: 0;
  padding: 0 12px;
  border-radius: var(--bilinux-radius-sm);
}}
popover.{EMOTE_PICKER} > contents {{
  padding: 0;
  border-radius: var(--bilinux-radius-xl);
}}
.{EMOTE_GRID} {{
  padding: 8px;
}}
.{EMOTE_GRID} > flowboxchild {{
  padding: 0;
}}
button.{EMOTE_CELL} {{
  min-height: 0;
  min-width: 0;
  padding: 0;
  border-radius: var(--bilinux-radius-md);
  outline: none;
}}
button.{EMOTE_TEXT} {{
  min-height: 32px;
  min-width: 0;
  padding: 0 8px;
  border-radius: var(--bilinux-radius-md);
  outline: none;
}}
button.{EMOTE_TEXT} label {{
  font-size: 13px;
}}
button.{EMOTE_CELL}:hover,
button.{EMOTE_TEXT}:hover {{
  background-color: var(--bilinux-fill-hover);
}}
separator.{EMOTE_SEP} {{
  min-height: 1px;
  background-color: var(--bilinux-line);
}}
.{EMOTE_TABS} {{
  min-height: 40px;
  padding: 4px 8px;
}}
button.{EMOTE_TAB} {{
  min-height: 32px;
  min-width: 32px;
  padding: 0 5px;
  border-radius: var(--bilinux-radius-md);
  outline: none;
}}
button.{EMOTE_TAB}.{EMOTE_TAB_TEXT} {{
  padding: 0 12px;
}}
button.{EMOTE_TAB}:hover {{
  background-color: var(--bilinux-fill-hover);
}}
button.{EMOTE_TAB}:checked {{
  background-color: var(--bilinux-fill-select);
}}"
    )
}

/// Build a `MenuButton` backed by `menu` whose auto-created `PopoverMenu`
/// omits the speech-bubble arrow (`has_arrow = false`) and whose button
/// defaults to no dropdown arrow (`always_show_arrow = false`). Callers
/// configure icon/label, tooltip, and classes on the returned widget.
pub fn menu_button(menu: &impl IsA<gtk4::gio::MenuModel>) -> gtk4::MenuButton {
    let button = gtk4::MenuButton::builder()
        .menu_model(menu)
        .always_show_arrow(false)
        .build();
    if let Some(popover) = button.popover() {
        popover.set_has_arrow(false);
    }
    button
}

/// Disable the speech-bubble arrow on an `adw::ComboRow`'s internal popover,
/// right-align it beneath the dropdown chevron so it matches the clean
/// arrowless context-menu style (`PopoverMenu`), and hide the internal
/// scrollbar (`PolicyType::External` keeps scrolling active if constrained).
pub fn style_combo_row(row: &adw::ComboRow) {
    if let Some(popover) = find_descendant::<gtk4::Popover>(row.upcast_ref()) {
        popover.set_has_arrow(false);
        popover.set_halign(gtk4::Align::End);
        if let Some(scrolled) = find_descendant::<gtk4::ScrolledWindow>(popover.upcast_ref()) {
            scrolled.set_policy(gtk4::PolicyType::Never, gtk4::PolicyType::External);
        }
    }
}

fn find_descendant<T: IsA<gtk4::Widget>>(widget: &gtk4::Widget) -> Option<T> {
    if let Ok(found) = widget.clone().downcast::<T>() {
        return Some(found);
    }
    let mut child = widget.first_child();
    while let Some(w) = child {
        if let Some(found) = find_descendant::<T>(&w) {
            return Some(found);
        }
        child = w.next_sibling();
    }
    None
}

/// Restyle an Adwaita destructive response (or any labeled button) onto
/// the fill token. MessageDialog applies `destructive-action` (a
/// different hue); strip that class so the 70% mix is the only red.
pub fn mark_labeled_button_destructive(widget: &gtk4::Widget, label: &str) {
    if let Some(btn) = widget.downcast_ref::<gtk4::Button>()
        && button_text(btn).as_deref() == Some(label)
    {
        btn.remove_css_class("destructive-action");
        btn.add_css_class(DESTRUCTIVE_FILL);
        return;
    }
    let mut child = widget.first_child();
    while let Some(node) = child {
        mark_labeled_button_destructive(&node, label);
        child = node.next_sibling();
    }
}

/// Restyle an Adwaita destructive response onto the red text token (no red
/// fill), matching `--bilinux-destructive-color`.
pub fn mark_labeled_button_destructive_text(widget: &gtk4::Widget, label: &str) {
    if let Some(btn) = widget.downcast_ref::<gtk4::Button>()
        && button_text(btn).as_deref() == Some(label)
    {
        btn.remove_css_class("destructive-action");
        btn.remove_css_class(DESTRUCTIVE_FILL);
        btn.add_css_class(DESTRUCTIVE_TEXT);
        return;
    }
    let mut child = widget.first_child();
    while let Some(node) = child {
        mark_labeled_button_destructive_text(&node, label);
        child = node.next_sibling();
    }
}

fn button_text(btn: &gtk4::Button) -> Option<gtk4::glib::GString> {
    if let Some(text) = btn.label() {
        return Some(text);
    }
    let mut child = btn.first_child();
    while let Some(node) = child {
        if let Some(label) = node.downcast_ref::<gtk4::Label>() {
            return Some(label.label());
        }
        child = node.next_sibling();
    }
    None
}

/// A provider that logs CSS it cannot parse. bilinux ships every stylesheet,
/// so a parse error is a bug (tests assert there are none).
pub(crate) fn new_provider(layer: &'static str) -> gtk4::CssProvider {
    let provider = gtk4::CssProvider::new();
    provider.connect_parsing_error(move |_, section, error| {
        tracing::warn!(layer, at = %section.to_str(), error = %error, "CSS parsing error");
    });
    provider
}

// ---------------------------------------------------------------- palette

/// Generated by `scripts/dev/palette_audit.py restate` (do not hand-edit):
/// libadwaita's own rules for what the user gtk.css restyles. References
/// colours only, so with the colour layer removed it picks up gtk.css colours.
const WIDGET_STYLE_CSS: &str = include_str!("theme/widget-style.css");

/// Design-draft palette: `(libadwaita colour name, dark, light)`. Accent and
/// surfaces come from the design draft; status colours (destructive /
/// success / warning / error) and the shades, borders and backdrops the
/// draft does not give are libadwaita 1.10 defaults. Dialog uses the sidebar
/// dark / window light background so boxed-lists and cards step up one level;
/// popover uses the card background; thumbnail uses the window background.
const DESIGN_PALETTE: &[(&str, &str, &str)] = &[
    ("accent_bg_color", "#d0336c", "#d0336c"),
    ("accent_fg_color", "#ffffff", "#ffffff"),
    ("accent_color", "#f27aa6", "#c2306a"),
    ("destructive_bg_color", "#c01c28", "#e01b24"),
    ("destructive_fg_color", "white", "white"),
    (
        "destructive_color",
        "oklab(from @destructive_bg_color max(l, 0.85) a b)",
        "oklab(from @destructive_bg_color min(l, 0.5) a b)",
    ),
    ("success_bg_color", "#26a269", "#2ec27e"),
    ("success_fg_color", "white", "white"),
    (
        "success_color",
        "oklab(from @success_bg_color max(l, 0.85) a b)",
        "oklab(from @success_bg_color min(l, 0.5) a b)",
    ),
    ("warning_bg_color", "#cd9309", "#e5a50a"),
    ("warning_fg_color", "RGB(0 0 0 / 80%)", "RGB(0 0 0 / 80%)"),
    (
        "warning_color",
        "oklab(from @warning_bg_color max(l, 0.85) a b)",
        "oklab(from @warning_bg_color min(l, 0.5) a b)",
    ),
    ("error_bg_color", "#c01c28", "#e01b24"),
    ("error_fg_color", "white", "white"),
    (
        "error_color",
        "oklab(from @error_bg_color max(l, 0.85) a b)",
        "oklab(from @error_bg_color min(l, 0.5) a b)",
    ),
    ("window_bg_color", "#1e1e21", "#f4f4f6"),
    ("window_fg_color", "#f2f2f4", "#1f1f23"),
    ("view_bg_color", "#1e1e21", "#f4f4f6"),
    ("view_fg_color", "#f2f2f4", "#1f1f23"),
    ("headerbar_bg_color", "#2b2b2f", "#ffffff"),
    ("headerbar_fg_color", "#ffffff", "#1f1f23"),
    ("headerbar_border_color", "#ffffff", "#1f1f23"),
    (
        "headerbar_backdrop_color",
        "@window_bg_color",
        "@window_bg_color",
    ),
    (
        "headerbar_shade_color",
        "RGB(0 0 6 / 36%)",
        "RGB(0 0 6 / 12%)",
    ),
    (
        "headerbar_darker_shade_color",
        "RGB(0 0 12 / 90%)",
        "RGB(0 0 6 / 12%)",
    ),
    ("sidebar_bg_color", "#28282c", "#ebebee"),
    ("sidebar_fg_color", "#f2f2f4", "#1f1f23"),
    ("sidebar_backdrop_color", "#28282c", "#f2f2f4"),
    (
        "sidebar_border_color",
        "RGB(0 0 6 / 36%)",
        "RGB(0 0 6 / 7%)",
    ),
    ("sidebar_shade_color", "RGB(0 0 6 / 25%)", "RGB(0 0 6 / 7%)"),
    ("secondary_sidebar_bg_color", "#28282c", "#f3f3f5"),
    ("secondary_sidebar_fg_color", "#f2f2f4", "#1f1f23"),
    ("secondary_sidebar_backdrop_color", "#252529", "#f6f6fa"),
    (
        "secondary_sidebar_border_color",
        "RGB(0 0 6 / 36%)",
        "RGB(0 0 6 / 7%)",
    ),
    (
        "secondary_sidebar_shade_color",
        "RGB(0 0 6 / 25%)",
        "RGB(0 0 6 / 7%)",
    ),
    ("card_bg_color", "#2d2d31", "#ffffff"),
    ("card_fg_color", "#f2f2f4", "#1f1f23"),
    ("card_shade_color", "RGB(0 0 6 / 36%)", "RGB(0 0 6 / 7%)"),
    ("dialog_bg_color", "#28282c", "#f4f4f6"),
    ("dialog_fg_color", "#f2f2f4", "#1f1f23"),
    ("popover_bg_color", "#2d2d31", "#ffffff"),
    ("popover_fg_color", "#f2f2f4", "#1f1f23"),
    ("popover_shade_color", "RGB(0 0 6 / 25%)", "RGB(0 0 6 / 7%)"),
    ("thumbnail_bg_color", "#1e1e21", "#f4f4f6"),
    ("thumbnail_fg_color", "#f2f2f4", "#1f1f23"),
    ("shade_color", "RGB(0 0 6 / 25%)", "RGB(0 0 6 / 7%)"),
    ("scrollbar_outline_color", "RGB(0 0 12 / 95%)", "white"),
];

/// The design colour layer text for one scheme: `@define-color` for every
/// entry plus the matching `--*` variables on `:root` and `window` (the user
/// gtk.css sets `--accent-bg-color` / `--success-color` on `window`). Colours
/// only, no widget properties.
pub(crate) fn design_palette_css(dark: bool) -> String {
    let mut css = String::from(if dark {
        "/* bilinux design palette: dark */\n"
    } else {
        "/* bilinux design palette: light */\n"
    });
    for (name, dark_value, light_value) in DESIGN_PALETTE {
        let value = if dark { dark_value } else { light_value };
        css.push_str(&format!("@define-color {name} {value};\n"));
    }
    css.push_str(":root,\nwindow {\n");
    for (name, _, _) in DESIGN_PALETTE {
        css.push_str(&format!("  --{}: @{name};\n", name.replace('_', "-")));
    }
    css.push_str("}\n");
    css
}

/// Which palette-related providers a mode needs (design.md §2.1 table).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PaletteLayers {
    pub widget_style: bool,
    pub design_colors: bool,
}

pub fn layers_for(style: UiStyle, palette: PaletteMode) -> PaletteLayers {
    match (style, palette) {
        (UiStyle::Bilinux, PaletteMode::Design) => PaletteLayers {
            widget_style: true,
            design_colors: true,
        },
        (UiStyle::Bilinux, PaletteMode::System) => PaletteLayers {
            widget_style: true,
            design_colors: false,
        },
        // `palette` is kept but has no effect.
        (UiStyle::System, _) => PaletteLayers::default(),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LayerOp {
    AddWidgetStyle,
    RemoveWidgetStyle,
    AddDesignColors,
    RemoveDesignColors,
}

/// Provider changes from `current` to `target`; empty when equal, so
/// re-applying a mode never touches the display.
fn layer_ops(current: PaletteLayers, target: PaletteLayers) -> Vec<LayerOp> {
    let mut ops = Vec::new();
    match (current.widget_style, target.widget_style) {
        (false, true) => ops.push(LayerOp::AddWidgetStyle),
        (true, false) => ops.push(LayerOp::RemoveWidgetStyle),
        _ => {}
    }
    match (current.design_colors, target.design_colors) {
        (false, true) => ops.push(LayerOp::AddDesignColors),
        (true, false) => ops.push(LayerOp::RemoveDesignColors),
        _ => {}
    }
    ops
}

struct PaletteState {
    display: gtk4::gdk::Display,
    widget_style: gtk4::CssProvider,
    design_colors: gtk4::CssProvider,
    installed: PaletteLayers,
    /// Scheme of the text currently loaded into `design_colors`.
    colors_dark: Option<bool>,
    mode: (UiStyle, PaletteMode),
}

type AppearanceCallback = std::rc::Rc<dyn Fn()>;

thread_local! {
    static PALETTE: RefCell<Option<PaletteState>> = const { RefCell::new(None) };
    static APPEARANCE_SUBS: RefCell<Vec<(u64, AppearanceCallback)>> =
        const { RefCell::new(Vec::new()) };
    static NEXT_APPEARANCE_SUB: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

/// Subscribe to provider changes made by [`apply_appearance`] (style / palette
/// mode switches that do not flip `StyleManager::dark`). Must be paired with
/// [`unsubscribe_appearance`] on teardown / drop.
pub(crate) fn subscribe_appearance(cb: impl Fn() + 'static) -> u64 {
    let id = NEXT_APPEARANCE_SUB.with(|next| {
        let id = next.get();
        next.set(id.wrapping_add(1).max(1));
        id
    });
    APPEARANCE_SUBS.with(|subs| subs.borrow_mut().push((id, std::rc::Rc::new(cb))));
    id
}

/// Remove a subscription returned by [`subscribe_appearance`].
pub(crate) fn unsubscribe_appearance(id: u64) {
    APPEARANCE_SUBS.with(|subs| subs.borrow_mut().retain(|(sub_id, _)| *sub_id != id));
}

fn notify_appearance_subs() {
    let cbs: Vec<AppearanceCallback> = APPEARANCE_SUBS.with(|subs| {
        subs.borrow()
            .iter()
            .map(|(_, cb)| std::rc::Rc::clone(cb))
            .collect()
    });
    for cb in cbs {
        cb();
    }
}

/// Install / remove the widget-style and design colour providers for a mode.
/// Idempotent; a change restyles once and leaves no running frames. Main
/// thread only; a no-op without a display.
pub fn apply_appearance(style: UiStyle, palette: PaletteMode) {
    let target = layers_for(style, palette);
    let dark = adw::StyleManager::default().is_dark();
    let first = PALETTE.with(|cell| cell.borrow().is_none());
    if first {
        let Some(display) = gtk4::gdk::Display::default() else {
            return;
        };
        let widget_style = new_provider("widget-style");
        widget_style.load_from_string(WIDGET_STYLE_CSS);
        let state = PaletteState {
            display,
            widget_style,
            design_colors: new_provider("design-colors"),
            installed: PaletteLayers::default(),
            colors_dark: None,
            mode: (style, palette),
        };
        PALETTE.with(|cell| *cell.borrow_mut() = Some(state));
        // One-shot reload of the colour text when the system scheme flips.
        adw::StyleManager::default().connect_dark_notify(|manager| {
            sync_design_colors(manager.is_dark());
        });
    }
    let changed = PALETTE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(state) = guard.as_mut() else {
            return false;
        };
        state.mode = (style, palette);
        let mut changed = false;
        if target.design_colors && state.colors_dark != Some(dark) {
            state
                .design_colors
                .load_from_string(&design_palette_css(dark));
            state.colors_dark = Some(dark);
            changed = true;
        }
        let ops = layer_ops(state.installed, target);
        if !ops.is_empty() {
            changed = true;
        }
        for op in ops {
            match op {
                LayerOp::AddWidgetStyle => gtk4::style_context_add_provider_for_display(
                    &state.display,
                    &state.widget_style,
                    PALETTE_STYLE_PRIORITY,
                ),
                LayerOp::RemoveWidgetStyle => gtk4::style_context_remove_provider_for_display(
                    &state.display,
                    &state.widget_style,
                ),
                LayerOp::AddDesignColors => gtk4::style_context_add_provider_for_display(
                    &state.display,
                    &state.design_colors,
                    PALETTE_STYLE_PRIORITY,
                ),
                LayerOp::RemoveDesignColors => gtk4::style_context_remove_provider_for_display(
                    &state.display,
                    &state.design_colors,
                ),
            }
        }
        state.installed = target;
        changed
    });
    if changed {
        notify_appearance_subs();
    }
}

/// Dark / light flip: reload the colour text only if the layer is on; an
/// uninstalled layer is reloaded when it is next installed.
fn sync_design_colors(dark: bool) {
    PALETTE.with(|cell| {
        let mut guard = cell.borrow_mut();
        let Some(state) = guard.as_mut() else {
            return;
        };
        if !state.installed.design_colors {
            return;
        }
        if state.colors_dark != Some(dark) {
            state
                .design_colors
                .load_from_string(&design_palette_css(dark));
            state.colors_dark = Some(dark);
        }
    });
}

/// The mode last passed to [`apply_appearance`] (defaults before startup).
pub fn current_appearance() -> (UiStyle, PaletteMode) {
    PALETTE.with(|cell| {
        cell.borrow()
            .as_ref()
            .map(|state| state.mode)
            .unwrap_or_default()
    })
}

fn adw_color_scheme(scheme: ColorScheme) -> adw::ColorScheme {
    match scheme {
        ColorScheme::System => adw::ColorScheme::Default,
        ColorScheme::Light => adw::ColorScheme::ForceLight,
        ColorScheme::Dark => adw::ColorScheme::ForceDark,
    }
}

fn color_scheme_from_adw(scheme: adw::ColorScheme) -> ColorScheme {
    match scheme {
        adw::ColorScheme::ForceLight => ColorScheme::Light,
        adw::ColorScheme::ForceDark => ColorScheme::Dark,
        _ => ColorScheme::System,
    }
}

/// Apply the app-wide light / dark preference via `adw::StyleManager`.
/// Idempotent; a no-op without a display.
pub fn apply_color_scheme(scheme: ColorScheme) {
    if gtk4::gdk::Display::default().is_none() {
        return;
    }
    let target = adw_color_scheme(scheme);
    let manager = adw::StyleManager::default();
    if manager.color_scheme() != target {
        manager.set_color_scheme(target);
    }
}

/// Current app-wide color scheme (`ColorScheme::System` without a display).
pub fn current_color_scheme() -> ColorScheme {
    if gtk4::gdk::Display::default().is_none() {
        return ColorScheme::default();
    }
    color_scheme_from_adw(adw::StyleManager::default().color_scheme())
}

/// Startup: apply `appearance.json` before the first window is built, so no
/// frame is painted in the gtk.css palette or wrong color scheme first.
pub fn apply_saved_appearance() {
    let loaded = crate::appearance::load_report(&crate::appearance::settings_path());
    tracing::debug!(
        source = ?loaded.source,
        color_scheme = ?loaded.settings.color_scheme,
        style = ?loaded.settings.style,
        palette = ?loaded.settings.palette,
        "appearance"
    );
    apply_color_scheme(loaded.settings.color_scheme);
    apply_appearance(loaded.settings.style, loaded.settings.palette);
}

// ---------------------------------------------------------------- card shadows

/// One feed-card shadow layer (`x y blur spread colour`, CSS box-shadow
/// semantics). Drawn in `FeedCard::snapshot`, not CSS: hover / press
/// interpolate between the three sets. Black / white translucent, so the
/// same under every palette mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ShadowLayer {
    pub inset: bool,
    pub dx: f32,
    pub dy: f32,
    pub blur: f32,
    pub spread: f32,
    pub rgb: [f32; 3],
    pub alpha: f32,
}

/// Rest / hover / pressed shadow sets of one scheme. The three sets have the
/// same layers in the same order (interpolated element-wise), listed top
/// layer first like CSS `box-shadow`.
#[derive(Debug)]
pub struct CardShadows {
    pub rest: &'static [ShadowLayer],
    pub hover: &'static [ShadowLayer],
    pub pressed: &'static [ShadowLayer],
}

const BLACK: [f32; 3] = [0.0, 0.0, 0.0];
/// `rgb(0 0 6)`: the light-scheme shadow tint.
const INK: [f32; 3] = [0.0, 0.0, 6.0 / 255.0];

const fn layer(
    inset: bool,
    dy: f32,
    blur: f32,
    spread: f32,
    rgb: [f32; 3],
    alpha: f32,
) -> ShadowLayer {
    ShadowLayer {
        inset,
        dx: 0.0,
        dy,
        blur,
        spread,
        rgb,
        alpha,
    }
}

pub const CARD_SHADOWS_DARK: CardShadows = CardShadows {
    rest: &[
        layer(false, 1.0, 4.0, 0.0, BLACK, 0.14),
        layer(false, 4.0, 12.0, 0.0, BLACK, 0.10),
    ],
    hover: &[
        layer(false, 4.0, 10.0, 0.0, BLACK, 0.22),
        layer(false, 12.0, 28.0, 0.0, BLACK, 0.24),
    ],
    pressed: &[
        layer(false, 1.0, 3.0, 0.0, BLACK, 0.18),
        layer(false, 2.0, 8.0, 0.0, BLACK, 0.14),
    ],
};

pub const CARD_SHADOWS_LIGHT: CardShadows = CardShadows {
    rest: &[
        layer(false, 1.0, 3.0, 0.0, INK, 0.04),
        layer(false, 2.0, 8.0, 0.0, INK, 0.04),
    ],
    hover: &[
        layer(false, 4.0, 8.0, 0.0, INK, 0.07),
        layer(false, 12.0, 24.0, 0.0, INK, 0.10),
    ],
    pressed: &[
        layer(false, 1.0, 2.0, 0.0, INK, 0.06),
        layer(false, 2.0, 6.0, 0.0, INK, 0.05),
    ],
};

/// Shadow sets for the current scheme (`adw::StyleManager::is_dark()`).
pub fn card_shadows(dark: bool) -> &'static CardShadows {
    if dark {
        &CARD_SHADOWS_DARK
    } else {
        &CARD_SHADOWS_LIGHT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn up_all_avatar_uses_flat_neutral_fill() {
        let css = dynamics_css();
        let selector = format!(".{UP_SLOT} .{UP_ALL_AVATAR} avatar {{");
        let block = css.split_once(&selector).expect("all avatar rule").1;
        let block = block.split_once('}').expect("closed rule").0;
        for declaration in [
            "background-image: none;",
            "background-color: var(--bilinux-fill-select);",
            "color: var(--window-fg-color);",
        ] {
            assert!(
                block.contains(declaration),
                "missing `{declaration}` in {UP_ALL_AVATAR} rule:\n{block}"
            );
        }
    }

    #[test]
    fn up_strip_scroll_fades_both_edges_without_hard_lines() {
        let css = dynamics_css();
        for edge in ["left", "right"] {
            let selector = format!("scrolledwindow.{UP_STRIP_SCROLL} > undershoot.{edge} {{");
            let block = css.split_once(&selector).expect("edge fade rule").1;
            let block = block.split_once('}').expect("closed rule").0;
            for declaration in [
                "min-width: 32px;".to_owned(),
                format!(
                    "background-image: linear-gradient(to {edge}, transparent, var(--window-bg-color));"
                ),
                "background-color: transparent;".to_owned(),
                "border: none;".to_owned(),
                "box-shadow: none;".to_owned(),
            ] {
                assert!(
                    block.contains(&declaration),
                    "missing {declaration} on {edge}"
                );
            }
            assert_theme_colors_only(&selector, block);
        }
    }

    fn assert_theme_colors_only(layer: &str, css: &str) {
        let lower = css.to_ascii_lowercase();
        for forbidden in ["#", "rgb(", "rgba(", "hsl(", "hsla(", "@define-color"] {
            assert!(
                !lower.contains(forbidden),
                "unexpected hardcoded color token {forbidden:?} in {layer}"
            );
        }
    }

    #[test]
    fn radius_tokens_are_defined_and_valid() {
        for (name, value) in [
            ("--bilinux-radius-xs", "4px"),
            ("--bilinux-radius-sm", "6px"),
            ("--bilinux-radius-md", "8px"),
            ("--bilinux-radius-lg", "10px"),
            ("--bilinux-radius-xl", "12px"),
            ("--bilinux-radius-2xl", "14px"),
            ("--bilinux-radius-pill", "9999px"),
        ] {
            let decl = format!("{name}: {value};");
            assert!(CSS.contains(&decl), "missing radius token {decl}");
        }
    }

    #[test]
    fn derived_tokens_use_theme_vars_only() {
        let tokens = [
            ("line", 10, 12),
            ("fill-hover", 7, 6),
            ("fill-press", 13, 12),
            ("fill-select", 10, 9),
            ("fill-strong", 20, 18),
            ("accent-tint", 18, 12),
            ("rail-active-bg", 24, 18),
            ("focus-ring", 70, 70),
            ("scroll-thumb", 28, 30),
            ("avatar-ring-hover", 42, 35),
            ("avatar-ring-press", 55, 48),
        ];
        for dark in [true, false] {
            let css = derived_tokens_css(dark);
            assert_theme_colors_only("derived_tokens_css", css);
            let root_block = css.split_once('{').unwrap().1.split_once('}').unwrap().0;
            let declarations: Vec<_> = root_block
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
                .collect();
            assert_eq!(declarations.len(), tokens.len());
            for (name, dark_percent, light_percent) in tokens {
                let color = if matches!(name, "accent-tint" | "rail-active-bg" | "focus-ring") {
                    "--accent-bg-color"
                } else {
                    "--window-fg-color"
                };
                let percent = if dark { dark_percent } else { light_percent };
                assert!(declarations.contains(&format!(
                    "--bilinux-{name}: color-mix(in srgb, var({color}) {percent}%, transparent);"
                ).as_str()));
            }
            if dark {
                assert!(css.contains(&format!(
                    ".{ARTICLE_FORMULA_INVERT} {{\n  filter: invert(1) brightness(0.95);\n}}"
                )));
                assert!(css.contains(&format!(
                    ".{ARTICLE_FORMULA_COLORED} {{\n  background-color: var(--card-bg-color);\n}}"
                )));
            } else {
                assert!(css.contains(&format!(
                    ".{ARTICLE_FORMULA_INVERT} {{\n  filter: none;\n}}"
                )));
                assert!(css.contains(&format!(
                    ".{ARTICLE_FORMULA_COLORED} {{\n  background-color: transparent;\n}}"
                )));
            }
        }
        let shell_css = shell_chrome_css();
        assert_theme_colors_only("shell_chrome_css", &shell_css);
        assert!(shell_css.contains("--bilinux-shell-radius: var(--bilinux-radius-2xl);"));
        assert!(shell_css.contains(&format!(".{PAGE_SURFACE} {{")));
        assert!(shell_css.contains(&format!(".{PLAYER_SURFACE} {{")));
        assert!(shell_css.contains(&format!(
            ".{PLAYER_SURFACE}.{PLAYER_SURFACE_FULLSCREEN} {{\n  border-width: 0;\n}}"
        )));
        for class in [
            PAGE_TOOLBAR,
            PAGE_HEADER,
            PAGE_SURFACE,
            PLAYER_SURFACE,
            PLAYER_TABS,
        ] {
            assert!(shell_css.contains(&format!(".{class}")));
        }
        assert!(shell_css.contains("background-color: var(--window-bg-color);"));
        assert!(shell_css.contains("border-top-left-radius: var(--bilinux-surface-tl-r, 0px);"));
        assert!(shell_css.contains("border-radius: 0;"));
        let splitter = shell_css
            .split_once(&format!(".{PLAYER_TABS_SPLITTER} {{"))
            .unwrap()
            .1
            .split_once('}')
            .unwrap()
            .0;
        assert!(splitter.contains("background: transparent;"));
    }

    #[test]
    fn composer_bars_share_the_window_canvas_and_input_fill() {
        let detail = detail_live_css();
        let messages = messages_css();
        for (css, class) in [(&detail, REPLY_COMPOSER), (&messages, WHISPER_COMPOSER)] {
            let rule = css
                .split_once(&format!(".{class} {{"))
                .unwrap()
                .1
                .split_once('}')
                .unwrap()
                .0;
            assert!(rule.contains("background-color: var(--window-bg-color);"));
            assert!(rule.contains("border-top: 1px solid var(--bilinux-line);"));
        }
        for (css, class) in [
            (CSS, REPLY_INPUT),
            (messages.as_str(), WHISPER_COMPOSER_INPUT),
        ] {
            let rule = css
                .split_once(&format!(".{class} {{"))
                .unwrap()
                .1
                .split_once('}')
                .unwrap()
                .0;
            assert!(rule.contains("background-color: var(--bilinux-fill-hover);"));
        }
        let expanded = detail
            .split_once(&format!(".{REPLY_COMPOSER}.{REPLY_COMPOSER_EXPANDED} {{"))
            .unwrap()
            .1
            .split_once('}')
            .unwrap()
            .0;
        assert!(!expanded.contains("background"));
    }

    #[test]
    fn detail_tags_are_compact_rounded_rectangles() {
        let rules = detail_live_css();
        let tag = rules
            .split_once(&format!("button.{DETAIL_TAG} {{"))
            .unwrap()
            .1
            .split_once('}')
            .unwrap()
            .0;
        for value in [
            "min-height: 28px;",
            "padding: 0 10px;",
            "border-radius: var(--bilinux-radius-sm);",
        ] {
            assert!(tag.contains(value));
        }
    }

    #[test]
    fn scroll_feedback_only_keeps_horizontal_fades() {
        let css = shell_chrome_css();
        let feedback = css
            .split_once("scrolledwindow > overshoot.top")
            .unwrap()
            .1
            .split_once('}')
            .unwrap()
            .0;
        for edge in [
            "overshoot.bottom",
            "overshoot.left",
            "overshoot.right",
            "undershoot.top",
            "undershoot.bottom",
        ] {
            assert!(feedback.contains(&format!("scrolledwindow > {edge}")));
        }
        for declaration in [
            "background: none;",
            "background-image: none;",
            "box-shadow: none;",
            "border: none;",
        ] {
            assert!(feedback.contains(declaration));
        }
        for edge in ["left", "right"] {
            assert!(!css.contains(&format!("undershoot.{edge}")));
            for (rules, class) in [
                (dynamics_css(), UP_STRIP_SCROLL),
                (account_css(), ACCOUNT_SHELF_SCROLL),
                (follow_season_css(), FOLLOW_CHIP_SCROLL),
            ] {
                let selector = format!("scrolledwindow.{class} > undershoot.{edge}");
                let body = rules
                    .split_once(&selector)
                    .unwrap()
                    .1
                    .split_once('}')
                    .unwrap()
                    .0;
                if class == ACCOUNT_SHELF_SCROLL && edge == "left" {
                    assert!(body.contains("background-image: none;"));
                } else {
                    assert!(body.contains("linear-gradient"));
                }
            }
        }
    }

    #[test]
    fn card_shadow_sets_line_up() {
        for set in [&CARD_SHADOWS_DARK, &CARD_SHADOWS_LIGHT] {
            assert_eq!(set.rest.len(), set.hover.len());
            assert_eq!(set.rest.len(), set.pressed.len());
            for ((r, h), p) in set.rest.iter().zip(set.hover).zip(set.pressed) {
                assert_eq!(r.inset, h.inset);
                assert_eq!(r.inset, p.inset);
                assert_eq!(r.rgb, h.rgb);
                assert_eq!(r.rgb, p.rgb);
            }
            for layers in [set.rest, set.hover, set.pressed] {
                assert!(layers.iter().all(|l| !l.inset && l.spread == 0.0));
            }
        }
    }

    const MODES: [(UiStyle, PaletteMode); 4] = [
        (UiStyle::Bilinux, PaletteMode::Design),
        (UiStyle::Bilinux, PaletteMode::System),
        (UiStyle::System, PaletteMode::Design),
        (UiStyle::System, PaletteMode::System),
    ];

    fn run(mut layers: PaletteLayers, ops: &[LayerOp]) -> PaletteLayers {
        for op in ops {
            match op {
                LayerOp::AddWidgetStyle => {
                    assert!(!layers.widget_style, "double add");
                    layers.widget_style = true;
                }
                LayerOp::RemoveWidgetStyle => {
                    assert!(layers.widget_style, "remove of absent layer");
                    layers.widget_style = false;
                }
                LayerOp::AddDesignColors => {
                    assert!(!layers.design_colors, "double add");
                    layers.design_colors = true;
                }
                LayerOp::RemoveDesignColors => {
                    assert!(layers.design_colors, "remove of absent layer");
                    layers.design_colors = false;
                }
            }
        }
        layers
    }

    #[test]
    fn three_modes_map_to_layers() {
        let on = |w, c| PaletteLayers {
            widget_style: w,
            design_colors: c,
        };
        assert_eq!(
            layers_for(UiStyle::Bilinux, PaletteMode::Design),
            on(true, true)
        );
        assert_eq!(
            layers_for(UiStyle::Bilinux, PaletteMode::System),
            on(true, false)
        );
        assert_eq!(
            layers_for(UiStyle::System, PaletteMode::Design),
            on(false, false)
        );
        assert_eq!(
            layers_for(UiStyle::System, PaletteMode::System),
            on(false, false)
        );
    }

    #[test]
    fn transitions_are_idempotent_and_exact() {
        for from in MODES {
            for to in MODES {
                let current = layers_for(from.0, from.1);
                let target = layers_for(to.0, to.1);
                let ops = layer_ops(current, target);
                assert_eq!(run(current, &ops), target, "{from:?} -> {to:?}");
                // Applying the same mode again changes nothing.
                assert!(layer_ops(target, target).is_empty());
            }
        }
        assert!(layer_ops(PaletteLayers::default(), PaletteLayers::default()).is_empty());
    }

    #[test]
    fn design_palette_defines_colours_only() {
        for dark in [true, false] {
            let css = design_palette_css(dark);
            for (name, _, _) in DESIGN_PALETTE {
                assert!(css.contains(&format!("@define-color {name} ")), "{name}");
                let var = format!("--{}: @{name};", name.replace('_', "-"));
                assert!(css.contains(&var), "{var}");
            }
            // Every declaration in the rule block is a custom property.
            let block = css.split_once('{').map(|(_, b)| b).unwrap_or_default();
            for line in block.lines().map(str::trim) {
                assert!(
                    line.is_empty() || line == "}" || line.starts_with("--"),
                    "{line}"
                );
            }
        }
        assert!(design_palette_css(true).contains("@define-color window_bg_color #1e1e21;"));
        assert!(design_palette_css(false).contains("@define-color window_bg_color #f4f4f6;"));
        assert!(design_palette_css(true).contains("@define-color dialog_bg_color #28282c;"));
        assert!(design_palette_css(false).contains("@define-color dialog_bg_color #f4f4f6;"));
    }

    #[test]
    fn widget_style_is_generated_and_defines_no_colours() {
        assert!(WIDGET_STYLE_CSS.starts_with("/* GENERATED FILE"));
        assert!(!WIDGET_STYLE_CSS.contains("@define-color"));
        assert!(!WIDGET_STYLE_CSS.contains("prefers-color-scheme"));
    }

    fn parse_errors(css: &str) -> Vec<String> {
        let errors = std::rc::Rc::new(RefCell::new(Vec::new()));
        let provider = gtk4::CssProvider::new();
        {
            let errors = std::rc::Rc::clone(&errors);
            provider.connect_parsing_error(move |_, section, error| {
                errors
                    .borrow_mut()
                    .push(format!("{}: {error}", section.to_str()));
            });
        }
        provider.load_from_string(css);
        errors.take()
    }

    #[test]
    fn color_scheme_maps_to_adw_and_back() {
        for (scheme, adw_scheme) in [
            (ColorScheme::System, adw::ColorScheme::Default),
            (ColorScheme::Light, adw::ColorScheme::ForceLight),
            (ColorScheme::Dark, adw::ColorScheme::ForceDark),
        ] {
            assert_eq!(adw_color_scheme(scheme), adw_scheme);
            assert_eq!(color_scheme_from_adw(adw_scheme), scheme);
        }
        assert_eq!(
            color_scheme_from_adw(adw::ColorScheme::PreferLight),
            ColorScheme::System
        );
        assert_eq!(
            color_scheme_from_adw(adw::ColorScheme::PreferDark),
            ColorScheme::System
        );
    }

    // Run each GTK test in its own process so GTK stays on its initializing thread.
    #[test]
    #[ignore = "needs a display; run under Xvfb + GDK_BACKEND=x11 --test-threads=1"]
    fn palette_layers_parse_install_and_follow_dark() {
        gtk4::init().expect("display");
        adw::init().expect("adw");
        bundled_css_parses_without_errors();
        modes_install_and_follow_dark();
        derived_tokens_install_and_follow_dark();
        color_scheme_applies_and_reloads_layers();
        popover_reopen_after_color_scheme_switch_has_no_stale_text_color();
        menu_button_factory_disables_arrows();
        combo_row_helper_disables_arrow_and_aligns_end();
    }

    #[test]
    #[ignore = "requires a display"]
    fn borderless_surfaces_widget_checks() {
        use gtk4::{gdk, graphene};
        use std::{cell::Cell, rc::Rc};
        adw::init().unwrap();
        install();
        gtk4::Settings::default()
            .unwrap()
            .set_gtk_enable_animations(false);
        let root = gtk4::Box::new(gtk4::Orientation::Horizontal, 0);
        crate::widgets::page_chrome::apply_shell_side(&root, crate::layout_config::RailSide::Left);
        let rail =
            crate::widgets::rail::Rail::new_preview(&[], crate::layout_config::RailSide::Left);
        root.append(&rail);
        let column = gtk4::Box::new(gtk4::Orientation::Vertical, 16);
        column.set_margin_top(16);
        column.set_margin_start(16);
        column.set_hexpand(true);
        let list = gtk4::ListBox::builder()
            .css_classes(["boxed-list"])
            .height_request(64)
            .build();
        let card = gtk4::Box::builder()
            .css_classes(["card"])
            .height_request(64)
            .build();
        column.append(&list);
        column.append(&card);
        let tall = gtk4::Box::builder().height_request(1200).build();
        let scroll = gtk4::ScrolledWindow::builder()
            .child(&tall)
            .vexpand(true)
            .overlay_scrolling(false)
            .build();
        column.append(&scroll);
        let header = crate::widgets::page_chrome::header_bar();
        let toolbar = crate::widgets::page_chrome::page_toolbar(&header, &[], column.upcast_ref());
        root.append(&toolbar);
        let window = gtk4::Window::builder()
            .decorated(false)
            .default_width(640)
            .default_height(480)
            .child(&root)
            .build();
        window.present();
        settle(200);
        scroll.vadjustment().set_value(100.0);
        for (style, palette) in MODES {
            apply_appearance(style, palette);
            for scheme in [ColorScheme::Light, ColorScheme::Dark] {
                apply_color_scheme(scheme);
                settle(300);
                assert!(scroll.vadjustment().value() > 0.0);
                let (w, h) = (root.width() as f32, root.height() as f32);
                let snap = gtk4::Snapshot::new();
                gtk4::WidgetPaintable::new(Some(&root)).snapshot(&snap, w.into(), h.into());
                let texture = window.renderer().unwrap().render_texture(
                    snap.to_node().unwrap(),
                    Some(&graphene::Rect::new(0.0, 0.0, w, h)),
                );
                let mut dl = gdk::TextureDownloader::new(&texture);
                dl.set_format(gdk::MemoryFormat::R8g8b8a8);
                let (bytes, stride) = dl.download_bytes();
                let pixel = |x: usize, y: usize| {
                    let i = stride * y + 4 * x;
                    &bytes[i..i + 4]
                };
                // Sample the flat middle of each edge, away from rounded corners.
                let bg = pixel(88, 120);
                assert_eq!(pixel(100, 1), bg, "header background");
                assert_eq!(
                    pixel(80, 10),
                    bg,
                    "no vertical divider extending into headerbar"
                );
                for x in [1, 79, 81] {
                    assert_eq!(
                        pixel(x, 120),
                        bg,
                        "rail seam {style:?}/{palette:?}/{scheme:?}"
                    );
                }
                let divider = pixel(80, 120);
                assert_ne!(divider, bg, "continuous L-border left edge");
                let surface = toolbar.content().unwrap();
                let sbounds = surface.compute_bounds(&root).unwrap();
                let sy = sbounds.y() as usize;
                assert_eq!(sbounds.x(), 80.0);
                // Top-left tip of the 14 px rounded inner corner stays window bg (curved, not 90°).
                assert_eq!(pixel(80, sy), bg, "inner top-left corner must be rounded");
                // Flat top edge past the 14 px corner draws the same 1 px line.
                for x in [110, 160, root.width() as usize - 1] {
                    assert_eq!(pixel(x, sy), divider, "surface top L-border at x={x}");
                    assert_eq!(pixel(x, sy - 1), bg);
                    assert_eq!(pixel(x, sy + 1), bg);
                }
                for widget in [list.upcast_ref::<gtk4::Widget>(), card.upcast_ref()] {
                    let bounds = widget.compute_bounds(&root).unwrap();
                    let x = bounds.x() as usize;
                    let y = (bounds.y() + bounds.height() / 2.0) as usize;
                    assert_eq!(pixel(x - 1, y), bg, "unexpected outer shadow");
                    assert_eq!(pixel(x, y), pixel(x + 8, y), "unexpected inner border");
                    assert_ne!(pixel(x + 8, y), bg, "card needs a tonal fill");
                }
                let bounds = scroll.compute_bounds(&root).unwrap();
                for y in [bounds.y(), bounds.y() + bounds.height() - 1.0] {
                    assert_eq!(pixel(240, y as usize), bg, "scroll shadow");
                }
            }
        }
        settle(1200);
        let paints = Rc::new(Cell::new(0));
        let count = paints.clone();
        window
            .frame_clock()
            .unwrap()
            .connect_after_paint(move |_| count.set(count.get() + 1));
        settle(500);
        assert_eq!(paints.get(), 0, "idle scroller must not redraw");
        window.destroy();
    }

    fn combo_row_helper_disables_arrow_and_aligns_end() {
        let row = adw::ComboRow::builder()
            .title("示例")
            .model(&gtk4::StringList::new(&["甲", "乙"]))
            .build();
        style_combo_row(&row);
        let popover = find_descendant::<gtk4::Popover>(row.upcast_ref()).expect("ComboRow popover");
        assert!(!popover.has_arrow(), "ComboRow popover must disable arrow");
        assert_eq!(popover.halign(), gtk4::Align::End);
        let scrolled = find_descendant::<gtk4::ScrolledWindow>(popover.upcast_ref())
            .expect("ComboRow scrolled window");
        assert_eq!(
            scrolled.policy(),
            (gtk4::PolicyType::Never, gtk4::PolicyType::External)
        );
    }

    fn menu_button_factory_disables_arrows() {
        let menu = gtk4::gio::Menu::new();
        menu.append(Some("示例"), Some("app.sample"));
        let btn = menu_button(&menu);
        assert!(btn.menu_model().is_some());
        assert!(!btn.must_always_show_arrow());
        assert!(
            btn.popover().is_some_and(|p| !p.has_arrow()),
            "menu_button popover must disable speech-bubble arrow"
        );
    }

    fn bundled_css_parses_without_errors() {
        // The probe itself must see errors.
        assert!(!parse_errors("label { colour: red; }").is_empty());
        let palette_dark = design_palette_css(true);
        let palette_light = design_palette_css(false);
        let buttons = common_buttons_css();
        let shell_chrome = shell_chrome_css();
        let dynamics = dynamics_css();
        let article = article_css();
        let account = account_css();
        let follow_season = follow_season_css();
        let messages = messages_css();
        let detail_live = detail_live_css();
        let settings = settings_css();
        let overlays = overlays_css();
        for (name, css) in [
            ("tokens", CSS),
            ("common-buttons", buttons.as_str()),
            ("shell-chrome", shell_chrome.as_str()),
            ("discover-and-filter", discover_and_filter_css().as_str()),
            ("dynamics", dynamics.as_str()),
            ("article", article.as_str()),
            ("search", search_css()),
            ("account", account.as_str()),
            ("follow-season", follow_season.as_str()),
            ("messages", messages.as_str()),
            ("detail-live", detail_live.as_str()),
            ("settings", settings.as_str()),
            ("overlays", overlays.as_str()),
            ("derived-tokens-dark", derived_tokens_css(true)),
            ("derived-tokens-light", derived_tokens_css(false)),
            ("home", crate::pages::home::CSS),
            ("player", crate::pages::player::CSS),
            ("rail", crate::widgets::rail::CSS),
            ("widget-style", WIDGET_STYLE_CSS),
            ("palette-dark", palette_dark.as_str()),
            ("palette-light", palette_light.as_str()),
        ] {
            let errors = parse_errors(css);
            assert!(errors.is_empty(), "{name}: {errors:#?}");
        }
    }

    #[test]
    fn settings_css_uses_theme_colors_only() {
        let css = settings_css();
        assert_theme_colors_only("settings_css", &css);
        for class in [
            ABOUT_HERO,
            ABOUT_ICON,
            ABOUT_NAME,
            ABOUT_VERSION,
            SETTINGS_COLUMN,
            SETTINGS_SORT_BTN,
            SETTINGS_PILL_BTN,
            SETTINGS_ROW_VALUE,
            SETTINGS_MONO_ROW,
            SHORTCUT_KEYCAP,
            SHORTCUT_UNBOUND,
            SHORTCUT_RESET_BTN,
            SHORTCUT_CAPTURE_BOX,
            SHORTCUT_CAPTURE_CONFLICT,
            SHORTCUT_REPLACE_BTN,
        ] {
            assert!(css.contains(class), "{class}");
        }
        assert!(css.contains(&format!(".{SETTINGS_COLUMN} .boxed-list > row")));
        assert!(!css.contains(&format!(".{SETTINGS_COLUMN} row {{")));
    }

    #[test]
    fn overlays_css_uses_theme_colors_only() {
        let css = overlays_css();
        assert_theme_colors_only("overlays_css", &css);
        for class in [
            NEUTRAL_PILL,
            COIN_OPTION,
            COIN_OPTION_ICON,
            COIN_OPTION_LABEL,
            DIALOG_ERROR_ROW,
            DIALOG_SINGLE_LIST,
            DIALOG_CHECK,
            FAV_SKELETON_CHECK,
            FAV_SKELETON_BAR,
            FAV_SKELETON_SUB,
            CONFIRM_WARN,
            DESTRUCTIVE_TEXT,
            REPOST_INPUT,
            MENTION_GROUP,
            EMOTE_PICKER,
            EMOTE_GRID,
            EMOTE_CELL,
            EMOTE_TEXT,
            EMOTE_SEP,
            EMOTE_TABS,
            EMOTE_TAB,
            EMOTE_TAB_TEXT,
        ] {
            assert!(css.contains(class), "missing {class} in overlays CSS");
        }
        assert!(css.contains("popover,\npopover *:not(spinner) {\n  transition: none;\n}"));
        assert!(css.contains("popover.menu > contents"));
        assert!(css.contains("popover.menu modelbutton.flat"));
        assert!(css.contains("popover.menu separator"));
        assert!(!css.contains("row.combo popover.menu {\n"));
        assert!(css.contains("row.combo popover.menu > contents"));
        assert!(css.contains("row.combo popover.menu scrolledwindow > listview > row"));
    }

    #[test]
    fn article_css_uses_theme_colors_only() {
        let css = article_css();
        assert_theme_colors_only("article_css", &css);
        for forbidden in ["box-shadow", "transition"] {
            assert!(!css.contains(forbidden), "{forbidden} in article CSS");
        }
        for class in [
            ARTICLE_TITLE,
            ARTICLE_AUTHOR,
            ARTICLE_AUTHOR_NAME,
            ARTICLE_FOLLOW_BTN,
            ARTICLE_COLLECTION,
            ARTICLE_COLLECTION_CLICKABLE,
            ARTICLE_LIST_HEADER_WRAP,
            ARTICLE_LIST_HEADER,
            ARTICLE_LIST_COVER,
            ARTICLE_LIST_TITLE,
            ARTICLE_LIST_LIST,
            ARTICLE_LIST_ROW,
            ARTICLE_LIST_ROW_TITLE,
            ARTICLE_LIST_ROW_CURRENT,
            ARTICLE_LIST_THUMB,
            ARTICLE_BODY,
            ARTICLE_H1,
            ARTICLE_H2,
            ARTICLE_H3,
            ARTICLE_QUOTE,
            ARTICLE_QUOTE_TEXT,
            ARTICLE_CODE,
            ARTICLE_CODE_HEAD,
            ARTICLE_CODE_BODY,
            ARTICLE_FORMULA_COLORED,
            ARTICLE_PIC,
            ARTICLE_PIC_PH,
            ARTICLE_PIC_HOVER,
            ARTICLE_GALLERY,
            ARTICLE_EMBED,
            ARTICLE_EMBED_KIND,
            ARTICLE_ACTIONS,
            ARTICLE_ACT_BTN,
        ] {
            assert!(css.contains(class), "missing {class} in article CSS");
        }
        assert!(!CSS.contains(".bilinux-article-quote"));
        assert!(!CSS.contains(".bilinux-article-pic"));
        assert!(!CSS.contains(".bilinux-article-card"));
        assert!(!CSS.contains(".bilinux-article-code"));
    }

    #[test]
    fn detail_stats_and_toolbar_metrics() {
        let css = detail_live_css();
        let check = |selector: &str, declarations: &[&str]| {
            let rule = css.split_once(&format!("{selector} {{")).unwrap().1;
            let body = rule.split_once('}').unwrap().0;
            for &declaration in declarations {
                assert!(
                    body.contains(declaration),
                    "missing {declaration} in {selector}"
                );
            }
        };
        check(
            &format!(".{DETAIL_STATS}"),
            &[
                "font-size: 14px;",
                "line-height: 20px;",
                "font-feature-settings: 'tnum';",
            ],
        );
        check(
            &format!(".{DETAIL_STATS}.dim-label:not(label)"),
            &["opacity: 1;"],
        );
        check(
            &format!("image.{DETAIL_NOTICE_ICON}"),
            &["color: var(--bilinux-destructive-color);"],
        );
        check(
            &format!("button.{DETAIL_INTERACT_BTN}"),
            &["min-height: 48px;", "font-size: 16px;", "font-weight: 500;"],
        );
        check(
            &format!("menubutton.{DETAIL_INTERACT_CIRCLE} > button"),
            &[
                "min-width: 48px;",
                "min-height: 48px;",
                "-gtk-icon-size: 24px;",
            ],
        );
    }

    #[test]
    fn detail_actions_remain_transparent_in_every_interactive_state() {
        let css = detail_live_css();
        for suffix in [
            String::new(),
            ":hover".into(),
            ":active".into(),
            ".keyboard-activating".into(),
            format!(".{INTERACT_DONE}"),
            format!(".{INTERACT_DONE}:hover"),
            format!(".{INTERACT_DONE}:active"),
        ] {
            let selector = format!("button.{DETAIL_INTERACT_BTN}{suffix}");
            let mut declarations = String::new();
            for rule in css.split('}') {
                if let Some((selectors, body)) = rule.split_once('{')
                    && selectors.split(',').any(|part| part.trim() == selector)
                {
                    declarations.push_str(body);
                }
            }
            for property in ["background-color", "background-image", "box-shadow"] {
                let value = declarations
                    .split(';')
                    .filter_map(|decl| decl.trim().split_once(':'))
                    .filter(|(key, _)| key.trim() == property)
                    .map(|(_, value)| value.trim())
                    .next_back();
                assert_eq!(
                    value,
                    Some(if property == "background-color" {
                        "transparent"
                    } else {
                        "none"
                    }),
                    "{selector} must clear {property}"
                );
            }
        }
    }

    #[test]
    fn detail_live_css_uses_theme_colors_only() {
        let css = detail_live_css();
        assert_theme_colors_only("detail_live_css", &css);
        for class in [
            PANEL_PANED,
            PANEL_SURFACE,
            PANEL_HEADER,
            PANEL_HEADER_COMPACT,
            PANEL_TITLE,
            PANEL_COUNT,
            PANEL_TABS,
            SEGMENTED,
            SEGMENTED_BTN,
            REPLY_COMPOSER,
            REPLY_COMPOSER_EXPANDED,
            REPLY_SEND,
            DETAIL_OWNER,
            DETAIL_OWNER_NAME,
            DETAIL_STATS,
            DETAIL_NOTICE_ICON,
            DETAIL_TAG,
            DETAIL_DESC,
            DETAIL_EXPAND,
            DETAIL_FOLLOW_BTN,
            DETAIL_PGC_FOLLOW,
            DETAIL_INTERACT_BTN,
            DETAIL_INTERACT_CIRCLE,
            DETAIL_CHARGE_RING,
            PARTS_LIST,
            PARTS_GROUP_HEAD,
            PARTS_GROUP_FIRST,
            PARTS_GROUP_TITLE,
            PARTS_GROUP_COUNT,
            PARTS_ROW,
            PARTS_ROW_FIRST,
            PARTS_ROW_LAST,
            PARTS_ROW_TITLE,
            PARTS_ROW_DUR,
            PARTS_CURRENT,
            RELATED_LIST,
            RELATED_ROW,
            RELATED_COVER_WRAP,
            RELATED_TITLE,
            RELATED_META,
            LIVE_INFO,
            LIVE_TITLE,
            LIVE_BADGE,
            LIVE_BADGE_LIVE,
            LIVE_META,
            LIVE_RETRY,
            LIVE_STREAMER_LINK,
            LIVE_STREAMER_CLICKABLE,
            LIVE_STREAMER_NAME,
            AVATAR_RING,
            SC_STRIP,
            SC_BODY,
            SC_PAGER,
            SC_NAV,
            SC_NAME,
            SC_AMOUNT,
            SC_MSG,
            LIVE_CHAT_SCROLL,
            LIVE_CHAT_LIST,
            LIVE_CHAT_ROW,
            LIVE_CHAT_TEXT,
            LIVE_CHAT_PROBE,
            LIVE_JUMP_BTN,
        ] {
            assert!(css.contains(class), "missing {class} in detail_live CSS");
        }
        assert!(!CSS.contains("bilinux-interact-charge"));
        assert!(!CSS.contains("bilinux-interact-charging"));
        assert!(CSS.contains("--bilinux-sc-avatar-bg: rgb(255 255 255 / 0.22);"));
    }

    #[test]
    fn messages_css_uses_theme_colors_only() {
        let css = messages_css();
        assert_theme_colors_only("messages_css", &css);
        assert!(!css.contains("transition"), "transition in messages CSS");
        assert!(css.contains("--bilinux-fill-hover"));
        assert!(css.contains("--bilinux-fill-press"));
        assert!(css.contains("--bilinux-focus-ring"));
        assert!(css.contains(MSG_ROW_POPOVER_OPEN));
    }

    #[test]
    fn discover_and_filter_css_uses_theme_colors_only() {
        assert_theme_colors_only("discover_and_filter_css", &discover_and_filter_css());
    }

    #[test]
    fn search_css_uses_theme_colors_only() {
        let css = search_css();
        assert_theme_colors_only("search_css", css);
        assert!(css.contains(".bilinux-mention-row.bilinux-reply-highlight"));
        assert!(!css.contains("\n.bilinux-reply-highlight"));
    }

    #[test]
    fn account_css_uses_theme_colors_only() {
        assert_theme_colors_only("account_css", &account_css());
        assert!(CSS.contains("--bilinux-qr-bg: #ffffff;"));
        assert!(CSS.contains("--bilinux-qr-fg: #000000;"));
    }

    #[test]
    fn follow_season_css_uses_theme_colors_only() {
        let css = follow_season_css();
        assert_theme_colors_only("follow_season_css", &css);
        for edge in ["left", "right"] {
            let selector = format!("scrolledwindow.{FOLLOW_CHIP_SCROLL} > undershoot.{edge} {{");
            let block = css.split_once(&selector).expect("edge fade rule").1;
            let block = block.split_once('}').expect("closed rule").0;
            for declaration in [
                "min-width: 32px;".to_owned(),
                format!(
                    "background-image: linear-gradient(to {edge}, transparent, var(--window-bg-color));"
                ),
                "background-color: transparent;".to_owned(),
                "border: none;".to_owned(),
                "box-shadow: none;".to_owned(),
            ] {
                assert!(
                    block.contains(&declaration),
                    "missing {declaration} on {edge}"
                );
            }
        }
    }

    #[test]
    fn dynamics_css_uses_theme_colors_only() {
        let css = dynamics_css();
        assert_theme_colors_only("dynamics_css", &css);
        assert!(css.contains(DYN_TOPIC));
        assert!(css.contains(DYN_CARD_BODY));
        assert!(css.contains(DYN_AUTHOR_NAME));
        assert!(css.contains(DYN_AUTHOR_TIME));
        assert!(css.contains(DYN_ACTION_BAR));
        assert!(css.contains(DYN_LIVE_CARD));
        let live_card_block = css
            .split_once(&format!(".{DYN_LIVE_CARD} {{\n"))
            .expect("DYN_LIVE_CARD rule")
            .1
            .split_once('}')
            .expect("closed DYN_LIVE_CARD rule")
            .0;
        assert!(live_card_block.contains("background-color: var(--card-bg-color);"));
        assert!(live_card_block.contains("border-radius: var(--bilinux-radius-2xl);"));
        assert!(
            !live_card_block.contains("border:"),
            "live sidebar card must stay borderless like dynamics cards"
        );
        assert!(css.contains(DYN_LIVE_ROW));
        assert!(css.contains(&format!(".{DYN_MORE} {{ color: var(--accent-color);")));
        assert!(!CSS.contains(".bilinux-up-dot"));
        assert!(!CSS.contains("button.bilinux-dyn-new-banner"));
        assert!(!CSS.contains("button.bilinux-dyn-action"));
    }

    #[test]
    fn common_buttons_and_rail_css_use_theme_colors_only() {
        assert_theme_colors_only("common_buttons_css", &common_buttons_css());
        assert_theme_colors_only("rail::CSS", crate::widgets::rail::CSS);
    }

    #[test]
    fn space_actions_use_compact_geometry_and_registered_tokens() {
        let rule = |selector: &str| {
            CSS.split_once(&format!("{selector} {{\n"))
                .unwrap_or_else(|| panic!("missing space action selector {selector}"))
                .1
                .split_once('}')
                .expect("closed CSS rule")
                .0
        };
        let follow = rule("button.bilinux-space-follow");
        for declaration in [
            "min-height: 36px;",
            "min-width: 52px;",
            "padding: 0 18px;",
            "border: 0;",
            "border-radius: var(--bilinux-radius-pill);",
            "box-shadow: none;",
            "font-size: 14px;",
            "font-weight: 600;",
            "transition: background-color 140ms ease-in;",
        ] {
            assert!(follow.contains(declaration), "missing {declaration}");
        }
        assert!(!follow.contains("background-image"));
        let label = rule("button.bilinux-space-follow label");
        assert!(label.contains("font-size: 14px;"));
        assert!(label.contains("font-weight: 600;"));
        let neutral = rule("button.bilinux-space-follow:not(.suggested-action)");
        assert!(neutral.contains("background-color: var(--bilinux-fill-select);"));
        assert!(neutral.contains("color: var(--window-fg-color);"));

        let whisper = rule("button.bilinux-space-whisper");
        for declaration in [
            "min-width: 36px;",
            "min-height: 36px;",
            "padding: 0;",
            "border: 0;",
            "border-radius: var(--bilinux-radius-pill);",
            "background-color: var(--card-bg-color);",
            "background-image: none;",
            "box-shadow: none;",
            "color: var(--window-fg-color);",
            "-gtk-icon-size: 16px;",
            "transition: background-color 140ms ease-in;",
        ] {
            assert!(whisper.contains(declaration), "missing {declaration}");
        }
        for (selector, token, transition) in [
            (
                "button.bilinux-space-follow:not(.suggested-action):hover",
                "press",
                "transition: background-color 150ms ease-out;",
            ),
            (
                "button.bilinux-space-follow:not(.suggested-action):active",
                "strong",
                "transition: none;",
            ),
            (
                "button.bilinux-space-whisper:hover",
                "hover",
                "transition: background-color 150ms ease-out;",
            ),
            (
                "button.bilinux-space-whisper:active",
                "press",
                "transition: none;",
            ),
        ] {
            let body = rule(selector);
            assert!(body.contains(&format!("background-color: var(--bilinux-fill-{token});")));
            assert!(
                body.contains(transition),
                "missing {transition} in {selector}"
            );
        }
        for selector in [
            "button.bilinux-space-follow:focus:focus-visible",
            "button.bilinux-space-whisper:focus:focus-visible",
        ] {
            assert!(rule(selector).contains("outline: 2px solid var(--bilinux-focus-ring);"));
            assert!(rule(selector).contains("outline-offset: 2px;"));
        }
        let stat_sep = rule("separator.bilinux-space-stat-sep");
        for declaration in [
            "min-width: 1px;",
            "min-height: 20px;",
            "margin: 0;",
            "padding: 0;",
            "background-color: var(--bilinux-line);",
        ] {
            assert!(stat_sep.contains(declaration), "missing {declaration}");
        }
        for block in CSS.split('}').filter(|block| {
            block.contains("button.bilinux-space-follow")
                || block.contains("button.bilinux-space-whisper")
                || block.contains("separator.bilinux-space-stat-sep")
        }) {
            assert_theme_colors_only("space actions", block);
            for declaration in block.lines().map(str::trim) {
                if declaration.starts_with("border-radius:") {
                    assert_eq!(declaration, "border-radius: var(--bilinux-radius-pill);");
                }
            }
            for reference in block.split("var(").skip(1) {
                let token = reference.split_once(')').expect("closed token reference").0;
                assert!(
                    matches!(
                        token,
                        "--bilinux-radius-pill"
                            | "--bilinux-fill-select"
                            | "--bilinux-fill-press"
                            | "--bilinux-fill-strong"
                            | "--bilinux-fill-hover"
                            | "--card-bg-color"
                            | "--bilinux-line"
                            | "--bilinux-focus-ring"
                            | "--window-fg-color"
                    ),
                    "unregistered space action token {token}"
                );
            }
        }
    }

    #[test]
    fn interact_btn_consolidates_transition_rules() {
        let css = common_buttons_css();
        for rule in [
            "button.bilinux-interact-btn {\n  transition: background-color 140ms ease-in;\n}",
            "button.bilinux-interact-btn:hover {\n  transition: background-color 150ms ease-out;\n}",
            "button.bilinux-interact-btn:active {\n  transition: none;\n}",
            "button.bilinux-interact-btn * {\n  transition: none;\n}",
        ] {
            assert!(
                css.contains(rule),
                "missing rule in common_buttons_css:\n{rule}"
            );
        }
    }

    #[test]
    fn base_and_home_css_use_theme_colors_except_documented_exceptions() {
        let css_exceptions = [
            "--bilinux-scrim-bar: rgb(0 0 0 / 0.65);",
            "--bilinux-qr-bg: #ffffff;",
            "--bilinux-qr-fg: #000000;",
            ".bilinux-sc-tier-1 { --bilinux-sc-bg: #2A60B2; }",
            ".bilinux-sc-tier-2 { --bilinux-sc-bg: #427D9E; }",
            ".bilinux-sc-tier-3 { --bilinux-sc-bg: #E2B52B; }",
            ".bilinux-sc-tier-4 { --bilinux-sc-bg: #E09443; }",
            ".bilinux-sc-tier-5 { --bilinux-sc-bg: #E54D4D; }",
            ".bilinux-sc-tier-6 { --bilinux-sc-bg: #AB1A32; }",
            "color: #FFFFFF;",
            "--bilinux-sc-avatar-bg: rgb(255 255 255 / 0.22);",
            "text-shadow: 0 1px 1px rgba(0, 0, 0, 0.35);",
            "background-color: rgba(0, 0, 0, 0.4);",
            "color: #fff;",
            "background-color: rgba(0, 0, 0, 0.6);",
            "background-color: #000;",
        ];
        let mut filtered_css = String::new();
        let mut matched = vec![0usize; css_exceptions.len()];
        for line in CSS.lines() {
            let trimmed = line.trim();
            if let Some(idx) = css_exceptions.iter().position(|&ex| trimmed == ex) {
                matched[idx] += 1;
                continue;
            }
            filtered_css.push_str(line);
            filtered_css.push('\n');
        }
        for (ex, count) in css_exceptions.iter().zip(matched) {
            assert_eq!(count, 1, "expected documented CSS exception once: {ex}");
        }
        assert_theme_colors_only("CSS", &filtered_css);

        let home_exception = "background-color: rgb(0 0 0 / 0.62); color: white;";
        let mut filtered_home = String::new();
        let mut home_matched = 0usize;
        for line in crate::pages::home::CSS.lines() {
            if line.trim() == home_exception {
                home_matched += 1;
                continue;
            }
            filtered_home.push_str(line);
            filtered_home.push('\n');
        }
        assert_eq!(
            home_matched, 1,
            "expected documented duration badge exception once in home::CSS"
        );
        assert_theme_colors_only("home::CSS", &filtered_home);
    }

    fn derived_tokens_install_and_follow_dark() {
        let manager = adw::StyleManager::default();
        install();
        install();
        let provider = DERIVED_TOKENS.with(|cell| cell.borrow().clone().expect("derived tokens"));
        for (style, palette) in MODES {
            apply_appearance(style, palette);
            for (scheme, dark) in [
                (adw::ColorScheme::ForceLight, false),
                (adw::ColorScheme::ForceDark, true),
            ] {
                manager.set_color_scheme(scheme);
                let expected = gtk4::CssProvider::new();
                expected.load_from_string(derived_tokens_css(dark));
                assert_eq!(
                    provider.to_str(),
                    expected.to_str(),
                    "{style:?}/{palette:?}"
                );
                assert_eq!(
                    DERIVED_TOKENS.with(|cell| cell.borrow().clone()),
                    Some(provider.clone())
                );
            }
        }
    }

    fn modes_install_and_follow_dark() {
        let manager = adw::StyleManager::default();
        manager.set_color_scheme(adw::ColorScheme::ForceDark);
        // Providers serialise colours their own way; compare like with like.
        let expected = |dark: bool| {
            let provider = gtk4::CssProvider::new();
            provider.load_from_string(&design_palette_css(dark));
            provider.to_str().to_string()
        };
        assert_ne!(expected(true), expected(false));
        let state = || {
            PALETTE.with(|cell| {
                let guard = cell.borrow();
                let state = guard.as_ref().expect("palette state");
                (
                    state.installed,
                    state.colors_dark,
                    state.design_colors.to_str().to_string(),
                )
            })
        };
        for (style, palette) in MODES.into_iter().chain(MODES).rev() {
            apply_appearance(style, palette);
            apply_appearance(style, palette);
            assert_eq!(state().0, layers_for(style, palette));
            assert_eq!(current_appearance(), (style, palette));
        }
        apply_appearance(UiStyle::Bilinux, PaletteMode::Design);
        let (installed, colors_dark, text) = state();
        assert!(installed.design_colors);
        assert_eq!(colors_dark, Some(true));
        assert_eq!(text, expected(true));

        manager.set_color_scheme(adw::ColorScheme::ForceLight);
        let (_, colors_dark, text) = state();
        assert_eq!(colors_dark, Some(false));
        assert_eq!(text, expected(false));

        // Removed layer: no reload until it is installed again.
        apply_appearance(UiStyle::Bilinux, PaletteMode::System);
        manager.set_color_scheme(adw::ColorScheme::ForceDark);
        assert_eq!(state().1, Some(false));
        apply_appearance(UiStyle::Bilinux, PaletteMode::Design);
        let (_, colors_dark, text) = state();
        assert_eq!(colors_dark, Some(true));
        assert_eq!(text, expected(true));
    }

    fn color_scheme_applies_and_reloads_layers() {
        let manager = adw::StyleManager::default();
        install();
        apply_appearance(UiStyle::Bilinux, PaletteMode::Design);
        let derived = DERIVED_TOKENS.with(|cell| cell.borrow().clone().expect("derived tokens"));
        let expected_palette = |dark: bool| {
            let provider = gtk4::CssProvider::new();
            provider.load_from_string(&design_palette_css(dark));
            provider.to_str().to_string()
        };
        let expected_derived = |dark: bool| {
            let provider = gtk4::CssProvider::new();
            provider.load_from_string(derived_tokens_css(dark));
            provider.to_str().to_string()
        };
        let palette_state = || {
            PALETTE.with(|cell| {
                let guard = cell.borrow();
                let state = guard.as_ref().expect("palette state");
                (state.colors_dark, state.design_colors.to_str().to_string())
            })
        };

        for (scheme, adw_scheme, dark) in [
            (ColorScheme::Light, adw::ColorScheme::ForceLight, false),
            (ColorScheme::Dark, adw::ColorScheme::ForceDark, true),
        ] {
            apply_color_scheme(scheme);
            assert_eq!(current_color_scheme(), scheme);
            assert_eq!(manager.color_scheme(), adw_scheme);
            assert_eq!(manager.is_dark(), dark);
            let (colors_dark, palette_text) = palette_state();
            assert_eq!(colors_dark, Some(dark));
            assert_eq!(palette_text, expected_palette(dark));
            assert_eq!(derived.to_str(), expected_derived(dark));
        }

        apply_color_scheme(ColorScheme::System);
        assert_eq!(current_color_scheme(), ColorScheme::System);
        assert_eq!(manager.color_scheme(), adw::ColorScheme::Default);
        let sys_dark = manager.is_dark();
        let (colors_dark, palette_text) = palette_state();
        assert_eq!(colors_dark, Some(sys_dark));
        assert_eq!(palette_text, expected_palette(sys_dark));
        assert_eq!(derived.to_str(), expected_derived(sys_dark));
    }

    fn settle(ms: u64) {
        use std::time::{Duration, Instant};
        let ctx = gtk4::glib::MainContext::default();
        let end = Instant::now() + Duration::from_millis(ms);
        while Instant::now() < end {
            while ctx.pending() {
                ctx.iteration(false);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn popover_reopen_after_color_scheme_switch_has_no_stale_text_color() {
        use libadwaita::prelude::PreferencesGroupExt;

        fn find_popover(widget: &gtk4::Widget) -> Option<gtk4::Popover> {
            if let Ok(pop) = widget.clone().downcast::<gtk4::Popover>() {
                return Some(pop);
            }
            let mut child = widget.first_child();
            while let Some(w) = child {
                if let Some(pop) = find_popover(&w) {
                    return Some(pop);
                }
                child = w.next_sibling();
            }
            None
        }

        fn option_labels(widget: &gtk4::Widget, out: &mut Vec<gtk4::Label>) {
            if let Ok(label) = widget.clone().downcast::<gtk4::Label>()
                && label.is_visible()
                && !label.label().is_empty()
            {
                out.push(label);
            }
            let mut child = widget.first_child();
            while let Some(w) = child {
                option_labels(&w, out);
                child = w.next_sibling();
            }
        }

        let display = gtk4::gdk::Display::default().expect("display");
        let user_css = gtk4::CssProvider::new();
        user_css.load_from_string(
            "* { transition: all 0.25s ease-in; transition-property: background, color, background-color, border-color, outline-color; }",
        );
        gtk4::style_context_add_provider_for_display(
            &display,
            &user_css,
            PALETTE_STYLE_PRIORITY - 1,
        );
        install();
        apply_appearance(UiStyle::Bilinux, PaletteMode::Design);

        let group = adw::PreferencesGroup::builder().title("外观").build();
        let row = adw::ComboRow::builder()
            .title("颜色模式")
            .model(&gtk4::StringList::new(&["跟随系统", "浅色", "深色"]))
            .build();
        group.add(&row);
        let win = adw::Window::builder().content(&group).build();
        win.present();
        settle(150);

        let popover = find_popover(row.upcast_ref()).expect("ComboRow popover");
        let assert_labels = |dark: bool, stage: &str| {
            let mut labels = Vec::new();
            option_labels(popover.upcast_ref(), &mut labels);
            assert!(labels.len() >= 3, "{stage}: expected >=3 option labels");
            for label in labels {
                let c = label.color();
                if dark {
                    assert!(
                        c.red() > 0.9 && c.green() > 0.9 && c.blue() > 0.9,
                        "{stage}: expected light text for {:?}, got {c:?}",
                        label.label()
                    );
                } else {
                    assert!(
                        c.red() < 0.2 && c.green() < 0.2 && c.blue() < 0.2,
                        "{stage}: expected dark text for {:?}, got {c:?}",
                        label.label()
                    );
                }
            }
        };

        apply_color_scheme(ColorScheme::Dark);
        popover.popup();
        settle(150);
        assert_labels(true, "initial dark");

        apply_color_scheme(ColorScheme::Light);
        popover.popdown();
        settle(200);
        popover.popup();
        settle(80);
        assert_labels(false, "reopened light");

        apply_color_scheme(ColorScheme::Dark);
        popover.popdown();
        settle(200);
        popover.popup();
        settle(80);
        assert_labels(true, "reopened dark");

        popover.popdown();
        win.destroy();
        gtk4::style_context_remove_provider_for_display(&display, &user_css);
        apply_color_scheme(ColorScheme::System);
    }
}
