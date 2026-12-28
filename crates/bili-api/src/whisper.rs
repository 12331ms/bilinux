//! Private messages / whispers (`/session_svr/*` & `/svr_sync/*` on
//! `https://api.vc.bilibili.com`, plus batch user cards on `api.bilibili.com`).
//!
//! All endpoints require a logged-in session (`SESSDATA`; `-101` →
//! [`crate::Error::NotLoggedIn`]). `get_sessions` and `fetch_session_msgs` use
//! WBI signing with minimal web query params (verified by 2026-12-22 logged-in
//! probe); `single_unread`, `user/cards` and `update_ack` are unsigned.
//!
//! Logs record only `op`, HTTP status, envelope `code`, item counts, `has_more`
//! and aggregate unread numbers — never cookies, csrf, uids/talker_ids,
//! `msg_key`, `msg_seqno`, `ack_seqno`, cursors, names, message bodies or URLs.

use std::collections::{HashMap, HashSet};

use serde_json::Value;

use crate::client::Client;
use crate::dynamics::str_field;
use crate::error::{Error, Result};
use crate::feed::https_cover;
use crate::reply::ReplySpan;
use crate::rich_link::{RichTarget, classify_url, normalize_url};
use crate::sys_msg::{parse_sys_msg_content, scan_plain_segment};
use crate::upload::UploadedPic;

/// Default page size for `get_sessions`.
pub const WHISPER_SESSION_PAGE_SIZE: u32 = 20;
/// Default page size for `fetch_session_msgs`.
pub const WHISPER_MSG_PAGE_SIZE: u32 = 20;
/// Server byte limit for `msg[content]` in `web_im/v1/web_im/send_msg`.
pub const WHISPER_CONTENT_MAX_BYTES: usize = 2000;

const WHISPER_USER_CARDS_BATCH: usize = 50;
const SINGLE_CHAT_SESSION_TYPE: i32 = 1;
const SESSION_DETAIL_NOT_FOUND_CODE: i64 = 1_000_004;
const MESSAGE_REFERER: &str = "https://message.bilibili.com/";
const MESSAGE_ORIGIN: &str = "https://message.bilibili.com";

/// Unread counters returned by `GET /session_svr/v1/session_svr/single_unread`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WhisperUnread {
    pub follow_unread: u32,
    pub unfollow_unread: u32,
    pub biz_msg_follow_unread: u32,
    pub biz_msg_unfollow_unread: u32,
    pub unfollow_push_msg: u32,
    pub custom_unread: u32,
    pub dustbin_unread: u32,
    pub dustbin_push_msg: u32,
}

impl WhisperUnread {
    /// D3 chat unread count included in the "私信" chip and navigation rail
    /// badge: `follow_unread + unfollow_unread` (excluding `biz_msg_*`,
    /// `dustbin_*` and `custom_unread`).
    pub fn chat_unread(&self) -> u32 {
        self.follow_unread.saturating_add(self.unfollow_unread)
    }
}

/// Session list filter for `get_sessions`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum WhisperSessionFilter {
    /// `session_type=1`: followed/unfollowed users and official assistants.
    #[default]
    All,
    /// `session_type=2`: unfollowed users only.
    Unfollow,
}

impl WhisperSessionFilter {
    fn session_type_param(self) -> &'static str {
        match self {
            Self::All => "1",
            Self::Unfollow => "2",
        }
    }
}

/// Account metadata attached directly to official/system assistant sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WhisperAccountInfo {
    pub name: String,
    pub pic_url: String,
}

/// One single-chat whisper session (normal user or official assistant).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperSession {
    pub talker_id: u64,
    /// Always `1` (single chat / assistant); group chats are filtered out.
    pub session_type: i32,
    /// Microseconds; `> 0` means pinned.
    pub top_ts: u64,
    pub is_follow: bool,
    pub is_dnd: bool,
    /// Microsecond timestamp of the latest activity.
    pub session_ts: u64,
    pub ack_seqno: u64,
    pub max_seqno: u64,
    /// Normal chat unread count (counts toward D3 badge total).
    pub unread_count: u32,
    /// Notification/business unread count (dot only; NOT in D3 badge total).
    pub biz_msg_unread_count: u32,
    /// `0` = normal user; `> 0` = official/system assistant (e.g. 1, 5, 7, 8, 9).
    pub system_msg_type: i32,
    /// Present on official/system assistant sessions (`{name, pic_url}`).
    pub account_info: Option<WhisperAccountInfo>,
    /// Parsed latest message preview, if available.
    pub last_msg: Option<WhisperMsg>,
    pub live_status: i32,
}

/// One page of whisper sessions.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WhisperSessionPage {
    pub sessions: Vec<WhisperSession>,
    pub has_more: bool,
    /// Microsecond `end_ts` for the next page, strictly less than incoming `end_ts`.
    pub next_end_ts: Option<u64>,
}

/// User profile card from `GET /x/polymer/pc-electron/v1/user/cards`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WhisperUserCard {
    pub mid: u64,
    pub name: String,
    pub face: String,
    /// Official verification role (`0` = none).
    pub official_role: i32,
    /// Official verification type (`-1` = none, `0` = personal, `1` = org).
    pub official_type: i32,
    pub official_title: String,
    /// VIP status (`1` = active).
    pub vip_status: i32,
    /// VIP type (`0` = none, `1` = monthly, `2` = annual).
    pub vip_type: i32,
    /// Hex color string from `vip.nickname_color`, empty if absent.
    pub vip_nickname_color: String,
}

/// Direction cursor for `fetch_session_msgs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhisperFetchCursor {
    /// Latest messages in the session.
    Initial,
    /// Messages strictly older than `end_seqno` (exclusive).
    OlderThan(u64),
    /// Messages strictly newer than `begin_seqno` (exclusive).
    NewerThan(u64),
}

/// Inline emote metadata returned in `fetch_session_msgs.data.e_infos`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperEmote {
    pub text: String,
    pub url: String,
    /// Optional https animated URL (`webp_url` preferred over `gif_url`).
    pub anim_url: Option<String>,
    /// `2` = large (40px), otherwise small (20px).
    pub size: u8,
}

/// Kind of clickable share/push card inside a whisper message.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhisperShareKind {
    Video,
    Article,
    Dynamic,
    Bangumi,
    Live,
    Picture,
    Other,
}

/// Unified share/push card (covers `msg_type` 7, 11, 12, 13, 14).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperShareCard {
    pub kind: WhisperShareKind,
    pub title: String,
    pub summary: String,
    pub author: String,
    pub cover: String,
    /// Video duration in seconds (`0` if absent).
    pub duration: u32,
    /// Optional attached message (`attach_msg.content` on video/article pushes).
    pub attach_text: String,
    /// Short badge label (e.g. "视频", "专栏", "直播", "动态", "番剧").
    pub source_label: String,
    pub target: Option<RichTarget>,
}

/// One key-value detail row inside a notification card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperNotifyModule {
    pub title: String,
    pub detail: String,
}

/// One action link inside a notification or auto-reply push card.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperNotifyLink {
    pub text: String,
    pub target: RichTarget,
}

/// Structured notification or auto-reply push card (`msg_type` 10, 16).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperNotifyCard {
    pub title: String,
    pub text: String,
    pub text_spans: Vec<ReplySpan>,
    pub modules: Vec<WhisperNotifyModule>,
    pub links: Vec<WhisperNotifyLink>,
}

/// One segment inside a centered system tip (`msg_type == 18`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperTipSpan {
    pub text: String,
    pub target: Option<RichTarget>,
}

/// Parsed content of a whisper message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WhisperBody {
    Text {
        text: String,
        spans: Vec<ReplySpan>,
    },
    Image {
        url: String,
        width: u32,
        height: u32,
        is_sticker: bool,
        expired: bool,
    },
    ShareCard(WhisperShareCard),
    NotifyCard(WhisperNotifyCard),
    SystemTip(Vec<WhisperTipSpan>),
    Recalled,
    Unsupported {
        msg_type: i32,
        hint: &'static str,
    },
}

/// One whisper message in a conversation (filtered and parsed).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhisperMsg {
    pub msg_key: u64,
    pub msg_seqno: u64,
    pub sender_uid: u64,
    pub receiver_id: u64,
    pub receiver_type: i32,
    pub msg_type: i32,
    pub msg_status: i32,
    /// Unix timestamp in seconds.
    pub timestamp: i64,
    pub msg_source: i32,
    pub body: WhisperBody,
}

/// One page of messages in chronological ascending order (oldest -> newest).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WhisperMsgPage {
    pub messages: Vec<WhisperMsg>,
    pub has_more: bool,
    /// Raw envelope `min_seqno`, or `None` when empty (`0` or `u64::MAX`).
    pub min_seqno: Option<u64>,
    /// Raw envelope `max_seqno`, or `None` when empty (`0` or `u64::MAX`).
    pub max_seqno: Option<u64>,
}

/// Server receipt returned by `POST /web_im/v1/web_im/send_msg` (send text,
/// send image, or withdraw).
#[derive(Clone, PartialEq, Eq)]
pub struct WhisperSendReceipt {
    pub msg_key: u64,
    pub emotes: Vec<WhisperEmote>,
    /// Optional non-blocking safety reminder (`key_hit_infos.toast`).
    pub key_hit_toast: Option<String>,
}

/// Omit `msg_key`, toast text, and emote URLs from debug output.
impl std::fmt::Debug for WhisperSendReceipt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WhisperSendReceipt")
            .field("emotes_count", &self.emotes.len())
            .field("has_key_hit_toast", &self.key_hit_toast.is_some())
            .finish_non_exhaustive()
    }
}

impl WhisperMsgPage {
    /// Whether opening this session should send `update_ack(max_seqno)`.
    /// Skips empty sessions and sessions containing only a single `msg_type=18`
    /// system tip.
    pub fn should_ack(&self) -> bool {
        if self.max_seqno.is_none() {
            return false;
        }
        if self.messages.len() == 1 && self.messages[0].msg_type == 18 {
            return false;
        }
        true
    }
}

impl Client {
    /// Fetch unread private-message counters
    /// (`GET {vc_api_base}/session_svr/v1/session_svr/single_unread`).
    pub async fn whisper_unread(&self) -> Result<WhisperUnread> {
        let url = format!(
            "{}/session_svr/v1/session_svr/single_unread",
            self.config().vc_api_base
        );
        let params = [
            ("unread_type", "0".to_owned()),
            ("show_unfollow_list", "1".to_owned()),
            ("show_dustbin", "1".to_owned()),
            ("build", "0".to_owned()),
            ("mobi_app", "web".to_owned()),
        ];
        let data: Value = self
            .get_json_with(&url, &params, Some(MESSAGE_REFERER))
            .await?;
        let unread = parse_whisper_unread(&data);
        tracing::debug!(
            target: "bili_api",
            op = "whisper_unread",
            chat = unread.chat_unread(),
            follow = unread.follow_unread,
            unfollow = unread.unfollow_unread,
            "whisper unread"
        );
        Ok(unread)
    }

    /// Fetch one page of single-chat whisper sessions
    /// (`GET {vc_api_base}/session_svr/v1/session_svr/get_sessions`, WBI).
    pub async fn whisper_sessions(
        &self,
        filter: WhisperSessionFilter,
        end_ts: Option<u64>,
        size: u32,
    ) -> Result<WhisperSessionPage> {
        let url = format!(
            "{}/session_svr/v1/session_svr/get_sessions",
            self.config().vc_api_base
        );
        let page_size = if size == 0 {
            WHISPER_SESSION_PAGE_SIZE
        } else {
            size.min(100)
        };
        let mut params = vec![
            ("session_type", filter.session_type_param().to_owned()),
            ("group_fold", "1".to_owned()),
            ("unfollow_fold", "0".to_owned()),
            ("sort_rule", "2".to_owned()),
            ("size", page_size.to_string()),
            ("build", "0".to_owned()),
            ("mobi_app", "web".to_owned()),
        ];
        if let Some(ts) = end_ts {
            params.push(("end_ts", ts.to_string()));
        }
        let data: Value = self
            .get_signed_with(&url, &params, Some(MESSAGE_REFERER))
            .await?;
        let page = parse_whisper_sessions(&data, end_ts);
        tracing::debug!(
            target: "bili_api",
            op = "whisper_sessions",
            items = page.sessions.len(),
            has_more = page.has_more,
            "whisper sessions"
        );
        Ok(page)
    }

