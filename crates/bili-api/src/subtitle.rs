//! CC / AI subtitles: the track list comes with `/x/player/wbi/v2`
//! ([`crate::PlayerInfo`]); each track's body is a JSON file on the
//! subtitle CDN, converted to SRT for mpv. The track URL carries an
//! `auth_key` and is never logged or shown by `Debug`.

use serde::Deserialize;

use crate::client::Client;
use crate::error::{Error, Result};

/// One subtitle track of a part.
#[derive(Clone, PartialEq, Eq)]
pub struct SubtitleTrack {
    /// Language code, e.g. `zh-CN`, `en-US`, `ai-zh`.
    pub lan: String,
    /// Display name, e.g. `中文（中国）`, `中文（自动生成）`.
    pub lan_doc: String,
    /// AI-generated (`type == 1`, or an `ai-` language code).
    pub ai: bool,
    /// Absolute body URL (with `auth_key`). Never logged.
    url: String,
}

impl SubtitleTrack {
    /// A track with a body URL; a protocol-relative `//host/…` gets `https:`.
    pub fn new(lan: impl Into<String>, lan_doc: impl Into<String>, ai: bool, url: &str) -> Self {
        Self {
            lan: lan.into(),
            lan_doc: lan_doc.into(),
            ai,
            url: absolute_url(url),
        }
    }

    /// `(language, is_ai)` of this track; see [`lang_key`].
    pub fn key(&self) -> (String, bool) {
        let (lang, ai_code) = lang_key(&self.lan);
        (lang, self.ai || ai_code)
    }
}

impl std::fmt::Debug for SubtitleTrack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SubtitleTrack")
            .field("lan", &self.lan)
            .field("lan_doc", &self.lan_doc)
            .field("ai", &self.ai)
            .finish_non_exhaustive()
    }
}

/// One cue, in seconds.
#[derive(Debug, Clone, PartialEq)]
pub struct SubtitleLine {
    pub from: f64,
    pub to: f64,
    pub content: String,
}

/// `(language, is_ai)` from a Bilibili language code: an `ai-` prefix is
/// AI, the language is the lowercase part before the first `-` / `_`
/// (`zh-CN`, `zh-Hans`, `zh-TW` and `ai-zh` are all `zh`).
pub fn lang_key(lan: &str) -> (String, bool) {
    let lower = lan.trim().to_ascii_lowercase();
    let (rest, ai) = match lower.strip_prefix("ai-") {
        Some(rest) => (rest, true),
        None => (lower.as_str(), false),
    };
    let lang = rest.split(['-', '_']).next().unwrap_or("");
    (lang.to_owned(), ai)
}

/// SRT text of `lines`: numbered from 1, `HH:MM:SS,mmm` times, empty cues
/// dropped, blank lines inside a cue removed (they would end it).
pub fn to_srt(lines: &[SubtitleLine]) -> String {
    let mut out = String::new();
    let mut n = 0u32;
    for line in lines {
        let text: Vec<&str> = line
            .content
            .lines()
            .map(str::trim_end)
            .filter(|l| !l.trim().is_empty())
            .collect();
        if text.is_empty() {
            continue;
        }
        n += 1;
        let from = millis(line.from);
        let to = millis(line.to).max(from);
        out.push_str(&format!(
            "{n}\n{} --> {}\n{}\n\n",
            srt_time(from),
            srt_time(to),
            text.join("\n")
        ));
    }
    out
}

fn millis(secs: f64) -> u64 {
    if secs.is_finite() && secs > 0.0 {
        (secs * 1000.0).round() as u64
    } else {
        0
    }
}

fn srt_time(ms: u64) -> String {
    let (h, rest) = (ms / 3_600_000, ms % 3_600_000);
    let (m, rest) = (rest / 60_000, rest % 60_000);
    let (s, ms) = (rest / 1000, rest % 1000);
    format!("{h:02}:{m:02}:{s:02},{ms:03}")
}

fn absolute_url(url: &str) -> String {
    let url = url.trim();
    if url.starts_with("//") {
        format!("https:{url}")
    } else {
        url.to_owned()
    }
}

