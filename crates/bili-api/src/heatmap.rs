//! Optional BVC playback heatmap metadata. No scripts or unrelated loader fields
//! are retained; values express relative activity, never an audience count.

use serde_json::Value;

use crate::{Client, Result};

const MAX_SAMPLES: usize = 32_768;

#[derive(Debug, Clone, PartialEq)]
pub struct VideoHeatmap {
    step_sec: f64,
    values: Vec<f64>,
}

impl VideoHeatmap {
    pub fn new(step_sec: f64, values: Vec<f64>) -> Option<Self> {
        (step_sec.is_finite()
            && step_sec > 0.0
            && (2..=MAX_SAMPLES).contains(&values.len())
            && values.iter().all(|v| v.is_finite() && *v >= 0.0)
            && values.iter().any(|v| *v > 0.0)
            && (step_sec * values.len() as f64).is_finite())
        .then_some(Self { step_sec, values })
    }

    pub fn step_sec(&self) -> f64 {
        self.step_sec
    }

    pub fn values(&self) -> &[f64] {
        &self.values
    }
}

impl Client {
    /// One optional metadata read for the actual archive/part identity. Unlike
    /// regular API endpoints, the loader has no code/message/data envelope.
    pub async fn video_heatmap(&self, aid: u64, cid: u64) -> Result<Option<VideoHeatmap>> {
        if aid == 0 || cid == 0 {
            return Ok(None);
        }
        let url = format!(
            "{}/pbp/data?aid={aid}&cid={cid}&r=loader",
            self.config().pbp_base
        );
        let body = self.optional_metadata_json("video_heatmap", &url).await?;
        Ok(parse_heatmap(&body))
    }
}

fn parse_heatmap(body: &Value) -> Option<VideoHeatmap> {
    let data = body.get("modules")?.as_array()?.iter().find_map(|module| {
        (module.get("name")?.as_str()? == "pbp")
            .then(|| module.pointer("/params/data"))
            .flatten()
    })?;
    let values = data.pointer("/events/default")?.as_array()?;
    if !(2..=MAX_SAMPLES).contains(&values.len()) {
        return None;
    }
    VideoHeatmap::new(
        data.get("step_sec")?.as_f64()?,
        values
            .iter()
            .map(Value::as_f64)
            .collect::<Option<Vec<_>>>()?,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ClientConfig, Error};
    use serde_json::json;
    use wiremock::matchers::{method, path, query_param};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    fn body(step: Value, values: Value) -> Value {
        json!({"modules": [
            {"name":"unrelated"},
            {"name":"pbp","params":{"data":{"step_sec":step,"events":{"default":values}}}}
        ]})
    }

    #[test]
    fn validates_optional_loader_data_without_inventing_samples() {
        let parsed = parse_heatmap(&body(json!(3), json!([0, 2.5, 1]))).unwrap();
        assert_eq!(parsed.step_sec(), 3.0);
        assert_eq!(parsed.values(), [0.0, 2.5, 1.0]);
        for input in [
            json!({}),
            json!({"modules":[]}),
            body(json!(0), json!([1, 2])),
            body(json!(-3), json!([1, 2])),
            body(json!("3"), json!([1, 2])),
            body(json!(3), json!([])),
            body(json!(3), json!([1])),
            body(json!(3), json!([0, 0])),
            body(json!(3), json!([1, -1])),
            body(json!(3), json!([1, null])),
            body(json!(3), json!([1, "bad"])),
            body(json!(3), json!(vec![1; MAX_SAMPLES + 1])),
        ] {
            assert!(parse_heatmap(&input).is_none());
        }
        assert!(VideoHeatmap::new(f64::INFINITY, vec![1.0, 2.0]).is_none());
        assert!(VideoHeatmap::new(3.0, vec![1.0, f64::NAN]).is_none());
    }

    #[tokio::test]
    async fn loader_request_contract_and_failure_degradation() {
        let server = MockServer::start().await;
        let client = Client::new(ClientConfig {
            pbp_base: server.uri(),
            ..Default::default()
        })
        .unwrap();
        for (status, response, expect_error) in [
            (200, body(json!(3), json!([0, 2.5, 1])).to_string(), false),
            (200, json!({"modules":[]}).to_string(), false),
            (200, "invalid JSON".into(), true),
            (404, String::new(), true),
            (400, String::new(), true),
            (200, " ".repeat(16 * 1024 * 1024 + 1), true),
            (412, String::new(), true),
        ] {
            let mock = Mock::given(method("GET"))
                .and(path("/pbp/data"))
                .and(query_param("aid", "170001"))
                .and(query_param("cid", "279786"))
                .and(query_param("r", "loader"))
                .respond_with(ResponseTemplate::new(status).set_body_string(response))
                .expect(1)
                .mount_as_scoped(&server)
                .await;
            let result = client.video_heatmap(170001, 279786).await;
            assert_eq!(result.is_err(), expect_error);
            if status == 412 {
                assert!(matches!(result, Err(Error::Blocked { .. })));
            }
            drop(mock);
        }
        assert!(client.video_heatmap(0, 1).await.unwrap().is_none());
        Mock::given(method("GET"))
            .and(path("/playback-probe"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({"code":0,"data":{}})))
            .expect(1)
            .mount(&server)
            .await;
        let probe: Value = client
            .get_json(&format!("{}/playback-probe", server.uri()), &[])
            .await
            .expect("optional BVC 412 cannot block subsequent playback API requests");
        assert_eq!(probe, json!({}));
    }
}

/// Opt-in public metadata check; never part of the offline workspace suite.
#[cfg(test)]
#[tokio::test]
#[ignore = "requires public BVC network access"]
async fn heatmap_live_loader_contract() {
    let client = Client::new(Default::default()).unwrap();
    let data = client
        .video_heatmap(170001, 279786)
        .await
        .expect("public BVC metadata")
        .expect("known metadata sample");
    assert!(data.values().len() >= 2);
    println!(
        "BVC metadata verified: step_sec={} samples={}",
        data.step_sec(),
        data.values().len()
    );
}
