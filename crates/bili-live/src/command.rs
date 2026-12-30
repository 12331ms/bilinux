//! Command projection: `op 5` JSON body → [`LiveDanmakuEvent`],
//! [`LiveScEvent`] or a counted drop. Only `cmd` is used for dispatch;
//! danmaku, Super Chats and audience counts are projected; other
//! commands are counted by name and discarded.

use std::time::Instant;

use serde::Deserialize;
use serde_json::Value;

use crate::event::{
    DanmakuMode, LiveCommand, LiveDanmakuEmotes, LiveDanmakuEvent, LiveEmote, LiveScEvent,
    LiveSender, LiveSuperChat,
};

/// Longest command name kept for per-name counters (longer names are cut at
/// a char boundary).
pub(crate) const CMD_NAME_MAX: usize = 64;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Projected {
    Danmaku(LiveDanmakuEvent),
    /// Cumulative viewers from `WATCHED_CHANGE`, never concurrent viewers.
    Watched(u64),
    /// Concurrent viewers from `ONLINE_RANK_COUNT.data.online_count`.
    Online(u64),
    /// A supported legacy command with no usable audience field.
    Ignored,
    /// `SUPER_CHAT_MESSAGE` / `_JPN` / `_DELETE`.
    SuperChat(LiveScEvent),
    /// A command this crate does not project, by (truncated) name.
    Other(String),
    /// `DANMU_MSG` with a server mode we do not draw (e.g. 6 reverse, 7
    /// advanced).
    UnsupportedMode,
    /// Not JSON, no `cmd`, or a supported command with missing / mistyped
    /// required fields.
    Malformed,
}

#[derive(Deserialize)]
struct Envelope {
    cmd: String,
    #[serde(default)]
    info: Value,
}

/// `data` of a Super Chat command. Parsed in a second pass only for those
/// (rare) commands, so the `data` of every other command (`INTERACT_WORD`,
/// `ONLINE_RANK_V2`, …) stays skipped instead of becoming a `Value` tree.
#[derive(Deserialize)]
struct DataEnvelope {
    #[serde(default)]
    data: Value,
}

fn sc_data(body: &[u8]) -> Option<Value> {
    serde_json::from_slice::<DataEnvelope>(body)
        .ok()
        .map(|e| e.data)
}

/// Missing online counts are compatible legacy messages; a present field
/// must be an unsigned integer (including zero), never null or a string.
fn present_u64<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    u64::deserialize(d).map(Some)
}

pub(crate) fn project(body: &[u8], received: Instant) -> Projected {
    let Ok(env) = serde_json::from_slice::<Envelope>(body) else {
        return Projected::Malformed;
    };
    match env.cmd.as_str() {
        "ONLINE_RANK_COUNT" => {
            #[derive(Deserialize)]
            struct OnlineData {
                #[serde(default, deserialize_with = "present_u64")]
                online_count: Option<u64>,
            }
            #[derive(Deserialize)]
            struct OnlineEnvelope {
                data: OnlineData,
            }
            return serde_json::from_slice::<OnlineEnvelope>(body).map_or(
                Projected::Malformed,
                |e| {
                    e.data
                        .online_count
                        .map_or(Projected::Ignored, Projected::Online)
                },
            );
        }
        "WATCHED_CHANGE" => {
            #[derive(Deserialize)]
            struct WatchedData {
                num: u64,
            }
            #[derive(Deserialize)]
            struct WatchedEnvelope {
                data: WatchedData,
            }
            return serde_json::from_slice::<WatchedEnvelope>(body)
                .map_or(Projected::Malformed, |e| Projected::Watched(e.data.num));
        }
        "SUPER_CHAT_MESSAGE" | "SUPER_CHAT_MESSAGE_JPN" => {
            return sc_data(body)
                .and_then(|data| super_chat(&data))
                .map_or(Projected::Malformed, |sc| {
                    Projected::SuperChat(LiveScEvent::Add(sc))
                });
        }
        "SUPER_CHAT_MESSAGE_DELETE" => {
            return sc_data(body)
                .and_then(|data| super_chat_delete(&data))
                .map_or(Projected::Malformed, |ids| {
                    Projected::SuperChat(LiveScEvent::Delete(ids))
                });
        }
        _ => {}
    }
    if env.cmd != "DANMU_MSG" && !env.cmd.starts_with("DANMU_MSG:") {
        return Projected::Other(truncate_name(env.cmd));
    }
    danmu_msg(&env.info, received)
}

/// A non-negative integer given as a JSON number or a decimal string (the
/// `_JPN` variant sends `id` / `uid` as strings).
fn lenient_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

