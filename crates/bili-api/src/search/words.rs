//! Search words: suggestions while typing, trending words and the default
//! word for the entry placeholder. None of these need a WBI signature or
//! a login (2026-11-23 anonymous probe, no risk control seen).

use reqwest::Method;
use serde::Deserialize;
use serde_json::Value;

use super::str_field;
use crate::client::{Client, join_url_query};
use crate::error::{Error, Result};

/// One suggestion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// The word to put into the entry and search.
    pub value: String,
    /// Display text split into `(text, highlighted)` runs; highlighted runs
    /// are the part matching the input.
    pub segments: Vec<(String, bool)>,
}

/// One trending word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HotWord {
    /// The word to search.
    pub keyword: String,
    /// Display text (falls back to `keyword`).
    pub show_name: String,
}

/// The server's default search word.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DefaultWord {
    /// Placeholder text.
    pub show_name: String,
    /// The word an empty-entry search uses (`name`).
    pub keyword: String,
}

const SUGGEST_EM_OPEN: &str = "<em class=\"suggest_high_light\">";
const EM_CLOSE: &str = "</em>";

#[derive(Deserialize, Default)]
struct HotDataRaw {
    #[serde(default)]
    trending: Option<TrendingRaw>,
}

#[derive(Deserialize, Default)]
struct TrendingRaw {
    #[serde(default)]
    list: Vec<Value>,
}

impl Client {
    /// Suggestions for `term` (`s.search.bilibili.com/main/suggest`, up to
    /// 10). "No suggestion" (`code: 3` or an empty `result.tag`) is an empty
    /// list, not an error. The response has no `data` envelope.
    pub async fn search_suggest(&self, term: &str) -> Result<Vec<Suggestion>> {
        const OP: &str = "search_suggest";
        let url = join_url_query(
            &format!("{}/main/suggest", self.config().search_base),
            &[("term", term), ("main_ver", "v1")],
        );
        let resp = self.send_raw(OP, Method::GET, url, None).await?;
        let value = self.json_value(OP, resp).await?;
        let code = value
            .get("code")
            .and_then(Value::as_i64)
            .ok_or_else(|| Error::decode(OP, "missing .code"))?;
        match code {
            0 => {}
            3 => return Ok(Vec::new()),
            other => {
                return Err(Error::Api {
                    op: OP,
                    code: other,
                    message: str_field(&value, "msg").to_owned(),
                });
            }
        }
        let suggestions: Vec<Suggestion> = value
            .get("result")
            .and_then(|r| r.get("tag"))
            .and_then(Value::as_array)
            .map(|tags| tags.iter().filter_map(suggestion_from_value).collect())
            .unwrap_or_default();
        tracing::debug!(target: "bili_api", op = OP, n = suggestions.len(), "suggest");
        Ok(suggestions)
    }

    /// Trending words (`/x/web-interface/wbi/search/square`, unsigned).
    pub async fn search_hot(&self, limit: u32) -> Result<Vec<HotWord>> {
        const OP: &str = "search_hot";
        let limit = limit.to_string();
        let url = join_url_query(
            &format!(
                "{}/x/web-interface/wbi/search/square",
                self.config().api_base
            ),
            &[("limit", limit.as_str())],
        );
        let data: Option<HotDataRaw> = self.get_envelope(OP, &url).await?;
        let words: Vec<HotWord> = data
            .and_then(|d| d.trending)
            .map(|t| t.list.iter().filter_map(hot_from_value).collect())
            .unwrap_or_default();
        tracing::debug!(target: "bili_api", op = OP, n = words.len(), "hot words");
        Ok(words)
    }