#[derive(Deserialize)]
pub(crate) struct RawSubtitleList {
    #[serde(default)]
    subtitles: Vec<RawTrack>,
}

#[derive(Deserialize)]
struct RawTrack {
    #[serde(default)]
    lan: String,
    #[serde(default)]
    lan_doc: String,
    #[serde(default)]
    subtitle_url: String,
    #[serde(default, rename = "type")]
    kind: i64,
}

impl RawSubtitleList {
    /// The PGC display boundary rejects unsafe text/addresses without
    /// changing the ordinary player-info decoder's historical semantics.
    pub(crate) fn into_validated_tracks(self) -> Vec<SubtitleTrack> {
        self.into_tracks()
            .into_iter()
            .filter(|track| {
                !track.lan.chars().any(char::is_control)
                    && !track.lan_doc.chars().any(char::is_control)
                    && !track
                        .url
                        .chars()
                        .any(|c| c.is_control() || c.is_whitespace())
                    && url::Url::parse(&track.url).ok().is_some_and(|url| {
                        matches!(url.scheme(), "http" | "https")
                            && url.host_str().is_some()
                            && url.username().is_empty()
                            && url.password().is_none()
                    })
            })
            .collect()
    }

    /// Tracks with a body URL and a language code, in response order.
    pub(crate) fn into_tracks(self) -> Vec<SubtitleTrack> {
        self.subtitles
            .into_iter()
            .filter(|t| !t.subtitle_url.trim().is_empty() && !t.lan.trim().is_empty())
            .map(|t| {
                let ai = t.kind == 1 || lang_key(&t.lan).1;
                let doc = if t.lan_doc.trim().is_empty() {
                    t.lan.clone()
                } else {
                    t.lan_doc
                };
                SubtitleTrack::new(t.lan, doc, ai, &t.subtitle_url)
            })
            .collect()
    }
}

#[derive(Deserialize)]
struct RawBody {
    #[serde(default)]
    body: Vec<RawLine>,
}

#[derive(Deserialize)]
struct RawLine {
    #[serde(default)]
    from: f64,
    #[serde(default)]
    to: f64,
    #[serde(default)]
    content: String,
}