    /// Batch-fetch normal user cards for whisper session profiles
    /// (`GET {api_base}/x/polymer/pc-electron/v1/user/cards`, chunked ≤ 50).
    pub async fn whisper_user_cards(&self, uids: &[u64]) -> Result<HashMap<u64, WhisperUserCard>> {
        let mut seen = HashSet::new();
        let unique: Vec<u64> = uids
            .iter()
            .copied()
            .filter(|&uid| uid > 0 && seen.insert(uid))
            .collect();
        if unique.is_empty() {
            return Ok(HashMap::new());
        }
        let url = format!(
            "{}/x/polymer/pc-electron/v1/user/cards",
            self.config().api_base
        );
        let mut out = HashMap::with_capacity(unique.len());
        for chunk in unique.chunks(WHISPER_USER_CARDS_BATCH) {
            let csv = chunk
                .iter()
                .map(u64::to_string)
                .collect::<Vec<_>>()
                .join(",");
            let params = [
                ("uids", csv),
                ("build", "0".to_owned()),
                ("mobi_app", "web".to_owned()),
            ];
            let data: Value = self
                .get_json_with(&url, &params, Some(MESSAGE_REFERER))
                .await?;
            parse_whisper_user_cards(&data, &mut out);
        }
        tracing::debug!(
            target: "bili_api",
            op = "whisper_user_cards",
            requested = unique.len(),
            returned = out.len(),
            "whisper user cards"
        );
        Ok(out)
    }

    /// Fetch messages in one single-chat whisper session
    /// (`GET {vc_api_base}/svr_sync/v1/svr_sync/fetch_session_msgs`, WBI).
    pub async fn whisper_messages(
        &self,
        talker_id: u64,
        cursor: WhisperFetchCursor,
        size: u32,
    ) -> Result<WhisperMsgPage> {
        let url = format!(
            "{}/svr_sync/v1/svr_sync/fetch_session_msgs",
            self.config().vc_api_base
        );
        let page_size = if size == 0 {
            WHISPER_MSG_PAGE_SIZE
        } else {
            size.min(200)
        };
        let mut params = vec![
            ("talker_id", talker_id.to_string()),
            ("session_type", SINGLE_CHAT_SESSION_TYPE.to_string()),
            ("size", page_size.to_string()),
            ("sender_device_id", "1".to_owned()),
            ("build", "0".to_owned()),
            ("mobi_app", "web".to_owned()),
        ];
        match cursor {
            WhisperFetchCursor::Initial => {}
            WhisperFetchCursor::OlderThan(end_seqno) => {
                params.push(("end_seqno", end_seqno.to_string()));
            }
            WhisperFetchCursor::NewerThan(begin_seqno) => {
                params.push(("begin_seqno", begin_seqno.to_string()));
            }
        }
        let data: Value = self
            .get_signed_with(&url, &params, Some(MESSAGE_REFERER))
            .await?;
        let page = parse_whisper_messages(&data);
        tracing::debug!(
            target: "bili_api",
            op = "whisper_messages",
            items = page.messages.len(),
            has_more = page.has_more,
            "whisper messages"
        );
        Ok(page)
    }

    /// Explicitly mark messages up to `ack_seqno` as read for one session
    /// (`POST {vc_api_base}/session_svr/v1/session_svr/update_ack`, never retried).
    pub async fn whisper_ack(&self, talker_id: u64, ack_seqno: u64) -> Result<()> {
        let csrf = self.csrf()?;
        let url = format!(
            "{}/session_svr/v1/session_svr/update_ack",
            self.config().vc_api_base
        );
        let form = [
            ("talker_id", talker_id.to_string()),
            ("session_type", SINGLE_CHAT_SESSION_TYPE.to_string()),
            ("ack_seqno", ack_seqno.to_string()),
            ("build", "0".to_owned()),
            ("mobi_app", "web".to_owned()),
            ("csrf", csrf.clone()),
            ("csrf_token", csrf),
        ];
        self.post_form_with(
            "whisper_ack",
            &url,
            &form,
            Some(MESSAGE_REFERER),
            Some(MESSAGE_ORIGIN),
        )
        .await?;
        tracing::debug!(
            target: "bili_api",
            op = "whisper_ack",
            "whisper ack updated"
        );
        Ok(())
    }

    /// Send a plain-text private message (`msg_type=1`, WBI-signed query only,
    /// never retried).
    pub async fn whisper_send_text(
        &self,
        talker_id: u64,
        text: &str,
    ) -> Result<WhisperSendReceipt> {
        const OP: &str = "whisper_send_text";
        let (sender_uid, csrf) = self.ensure_whisper_auth()?;
        if talker_id == 0 {
            return Err(Error::decode(OP, "invalid talker_id"));
        }
        if text.trim().is_empty() {
            return Err(Error::decode(OP, "empty message text"));
        }
        let content = serde_json::json!({ "content": text }).to_string();
        if content.len() > WHISPER_CONTENT_MAX_BYTES {
            return Err(Error::Api {
                op: OP,
                code: 21_007,
                message: "消息过长".into(),
            });
        }
        self.send_whisper_raw(OP, sender_uid, csrf, talker_id, 1, content)
            .await
    }

    /// Send an uploaded image in a private message (`msg_type=2`, WBI-signed
    /// query only, never retried). `image_type` accepts MIME strings or short
    /// forms (`jpeg`/`jpg`/`png`/`gif`) and is normalized for the payload.
    pub async fn whisper_send_image(
        &self,
        talker_id: u64,
        pic: &UploadedPic,
        image_type: &str,
    ) -> Result<WhisperSendReceipt> {
        const OP: &str = "whisper_send_image";
        let (sender_uid, csrf) = self.ensure_whisper_auth()?;
        if talker_id == 0 {
            return Err(Error::decode(OP, "invalid talker_id"));
        }
        let normalized = normalize_im_image_type(image_type)
            .ok_or_else(|| Error::decode(OP, "unsupported image_type"))?;
        if pic.url.trim().is_empty() || pic.width == 0 || pic.height == 0 {
            return Err(Error::decode(OP, "invalid uploaded image"));
        }
        let content = serde_json::json!({
            "url": pic.url,
            "height": pic.height,
            "width": pic.width,
            "imageType": normalized,
            "original": 1,
            "size": pic.size_kb,
        })
        .to_string();
        if content.len() > WHISPER_CONTENT_MAX_BYTES {
            return Err(Error::Api {
                op: OP,
                code: 21_007,
                message: "消息过长".into(),
            });
        }
        self.send_whisper_raw(OP, sender_uid, csrf, talker_id, 2, content)
            .await
    }

    /// Withdraw a previously sent message (`msg_type=5`, `content` = decimal
    /// `msg_key`, WBI-signed query only, never retried).
    pub async fn whisper_withdraw(
        &self,
        talker_id: u64,
        msg_key: u64,
    ) -> Result<WhisperSendReceipt> {
        const OP: &str = "whisper_withdraw";
        let (sender_uid, csrf) = self.ensure_whisper_auth()?;
        if talker_id == 0 {
            return Err(Error::decode(OP, "invalid talker_id"));
        }
        if msg_key == 0 {
            return Err(Error::decode(OP, "invalid msg_key"));
        }
        self.send_whisper_raw(OP, sender_uid, csrf, talker_id, 5, msg_key.to_string())
            .await
    }

    /// Query a single whisper session
    /// (`GET {vc_api_base}/session_svr/v1/session_svr/session_detail`, unsigned).
    /// Maps server `code == 1000004` (never chatted) or `data == null` to
    /// `Ok(None)`.
    pub async fn whisper_session_detail(&self, talker_id: u64) -> Result<Option<WhisperSession>> {
        const OP: &str = "whisper_session_detail";
        if talker_id == 0 {
            return Ok(None);
        }
        let url = format!(
            "{}/session_svr/v1/session_svr/session_detail",
            self.config().vc_api_base
        );
        let params = [
            ("talker_id", talker_id.to_string()),
            ("session_type", SINGLE_CHAT_SESSION_TYPE.to_string()),
            ("build", "0".to_owned()),
            ("mobi_app", "web".to_owned()),
        ];
        let data: Value = match self
            .get_json_with(&url, &params, Some(MESSAGE_REFERER))
            .await
        {
            Ok(v) => v,
            Err(Error::Api {
                code: SESSION_DETAIL_NOT_FOUND_CODE,
                ..
            }) => {
                tracing::debug!(
                    target: "bili_api",
                    op = OP,
                    found = false,
                    "whisper session detail"
                );
                return Ok(None);
            }
            Err(e) => return Err(e),
        };
        let empty_emotes = HashMap::new();
        let session = if data.is_null() {
            None
        } else {
            parse_whisper_session(&data, &empty_emotes)
        };
        tracing::debug!(
            target: "bili_api",
            op = OP,
            found = session.is_some(),
            "whisper session detail"
        );
        Ok(session)
    }

    /// Pin (`pinned = true`, `op_type = 0`) or unpin (`pinned = false`,
    /// `op_type = 1`) a whisper session (`POST .../set_top`, unsigned, never
    /// retried).
    pub async fn whisper_set_top(&self, talker_id: u64, pinned: bool) -> Result<()> {
        const OP: &str = "whisper_set_top";
        let csrf = self.csrf()?;
        if talker_id == 0 {
            return Err(Error::decode(OP, "invalid talker_id"));
        }
        let url = format!(
            "{}/session_svr/v1/session_svr/set_top",
            self.config().vc_api_base
        );
        let form = [
            ("talker_id", talker_id.to_string()),
            ("session_type", SINGLE_CHAT_SESSION_TYPE.to_string()),
            ("op_type", if pinned { "0" } else { "1" }.to_owned()),
            ("build", "0".to_owned()),
            ("mobi_app", "web".to_owned()),
            ("csrf", csrf.clone()),
            ("csrf_token", csrf),
        ];
        self.post_form_with(OP, &url, &form, Some(MESSAGE_REFERER), Some(MESSAGE_ORIGIN))
            .await?;
        tracing::debug!(
            target: "bili_api",
            op = OP,
            pinned,
            "whisper top updated"
        );
        Ok(())
    }

    /// Remove a session from the session list without deleting remote history
    /// (`POST .../remove_session`, unsigned, never retried).
    pub async fn whisper_remove_session(&self, talker_id: u64) -> Result<()> {
        const OP: &str = "whisper_remove_session";
        let csrf = self.csrf()?;
        if talker_id == 0 {
            return Err(Error::decode(OP, "invalid talker_id"));
        }
        let url = format!(
            "{}/session_svr/v1/session_svr/remove_session",
            self.config().vc_api_base
        );
        let form = [
            ("talker_id", talker_id.to_string()),
            ("session_type", SINGLE_CHAT_SESSION_TYPE.to_string()),
            ("build", "0".to_owned()),
            ("mobi_app", "web".to_owned()),
            ("csrf", csrf.clone()),
            ("csrf_token", csrf),
        ];
        self.post_form_with(OP, &url, &form, Some(MESSAGE_REFERER), Some(MESSAGE_ORIGIN))
            .await?;
        tracing::debug!(
            target: "bili_api",
            op = OP,
            "whisper session removed"
        );
        Ok(())
    }

    /// Toggle do-not-disturb for a normal user session
    /// (`POST .../link_setting/v1/link_setting/set_msg_dnd`, unsigned, never
    /// retried).
    pub async fn whisper_set_dnd(&self, talker_id: u64, dnd: bool) -> Result<()> {
        const OP: &str = "whisper_set_dnd";
        let (uid, csrf) = self.ensure_whisper_auth()?;
        if talker_id == 0 {
            return Err(Error::decode(OP, "invalid talker_id"));
        }
        let url = format!(
            "{}/link_setting/v1/link_setting/set_msg_dnd",
            self.config().vc_api_base
        );
        let form = [
            ("uid", uid.to_string()),
            ("dnd_uid", talker_id.to_string()),
            ("setting", if dnd { "1" } else { "0" }.to_owned()),
            ("build", "0".to_owned()),
            ("mobi_app", "web".to_owned()),
            ("csrf", csrf.clone()),
            ("csrf_token", csrf),
        ];
        self.post_form_with(OP, &url, &form, Some(MESSAGE_REFERER), Some(MESSAGE_ORIGIN))
            .await?;
        tracing::debug!(
            target: "bili_api",
            op = OP,
            dnd,
            "whisper dnd updated"
        );
        Ok(())
    }

    fn ensure_whisper_auth(&self) -> Result<(u64, String)> {
        let csrf = self.csrf()?;
        let uid = self.self_uid().ok_or(Error::NotLoggedIn)?;
        Ok((uid, csrf))
    }