    /// Default search word (`/x/web-interface/wbi/search/default`,
    /// unsigned); `None` when the server has none.
    pub async fn search_default_word(&self) -> Result<Option<DefaultWord>> {
        const OP: &str = "search_default_word";
        let url = format!(
            "{}/x/web-interface/wbi/search/default",
            self.config().api_base
        );
        let data: Option<Value> = self.get_envelope(OP, &url).await?;
        Ok(data.as_ref().and_then(|d| {
            let keyword = str_field(d, "name").trim();
            if keyword.is_empty() {
                return None;
            }
            let show = str_field(d, "show_name").trim();
            Some(DefaultWord {
                show_name: if show.is_empty() { keyword } else { show }.to_owned(),
                keyword: keyword.to_owned(),
            })
        }))
    }
}

fn suggestion_from_value(v: &Value) -> Option<Suggestion> {
    let value = str_field(v, "value").trim();
    if value.is_empty() {
        return None;
    }
    let name = str_field(v, "name");
    let segments = if name.is_empty() {
        vec![(value.to_owned(), false)]
    } else {
        highlight_segments(name)
    };
    Some(Suggestion {
        value: value.to_owned(),
        segments,
    })
}

fn hot_from_value(v: &Value) -> Option<HotWord> {
    let keyword = str_field(v, "keyword").trim();
    if keyword.is_empty() {
        return None;
    }
    let show = str_field(v, "show_name").trim();
    Some(HotWord {
        keyword: keyword.to_owned(),
        show_name: if show.is_empty() { keyword } else { show }.to_owned(),
    })
}