fn lenient_i64(v: &Value) -> Option<i64> {
    match v {
        Value::Number(n) => n.as_i64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

/// `data.{id, uid, price, message, start_time, end_time, time,
/// user_info.{uname, face}}`. Required: `id`, `price`, `end_time`, non-empty
/// `message`. A missing `start_time` is `end_time - time` (or `end_time`).
fn super_chat(data: &Value) -> Option<LiveSuperChat> {
    let id = lenient_u64(data.get("id")?)?;
    let price = u32::try_from(lenient_u64(data.get("price")?)?).ok()?;
    let end_time = lenient_i64(data.get("end_time")?)?;
    let message = data.get("message")?.as_str()?;
    if message.is_empty() {
        return None;
    }
    let start_time = data
        .get("start_time")
        .and_then(lenient_i64)
        .or_else(|| {
            let time = data.get("time").and_then(lenient_i64)?;
            Some(end_time.saturating_sub(time))
        })
        .unwrap_or(end_time);
    let user = data.get("user_info");
    let text = |key: &str| {
        user.and_then(|u| u.get(key))
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned()
    };
    Some(LiveSuperChat {
        id,
        uid: data.get("uid").and_then(lenient_u64).unwrap_or(0),
        uname: text("uname"),
        face: https_url(text("face")),
        price,
        message: message.to_owned(),
        start_time,
        end_time,
    })
}

/// Avatars / emotes may arrive as `http://` or protocol-relative `//host/…`.
fn https_url(url: String) -> String {
    if let Some(rest) = url.strip_prefix("//") {
        return format!("https://{rest}");
    }
    match url.strip_prefix("http://") {
        Some(rest) => format!("https://{rest}"),
        None => url,
    }
}

fn normalize_emote_url(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return String::new();
    }
    let upgraded = https_url(trimmed.to_owned());
    if upgraded.starts_with("https://") {
        upgraded
    } else {
        String::new()
    }
}

fn is_anim_ext(url: &str) -> bool {
    let without_query = url.split(['?', '#']).next().unwrap_or("");
    let path = if let Some((_, rest)) = without_query.split_once("://") {
        rest.split_once('/').map_or("", |(_, p)| p)
    } else if let Some(rest) = without_query.strip_prefix("//") {
        rest.split_once('/').map_or("", |(_, p)| p)
    } else {
        without_query
    };
    let clean_path = path.split_once('@').map_or(path, |(stem, _)| stem);
    let seg = clean_path.rsplit('/').next().unwrap_or("");
    matches!(
        seg.rsplit_once('.'),
        Some((stem, ext))
            if !stem.is_empty()
                && (ext.eq_ignore_ascii_case("gif") || ext.eq_ignore_ascii_case("webp"))
    )
}

fn lenient_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::Number(n) => n.as_u64().map(|x| x != 0),
        Value::String(s) => match s.trim() {
            "1" | "true" => Some(true),
            "0" | "false" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

fn lenient_pos_u32(v: &Value) -> Option<u32> {
    lenient_u64(v)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n > 0)
}

fn parse_emote_value(text: String, val: &Value) -> Option<LiveEmote> {
    let obj = val.as_object()?;
    let get_str = |k: &str| obj.get(k).and_then(Value::as_str).unwrap_or("");
    let static_n = normalize_emote_url(get_str("url"));
    let webp_n = normalize_emote_url(get_str("webp_url"));
    let gif_n = normalize_emote_url(get_str("gif_url"));
    let url = if !static_n.is_empty() {
        static_n
    } else if !gif_n.is_empty() {
        gif_n.clone()
    } else if !webp_n.is_empty() {
        webp_n.clone()
    } else {
        return None;
    };
    let is_dynamic = obj
        .get("is_dynamic")
        .and_then(lenient_bool)
        .unwrap_or(false);
    let anim_url = if !webp_n.is_empty() {
        Some(webp_n)
    } else if !gif_n.is_empty() {
        Some(gif_n)
    } else if is_anim_ext(&url) || is_dynamic {
        Some(url.clone())
    } else {
        None
    };
    let width = obj.get("width").and_then(lenient_pos_u32);
    let height = obj.get("height").and_then(lenient_pos_u32);
    let in_player_area = obj
        .get("in_player_area")
        .and_then(lenient_bool)
        .unwrap_or(true);
    Some(LiveEmote {
        text,
        url,
        anim_url,
        width,
        height,
        is_dynamic,
        in_player_area,
    })
}

fn parse_json_object(v: &Value) -> Option<Value> {
    match v {
        Value::Object(_) => Some(v.clone()),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.starts_with('{') {
                serde_json::from_str::<Value>(trimmed)
                    .ok()
                    .filter(Value::is_object)
            } else {
                None
            }
        }
        _ => None,
    }
}