    async fn send_whisper_raw(
        &self,
        op: &'static str,
        sender_uid: u64,
        csrf: String,
        talker_id: u64,
        msg_type: i32,
        content: String,
    ) -> Result<WhisperSendReceipt> {
        let dev_id = self.whisper_dev_id(sender_uid);
        let timestamp = crate::client::unix_secs();
        let url = format!("{}/web_im/v1/web_im/send_msg", self.config().vc_api_base);
        let query_params = [
            ("w_sender_uid", sender_uid.to_string()),
            ("w_receiver_id", talker_id.to_string()),
            ("w_dev_id", dev_id.clone()),
        ];
        let form = [
            ("msg[sender_uid]", sender_uid.to_string()),
            ("msg[receiver_id]", talker_id.to_string()),
            ("msg[receiver_type]", SINGLE_CHAT_SESSION_TYPE.to_string()),
            ("msg[msg_type]", msg_type.to_string()),
            ("msg[msg_status]", "0".to_owned()),
            ("msg[content]", content),
            ("msg[timestamp]", timestamp.to_string()),
            ("msg[new_face_version]", "1".to_owned()),
            ("msg[dev_id]", dev_id),
            ("from_firework", "0".to_owned()),
            ("build", "0".to_owned()),
            ("mobi_app", "web".to_owned()),
            ("csrf", csrf.clone()),
            ("csrf_token", csrf),
        ];
        let data = self
            .post_signed_form_data(
                op,
                &url,
                &query_params,
                &form,
                Some(MESSAGE_REFERER),
                Some(MESSAGE_ORIGIN),
            )
            .await?;
        let receipt = parse_send_receipt(&data);
        tracing::debug!(
            target: "bili_api",
            op,
            msg_type,
            emotes = receipt.emotes.len(),
            has_key_hit_toast = receipt.key_hit_toast.is_some(),
            "whisper sent"
        );
        Ok(receipt)
    }
}

fn normalize_im_image_type(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "jpeg" | "jpg" | "image/jpeg" | "image/jpg" => Some("jpeg"),
        "png" | "image/png" => Some("png"),
        "gif" | "image/gif" => Some("gif"),
        _ => None,
    }
}

fn parse_send_receipt(data: &Value) -> WhisperSendReceipt {
    let msg_key = loose_u64_field(data, "msg_key");
    let emotes = parse_emotes_vec(data.get("e_infos"));
    let key_hit_toast = data
        .get("key_hit_infos")
        .and_then(|v| v.get("toast"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    WhisperSendReceipt {
        msg_key,
        emotes,
        key_hit_toast,
    }
}

fn parse_whisper_unread(data: &Value) -> WhisperUnread {
    WhisperUnread {
        follow_unread: loose_u32_field(data, "follow_unread"),
        unfollow_unread: loose_u32_field(data, "unfollow_unread"),
        biz_msg_follow_unread: loose_u32_field(data, "biz_msg_follow_unread"),
        biz_msg_unfollow_unread: loose_u32_field(data, "biz_msg_unfollow_unread"),
        unfollow_push_msg: loose_u32_field(data, "unfollow_push_msg"),
        custom_unread: loose_u32_field(data, "custom_unread"),
        dustbin_unread: loose_u32_field(data, "dustbin_unread"),
        dustbin_push_msg: loose_u32_field(data, "dustbin_push_msg"),
    }
}

fn parse_whisper_sessions(data: &Value, incoming_end_ts: Option<u64>) -> WhisperSessionPage {
    let Some(list) = data.get("session_list").and_then(Value::as_array) else {
        return WhisperSessionPage::default();
    };
    let raw_has_more = loose_bool(data.get("has_more"));
    let raw_last_ts = list
        .last()
        .map(|entry| loose_u64_field(entry, "session_ts"))
        .filter(|&ts| ts > 0);
    let empty_emotes = HashMap::new();
    let sessions: Vec<WhisperSession> = list
        .iter()
        .filter_map(|entry| parse_whisper_session(entry, &empty_emotes))
        .collect();
    let next_end_ts =
        raw_last_ts.filter(|&last| raw_has_more && incoming_end_ts.is_none_or(|prev| last < prev));
    WhisperSessionPage {
        sessions,
        has_more: next_end_ts.is_some(),
        next_end_ts,
    }
}

fn parse_whisper_session(
    v: &Value,
    emotes: &HashMap<String, WhisperEmote>,
) -> Option<WhisperSession> {
    let talker_id = loose_u64_field(v, "talker_id");
    let session_type = loose_i32(v.get("session_type"), 0);
    if talker_id == 0 || session_type != SINGLE_CHAT_SESSION_TYPE {
        return None;
    }
    let account_info = v.get("account_info").and_then(|acc| {
        if !acc.is_object() {
            return None;
        }
        let name = str_field(acc, "name").trim().to_owned();
        let pic_url = https_url_or_empty(str_field(acc, "pic_url"));
        (!name.is_empty() || !pic_url.is_empty()).then_some(WhisperAccountInfo { name, pic_url })
    });
    let last_msg = v
        .get("last_msg")
        .filter(|m| m.is_object())
        .and_then(|m| parse_whisper_msg(m, emotes));
    Some(WhisperSession {
        talker_id,
        session_type,
        top_ts: loose_u64_field(v, "top_ts"),
        is_follow: loose_bool(v.get("is_follow")),
        is_dnd: loose_bool(v.get("is_dnd")),
        session_ts: loose_u64_field(v, "session_ts"),
        ack_seqno: loose_u64_field(v, "ack_seqno"),
        max_seqno: loose_u64_field(v, "max_seqno"),
        unread_count: loose_u32_field(v, "unread_count"),
        biz_msg_unread_count: loose_u32_field(v, "biz_msg_unread_count"),
        system_msg_type: loose_i32(v.get("system_msg_type"), 0),
        account_info,
        last_msg,
        live_status: loose_i32(v.get("live_status"), 0),
    })
}

fn parse_whisper_user_cards(data: &Value, out: &mut HashMap<u64, WhisperUserCard>) {
    let Some(map) = data.as_object() else {
        return;
    };
    for (key, val) in map {
        if !val.is_object() {
            continue;
        }
        let mid = match loose_u64(val.get("mid")) {
            0 => key.trim().parse::<u64>().unwrap_or(0),
            m => m,
        };
        if mid == 0 {
            continue;
        }
        let official = val.get("official").filter(|o| o.is_object());
        let vip = val.get("vip").filter(|o| o.is_object());
        let card = WhisperUserCard {
            mid,
            name: str_field(val, "name").to_owned(),
            face: https_url_or_empty(str_field(val, "face")),
            official_role: official.map(|o| loose_i32(o.get("role"), 0)).unwrap_or(0),
            official_type: official.map(|o| loose_i32(o.get("type"), -1)).unwrap_or(-1),
            official_title: official
                .map(|o| str_field(o, "title").to_owned())
                .unwrap_or_default(),
            vip_status: vip.map(|o| loose_i32(o.get("status"), 0)).unwrap_or(0),
            vip_type: vip.map(|o| loose_i32(o.get("type"), 0)).unwrap_or(0),
            vip_nickname_color: vip
                .map(|o| str_field(o, "nickname_color").trim().to_owned())
                .unwrap_or_default(),
        };
        out.insert(mid, card);
    }
}

fn parse_whisper_messages(data: &Value) -> WhisperMsgPage {
    let emotes = parse_emotes(data.get("e_infos"));
    let raw_min = loose_u64_field(data, "min_seqno");
    let min_seqno = (raw_min > 0 && raw_min != u64::MAX).then_some(raw_min);
    let raw_max = loose_u64_field(data, "max_seqno");
    let max_seqno = (raw_max > 0 && raw_max != u64::MAX).then_some(raw_max);
    let raw_has_more = loose_bool(data.get("has_more"));
    let mut messages: Vec<WhisperMsg> = data
        .get("messages")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| parse_whisper_msg(m, &emotes))
                .collect()
        })
        .unwrap_or_default();
    // API returns newest-first; flip to chronological ascending (oldest -> newest).
    messages.reverse();
    WhisperMsgPage {
        messages,
        has_more: raw_has_more && min_seqno.is_some(),
        min_seqno,
        max_seqno,
    }
}

fn parse_emotes_vec(v: Option<&Value>) -> Vec<WhisperEmote> {
    let mut out = Vec::new();
    let Some(arr) = v.and_then(Value::as_array) else {
        return out;
    };
    for item in arr {
        let text = str_field(item, "text").trim();
        if text.is_empty() {
            continue;
        }
        let static_raw = first_non_empty(&[str_field(item, "url"), str_field(item, "uri")]);
        let (url, anim_url) = crate::feed::resolve_emote_urls(
            static_raw,
            str_field(item, "webp_url"),
            str_field(item, "gif_url"),
        );
        if url.is_empty() {
            continue;
        }
        let size = if loose_i32(item.get("size"), 1) == 2 {
            2
        } else {
            1
        };
        out.push(WhisperEmote {
            text: text.to_owned(),
            url,
            anim_url,
            size,
        });
    }
    out
}

fn parse_emotes(v: Option<&Value>) -> HashMap<String, WhisperEmote> {
    let mut out = HashMap::new();
    for em in parse_emotes_vec(v) {
        out.insert(em.text.clone(), em);
    }
    out
}

fn parse_whisper_msg(v: &Value, emotes: &HashMap<String, WhisperEmote>) -> Option<WhisperMsg> {
    let msg_type = loose_i32(v.get("msg_type"), 0);
    let msg_status = loose_i32(v.get("msg_status"), 0);
    // Filter recall control frames (msg_type == 5) and system-recalled messages (msg_status == 2).
    if msg_type == 5 || msg_status == 2 {
        return None;
    }
    let msg_seqno = loose_u64_field(v, "msg_seqno");
    let msg_key = loose_u64_field(v, "msg_key");
    if msg_type == 0 && msg_seqno == 0 && msg_key == 0 {
        return None;
    }
    let raw_content = str_field(v, "content");
    let body = parse_whisper_body(msg_type, msg_status, raw_content, emotes);
    Some(WhisperMsg {
        msg_key,
        msg_seqno,
        sender_uid: loose_u64_field(v, "sender_uid"),
        receiver_id: loose_u64_field(v, "receiver_id"),
        receiver_type: loose_i32(v.get("receiver_type"), 1),
        msg_type,
        msg_status,
        timestamp: loose_i64(v.get("timestamp")),
        msg_source: loose_i32(v.get("msg_source"), 0),
        body,
    })
}

/// Pure parser turning `(msg_type, msg_status, raw_content, e_infos)` into a
/// structured [`WhisperBody`].
///
/// When `msg_status == 1` (recalled by user), `raw_content` is never parsed or
/// retained so recalled message text can never leak to the UI.
pub fn parse_whisper_body(
    msg_type: i32,
    msg_status: i32,
    raw_content: &str,
    emotes: &HashMap<String, WhisperEmote>,
) -> WhisperBody {
    if msg_status == 1 {
        return WhisperBody::Recalled;
    }
    match msg_type {
        1 => parse_text_body(raw_content, emotes),
        2 | 6 => parse_image_body(raw_content, msg_type == 6, msg_status == 50),
        7 => parse_share_v2_body(raw_content),
        10 => parse_notify_body(raw_content),
        11 => parse_video_card_body(raw_content),
        12 => parse_article_card_body(raw_content),
        13 => parse_picture_card_body(raw_content),
        14 => parse_common_share_body(raw_content),
        16 => parse_auto_reply_push_body(raw_content),
        18 => parse_system_tip_body(raw_content),
        19 => WhisperBody::Unsupported {
            msg_type: 19,
            hint: "电脑端暂不支持，请至 APP 查看",
        },
        other => WhisperBody::Unsupported {
            msg_type: other,
            hint: "暂不支持该消息类型",
        },
    }
}

/// Single-line preview summary shown in the left whisper session list.
pub fn whisper_msg_preview(body: &WhisperBody) -> String {
    match body {
        WhisperBody::Text { text, .. } => collapse_ws(text),
        WhisperBody::Image { expired: true, .. } => "[图片已失效]".to_owned(),
        WhisperBody::Image {
            is_sticker: true, ..
        } => "[表情]".to_owned(),
        WhisperBody::Image { .. } => "[图片]".to_owned(),
        WhisperBody::ShareCard(card) => {
            let title = collapse_ws(&card.title);
            if title.is_empty() {
                format!("[{}]", card.source_label)
            } else {
                format!("[{}] {title}", card.source_label)
            }
        }
        WhisperBody::NotifyCard(card) => {
            let title = collapse_ws(&card.title);
            if !title.is_empty() {
                title
            } else {
                let text = collapse_ws(&card.text);
                if text.is_empty() {
                    "[通知]".to_owned()
                } else {
                    text
                }
            }
        }
        WhisperBody::SystemTip(spans) => {
            let joined: String = spans.iter().map(|s| s.text.as_str()).collect();
            collapse_ws(&joined)
        }
        WhisperBody::Recalled => "[撤回了一条消息]".to_owned(),
        WhisperBody::Unsupported { hint, .. } => format!("[{hint}]"),
    }
}