/// Split a suggestion `name` on the exact `<em class="suggest_high_light">`
/// … `</em>` pair into plain / highlighted runs. No generic HTML parsing:
/// anything else stays literal text. An unclosed highlight runs to the end.
fn highlight_segments(name: &str) -> Vec<(String, bool)> {
    let mut segments = Vec::new();
    let mut push = |text: &str, hl: bool| {
        if !text.is_empty() {
            segments.push((text.to_owned(), hl));
        }
    };
    let mut rest = name;
    while let Some(start) = rest.find(SUGGEST_EM_OPEN) {
        push(&rest[..start], false);
        let inner = &rest[start + SUGGEST_EM_OPEN.len()..];
        match inner.find(EM_CLOSE) {
            Some(end) => {
                push(&inner[..end], true);
                rest = &inner[end + EM_CLOSE.len()..];
            }
            None => {
                push(inner, true);
                rest = "";
            }
        }
    }
    push(rest, false);
    segments
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::tests::mock_client;
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param, query_param_is_missing};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn seg(text: &str, hl: bool) -> (String, bool) {
        (text.to_owned(), hl)
    }

    #[test]
    fn highlight_segments_split_exact_tags() {
        assert_eq!(
            highlight_segments("<em class=\"suggest_high_light\">影视</em>飓风"),
            [seg("影视", true), seg("飓风", false)]
        );
        assert_eq!(
            highlight_segments(
                "原<em class=\"suggest_high_light\">神</em>启动<em class=\"suggest_high_light\">x</em>"
            ),
            [
                seg("原", false),
                seg("神", true),
                seg("启动", false),
                seg("x", true)
            ]
        );
        // Pinyin input: no em at all.
        assert_eq!(highlight_segments("yuanshen"), [seg("yuanshen", false)]);
        // Other tags are not ours: literal text.
        assert_eq!(
            highlight_segments("<em class=\"keyword\">a</em>"),
            [seg("<em class=\"keyword\">a</em>", false)]
        );
        // Unclosed highlight runs to the end.
        assert_eq!(
            highlight_segments("a<em class=\"suggest_high_light\">b"),
            [seg("a", false), seg("b", true)]
        );
        assert!(highlight_segments("").is_empty());
    }

    #[tokio::test]
    async fn suggest_parses_tags_without_signature() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/main/suggest"))
            .and(query_param("term", "影视 x"))
            .and(query_param("main_ver", "v1"))
            .and(query_param_is_missing("w_rid"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "exp_str": "",
                "code": 0,
                "result": {"tag": [
                    {"value": "影视飓风", "term": "影视飓风", "ref": 0,
                     "name": "<em class=\"suggest_high_light\">影视</em>飓风", "spid": 5},
                    {"value": "", "name": "空 value"},
                    {"value": "yingshi", "name": ""}
                ]},
                "stoken": "1"
            })))
            .mount(&server)
            .await;
        let list = mock_client(&server)
            .await
            .search_suggest("影视 x")
            .await
            .expect("suggest");
        assert_eq!(
            list,
            [
                Suggestion {
                    value: "影视飓风".to_owned(),
                    segments: vec![seg("影视", true), seg("飓风", false)],
                },
                Suggestion {
                    value: "yingshi".to_owned(),
                    segments: vec![seg("yingshi", false)],
                },
            ]
        );
    }

    #[tokio::test]
    async fn suggest_code_3_is_empty() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/main/suggest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "exp_str": "", "code": 3, "result": {"tag": []}, "total_count": 0
            })))
            .mount(&server)
            .await;
        let list = mock_client(&server)
            .await
            .search_suggest("zzzz")
            .await
            .expect("suggest");
        assert!(list.is_empty());
    }

    #[tokio::test]
    async fn suggest_other_code_is_api_error() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/main/suggest"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code": -400})))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .search_suggest("a")
            .await
            .expect_err("code -400");
        assert!(matches!(err, Error::Api { code: -400, .. }), "{err:?}");
    }

    #[tokio::test]
    async fn hot_words_parse_trending_list() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/square"))
            .and(query_param("limit", "10"))
            .and(query_param_is_missing("w_rid"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "message": "OK", "ttl": 1,
                "data": {"trending": {"title": "bilibili热搜", "list": [
                    {"keyword": "樊振东1-3约内斯库", "show_name": "樊振东1-3约内斯库",
                     "icon": "http://i0.hdslb.com/x.png", "heat_score": 1857951},
                    {"keyword": "", "show_name": "空词"},
                    {"keyword": "BLG", "show_name": ""}
                ], "top_list": []}}
            })))
            .mount(&server)
            .await;
        let words = mock_client(&server)
            .await
            .search_hot(10)
            .await
            .expect("hot");
        assert_eq!(
            words,
            [
                HotWord {
                    keyword: "樊振东1-3约内斯库".to_owned(),
                    show_name: "樊振东1-3约内斯库".to_owned(),
                },
                HotWord {
                    keyword: "BLG".to_owned(),
                    show_name: "BLG".to_owned(),
                },
            ]
        );
    }

    #[tokio::test]
    async fn hot_words_without_trending_is_empty() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/square"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "message": "OK", "data": null
            })))
            .mount(&server)
            .await;
        let words = mock_client(&server)
            .await
            .search_hot(10)
            .await
            .expect("hot");
        assert!(words.is_empty());
    }

    #[tokio::test]
    async fn default_word_parses_and_missing_is_none() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/default"))
            .and(query_param_is_missing("w_rid"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "message": "OK", "ttl": 1,
                "data": {"seid": "1", "id": 6690063342684837280u64, "type": 0,
                         "show_name": "抽象历史人物志", "name": "抽象历史", "url": ""}
            })))
            .up_to_n_times(1)
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/default"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "message": "OK", "data": {"show_name": "", "name": ""}
            })))
            .mount(&server)
            .await;
        let client = mock_client(&server).await;
        let word = client.search_default_word().await.expect("default");
        assert_eq!(
            word,
            Some(DefaultWord {
                show_name: "抽象历史人物志".to_owned(),
                keyword: "抽象历史".to_owned(),
            })
        );
        assert_eq!(client.search_default_word().await.expect("default"), None);
    }

    #[tokio::test]
    async fn default_word_v_voucher_maps_to_risk_verification() {
        let server = MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/x/web-interface/wbi/search/default"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "code": 0, "message": "0", "data": {"v_voucher": "v"}
            })))
            .mount(&server)
            .await;
        let err = mock_client(&server)
            .await
            .search_default_word()
            .await
            .expect_err("v_voucher");
        assert!(matches!(err, Error::RiskVerification { .. }), "{err:?}");
    }
}