/// Fast-path check for `extra` JSON strings: returns `true` only when the
/// string may contain a non-empty `emots` map or `dm_type: 1`.
fn extra_str_may_have_emotes(s: &str) -> bool {
    if let Some(idx) = s.find("\"emots\"") {
        let after = s[idx + 7..].trim_start();
        let after = after.strip_prefix(':').map(str::trim_start).unwrap_or("");
        if after.starts_with('{') && !after.starts_with("{}") {
            return true;
        }
    }
    if let Some(idx) = s.find("\"dm_type\"") {
        let after = s[idx + 9..].trim_start();
        let after = after.strip_prefix(':').map(str::trim_start).unwrap_or("");
        if after.starts_with('1') {
            let next = after.as_bytes().get(1).copied();
            if !next.is_some_and(|b| b.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

/// Parses inline (`info[0][15].extra.emots`) and big (`dm_type == 1` /
/// `info[0][13]`) emotes from `DANMU_MSG` `info`. Plain text messages hit a
/// zero-allocation fast path without parsing `extra`.
fn parse_danmu_emotes(info: &Value, text: &str) -> LiveDanmakuEmotes {
    let Some(meta) = info.get(0).and_then(Value::as_array) else {
        return LiveDanmakuEmotes::None;
    };
    let meta_dm_type = meta.get(12).and_then(lenient_u64).unwrap_or(0);
    let slot13 = meta.get(13);
    let slot13_has_url = slot13.is_some_and(|v| match v {
        Value::Object(map) => map.get("url").and_then(Value::as_str).is_some(),
        Value::String(s) => s.contains("\"url\""),
        _ => false,
    });
    let raw_extra = meta.get(15).and_then(|v| v.get("extra"));
    let extra_may_parse = match raw_extra {
        Some(Value::String(s)) => extra_str_may_have_emotes(s),
        Some(Value::Object(_)) => true,
        _ => false,
    };
    if meta_dm_type == 0 && !slot13_has_url && !extra_may_parse {
        return LiveDanmakuEmotes::None;
    }

    let extra_parsed = if extra_may_parse {
        raw_extra.and_then(parse_json_object)
    } else {
        None
    };
    let extra_dm_type = extra_parsed
        .as_ref()
        .and_then(|e| e.get("dm_type"))
        .and_then(lenient_u64)
        .unwrap_or(0);
    let is_big = meta_dm_type == 1 || extra_dm_type == 1 || slot13_has_url;
    if is_big && let Some(val) = slot13.and_then(parse_json_object) {
        let label = if !text.is_empty() {
            text.to_owned()
        } else {
            val.get("emoji")
                .or_else(|| val.get("descript"))
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        if let Some(em) = parse_emote_value(label, &val) {
            return LiveDanmakuEmotes::Big(em);
        }
    }

    if let Some(emots) = extra_parsed
        .as_ref()
        .and_then(|e| e.get("emots"))
        .and_then(Value::as_object)
    {
        let mut out: Vec<LiveEmote> = emots
            .iter()
            .filter(|(k, _)| !k.is_empty())
            .filter_map(|(k, v)| parse_emote_value(k.clone(), v))
            .collect();
        if !out.is_empty() {
            out.sort_by(|a, b| a.text.cmp(&b.text));
            return LiveDanmakuEmotes::Inline(out);
        }
    }

    LiveDanmakuEmotes::None
}

/// `data.ids`: a non-empty array of numbers or decimal strings.
fn super_chat_delete(data: &Value) -> Option<Vec<u64>> {
    let ids = data.get("ids")?.as_array()?;
    let ids: Vec<u64> = ids.iter().map(lenient_u64).collect::<Option<_>>()?;
    (!ids.is_empty()).then_some(ids)
}

/// `info[0][1]` mode, `info[0][2]` font size, `info[0][3]` colour (decimal
/// RGB), `info[0][4]` send time (UNIX ms), `info[1]` text, `info[2]` sender
/// (optional).
fn danmu_msg(info: &Value, received: Instant) -> Projected {
    let Some(fields) = danmu_fields(info) else {
        return Projected::Malformed;
    };
    let (mode, font_size, color, sent_unix_ms, text) = fields;
    let Some(mode) = DanmakuMode::from_code(mode) else {
        return Projected::UnsupportedMode;
    };
    let emotes = parse_danmu_emotes(info, &text);
    Projected::Danmaku(LiveDanmakuEvent {
        text,
        mode,
        font_size,
        color,
        sent_unix_ms,
        received,
        source: LiveCommand::DanmuMsg,
        sender: sender(info),
        emotes,
    })
}

/// `info[2][0]` uid (JSON number), `info[2][1]` name (non-empty string).
fn sender(info: &Value) -> Option<LiveSender> {
    let user = info.get(2)?.as_array()?;
    let uid = user.first()?.as_u64()?;
    let uname = user.get(1)?.as_str()?;
    if uname.is_empty() {
        return None;
    }
    Some(LiveSender {
        uid,
        uname: uname.to_owned(),
    })
}

type Fields = (u64, u32, u32, Option<i64>, String);

fn danmu_fields(info: &Value) -> Option<Fields> {
    let info = info.as_array()?;
    let meta = info.first()?.as_array()?;
    let text = info.get(1)?.as_str()?;
    if text.is_empty() {
        return None;
    }
    let mode = meta.get(1)?.as_u64()?;
    let font_size = u32::try_from(meta.get(2)?.as_u64()?).ok()?;
    let color = u32::try_from(meta.get(3)?.as_u64()?)
        .ok()
        .filter(|c| *c <= 0xFF_FFFF)?;
    let sent_unix_ms = meta.get(4).and_then(Value::as_i64).filter(|t| *t > 0);
    Some((mode, font_size, color, sent_unix_ms, text.to_owned()))
}

fn truncate_name(mut name: String) -> String {
    if name.len() > CMD_NAME_MAX {
        let mut cut = CMD_NAME_MAX;
        while !name.is_char_boundary(cut) {
            cut -= 1;
        }
        name.truncate(cut);
    }
    name
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// Shape of a real `DANMU_MSG` (2026-10-25 probe), with fake values.
    pub(crate) fn danmu_json(text: &str, mode: u64, color: u64, sent: i64) -> Value {
        json!({
            "cmd": "DANMU_MSG",
            "dm_v2": "",
            "info": [
                [0, mode, 25, color, sent, 1_700_000_000, 0, "fixture", 0, 0, 0, "", 0,
                 "{}", "{}", {"mode": 0, "extra": "{\"dm_type\":0}"}, {"activity_identity": ""}, 0],
                text,
                [1000, "测试用户", 0, 0, 0, 10000, 1, ""],
                [],
                [0, 0, 9868950, ">50000", 0],
                ["", ""],
                0, 0, null,
                {"ts": 1_700_000_000, "ct": "fixture"},
                0, 0, null, null, 0, 0, [0], null
            ]
        })
    }

    fn proj(v: &Value) -> Projected {
        project(&serde_json::to_vec(v).expect("json"), Instant::now())
    }

    #[test]
    fn watched_count_is_numeric_and_distinct_from_popularity_and_rank() {
        for count in [0, 12_345, u64::MAX] {
            assert_eq!(
                proj(&json!({"cmd": "WATCHED_CHANGE", "data": {"num": count}})),
                Projected::Watched(count)
            );
        }
        for data in [
            json!({}),
            json!({"num": -1}),
            json!({"num": "123"}),
            json!(null),
        ] {
            assert_eq!(
                proj(&json!({"cmd": "WATCHED_CHANGE", "data": data})),
                Projected::Malformed
            );
        }
        assert_eq!(
            proj(&json!({"cmd": "ONLINE_RANK_COUNT", "data": {"count": 42}})),
            Projected::Ignored,
            "legacy rank counts must not become audience updates"
        );
    }

    #[test]
    fn online_count_uses_only_the_unsigned_numeric_online_field() {
        for count in [0, 137, 11_072, u64::MAX] {
            assert_eq!(
                proj(&json!({"cmd": "ONLINE_RANK_COUNT", "data": {
                    "count": 42, "online_count": count, "online_count_text": "1万+"
                }})),
                Projected::Online(count)
            );
        }
        for data in [
            json!({}),
            json!({"count": 42}),
            json!({"online_count_text": "1万+"}),
        ] {
            assert_eq!(
                proj(&json!({"cmd": "ONLINE_RANK_COUNT", "data": data})),
                Projected::Ignored
            );
        }
        for value in [
            json!(-1),
            json!(1.5),
            json!(137.0),
            json!("137"),
            json!(true),
            json!(null),
            json!({}),
            json!([]),
        ] {
            assert_eq!(
                proj(&json!({"cmd": "ONLINE_RANK_COUNT", "data": {
                    "online_count": value, "count": 42, "online_count_text": "1万+"
                }})),
                Projected::Malformed,
                "invalid online_count {value}"
            );
        }
        for value in [
            json!({"cmd": "ONLINE_RANK_COUNT"}),
            json!({"cmd": "ONLINE_RANK_COUNT", "data": null}),
        ] {
            assert_eq!(proj(&value), Projected::Malformed);
        }
        assert_eq!(
            project(
                br#"{"cmd":"ONLINE_RANK_COUNT","data":{"online_count":}}"#,
                Instant::now()
            ),
            Projected::Malformed
        );
    }

    #[test]
    fn danmu_msg_projects_fields() {
        let now = Instant::now();
        let body =
            serde_json::to_vec(&danmu_json("你好", 1, 0xFF_FFFF, 1_761_000_000_123)).expect("json");
        let Projected::Danmaku(ev) = project(&body, now) else {
            panic!("expected danmaku");
        };
        assert_eq!(
            ev,
            LiveDanmakuEvent {
                text: "你好".into(),
                mode: DanmakuMode::Scroll,
                font_size: 25,
                color: 0xFF_FFFF,
                sent_unix_ms: Some(1_761_000_000_123),
                received: now,
                source: LiveCommand::DanmuMsg,
                sender: Some(LiveSender {
                    uid: 1000,
                    uname: "测试用户".into(),
                }),
                emotes: LiveDanmakuEmotes::None,
            }
        );
    }

    #[test]
    fn masked_sender_is_kept_verbatim() {
        let mut v = danmu_json("x", 1, 0, 1);
        v["info"][2][1] = json!("测***");
        assert!(matches!(
            proj(&v),
            Projected::Danmaku(e) if e.sender.as_ref().is_some_and(|s| s.uname == "测***")
        ));
    }

    #[test]
    fn bad_sender_is_none_and_keeps_danmaku() {
        let base = danmu_json("x", 1, 0, 1);
        let mut cases = Vec::new();
        let mut v = base.clone();
        v["info"].as_array_mut().expect("info").truncate(2);
        cases.push(v);
        let mut v = base.clone();
        v["info"][2] = json!(null);
        cases.push(v);
        let mut v = base.clone();
        v["info"][2] = json!([]);
        cases.push(v);
        let mut v = base.clone();
        v["info"][2] = json!([1000]);
        cases.push(v);
        let mut v = base.clone();
        v["info"][2][0] = json!("1000");
        cases.push(v);
        let mut v = base.clone();
        v["info"][2][0] = json!(-1);
        cases.push(v);
        let mut v = base.clone();
        v["info"][2][1] = json!(5);
        cases.push(v);
        let mut v = base;
        v["info"][2][1] = json!("");
        cases.push(v);
        for (i, v) in cases.iter().enumerate() {
            match proj(v) {
                Projected::Danmaku(e) => assert_eq!(e.sender, None, "case {i}"),
                other => panic!("case {i}: {other:?}"),
            }
        }
    }

    #[test]
    fn suffixed_cmd_and_modes() {
        let mut v = danmu_json("x", 4, 0x00_FF00, 1);
        v["cmd"] = json!("DANMU_MSG:4:0:2:2:2:0");
        assert!(matches!(proj(&v), Projected::Danmaku(e) if e.mode == DanmakuMode::Bottom));
        let v = danmu_json("x", 5, 0, 1);
        assert!(matches!(proj(&v), Projected::Danmaku(e) if e.mode == DanmakuMode::Top));
        for mode in [0, 6, 7, 8, 100] {
            assert_eq!(
                proj(&danmu_json("x", mode, 0, 1)),
                Projected::UnsupportedMode
            );
        }
    }

    #[test]
    fn missing_send_time_is_none() {
        let mut v = danmu_json("x", 1, 0, 0);
        assert!(matches!(proj(&v), Projected::Danmaku(e) if e.sent_unix_ms.is_none()));
        v["info"][0][4] = json!("str");
        assert!(matches!(proj(&v), Projected::Danmaku(e) if e.sent_unix_ms.is_none()));
        v["info"][0].as_array_mut().expect("meta").truncate(4);
        assert!(matches!(proj(&v), Projected::Danmaku(e) if e.sent_unix_ms.is_none()));
    }

    #[test]
    fn malformed_danmu_msg() {
        let base = danmu_json("x", 1, 0, 1);
        let mut cases = Vec::new();
        let mut v = base.clone();
        v["info"] = json!(null);
        cases.push(v);
        let mut v = base.clone();
        v["info"][1] = json!(5);
        cases.push(v);
        let mut v = base.clone();
        v["info"][1] = json!("");
        cases.push(v);
        let mut v = base.clone();
        v["info"][0][1] = json!("1");
        cases.push(v);
        let mut v = base.clone();
        v["info"][0][2] = json!(-1);
        cases.push(v);
        let mut v = base.clone();
        v["info"][0][3] = json!(0x100_0000);
        cases.push(v);
        let mut v = base.clone();
        v["info"] = json!([[0, 1]]);
        cases.push(v);
        let mut v = base;
        v["info"] = json!({});
        cases.push(v);
        for (i, v) in cases.iter().enumerate() {
            assert_eq!(proj(v), Projected::Malformed, "case {i}");
        }
        for body in [&b"not json"[..], b"{}", br#"{"cmd":5}"#, b""] {
            assert_eq!(project(body, Instant::now()), Projected::Malformed);
        }
    }

    /// Shape of a real `SUPER_CHAT_MESSAGE` (E2 sample), with fake values.
    pub(crate) fn super_chat_json(id: u64, price: u64, message: &str) -> Value {
        json!({
            "cmd": "SUPER_CHAT_MESSAGE",
            "data": {
                "background_bottom_color": "#2A60B2",
                "background_color": "#EDF5FF",
                "background_image": "https://i0.hdslb.com/fixture.png",
                "background_price_color": "#7497CD",
                "end_time": 1_700_000_060,
                "id": id,
                "medal_info": {"medal_name": "fixture"},
                "message": message,
                "message_font_color": "#A3F6FF",
                "price": price,
                "start_time": 1_700_000_000,
                "time": 60,
                "ts": 1_700_000_000,
                "uid": 1000,
                "user_info": {"face": "https://i0.hdslb.com/face.jpg", "face_frame": "", "guard_level": 0, "uname": "测试用户"}
            },
            "roomid": 7734200
        })
    }

    #[test]
    fn super_chat_projects_fields() {
        let v = super_chat_json(42, 30, "醒目");
        assert_eq!(
            proj(&v),
            Projected::SuperChat(LiveScEvent::Add(LiveSuperChat {
                id: 42,
                uid: 1000,
                uname: "测试用户".into(),
                face: "https://i0.hdslb.com/face.jpg".into(),
                price: 30,
                message: "醒目".into(),
                start_time: 1_700_000_000,
                end_time: 1_700_000_060,
            }))
        );
    }

    #[test]
    fn super_chat_jpn_with_string_numbers_matches_plain() {
        let plain = proj(&super_chat_json(42, 30, "醒目"));
        let mut v = super_chat_json(42, 30, "醒目");
        v["cmd"] = json!("SUPER_CHAT_MESSAGE_JPN");
        for key in ["id", "uid", "price", "start_time", "end_time"] {
            let n = v["data"][key].to_string();
            v["data"][key] = json!(n);
        }
        v["data"]["message_jpn"] = json!("翻訳");
        v["roomid"] = json!("7734200");
        assert_eq!(proj(&v), plain);
    }

    #[test]
    fn super_chat_optional_fields() {
        let mut v = super_chat_json(1, 50, "x");
        let data = v["data"].as_object_mut().expect("data");
        data.remove("start_time");
        data.remove("user_info");
        data.remove("uid");
        let Projected::SuperChat(LiveScEvent::Add(sc)) = proj(&v) else {
            panic!("sc");
        };
        assert_eq!(sc.start_time, 1_700_000_000, "end_time - time");
        assert_eq!((sc.uid, sc.uname.as_str(), sc.face.as_str()), (0, "", ""));
        assert_eq!(https_url("//h/f.jpg".into()), "https://h/f.jpg");
        assert_eq!(https_url("http://h/f.jpg".into()), "https://h/f.jpg");
        v["data"].as_object_mut().expect("data").remove("time");
        let Projected::SuperChat(LiveScEvent::Add(sc)) = proj(&v) else {
            panic!("sc");
        };
        assert_eq!(sc.start_time, sc.end_time);
    }

    #[test]
    fn malformed_super_chat() {
        let base = super_chat_json(1, 30, "x");
        let mut cases = Vec::new();
        for key in ["id", "price", "end_time", "message"] {
            let mut v = base.clone();
            v["data"].as_object_mut().expect("data").remove(key);
            cases.push(v);
        }
        let mut v = base.clone();
        v["data"]["message"] = json!("");
        cases.push(v);
        let mut v = base.clone();
        v["data"]["id"] = json!("abc");
        cases.push(v);
        let mut v = base.clone();
        v["data"]["price"] = json!(-1);
        cases.push(v);
        let mut v = base;
        v["data"] = json!(null);
        cases.push(v);
        for (i, v) in cases.iter().enumerate() {
            assert_eq!(proj(v), Projected::Malformed, "case {i}");
        }
    }

    #[test]
    fn super_chat_delete_ids() {
        let v = json!({"cmd": "SUPER_CHAT_MESSAGE_DELETE", "data": {"ids": [7, "8"]}, "roomid": 1});
        assert_eq!(
            proj(&v),
            Projected::SuperChat(LiveScEvent::Delete(vec![7, 8]))
        );
        for data in [
            json!({"ids": []}),
            json!({}),
            json!({"ids": ["x"]}),
            json!(null),
        ] {
            let v = json!({"cmd": "SUPER_CHAT_MESSAGE_DELETE", "data": data});
            assert_eq!(proj(&v), Projected::Malformed);
        }
    }

    #[test]
    fn super_chat_debug_is_redacted() {
        let Projected::SuperChat(ev) = proj(&super_chat_json(42, 30, "秘密留言")) else {
            panic!("sc");
        };
        let d = format!("{ev:?}");
        assert!(d.contains("42") && d.contains("30"), "{d}");
        for needle in ["秘密留言", "测试用户", "1000", "face.jpg"] {
            assert!(!d.contains(needle), "{needle} in {d}");
        }
    }

    #[test]
    fn other_commands_are_named() {
        let v = json!({"cmd": "INTERACT_WORD_V2", "data": {"uname": "x"}});
        assert_eq!(proj(&v), Projected::Other("INTERACT_WORD_V2".into()));
        // A DANMU_MSG-like prefix without the colon is not DANMU_MSG.
        let v = json!({"cmd": "DANMU_MSGX", "info": []});
        assert_eq!(proj(&v), Projected::Other("DANMU_MSGX".into()));
        let long = "长".repeat(40);
        let Projected::Other(name) = proj(&json!({"cmd": long})) else {
            panic!("other");
        };
        assert!(name.len() <= CMD_NAME_MAX);
        assert!(long.starts_with(&name));
    }

    #[test]
    fn danmu_plain_fast_path_returns_no_emotes() {
        let mut v = danmu_json("你好", 1, 0xFF_FFFF, 1);
        v["info"][0][15]["extra"] = json!(r#"{"dm_type":0,"emots":null}"#);
        assert!(matches!(
            proj(&v),
            Projected::Danmaku(e) if e.emotes == LiveDanmakuEmotes::None
        ));
        v["info"][0][15]["extra"] = json!(r#"{"dm_type":0,"emots":{}}"#);
        assert!(matches!(
            proj(&v),
            Projected::Danmaku(e) if e.emotes == LiveDanmakuEmotes::None
        ));
        assert!(!extra_str_may_have_emotes(r#"{"dm_type":0,"emots":null}"#));
        assert!(!extra_str_may_have_emotes(r#"{"dm_type":0,"emots":{}}"#));
        assert!(!extra_str_may_have_emotes(r#"{"dm_type":10}"#));
        assert!(extra_str_may_have_emotes(r#"{"dm_type":1}"#));
        assert!(extra_str_may_have_emotes(r#"{"emots":{"[doge]":{}}}"#));
    }

    #[test]
    fn danmu_parses_inline_emots_string_and_object() {
        let mut v = danmu_json("哈哈[doge][赞]", 1, 0xFF_FFFF, 1);
        let extra = json!({
            "dm_type": 0,
            "emots": {
                "[doge]": {
                    "url": "http://i0.hdslb.com/bfs/emote/doge.png",
                    "webp_url": "//i0.hdslb.com/bfs/emote/doge.webp",
                    "gif_url": "http://i0.hdslb.com/bfs/emote/doge.gif",
                    "width": 60,
                    "height": 60,
                    "is_dynamic": 1
                },
                "[赞]": {
                    "url": "//i0.hdslb.com/bfs/emote/zan.gif@20w.png",
                    "width": 40,
                    "height": 40,
                    "in_player_area": 0
                },
                "[bad]": {
                    "url": "ftp://invalid/x.png"
                },
                "[nul]": {
                    "url": "https://i0.hdslb.com/a\0b.png"
                }
            }
        });
        v["info"][0][15]["extra"] = json!(extra.to_string());
        let Projected::Danmaku(ev) = proj(&v) else {
            panic!("expected danmaku");
        };
        let LiveDanmakuEmotes::Inline(list) = ev.emotes else {
            panic!("expected inline emotes");
        };
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].text, "[doge]");
        assert_eq!(list[0].url, "https://i0.hdslb.com/bfs/emote/doge.png");
        assert_eq!(
            list[0].anim_url.as_deref(),
            Some("https://i0.hdslb.com/bfs/emote/doge.webp"),
            "webp_url wins over gif_url"
        );
        assert_eq!((list[0].width, list[0].height), (Some(60), Some(60)));
        assert!(list[0].is_dynamic);
        assert!(list[0].in_player_area);

        assert_eq!(list[1].text, "[赞]");
        assert_eq!(
            list[1].url,
            "https://i0.hdslb.com/bfs/emote/zan.gif@20w.png"
        );
        assert_eq!(
            list[1].anim_url.as_deref(),
            Some("https://i0.hdslb.com/bfs/emote/zan.gif@20w.png"),
            ".gif url promoted to anim_url"
        );
        assert!(!list[1].in_player_area);

        // Object form of extra works identically.
        let mut obj_v = danmu_json("哈哈[doge][赞]", 1, 0xFF_FFFF, 1);
        obj_v["info"][0][15]["extra"] = extra;
        let Projected::Danmaku(obj_ev) = proj(&obj_v) else {
            panic!("expected danmaku");
        };
        assert_eq!(obj_ev.emotes, LiveDanmakuEmotes::Inline(list));
    }

    #[test]
    fn danmu_parses_big_emote_and_respects_flags() {
        // Object in info[0][13] with wide dimensions and in_player_area=0.
        let mut v = danmu_json("[room_hi]", 1, 0xFF_FFFF, 1);
        v["info"][0][12] = json!(1);
        v["info"][0][13] = json!({
            "bulge_display": 1,
            "emoticon_unique": "room_123_1",
            "width": 324,
            "height": 162,
            "in_player_area": 0,
            "is_dynamic": 1,
            "url": "http://i0.hdslb.com/bfs/live/room_hi.png"
        });
        let Projected::Danmaku(ev) = proj(&v) else {
            panic!("expected danmaku");
        };
        let LiveDanmakuEmotes::Big(em) = ev.emotes else {
            panic!("expected big emote");
        };
        assert_eq!(em.text, "[room_hi]");
        assert_eq!(em.url, "https://i0.hdslb.com/bfs/live/room_hi.png");
        assert_eq!(
            em.anim_url.as_deref(),
            Some("https://i0.hdslb.com/bfs/live/room_hi.png"),
            "is_dynamic promotes url to anim_url"
        );
        assert_eq!((em.width, em.height), (Some(324), Some(162)));
        assert!(!em.in_player_area);

        // String JSON in info[0][13] with omitted in_player_area defaults to true.
        let mut v2 = danmu_json("[room_ok]", 1, 0xFF_FFFF, 1);
        v2["info"][0][13] = json!(
            json!({
                "url": "//i0.hdslb.com/bfs/live/room_ok.webp",
                "width": 162,
                "height": 162
            })
            .to_string()
        );
        v2["info"][0][15]["extra"] = json!(r#"{"dm_type":1}"#);
        let Projected::Danmaku(ev2) = proj(&v2) else {
            panic!("expected danmaku");
        };
        let LiveDanmakuEmotes::Big(em2) = ev2.emotes else {
            panic!("expected big emote");
        };
        assert!(em2.in_player_area);
        assert_eq!(
            em2.anim_url.as_deref(),
            Some("https://i0.hdslb.com/bfs/live/room_ok.webp")
        );

        // Missing / invalid info[0][13] falls back safely to None.
        let mut v3 = danmu_json("[room_bad]", 1, 0xFF_FFFF, 1);
        v3["info"][0][12] = json!(1);
        v3["info"][0][13] = json!("{}");
        assert!(matches!(
            proj(&v3),
            Projected::Danmaku(e) if e.emotes == LiveDanmakuEmotes::None
        ));
        v3["info"][0][13] = json!({"url": "https://i0.hdslb.com/bad\0.png"});
        assert!(matches!(
            proj(&v3),
            Projected::Danmaku(e) if e.emotes == LiveDanmakuEmotes::None
        ));
    }

    #[test]
    fn live_emote_debug_is_redacted() {
        let em = LiveEmote {
            text: "[secret_trigger]".into(),
            url: "https://i0.hdslb.com/bfs/live/secret.png".into(),
            anim_url: Some("https://i0.hdslb.com/bfs/live/secret.webp".into()),
            width: Some(162),
            height: Some(162),
            is_dynamic: true,
            in_player_area: true,
        };
        let d = format!("{em:?}");
        assert!(d.contains("162") && d.contains("has_anim: true"), "{d}");
        for needle in ["secret_trigger", "hdslb", "secret.png", "secret.webp"] {
            assert!(!d.contains(needle), "{needle} leaked in {d}");
        }
    }
}