fn parse_text_body(raw_content: &str, emotes: &HashMap<String, WhisperEmote>) -> WhisperBody {
    let text = match serde_json::from_str::<Value>(raw_content) {
        Ok(Value::Object(map)) => map
            .get("content")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .unwrap_or_else(|| raw_content.to_owned()),
        _ => raw_content.to_owned(),
    };
    let mut spans = Vec::new();
    if !text.is_empty() {
        if emotes.is_empty() {
            scan_plain_segment(&text, &mut spans);
        } else {
            let mut pos = 0usize;
            let mut scan = 0usize;
            while let Some(rel_open) = text[scan..].find('[') {
                let open = scan + rel_open;
                let Some(rel_close) = text[open + 1..].find(']') else {
                    break;
                };
                let close = open + 1 + rel_close;
                if let Some(rel_inner) = text[open + 1..close].find('[') {
                    scan = open + 1 + rel_inner;
                    continue;
                }
                let token = &text[open..=close];
                if let Some(em) = emotes.get(token) {
                    if open > pos {
                        scan_plain_segment(&text[pos..open], &mut spans);
                    }
                    spans.push(ReplySpan::Emote {
                        name: em.text.clone(),
                        url: em.url.clone(),
                        anim_url: em.anim_url.clone(),
                        large: em.size == 2,
                    });
                    pos = close + 1;
                    scan = pos;
                } else {
                    scan = close + 1;
                }
            }
            if pos < text.len() {
                scan_plain_segment(&text[pos..], &mut spans);
            }
        }
    }
    WhisperBody::Text { text, spans }
}

fn parse_image_body(raw_content: &str, is_sticker: bool, expired: bool) -> WhisperBody {
    if expired {
        return WhisperBody::Image {
            url: String::new(),
            width: 0,
            height: 0,
            is_sticker,
            expired: true,
        };
    }
    let v: Value = serde_json::from_str(raw_content).unwrap_or(Value::Null);
    WhisperBody::Image {
        url: https_url_or_empty(str_field(&v, "url")),
        width: loose_u32_field(&v, "width"),
        height: loose_u32_field(&v, "height"),
        is_sticker,
        expired: false,
    }
}

fn parse_share_v2_body(raw_content: &str) -> WhisperBody {
    let v: Value = serde_json::from_str(raw_content).unwrap_or(Value::Null);
    let source = loose_i32(v.get("source"), 0);
    let id = loose_u64_field(&v, "id");
    let bvid = str_field(&v, "bvid").trim();
    let raw_title = str_field(&v, "title").trim();
    let headline = str_field(&v, "headline").trim();
    let title = if !raw_title.is_empty() {
        raw_title.to_owned()
    } else {
        headline.to_owned()
    };
    let summary = if !headline.is_empty() && headline != title {
        headline.to_owned()
    } else {
        String::new()
    };
    let author = str_field(&v, "author").trim().to_owned();
    let cover = https_url_or_empty(str_field(&v, "thumb"));
    let raw_url = str_field(&v, "url");
    let source_desc = str_field(&v, "source_desc").trim();

    let fallback_url = || validated_url_target(raw_url);
    let (kind, default_label, target) = match source {
        5 => {
            let target = (!bvid.is_empty())
                .then(|| validated_url_target(&format!("https://www.bilibili.com/video/{bvid}")))
                .flatten()
                .or_else(|| {
                    (id > 0)
                        .then(|| RichTarget::Url(format!("https://www.bilibili.com/video/av{id}")))
                })
                .or_else(fallback_url);
            (WhisperShareKind::Video, "视频", target)
        }
        6 => {
            let target = if id > 0 {
                Some(RichTarget::Url(format!(
                    "https://www.bilibili.com/read/cv{id}"
                )))
            } else {
                fallback_url()
            };
            (WhisperShareKind::Article, "专栏", target)
        }
        11 => {
            let target = if id > 0 {
                Some(RichTarget::Url(format!("https://t.bilibili.com/{id}")))
            } else {
                fallback_url()
            };
            (WhisperShareKind::Dynamic, "动态", target)
        }
        7 => {
            let target = if id > 0 {
                Some(RichTarget::Url(format!(
                    "https://www.bilibili.com/bangumi/play/ss{id}"
                )))
            } else {
                fallback_url()
            };
            (WhisperShareKind::Bangumi, "番剧", target)
        }
        16 => {
            let target = if id > 0 {
                Some(RichTarget::Url(format!(
                    "https://www.bilibili.com/bangumi/play/ep{id}"
                )))
            } else {
                fallback_url()
            };
            (WhisperShareKind::Bangumi, "番剧", target)
        }
        2 => (WhisperShareKind::Picture, "相簿", fallback_url()),
        _ => (WhisperShareKind::Other, "分享", fallback_url()),
    };
    let source_label = if source_desc.is_empty() {
        default_label.to_owned()
    } else {
        source_desc.to_owned()
    };
    WhisperBody::ShareCard(WhisperShareCard {
        kind,
        title,
        summary,
        author,
        cover,
        duration: 0,
        attach_text: String::new(),
        source_label,
        target,
    })
}

fn parse_video_card_body(raw_content: &str) -> WhisperBody {
    let v: Value = serde_json::from_str(raw_content).unwrap_or(Value::Null);
    let bvid = str_field(&v, "bvid").trim();
    let rid = loose_u64_field(&v, "rid");
    let target = (!bvid.is_empty())
        .then(|| validated_url_target(&format!("https://www.bilibili.com/video/{bvid}")))
        .flatten()
        .or_else(|| {
            (rid > 0).then(|| RichTarget::Url(format!("https://www.bilibili.com/video/av{rid}")))
        });
    let raw_title = str_field(&v, "title").trim();
    let title = if !raw_title.is_empty() {
        raw_title.to_owned()
    } else if !bvid.is_empty() {
        bvid.to_owned()
    } else if rid > 0 {
        format!("视频 av{rid}")
    } else {
        "视频推送".to_owned()
    };
    let attach_text = v
        .get("attach_msg")
        .map(|a| str_field(a, "content").trim().to_owned())
        .unwrap_or_default();
    WhisperBody::ShareCard(WhisperShareCard {
        kind: WhisperShareKind::Video,
        title,
        summary: str_field(&v, "desc").trim().to_owned(),
        author: String::new(),
        cover: https_url_or_empty(str_field(&v, "cover")),
        duration: loose_u32_field(&v, "times"),
        attach_text,
        source_label: "视频".to_owned(),
        target,
    })
}

fn parse_article_card_body(raw_content: &str) -> WhisperBody {
    let v: Value = serde_json::from_str(raw_content).unwrap_or(Value::Null);
    let rid = loose_u64_field(&v, "rid");
    let target =
        (rid > 0).then(|| RichTarget::Url(format!("https://www.bilibili.com/read/cv{rid}")));
    let raw_title = str_field(&v, "title").trim();
    let title = if !raw_title.is_empty() {
        raw_title.to_owned()
    } else if rid > 0 {
        format!("专栏 cv{rid}")
    } else {
        "专栏推送".to_owned()
    };
    let cover = v
        .get("image_urls")
        .and_then(Value::as_array)
        .and_then(|arr| arr.iter().find_map(Value::as_str))
        .map(https_url_or_empty)
        .unwrap_or_default();
    let attach_text = v
        .get("attach_msg")
        .map(|a| str_field(a, "content").trim().to_owned())
        .unwrap_or_default();
    WhisperBody::ShareCard(WhisperShareCard {
        kind: WhisperShareKind::Article,
        title,
        summary: str_field(&v, "summary").trim().to_owned(),
        author: str_field(&v, "author").trim().to_owned(),
        cover,
        duration: 0,
        attach_text,
        source_label: "专栏".to_owned(),
        target,
    })
}

fn parse_picture_card_body(raw_content: &str) -> WhisperBody {
    let v: Value = serde_json::from_str(raw_content).unwrap_or(Value::Null);
    WhisperBody::ShareCard(WhisperShareCard {
        kind: WhisperShareKind::Picture,
        title: str_field(&v, "title").trim().to_owned(),
        summary: String::new(),
        author: String::new(),
        cover: https_url_or_empty(str_field(&v, "pic_url")),
        duration: 0,
        attach_text: String::new(),
        source_label: "图片".to_owned(),
        target: validated_url_target(str_field(&v, "jump_url")),
    })
}

fn parse_common_share_body(raw_content: &str) -> WhisperBody {
    let v: Value = serde_json::from_str(raw_content).unwrap_or(Value::Null);
    let source = str_field(&v, "source").trim();
    let kind = if source == "直播" {
        WhisperShareKind::Live
    } else {
        WhisperShareKind::Other
    };
    let source_label = if source.is_empty() {
        "分享".to_owned()
    } else {
        source.to_owned()
    };
    WhisperBody::ShareCard(WhisperShareCard {
        kind,
        title: str_field(&v, "title").trim().to_owned(),
        summary: str_field(&v, "desc").trim().to_owned(),
        author: str_field(&v, "author").trim().to_owned(),
        cover: https_url_or_empty(str_field(&v, "cover")),
        duration: 0,
        attach_text: String::new(),
        source_label,
        target: validated_url_target(str_field(&v, "url")),
    })
}

fn parse_notify_body(raw_content: &str) -> WhisperBody {
    let v: Value = serde_json::from_str(raw_content).unwrap_or(Value::Null);
    let title = str_field(&v, "title").trim().to_owned();
    let (text, text_spans) = parse_sys_msg_content(str_field(&v, "text"), "");
    let modules = v
        .get("modules")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|m| {
                    let t = str_field(m, "title").trim().to_owned();
                    let d = str_field(m, "detail").trim().to_owned();
                    (!t.is_empty() || !d.is_empty()).then_some(WhisperNotifyModule {
                        title: t,
                        detail: d,
                    })
                })
                .collect()
        })
        .unwrap_or_default();

    let mut links = Vec::new();
    for (uri_key, cfg_key, text_key) in [
        ("jump_uri", "jump_uri_config", "jump_text"),
        ("jump_uri_2", "jump_uri_2_config", "jump_text_2"),
        ("jump_uri_3", "jump_uri_3_config", "jump_text_3"),
    ] {
        let cfg = v.get(cfg_key);
        let target = [
            cfg.map(|c| str_field(c, "web_uri")).unwrap_or(""),
            cfg.map(|c| str_field(c, "all_uri")).unwrap_or(""),
            str_field(&v, uri_key),
        ]
        .into_iter()
        .find_map(validated_url_target);
        if let Some(target) = target {
            let label = first_non_empty(&[
                cfg.map(|c| str_field(c, "text")).unwrap_or(""),
                str_field(&v, text_key),
                "查看详情",
            ]);
            links.push(WhisperNotifyLink {
                text: label.to_owned(),
                target,
            });
        }
    }

    WhisperBody::NotifyCard(WhisperNotifyCard {
        title,
        text,
        text_spans,
        modules,
        links,
    })
}

fn parse_auto_reply_push_body(raw_content: &str) -> WhisperBody {
    let v: Value = serde_json::from_str(raw_content).unwrap_or(Value::Null);
    let title = str_field(&v, "main_title").trim().to_owned();
    let (text, text_spans) = parse_sys_msg_content(str_field(&v, "reply_content"), "");
    let mut modules = Vec::new();
    let mut links = Vec::new();
    if let Some(cards) = v.get("sub_cards").and_then(Value::as_array) {
        for card in cards {
            let label = first_non_empty(&[
                str_field(card, "field1"),
                str_field(card, "field2"),
                str_field(card, "field3"),
                str_field(card, "field4"),
            ]);
            if let Some(target) = validated_url_target(str_field(card, "jump_url")) {
                links.push(WhisperNotifyLink {
                    text: if label.is_empty() {
                        "查看详情".to_owned()
                    } else {
                        label.to_owned()
                    },
                    target,
                });
            } else if !label.is_empty() {
                let detail = str_field(card, "field2").trim();
                modules.push(WhisperNotifyModule {
                    title: label.to_owned(),
                    detail: if detail == label {
                        String::new()
                    } else {
                        detail.to_owned()
                    },
                });
            }
        }
    }
    WhisperBody::NotifyCard(WhisperNotifyCard {
        title,
        text,
        text_spans,
        modules,
        links,
    })
}

fn parse_system_tip_body(raw_content: &str) -> WhisperBody {
    let outer: Value = serde_json::from_str(raw_content).unwrap_or(Value::Null);
    let inner = match outer.get("content").and_then(Value::as_str) {
        Some(s) => s,
        None => raw_content,
    };
    if let Ok(items) = serde_json::from_str::<Vec<Value>>(inner) {
        let spans: Vec<WhisperTipSpan> = items
            .iter()
            .filter_map(|el| {
                let text = str_field(el, "text");
                if text.is_empty() {
                    return None;
                }
                let target = validated_url_target(str_field(el, "jump_url"));
                Some(WhisperTipSpan {
                    text: text.to_owned(),
                    target,
                })
            })
            .collect();
        if !spans.is_empty() {
            return WhisperBody::SystemTip(spans);
        }
    }
    let fallback = inner.trim();
    let spans = if fallback.is_empty() {
        Vec::new()
    } else {
        vec![WhisperTipSpan {
            text: fallback.to_owned(),
            target: None,
        }]
    };
    WhisperBody::SystemTip(spans)
}

