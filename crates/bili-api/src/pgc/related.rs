//! PGC recommendations are works, not ordinary archives.

use std::fmt;

use serde_json::Value;

use super::decode::{media_url, optional_number, positive};
use crate::feed::https_cover;
use crate::{Client, Error, Result};

const OP: &str = "pgc_related";

#[derive(Clone, PartialEq, Eq)]
pub struct PgcRelatedItem {
    pub season_id: u64,
    pub season_type: Option<u64>,
    pub title: String,
    pub cover: String,
    pub index_show: Option<String>,
}

impl fmt::Debug for PgcRelatedItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PgcRelatedItem")
            .field("season_id", &self.season_id)
            .field("season_type", &self.season_type)
            .field("has_update", &self.index_show.is_some())
            .finish_non_exhaustive()
    }
}

impl Client {
    pub async fn pgc_related(&self, season_id: u64) -> Result<Vec<PgcRelatedItem>> {
        if season_id == 0 {
            return Err(Error::decode(OP, ".request.season_id"));
        }
        let url = format!(
            "{}/pgc/season/web/related/recommend",
            self.config().api_base
        );
        let data: Value = self
            .get_json(&url, &[("season_id", season_id.to_string())])
            .await
            .map_err(super::read_error)?;
        let seasons = data
            .get("season")
            .and_then(Value::as_array)
            .ok_or_else(|| Error::decode(OP, ".data.season"))?;
        Ok(seasons.iter().filter_map(item).collect())
    }
}

fn display_text(value: &Value) -> Option<String> {
    let text = value.as_str()?;
    (!text.trim().is_empty() && !text.chars().any(char::is_control)).then(|| text.to_owned())
}

fn item(value: &Value) -> Option<PgcRelatedItem> {
    let season_id = positive(value.get("season_id")?, OP, ".data.season.season_id").ok()?;
    let title = display_text(value.get("title")?)?;
    let cover = https_cover(value.get("cover")?.as_str()?);
    media_url(&Value::String(cover.clone()), OP, ".data.season.cover").ok()?;
    let season_type = optional_number(value.get("season_type"), OP, ".data.season.season_type")
        .ok()?
        .filter(|id| *id > 0);
    let index_show = match value.get("new_ep") {
        None | Some(Value::Null) => None,
        Some(update) if update.is_object() => update.get("index_show").and_then(display_text),
        Some(_) => None,
    };
    Some(PgcRelatedItem {
        season_id,
        season_type,
        title,
        cover,
        index_show,
    })
}