impl Client {
    /// Downloads and parses one track's body (`{body: [{from, to,
    /// content}]}`). Not a Bilibili envelope; any non-JSON body is
    /// [`Error::Decode`]. Logs only `op`, `lan` and the cue count.
    pub async fn subtitle_body(&self, track: &SubtitleTrack) -> Result<Vec<SubtitleLine>> {
        const OP: &str = "subtitle_body";
        if !track.url.starts_with("https://") && !track.url.starts_with("http://") {
            return Err(Error::decode(OP, "no subtitle url"));
        }
        let text = self.get_text(OP, &track.url).await?;
        let raw: RawBody =
            serde_json::from_str(&text).map_err(|e| Error::decode_json(OP, "body", &e))?;
        let lines: Vec<SubtitleLine> = raw
            .body
            .into_iter()
            .map(|l| SubtitleLine {
                from: l.from,
                to: l.to,
                content: l.content,
            })
            .collect();
        tracing::debug!(
            target: "bili_api",
            op = OP,
            lan = %track.lan,
            lines = lines.len(),
            "ok"
        );
        Ok(lines)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn line(from: f64, to: f64, content: &str) -> SubtitleLine {
        SubtitleLine {
            from,
            to,
            content: content.into(),
        }
    }

    #[test]
    fn lang_key_folds_regions_and_ai_prefix() {
        for (lan, want) in [
            ("zh-CN", ("zh", false)),
            ("zh-Hans", ("zh", false)),
            ("zh-TW", ("zh", false)),
            ("zh-HK", ("zh", false)),
            ("ai-zh", ("zh", true)),
            ("en-US", ("en", false)),
            ("ai-en", ("en", true)),
            ("ja", ("ja", false)),
            ("AI-JA", ("ja", true)),
            ("es_419", ("es", false)),
            ("xyz-Foo", ("xyz", false)),
        ] {
            let (lang, ai) = lang_key(lan);
            assert_eq!((lang.as_str(), ai), want, "{lan}");
        }
    }

    #[test]
    fn srt_times_and_numbering() {
        let srt = to_srt(&[
            line(0.0, 1.5, "第一行"),
            line(61.2345, 62.0, "a"),
            line(3_725.999_6, 3_726.5, "b"),
        ]);
        assert_eq!(
            srt,
            "1\n00:00:00,000 --> 00:00:01,500\n第一行\n\n\
             2\n00:01:01,235 --> 00:01:02,000\na\n\n\
             3\n01:02:06,000 --> 01:02:06,500\nb\n\n"
        );
    }

    #[test]
    fn srt_multiline_empty_and_reversed() {
        assert_eq!(to_srt(&[]), "");
        let srt = to_srt(&[
            line(1.0, 2.0, "  "),
            line(2.0, 3.0, "上\n\n下\n"),
            line(5.0, 4.0, "x"),
            line(f64::NAN, -1.0, "y"),
        ]);
        assert_eq!(
            srt,
            "1\n00:00:02,000 --> 00:00:03,000\n上\n下\n\n\
             2\n00:00:05,000 --> 00:00:05,000\nx\n\n\
             3\n00:00:00,000 --> 00:00:00,000\ny\n\n"
        );
    }

    #[test]
    fn track_debug_hides_url_and_url_is_absolute() {
        let t = SubtitleTrack::new(
            "ai-zh",
            "中文",
            true,
            "//aisubtitle.hdslb.com/x.json?auth_key=s",
        );
        assert_eq!(t.url, "https://aisubtitle.hdslb.com/x.json?auth_key=s");
        let shown = format!("{t:?}");
        assert!(
            !shown.contains("auth_key") && !shown.contains("hdslb"),
            "{shown}"
        );
        assert_eq!(t.key(), ("zh".to_owned(), true));
    }

    #[test]
    fn raw_list_keeps_order_and_drops_unusable() {
        let raw: RawSubtitleList = serde_json::from_value(json!({"subtitles": [
            {"lan": "zh-CN", "lan_doc": "中文（中国）", "subtitle_url": "//a/1.json", "type": 0},
            {"lan": "en-US", "lan_doc": "", "subtitle_url": "", "type": 0},
            {"lan": "ai-zh", "lan_doc": "中文（自动生成）", "subtitle_url": "//a/2.json", "type": 1},
            {"lan": "ai-en", "lan_doc": "English", "subtitle_url": "//a/3.json"},
            {"lan": "", "subtitle_url": "//a/4.json"}
        ]}))
        .expect("parse");
        let tracks = raw.into_tracks();
        let got: Vec<(&str, bool)> = tracks.iter().map(|t| (t.lan.as_str(), t.ai)).collect();
        assert_eq!(got, [("zh-CN", false), ("ai-zh", true), ("ai-en", true)]);
    }

    #[tokio::test]
    async fn subtitle_body_parses_and_rejects_non_json() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/bfs/subtitle/ok.json"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "font_size": 0.4,
                "body": [
                    {"from": 0.5, "to": 2.0, "sid": 1, "location": 2, "content": "你好"},
                    {"from": 2.0, "to": 3.25, "content": "world"}
                ]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/bfs/subtitle/bad.json"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>nope</html>"))
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let ok = SubtitleTrack::new(
            "zh-CN",
            "中文",
            false,
            &format!("{}/bfs/subtitle/ok.json?auth_key=secret", server.uri()),
        );
        let lines = client.subtitle_body(&ok).await.expect("body");
        assert_eq!(
            lines,
            vec![line(0.5, 2.0, "你好"), line(2.0, 3.25, "world")]
        );
        let bad = SubtitleTrack::new(
            "zh-CN",
            "中文",
            false,
            &format!("{}/bfs/subtitle/bad.json?auth_key=secret", server.uri()),
        );
        let err = client.subtitle_body(&bad).await.expect_err("not json");
        assert!(matches!(err, Error::Decode { .. }), "{err:?}");
        let shown = format!("{err} {err:?}");
        assert!(
            !shown.contains("auth_key") && !shown.contains("secret"),
            "{shown}"
        );
    }
}