fn validated_url_target(raw: &str) -> Option<RichTarget> {
    let url = normalize_url(raw)?;
    classify_url(&url)?;
    Some(RichTarget::Url(url))
}

fn https_url_or_empty(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        https_cover(trimmed)
    }
}

fn first_non_empty<'a>(candidates: &[&'a str]) -> &'a str {
    candidates
        .iter()
        .map(|s| s.trim())
        .find(|s| !s.is_empty())
        .unwrap_or("")
}

fn collapse_ws(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev_space = true;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Loose `u64` deserialization accepting JSON integer or decimal string
/// without going through `f64` (preserves 19-digit `msg_key` and `u64::MAX`).
fn loose_u64(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

fn loose_u64_field(v: &Value, key: &str) -> u64 {
    loose_u64(v.get(key))
}

fn loose_u32_field(v: &Value, key: &str) -> u32 {
    loose_u64_field(v, key).min(u64::from(u32::MAX)) as u32
}

fn loose_i64(v: Option<&Value>) -> i64 {
    match v {
        Some(Value::Number(n)) => n.as_i64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<i64>().unwrap_or(0),
        _ => 0,
    }
}

fn loose_i32(v: Option<&Value>, default: i32) -> i32 {
    match v {
        Some(Value::Number(n)) => n
            .as_i64()
            .and_then(|x| i32::try_from(x).ok())
            .unwrap_or(default),
        Some(Value::String(s)) => s.trim().parse::<i32>().unwrap_or(default),
        _ => default,
    }
}

fn loose_bool(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_i64().is_some_and(|x| x != 0),
        Some(Value::String(s)) => matches!(s.trim(), "1" | "true"),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::{mock_client, mount_nav};
    use crate::error::Error;
    use crate::session::{Secret, Session};
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn ok(data: Value) -> Value {
        json!({"code": 0, "message": "0", "data": data})
    }

    fn load_test_session(client: &Client) {
        client.load_session(&Session::new(
            Secret::new("fixture-sess"),
            Secret::new("fixture-jct"),
            "10001".into(),
            "fixture-ck".into(),
            None,
            Secret::new("fixture-refresh"),
        ));
    }

    #[tokio::test]
    async fn self_uid_reads_and_clears_dede_user_id() {
        let server = MockServer::start().await;
        let client = mock_client(&server).await;
        assert_eq!(client.self_uid(), None);
        load_test_session(&client);
        assert_eq!(client.self_uid(), Some(10001));
        client.clear_session();
        assert_eq!(client.self_uid(), None);
    }

    #[tokio::test]
    async fn whisper_unread_parses_all_eight_fields_and_d3_chat_total() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/session_svr/v1/session_svr/single_unread"))
            .and(header("referer", MESSAGE_REFERER))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "follow_unread": 3,
                "unfollow_unread": 2,
                "biz_msg_follow_unread": 7,
                "biz_msg_unfollow_unread": 4,
                "unfollow_push_msg": 1,
                "custom_unread": 5,
                "dustbin_unread": 9,
                "dustbin_push_msg": 6
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let u = client.whisper_unread().await.expect("unread");
        assert_eq!(u.follow_unread, 3);
        assert_eq!(u.unfollow_unread, 2);
        assert_eq!(u.biz_msg_follow_unread, 7);
        assert_eq!(u.biz_msg_unfollow_unread, 4);
        assert_eq!(u.unfollow_push_msg, 1);
        assert_eq!(u.custom_unread, 5);
        assert_eq!(u.dustbin_unread, 9);
        assert_eq!(u.dustbin_push_msg, 6);
        assert_eq!(u.chat_unread(), 5, "D3 sums follow + unfollow only");

        let reqs = server.received_requests().await.unwrap();
        let q = reqs[0].url.query().unwrap_or("");
        assert!(q.contains("unread_type=0"), "{q}");
        assert!(q.contains("show_dustbin=1"), "{q}");
        assert!(
            !q.contains("w_rid="),
            "single_unread must stay unsigned: {q}"
        );
    }

    #[tokio::test]
    async fn whisper_sessions_all_unfollow_paging_filter_and_anti_loop() {
        let server = MockServer::start().await;
        mount_nav(&server).await;

        Mock::given(method("GET"))
            .and(path("/session_svr/v1/session_svr/get_sessions"))
            .and(header("referer", MESSAGE_REFERER))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "has_more": 1,
                "session_list": [
                    {
                        "talker_id": 1001,
                        "session_type": 1,
                        "top_ts": 1_700_000_999_000_000u64,
                        "is_follow": 1,
                        "is_dnd": 0,
                        "session_ts": 1_700_000_200_000_000u64,
                        "ack_seqno": 10,
                        "max_seqno": 12,
                        "unread_count": 2,
                        "biz_msg_unread_count": 0,
                        "system_msg_type": 0,
                        "last_msg": {
                            "sender_uid": 1001,
                            "receiver_id": 10001,
                            "receiver_type": 1,
                            "msg_type": 1,
                            "content": r#"{"content":"你好"}"#,
                            "msg_seqno": 12,
                            "timestamp": 1_700_000_200,
                            "msg_key": 7412345678901234567u64,
                            "msg_status": 0
                        }
                    },
                    {
                        "talker_id": 8888,
                        "session_type": 2,
                        "session_ts": 1_700_000_150_000_000u64
                    },
                    {
                        "talker_id": 2002,
                        "session_type": 1,
                        "top_ts": 0,
                        "is_follow": 0,
                        "is_dnd": 1,
                        "session_ts": 1_700_000_100_000_000u64,
                        "ack_seqno": 5,
                        "max_seqno": 6,
                        "unread_count": 0,
                        "biz_msg_unread_count": 1,
                        "system_msg_type": 7,
                        "account_info": {
                            "name": "UP主小助手",
                            "pic_url": "http://i0.hdslb.com/bfs/face/helper.png"
                        }
                    }
                ]
            }))))
            .up_to_n_times(1)
            .mount(&server)
            .await;

        // Second request returns stalled end_ts -> anti-loop must stop paging.
        Mock::given(method("GET"))
            .and(path("/session_svr/v1/session_svr/get_sessions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "has_more": 1,
                "session_list": [
                    {
                        "talker_id": 3003,
                        "session_type": 1,
                        "session_ts": 1_700_000_100_000_000u64,
                        "is_follow": 0
                    }
                ]
            }))))
            .up_to_n_times(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let p1 = client
            .whisper_sessions(WhisperSessionFilter::All, None, 20)
            .await
            .expect("page 1");
        assert_eq!(p1.sessions.len(), 2, "group chat session_type=2 filtered");
        assert!(p1.has_more);
        assert_eq!(p1.next_end_ts, Some(1_700_000_100_000_000));
        assert_eq!(p1.sessions[0].talker_id, 1001);
        assert_eq!(
            p1.sessions[0].last_msg.as_ref().unwrap().msg_key,
            7412345678901234567
        );
        assert_eq!(
            p1.sessions[1].account_info.as_ref().unwrap().pic_url,
            "https://i0.hdslb.com/bfs/face/helper.png"
        );

        let p2 = client
            .whisper_sessions(WhisperSessionFilter::Unfollow, p1.next_end_ts, 20)
            .await
            .expect("page 2");
        assert!(!p2.has_more, "non-decreasing end_ts stops paging");
        assert_eq!(p2.next_end_ts, None);

        let reqs = server.received_requests().await.unwrap();
        let sess_reqs: Vec<_> = reqs
            .iter()
            .filter(|r| r.url.path() == "/session_svr/v1/session_svr/get_sessions")
            .collect();
        let q1 = sess_reqs[0].url.query().unwrap_or("");
        assert!(q1.contains("session_type=1"), "{q1}");
        assert!(q1.contains("group_fold=1"), "{q1}");
        assert!(q1.contains("unfollow_fold=0"), "{q1}");
        assert!(q1.contains("sort_rule=2"), "{q1}");
        assert!(q1.contains("w_rid="), "must be WBI signed: {q1}");
        assert!(!q1.contains("statistics="), "{q1}");
        let q2 = sess_reqs[1].url.query().unwrap_or("");
        assert!(q2.contains("session_type=2"), "{q2}");
        assert!(q2.contains("end_ts=1700000100000000"), "{q2}");
    }

    #[tokio::test]
    async fn whisper_user_cards_chunks_over_50_handles_strings_nulls_and_missing() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/polymer/pc-electron/v1/user/cards"))
            .and(header("referer", MESSAGE_REFERER))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "1": {
                    "mid": "1",
                    "name": "用户甲",
                    "face": "http://i0.hdslb.com/bfs/face/1.jpg",
                    "official": {"role": 1, "type": 0, "title": "知名UP主"},
                    "vip": {"status": 1, "type": 2, "due_date": "1800000000000", "role": "3", "nickname_color": "#FB7299"},
                    "name_render": null
                },
                "2": {
                    "mid": 2,
                    "name": "用户乙",
                    "face": "//i0.hdslb.com/bfs/face/2.jpg",
                    "official": null,
                    "vip": null
                }
            }))))
            .up_to_n_times(1)
            .mount(&server)
            .await;

        Mock::given(method("GET"))
            .and(path("/x/polymer/pc-electron/v1/user/cards"))
            .and(header("referer", MESSAGE_REFERER))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "55": {
                    "mid": "55",
                    "name": "第二批用户",
                    "face": "https://i0.hdslb.com/bfs/face/55.jpg"
                }
            }))))
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        // Empty / zero uids -> no network request.
        assert!(client.whisper_user_cards(&[0, 0]).await.unwrap().is_empty());

        // 55 unique uids plus duplicates and 0 -> 2 HTTP batches (50 + 5).
        let mut uids: Vec<u64> = (1..=55).collect();
        uids.push(1);
        uids.push(0);
        let cards = client.whisper_user_cards(&uids).await.expect("cards");
        assert_eq!(cards.len(), 3, "missing uids silently omitted");
        assert_eq!(cards[&1].name, "用户甲");
        assert_eq!(cards[&1].face, "https://i0.hdslb.com/bfs/face/1.jpg");
        assert_eq!(cards[&1].official_role, 1);
        assert_eq!(cards[&1].official_type, 0);
        assert_eq!(cards[&1].vip_nickname_color, "#FB7299");
        assert_eq!(cards[&2].face, "https://i0.hdslb.com/bfs/face/2.jpg");
        assert_eq!(cards[&2].official_type, -1);
        assert_eq!(cards[&55].name, "第二批用户");

        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 2);
        let first_uids = reqs[0]
            .url
            .query_pairs()
            .find(|(k, _)| k == "uids")
            .unwrap()
            .1;
        assert_eq!(first_uids.split(',').count(), 50);
        let second_uids = reqs[1]
            .url
            .query_pairs()
            .find(|(k, _)| k == "uids")
            .unwrap()
            .1;
        assert_eq!(second_uids.split(',').count(), 5);
    }

    #[tokio::test]
    async fn whisper_messages_reverses_filters_handles_empty_sentinel_and_should_ack() {
        let server = MockServer::start().await;
        mount_nav(&server).await;

        // Response 1: newest-first with msg_type=5 and msg_status=2 filtered out.
        Mock::given(method("GET"))
            .and(path("/svr_sync/v1/svr_sync/fetch_session_msgs"))
            .and(header("referer", MESSAGE_REFERER))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "has_more": 1,
                "min_seqno": 100,
                "max_seqno": 104,
                "e_infos": [
                    {"text": "[doge]", "url": "http://i0.hdslb.com/bfs/emote/doge.png", "size": 1}
                ],
                "messages": [
                    {
                        "sender_uid": 200, "receiver_id": 10001, "receiver_type": 1,
                        "msg_type": 5, "msg_status": 0, "msg_seqno": 104, "msg_key": 904,
                        "timestamp": 1700000040, "content": "903"
                    },
                    {
                        "sender_uid": 200, "receiver_id": 10001, "receiver_type": 1,
                        "msg_type": 1, "msg_status": 2, "msg_seqno": 103, "msg_key": 903,
                        "timestamp": 1700000030, "content": r#"{"content":"系统撤回"}"#
                    },
                    {
                        "sender_uid": 200, "receiver_id": 10001, "receiver_type": 1,
                        "msg_type": 1, "msg_status": 0, "msg_seqno": 102, "msg_key": 902,
                        "timestamp": 1700000020, "content": r#"{"content":"新消息[doge]"}"#
                    },
                    {
                        "sender_uid": 10001, "receiver_id": 200, "receiver_type": 1,
                        "msg_type": 1, "msg_status": 0, "msg_seqno": 100, "msg_key": 900,
                        "timestamp": 1700000010, "content": r#"{"content":"旧消息"}"#
                    }
                ]
            }))))
            .up_to_n_times(1)
            .mount(&server)
            .await;

        // Response 2: empty session sentinel (min_seqno = u64::MAX, max_seqno = 0, messages = null).
        Mock::given(method("GET"))
            .and(path("/svr_sync/v1/svr_sync/fetch_session_msgs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "has_more": 0,
                "min_seqno": u64::MAX,
                "max_seqno": 0,
                "messages": null
            }))))
            .up_to_n_times(1)
            .mount(&server)
            .await;

        // Response 3: single msg_type=18 system tip -> should_ack() == false.
        Mock::given(method("GET"))
            .and(path("/svr_sync/v1/svr_sync/fetch_session_msgs"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "has_more": 0,
                "min_seqno": 1,
                "max_seqno": 1,
                "messages": [
                    {
                        "sender_uid": 200, "receiver_id": 10001, "receiver_type": 1,
                        "msg_type": 18, "msg_status": 0, "msg_seqno": 1, "msg_key": 1,
                        "timestamp": 1700000000,
                        "content": r#"{"content":"[{\"text\":\"对方未关注你，最多发1条消息\"}]"}"#
                    }
                ]
            }))))
            .up_to_n_times(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        let p1 = client
            .whisper_messages(200, WhisperFetchCursor::Initial, 20)
            .await
            .expect("initial");
        assert!(p1.has_more);
        assert_eq!(p1.min_seqno, Some(100));
        assert_eq!(p1.max_seqno, Some(104));
        assert!(p1.should_ack());
        assert_eq!(
            p1.messages.iter().map(|m| m.msg_seqno).collect::<Vec<_>>(),
            [100, 102]
        );
        match &p1.messages[1].body {
            WhisperBody::Text { spans, .. } => {
                assert_eq!(
                    spans,
                    &[
                        ReplySpan::Text("新消息".into()),
                        ReplySpan::Emote {
                            name: "[doge]".into(),
                            url: "https://i0.hdslb.com/bfs/emote/doge.png".into(),
                            anim_url: None,
                            large: false,
                        }
                    ]
                );
            }
            other => panic!("expected text, got {other:?}"),
        }

        let p2 = client
            .whisper_messages(200, WhisperFetchCursor::NewerThan(104), 20)
            .await
            .expect("empty newer");
        assert!(!p2.has_more);
        assert_eq!(p2.min_seqno, None);
        assert_eq!(p2.max_seqno, None);
        assert!(!p2.should_ack());
        assert!(p2.messages.is_empty());

        let p3 = client
            .whisper_messages(200, WhisperFetchCursor::OlderThan(100), 20)
            .await
            .expect("tip only");
        assert_eq!(p3.messages.len(), 1);
        assert!(!p3.should_ack(), "single msg_type=18 must skip ack");
    }

    #[tokio::test]
    async fn whisper_ack_sends_form_origin_referer_and_maps_errors_without_retry() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/session_svr/v1/session_svr/update_ack"))
            .and(header("referer", MESSAGE_REFERER))
            .and(header("origin", MESSAGE_ORIGIN))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"code": 0, "message": "0"})),
            )
            .expect(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        // Missing csrf -> NotLoggedIn without hitting network.
        assert!(matches!(
            client.whisper_ack(200, 105).await,
            Err(Error::NotLoggedIn)
        ));

        load_test_session(&client);
        client.whisper_ack(200, 105).await.expect("ack ok");
        let reqs = server.received_requests().await.unwrap();
        let body = String::from_utf8_lossy(&reqs[0].body);
        for want in [
            "talker_id=200",
            "session_type=1",
            "ack_seqno=105",
            "build=0",
            "mobi_app=web",
            "csrf=fixture-jct",
            "csrf_token=fixture-jct",
        ] {
            assert!(body.contains(want), "{want} missing in {body}");
        }

        // -101, -111, HTTP 412 error mappings (each exactly 1 attempt, no retry).
        for (status, resp_body, check) in [
            (
                200u16,
                json!({"code": -101, "message": "未登录"}),
                "not_logged_in",
            ),
            (
                200u16,
                json!({"code": -111, "message": "csrf"}),
                "csrf_invalid",
            ),
            (412u16, json!({}), "blocked"),
        ] {
            let s = MockServer::start().await;
            let tpl = if status == 412 {
                ResponseTemplate::new(412).set_body_string("<html>blocked</html>")
            } else {
                ResponseTemplate::new(status).set_body_json(resp_body)
            };
            Mock::given(method("POST"))
                .and(path("/session_svr/v1/session_svr/update_ack"))
                .respond_with(tpl)
                .expect(1)
                .mount(&s)
                .await;
            let c = mock_client(&s).await;
            load_test_session(&c);
            let err = c.whisper_ack(200, 105).await.expect_err(check);
            match check {
                "not_logged_in" => assert!(matches!(err, Error::NotLoggedIn), "{err:?}"),
                "csrf_invalid" => assert!(
                    matches!(err, Error::CsrfInvalid { op: "whisper_ack" }),
                    "{err:?}"
                ),
                "blocked" => assert!(
                    matches!(err, Error::Blocked { op: "whisper_ack" }),
                    "{err:?}"
                ),
                _ => unreachable!(),
            }
        }
    }

    #[test]
    fn parse_whisper_body_covers_all_msg_types_and_recalled_drops_content() {
        let mut emotes = HashMap::new();
        emotes.insert(
            "[tv_doge]".into(),
            WhisperEmote {
                text: "[tv_doge]".into(),
                url: "https://i0.hdslb.com/bfs/emote/tv_doge.png".into(),
                anim_url: Some("https://i0.hdslb.com/bfs/emote/tv_doge.gif".into()),
                size: 2,
            },
        );

        // Recalled (msg_status == 1) MUST discard raw content completely.
        let recalled = parse_whisper_body(1, 1, r#"{"content":"秘密原文不可泄露"}"#, &emotes);
        assert_eq!(recalled, WhisperBody::Recalled);
        assert!(!format!("{recalled:?}").contains("秘密原文"));
        assert_eq!(whisper_msg_preview(&recalled), "[撤回了一条消息]");

        // 1: Text with emote + bare URL + BV + nested bracket.
        let text = parse_whisper_body(
            1,
            0,
            r#"{"content":"看 [前缀[tv_doge] 和 BV1GJ411x7h7 https://example.com/a"}"#,
            &emotes,
        );
        match &text {
            WhisperBody::Text { spans, .. } => {
                assert!(spans.iter().any(|s| matches!(
                    s,
                    ReplySpan::Emote { name, large: true, .. } if name == "[tv_doge]"
                )));
                assert!(spans.iter().any(|s| matches!(
                    s,
                    ReplySpan::Link { text, target: Some(RichTarget::Url(u)) }
                    if text == "BV1GJ411x7h7" && u == "https://www.bilibili.com/video/BV1GJ411x7h7"
                )));
                assert!(spans.iter().any(|s| matches!(
                    s,
                    ReplySpan::Link { target: Some(RichTarget::Url(u)), .. }
                    if u == "https://example.com/a"
                )));
            }
            other => panic!("expected text, got {other:?}"),
        }

        // 2 & 6: Image, sticker, and msg_status == 50 expired.
        let img = parse_whisper_body(
            2,
            0,
            r#"{"url":"http://i0.hdslb.com/bfs/im/p.png","width":800,"height":600}"#,
            &emotes,
        );
        assert_eq!(
            img,
            WhisperBody::Image {
                url: "https://i0.hdslb.com/bfs/im/p.png".into(),
                width: 800,
                height: 600,
                is_sticker: false,
                expired: false,
            }
        );
        assert_eq!(whisper_msg_preview(&img), "[图片]");

        let sticker = parse_whisper_body(
            6,
            0,
            r#"{"url":"//i0.hdslb.com/bfs/im/s.gif","width":120,"height":120}"#,
            &emotes,
        );
        assert_eq!(whisper_msg_preview(&sticker), "[表情]");

        let expired = parse_whisper_body(
            2,
            50,
            r#"{"url":"https://i0.hdslb.com/bfs/im/dead.png"}"#,
            &emotes,
        );
        assert_eq!(
            expired,
            WhisperBody::Image {
                url: String::new(),
                width: 0,
                height: 0,
                is_sticker: false,
                expired: true,
            }
        );
        assert_eq!(whisper_msg_preview(&expired), "[图片已失效]");

        // 7: Share v2 (video, article, dynamic, bangumi ss/ep, album).
        let share_vid = parse_whisper_body(
            7,
            0,
            r#"{"source":5,"id":123,"bvid":"BV1GJ411x7h7","title":"好视频","thumb":"http://i0.hdslb.com/a.jpg","author":"UP"}"#,
            &emotes,
        );
        assert!(matches!(
            &share_vid,
            WhisperBody::ShareCard(c)
                if c.kind == WhisperShareKind::Video
                    && c.target == Some(RichTarget::Url("https://www.bilibili.com/video/BV1GJ411x7h7".into()))
        ));
        assert_eq!(whisper_msg_preview(&share_vid), "[视频] 好视频");

        let share_art =
            parse_whisper_body(7, 0, r#"{"source":6,"id":456,"title":"专栏"}"#, &emotes);
        assert!(matches!(
            &share_art,
            WhisperBody::ShareCard(c)
                if c.kind == WhisperShareKind::Article
                    && c.target == Some(RichTarget::Url("https://www.bilibili.com/read/cv456".into()))
        ));

        let share_dyn = parse_whisper_body(
            7,
            0,
            r#"{"source":11,"id":"987654321","title":"一条动态"}"#,
            &emotes,
        );
        assert!(matches!(
            &share_dyn,
            WhisperBody::ShareCard(c)
                if c.kind == WhisperShareKind::Dynamic
                    && c.target == Some(RichTarget::Url("https://t.bilibili.com/987654321".into()))
        ));

        let share_ep =
            parse_whisper_body(7, 0, r#"{"source":16,"id":789,"title":"番剧"}"#, &emotes);
        assert!(matches!(
            &share_ep,
            WhisperBody::ShareCard(c)
                if c.kind == WhisperShareKind::Bangumi
                    && c.target == Some(RichTarget::Url("https://www.bilibili.com/bangumi/play/ep789".into()))
        ));

        // 11: Video push (with type_ and attach_msg).
        let vid_push = parse_whisper_body(
            11,
            0,
            r#"{"type_":1,"rid":170001,"bvid":"BV1xx411c7mD","title":"新稿件","cover":"//i0.hdslb.com/v.jpg","times":245,"desc":"简介","attach_msg":{"id":1,"content":"快来三连"}}"#,
            &emotes,
        );
        assert!(matches!(
            &vid_push,
            WhisperBody::ShareCard(c)
                if c.kind == WhisperShareKind::Video
                    && c.duration == 245
                    && c.attach_text == "快来三连"
                    && c.target == Some(RichTarget::Url("https://www.bilibili.com/video/BV1xx411c7mD".into()))
        ));

        // 12: Article push.
        let art_push = parse_whisper_body(
            12,
            0,
            r#"{"rid":9988,"title":"新专栏","summary":"摘要","author":"作者","image_urls":["http://i0.hdslb.com/c.jpg"],"attach_msg":{"content":"欢迎阅读"}}"#,
            &emotes,
        );
        assert!(matches!(
            &art_push,
            WhisperBody::ShareCard(c)
                if c.kind == WhisperShareKind::Article
                    && c.cover == "https://i0.hdslb.com/c.jpg"
                    && c.attach_text == "欢迎阅读"
                    && c.target == Some(RichTarget::Url("https://www.bilibili.com/read/cv9988".into()))
        ));

        // 13: Picture card.
        let pic_card = parse_whisper_body(
            13,
            0,
            r#"{"pic_url":"http://i0.hdslb.com/p.jpg","jump_url":"https://www.bilibili.com/blackboard/a.html","title":"活动图"}"#,
            &emotes,
        );
        assert!(matches!(
            &pic_card,
            WhisperBody::ShareCard(c)
                if c.kind == WhisperShareKind::Picture
                    && c.cover == "https://i0.hdslb.com/p.jpg"
                    && c.target == Some(RichTarget::Url("https://www.bilibili.com/blackboard/a.html".into()))
        ));

        // 14: Common share (Live).
        let live_card = parse_whisper_body(
            14,
            0,
            r#"{"source":"直播","title":"开播啦","author":"主播","cover":"//i0.hdslb.com/l.jpg","desc":"游戏","url":"https://live.bilibili.com/23929781"}"#,
            &emotes,
        );
        assert!(matches!(
            &live_card,
            WhisperBody::ShareCard(c)
                if c.kind == WhisperShareKind::Live
                    && c.source_label == "直播"
                    && c.target == Some(RichTarget::Url("https://live.bilibili.com/23929781".into()))
        ));

        // 10: Notify card (including falling past non-http all_uri to valid jump_uri_2).
        let notify = parse_whisper_body(
            10,
            0,
            r#"{"title":"创作激励","text":"查看 BV1GJ411x7h7","modules":[{"title":"状态","detail":"已发放"}],"jump_text":"去看看","jump_uri":"bilibili://ignored","jump_uri_config":{"web_uri":"https://www.bilibili.com/read/cv1","text":"网页查看"},"jump_text_2":"活动详情","jump_uri_2":"https://www.bilibili.com/read/cv2","jump_uri_2_config":{"web_uri":"","all_uri":"bilibili://app-only"}}"#,
            &emotes,
        );
        match &notify {
            WhisperBody::NotifyCard(n) => {
                assert_eq!(n.title, "创作激励");
                assert_eq!(n.modules.len(), 1);
                assert_eq!(n.links.len(), 2);
                assert_eq!(n.links[0].text, "网页查看");
                assert_eq!(
                    n.links[0].target,
                    RichTarget::Url("https://www.bilibili.com/read/cv1".into())
                );
                assert_eq!(n.links[1].text, "活动详情");
                assert_eq!(
                    n.links[1].target,
                    RichTarget::Url("https://www.bilibili.com/read/cv2".into())
                );
            }
            other => panic!("expected notify, got {other:?}"),
        }
        assert_eq!(whisper_msg_preview(&notify), "创作激励");

        // 16: Auto-reply push.
        let push = parse_whisper_body(
            16,
            0,
            r#"{"main_title":"感谢关注","reply_content":"欢迎来到我的频道","sub_cards":[{"field1":"精选视频","jump_url":"https://www.bilibili.com/video/BV1GJ411x7h7"}]}"#,
            &emotes,
        );
        match &push {
            WhisperBody::NotifyCard(n) => {
                assert_eq!(n.title, "感谢关注");
                assert_eq!(n.text, "欢迎来到我的频道");
                assert_eq!(n.links.len(), 1);
                assert_eq!(n.links[0].text, "精选视频");
            }
            other => panic!("expected notify, got {other:?}"),
        }

        // 18: System tip (double JSON).
        let tip = parse_whisper_body(
            18,
            0,
            r#"{"content":"[{\"text\":\"点击查看 \"},{\"text\":\"隐私设置\",\"jump_url\":\"https://www.bilibili.com/h5/privacy\"}]"}"#,
            &emotes,
        );
        assert_eq!(
            tip,
            WhisperBody::SystemTip(vec![
                WhisperTipSpan {
                    text: "点击查看 ".into(),
                    target: None,
                },
                WhisperTipSpan {
                    text: "隐私设置".into(),
                    target: Some(RichTarget::Url(
                        "https://www.bilibili.com/h5/privacy".into()
                    )),
                },
            ])
        );
        assert_eq!(whisper_msg_preview(&tip), "点击查看 隐私设置");

        // 19: AI message & unknown type.
        let ai = parse_whisper_body(19, 0, r#"{"content":{}}"#, &emotes);
        assert_eq!(
            ai,
            WhisperBody::Unsupported {
                msg_type: 19,
                hint: "电脑端暂不支持，请至 APP 查看",
            }
        );
        let unk = parse_whisper_body(999, 0, "{}", &emotes);
        assert_eq!(
            unk,
            WhisperBody::Unsupported {
                msg_type: 999,
                hint: "暂不支持该消息类型",
            }
        );
    }

    fn is_upper_uuid_v4(s: &str) -> bool {
        let bytes = s.as_bytes();
        if bytes.len() != 36 {
            return false;
        }
        for (i, &b) in bytes.iter().enumerate() {
            match i {
                8 | 13 | 18 | 23 => {
                    if b != b'-' {
                        return false;
                    }
                }
                14 => {
                    if b != b'4' {
                        return false;
                    }
                }
                19 => {
                    if !matches!(b, b'8' | b'9' | b'A' | b'B') {
                        return false;
                    }
                }
                _ => {
                    if !matches!(b, b'0'..=b'9' | b'A'..=b'F') {
                        return false;
                    }
                }
            }
        }
        true
    }

    fn parse_form_body(body: &[u8]) -> HashMap<String, String> {
        url::form_urlencoded::parse(body)
            .into_owned()
            .collect::<HashMap<_, _>>()
    }

    #[tokio::test]
    async fn whisper_send_text_signs_only_query_reuses_dev_id_and_parses_receipt() {
        let server = MockServer::start().await;
        mount_nav(&server).await;

        Mock::given(method("POST"))
            .and(path("/web_im/v1/web_im/send_msg"))
            .and(header("referer", MESSAGE_REFERER))
            .and(header("origin", MESSAGE_ORIGIN))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "msg_key": "7412345678901234999",
                "e_infos": [
                    {
                        "text": "[doge]",
                        "url": "http://i0.hdslb.com/bfs/emote/doge.png",
                        "webp_url": "http://i0.hdslb.com/bfs/emote/doge.webp",
                        "gif_url": "http://i0.hdslb.com/bfs/emote/doge.gif",
                        "size": 2
                    }
                ],
                "key_hit_infos": {
                    "toast": "请注意保护个人隐私安全",
                    "rule_id": 42
                }
            }))))
            .expect(3)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        load_test_session(&client);

        let r1 = client
            .whisper_send_text(2002, "你好 [doge]")
            .await
            .expect("send 1");
        assert_eq!(r1.msg_key, 7412345678901234999);
        assert_eq!(r1.emotes.len(), 1);
        assert_eq!(r1.emotes[0].text, "[doge]");
        assert_eq!(r1.emotes[0].url, "https://i0.hdslb.com/bfs/emote/doge.png");
        assert_eq!(
            r1.emotes[0].anim_url.as_deref(),
            Some("https://i0.hdslb.com/bfs/emote/doge.webp")
        );
        assert_eq!(r1.emotes[0].size, 2);
        assert_eq!(r1.key_hit_toast.as_deref(), Some("请注意保护个人隐私安全"));

        // Debug must redact msg_key, toast text, and emote URLs.
        let dbg = format!("{r1:?}");
        assert!(!dbg.contains("7412345678901234999"), "{dbg}");
        assert!(!dbg.contains("个人隐私"), "{dbg}");
        assert!(!dbg.contains("doge.gif"), "{dbg}");
        assert!(!dbg.contains("doge.webp"), "{dbg}");
        assert!(!dbg.contains("doge.png"), "{dbg}");
        assert!(dbg.contains("emotes_count: 1"), "{dbg}");
        assert!(dbg.contains("has_key_hit_toast: true"), "{dbg}");

        // Second send under the same uid must reuse the exact same dev_id.
        client
            .whisper_send_text(2002, "第二条")
            .await
            .expect("send 2");

        // Switching account via load_session must rotate dev_id.
        client.load_session(&Session::new(
            Secret::new("fixture-sess-2"),
            Secret::new("fixture-jct-2"),
            "20002".into(),
            "fixture-ck-2".into(),
            None,
            Secret::new("fixture-refresh-2"),
        ));
        client
            .whisper_send_text(2002, "换号消息")
            .await
            .expect("send 3");

        let reqs = server.received_requests().await.expect("reqs");
        let send_reqs: Vec<_> = reqs
            .iter()
            .filter(|r| r.url.path() == "/web_im/v1/web_im/send_msg")
            .collect();
        assert_eq!(send_reqs.len(), 3);

        // Verify query-only WBI signing on req 0 against the known nav_body mixin key.
        let q0: HashMap<String, String> = send_reqs[0].url.query_pairs().into_owned().collect();
        assert_eq!(q0.len(), 5, "query must have exactly 5 keys: {q0:?}");
        assert_eq!(q0.get("w_sender_uid").map(String::as_str), Some("10001"));
        assert_eq!(q0.get("w_receiver_id").map(String::as_str), Some("2002"));
        let dev0 = q0.get("w_dev_id").expect("w_dev_id");
        assert!(is_upper_uuid_v4(dev0), "invalid UUID v4: {dev0}");
        let wts: i64 = q0.get("wts").expect("wts").parse().expect("wts int");
        let w_rid = q0.get("w_rid").expect("w_rid");
        let mixin = crate::wbi::mixin_key(
            "7cd084941338484aae1ad9425b84077c",
            "4932caff0ff746eab6f01bf08b70ac45",
        );
        let (_, expected_rid) = crate::wbi::sign(
            &[
                ("w_sender_uid", "10001"),
                ("w_receiver_id", "2002"),
                ("w_dev_id", dev0.as_str()),
            ],
            &mixin,
            wts,
        );
        assert_eq!(
            w_rid, &expected_rid,
            "WBI w_rid must be computed strictly from URL query params, excluding form body"
        );

        let form0 = parse_form_body(&send_reqs[0].body);
        assert_eq!(
            form0.get("msg[sender_uid]").map(String::as_str),
            Some("10001")
        );
        assert_eq!(
            form0.get("msg[receiver_id]").map(String::as_str),
            Some("2002")
        );
        assert_eq!(
            form0.get("msg[receiver_type]").map(String::as_str),
            Some("1")
        );
        assert_eq!(form0.get("msg[msg_type]").map(String::as_str), Some("1"));
        assert_eq!(form0.get("msg[msg_status]").map(String::as_str), Some("0"));
        assert_eq!(
            form0.get("msg[content]").map(String::as_str),
            Some(r#"{"content":"你好 [doge]"}"#)
        );
        assert!(
            form0
                .get("msg[timestamp]")
                .and_then(|s| s.parse::<i64>().ok())
                .is_some_and(|t| t > 0)
        );
        assert_eq!(
            form0.get("msg[new_face_version]").map(String::as_str),
            Some("1")
        );
        assert_eq!(form0.get("msg[dev_id]"), Some(dev0));
        assert_eq!(form0.get("from_firework").map(String::as_str), Some("0"));
        assert_eq!(form0.get("build").map(String::as_str), Some("0"));
        assert_eq!(form0.get("mobi_app").map(String::as_str), Some("web"));
        assert_eq!(form0.get("csrf").map(String::as_str), Some("fixture-jct"));
        assert_eq!(
            form0.get("csrf_token").map(String::as_str),
            Some("fixture-jct")
        );

        let q1: HashMap<String, String> = send_reqs[1].url.query_pairs().into_owned().collect();
        let dev1 = q1.get("w_dev_id").expect("dev1");
        assert_eq!(dev0, dev1, "same uid reuses dev_id");

        let q2: HashMap<String, String> = send_reqs[2].url.query_pairs().into_owned().collect();
        let dev2 = q2.get("w_dev_id").expect("dev2");
        assert!(is_upper_uuid_v4(dev2), "invalid UUID v4: {dev2}");
        assert_ne!(dev0, dev2, "account switch resets dev_id");

        // Logout clears dev_id so re-login generates a fresh UUID.
        client.clear_session();
        load_test_session(&client);
        let dev_after_logout = client.whisper_dev_id(10001);
        assert!(is_upper_uuid_v4(&dev_after_logout));
        assert_ne!(dev_after_logout, *dev0, "logout resets dev_id");
    }

    #[tokio::test]
    async fn whisper_send_text_validates_auth_empty_and_2000_byte_limit_before_network() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({}))))
            .expect(0)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        // Logged out -> NotLoggedIn before network.
        assert!(matches!(
            client.whisper_send_text(2002, "hi").await,
            Err(Error::NotLoggedIn)
        ));

        load_test_session(&client);
        // talker_id == 0 -> Decode.
        assert!(matches!(
            client.whisper_send_text(0, "hi").await,
            Err(Error::Decode {
                op: "whisper_send_text",
                ..
            })
        ));
        // Empty / whitespace -> Decode.
        assert!(matches!(
            client.whisper_send_text(2002, "   \n\t ").await,
            Err(Error::Decode {
                op: "whisper_send_text",
                ..
            })
        ));
        // Serialized JSON > 2000 bytes -> Api { code: 21007 } before network.
        // {"content":"..."} adds 14 bytes overhead, so 1987 ASCII bytes = 2001 bytes.
        let over = "a".repeat(WHISPER_CONTENT_MAX_BYTES - 13);
        let err = client
            .whisper_send_text(2002, &over)
            .await
            .expect_err("over 2000 bytes");
        assert!(
            matches!(
                err,
                Error::Api {
                    op: "whisper_send_text",
                    code: 21_007,
                    ..
                }
            ),
            "{err:?}"
        );
        assert!(server.received_requests().await.unwrap().is_empty());
    }

    #[tokio::test]
    async fn whisper_send_image_and_withdraw_build_expected_payloads() {
        let server = MockServer::start().await;
        mount_nav(&server).await;

        Mock::given(method("POST"))
            .and(path("/web_im/v1/web_im/send_msg"))
            .and(header("referer", MESSAGE_REFERER))
            .and(header("origin", MESSAGE_ORIGIN))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(ok(json!({"msg_key": 9988776655u64}))),
            )
            .expect(2)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        load_test_session(&client);

        let pic = UploadedPic {
            url: "http://i0.hdslb.com/bfs/im/verbatim.jpg".into(),
            width: 800,
            height: 600,
            size_kb: 42.75,
        };
        // Reject unsupported image_type before hitting network.
        assert!(matches!(
            client.whisper_send_image(2002, &pic, "image/webp").await,
            Err(Error::Decode {
                op: "whisper_send_image",
                ..
            })
        ));
        // Reject msg_key == 0 before hitting network.
        assert!(matches!(
            client.whisper_withdraw(2002, 0).await,
            Err(Error::Decode {
                op: "whisper_withdraw",
                ..
            })
        ));

        let img_receipt = client
            .whisper_send_image(2002, &pic, "image/jpeg")
            .await
            .expect("send image");
        assert_eq!(img_receipt.msg_key, 9988776655);

        let withdraw_receipt = client
            .whisper_withdraw(2002, 7412345678901234999)
            .await
            .expect("withdraw");
        assert_eq!(withdraw_receipt.msg_key, 9988776655);

        let reqs = server.received_requests().await.unwrap();
        let send_reqs: Vec<_> = reqs
            .iter()
            .filter(|r| r.url.path() == "/web_im/v1/web_im/send_msg")
            .collect();
        assert_eq!(send_reqs.len(), 2);

        let img_form = parse_form_body(&send_reqs[0].body);
        assert_eq!(img_form.get("msg[msg_type]").map(String::as_str), Some("2"));
        let img_json: Value =
            serde_json::from_str(img_form.get("msg[content]").expect("content")).expect("json");
        assert_eq!(img_json["url"], "http://i0.hdslb.com/bfs/im/verbatim.jpg");
        assert_eq!(img_json["width"], 800);
        assert_eq!(img_json["height"], 600);
        assert_eq!(img_json["imageType"], "jpeg");
        assert_eq!(img_json["original"], 1);
        assert_eq!(img_json["size"], 42.75);

        let wd_form = parse_form_body(&send_reqs[1].body);
        assert_eq!(wd_form.get("msg[msg_type]").map(String::as_str), Some("5"));
        assert_eq!(
            wd_form.get("msg[content]").map(String::as_str),
            Some("7412345678901234999"),
            "withdraw content must be raw numeric msg_key, not JSON"
        );
    }

    #[tokio::test]
    async fn whisper_send_maps_errors_without_retrying() {
        for (status, resp, check) in [
            (
                200u16,
                json!({"code": -101, "message": "未登录"}),
                "not_logged_in",
            ),
            (200u16, json!({"code": -111, "message": "csrf"}), "csrf"),
            (200u16, json!({"code": -799, "message": "rate"}), "rate"),
            (200u16, json!({"code": -352, "message": "risk"}), "api_-352"),
            (
                200u16,
                json!({"code": 21_041, "message": "超时"}),
                "api_21041",
            ),
            (
                200u16,
                json!({"code": 0, "data": {"v_voucher": "voucher-x"}}),
                "voucher",
            ),
            (412u16, json!({}), "blocked"),
        ] {
            let s = MockServer::start().await;
            mount_nav(&s).await;
            let tpl = if status == 412 {
                ResponseTemplate::new(412).set_body_string("<html>waf</html>")
            } else {
                ResponseTemplate::new(status).set_body_json(resp)
            };
            Mock::given(method("POST"))
                .and(path("/web_im/v1/web_im/send_msg"))
                .respond_with(tpl)
                .expect(1)
                .mount(&s)
                .await;
            let c = mock_client(&s).await;
            load_test_session(&c);
            let err = c.whisper_send_text(2002, "hello").await.expect_err(check);
            match check {
                "not_logged_in" => assert!(matches!(err, Error::NotLoggedIn), "{err:?}"),
                "csrf" => assert!(
                    matches!(
                        err,
                        Error::CsrfInvalid {
                            op: "whisper_send_text"
                        }
                    ),
                    "{err:?}"
                ),
                "rate" => assert!(
                    matches!(
                        err,
                        Error::RateLimited {
                            op: "whisper_send_text"
                        }
                    ),
                    "{err:?}"
                ),
                "api_-352" => assert!(
                    matches!(
                        err,
                        Error::Api {
                            op: "whisper_send_text",
                            code: -352,
                            ..
                        }
                    ),
                    "{err:?}"
                ),
                "api_21041" => assert!(
                    matches!(
                        err,
                        Error::Api {
                            op: "whisper_send_text",
                            code: 21_041,
                            ..
                        }
                    ),
                    "{err:?}"
                ),
                "voucher" => assert!(
                    matches!(
                        err,
                        Error::RiskVerification {
                            op: "whisper_send_text"
                        }
                    ),
                    "{err:?}"
                ),
                "blocked" => assert!(
                    matches!(
                        err,
                        Error::Blocked {
                            op: "whisper_send_text"
                        }
                    ),
                    "{err:?}"
                ),
                _ => unreachable!(),
            }
        }
    }

    #[tokio::test]
    async fn whisper_session_detail_handles_found_1000004_null_and_errors() {
        let server = MockServer::start().await;
        // 1. Found session
        Mock::given(method("GET"))
            .and(path("/session_svr/v1/session_svr/session_detail"))
            .and(header("referer", MESSAGE_REFERER))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(json!({
                "talker_id": 5566,
                "session_type": 1,
                "top_ts": 0,
                "is_follow": 1,
                "is_dnd": 0,
                "session_ts": 1_700_000_500_000_000u64,
                "ack_seqno": 10,
                "max_seqno": 11,
                "unread_count": 1,
                "biz_msg_unread_count": 0,
                "system_msg_type": 0
            }))))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        // 2. 1000004 (never chatted) -> Ok(None)
        Mock::given(method("GET"))
            .and(path("/session_svr/v1/session_svr/session_detail"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 1_000_004,
                "message": "入口节点已存在",
                "data": null
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        // 3. code 0 + data null -> Ok(None)
        Mock::given(method("GET"))
            .and(path("/session_svr/v1/session_svr/session_detail"))
            .respond_with(ResponseTemplate::new(200).set_body_json(ok(Value::Null)))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        // 4. -101 -> Err(NotLoggedIn)
        Mock::given(method("GET"))
            .and(path("/session_svr/v1/session_svr/session_detail"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"code": -101, "message": "未登录"})),
            )
            .up_to_n_times(1)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        assert_eq!(client.whisper_session_detail(0).await.unwrap(), None);

        let found = client
            .whisper_session_detail(5566)
            .await
            .expect("found")
            .expect("some");
        assert_eq!(found.talker_id, 5566);
        assert_eq!(found.unread_count, 1);

        assert_eq!(
            client.whisper_session_detail(5566).await.expect("1000004"),
            None
        );
        assert_eq!(
            client.whisper_session_detail(5566).await.expect("null"),
            None
        );
        assert!(matches!(
            client.whisper_session_detail(5566).await,
            Err(Error::NotLoggedIn)
        ));

        let reqs = server.received_requests().await.unwrap();
        let q = reqs[0].url.query().unwrap_or("");
        assert!(q.contains("talker_id=5566"), "{q}");
        assert!(q.contains("session_type=1"), "{q}");
        assert!(
            !q.contains("w_rid="),
            "session_detail must stay unsigned: {q}"
        );
    }

    #[tokio::test]
    async fn whisper_manage_endpoints_send_expected_forms_and_never_retry() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/session_svr/v1/session_svr/set_top"))
            .and(header("referer", MESSAGE_REFERER))
            .and(header("origin", MESSAGE_ORIGIN))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 0})))
            .expect(2)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/session_svr/v1/session_svr/remove_session"))
            .and(header("referer", MESSAGE_REFERER))
            .and(header("origin", MESSAGE_ORIGIN))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 0})))
            .expect(1)
            .mount(&server)
            .await;
        Mock::given(method("POST"))
            .and(path("/link_setting/v1/link_setting/set_msg_dnd"))
            .and(header("referer", MESSAGE_REFERER))
            .and(header("origin", MESSAGE_ORIGIN))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": 0})))
            .expect(2)
            .mount(&server)
            .await;

        let client = mock_client(&server).await;
        // Missing csrf -> NotLoggedIn without hitting network.
        assert!(matches!(
            client.whisper_set_top(3003, true).await,
            Err(Error::NotLoggedIn)
        ));
        assert!(matches!(
            client.whisper_remove_session(3003).await,
            Err(Error::NotLoggedIn)
        ));
        assert!(matches!(
            client.whisper_set_dnd(3003, true).await,
            Err(Error::NotLoggedIn)
        ));

        load_test_session(&client);
        client.whisper_set_top(3003, true).await.expect("pin");
        client.whisper_set_top(3003, false).await.expect("unpin");
        client.whisper_remove_session(3003).await.expect("remove");
        client.whisper_set_dnd(3003, true).await.expect("dnd on");
        client.whisper_set_dnd(3003, false).await.expect("dnd off");

        let reqs = server.received_requests().await.unwrap();
        assert_eq!(reqs.len(), 5);
        for req in &reqs {
            let q = req.url.query().unwrap_or("");
            assert!(
                !q.contains("w_rid="),
                "manage endpoint must be unsigned: {q}"
            );
        }

        let pin_form = parse_form_body(&reqs[0].body);
        assert_eq!(pin_form.get("talker_id").map(String::as_str), Some("3003"));
        assert_eq!(pin_form.get("session_type").map(String::as_str), Some("1"));
        assert_eq!(pin_form.get("op_type").map(String::as_str), Some("0"));
        assert_eq!(
            pin_form.get("csrf").map(String::as_str),
            Some("fixture-jct")
        );
        assert_eq!(
            pin_form.get("csrf_token").map(String::as_str),
            Some("fixture-jct")
        );

        let unpin_form = parse_form_body(&reqs[1].body);
        assert_eq!(unpin_form.get("op_type").map(String::as_str), Some("1"));

        let rm_form = parse_form_body(&reqs[2].body);
        assert_eq!(rm_form.get("talker_id").map(String::as_str), Some("3003"));
        assert_eq!(rm_form.get("session_type").map(String::as_str), Some("1"));
        assert_eq!(rm_form.get("csrf").map(String::as_str), Some("fixture-jct"));
        assert_eq!(
            rm_form.get("csrf_token").map(String::as_str),
            Some("fixture-jct")
        );

        let dnd_on = parse_form_body(&reqs[3].body);
        assert_eq!(dnd_on.get("uid").map(String::as_str), Some("10001"));
        assert_eq!(dnd_on.get("dnd_uid").map(String::as_str), Some("3003"));
        assert_eq!(dnd_on.get("setting").map(String::as_str), Some("1"));
        assert_eq!(dnd_on.get("csrf").map(String::as_str), Some("fixture-jct"));
        assert_eq!(
            dnd_on.get("csrf_token").map(String::as_str),
            Some("fixture-jct")
        );

        let dnd_off = parse_form_body(&reqs[4].body);
        assert_eq!(dnd_off.get("setting").map(String::as_str), Some("0"));

        // Verify -111 and -101 map cleanly without retry.
        for (code, is_csrf) in [(-111_i64, true), (-101, false)] {
            let s = MockServer::start().await;
            Mock::given(method("POST"))
                .and(path("/session_svr/v1/session_svr/set_top"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": code})))
                .expect(1)
                .mount(&s)
                .await;
            Mock::given(method("POST"))
                .and(path("/session_svr/v1/session_svr/remove_session"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": code})))
                .expect(1)
                .mount(&s)
                .await;
            Mock::given(method("POST"))
                .and(path("/link_setting/v1/link_setting/set_msg_dnd"))
                .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": code})))
                .expect(1)
                .mount(&s)
                .await;
            let c = mock_client(&s).await;
            load_test_session(&c);
            let e1 = c.whisper_set_top(3003, true).await.expect_err("set_top");
            let e2 = c.whisper_remove_session(3003).await.expect_err("remove");
            let e3 = c.whisper_set_dnd(3003, true).await.expect_err("set_dnd");
            for (err, want_op) in [
                (e1, "whisper_set_top"),
                (e2, "whisper_remove_session"),
                (e3, "whisper_set_dnd"),
            ] {
                if is_csrf {
                    assert!(
                        matches!(err, Error::CsrfInvalid { op } if op == want_op),
                        "{err:?}"
                    );
                } else {
                    assert!(matches!(err, Error::NotLoggedIn), "{err:?}");
                }
            }
        }
    }
}
