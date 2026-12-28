//! Field-path-only errors at the untrusted JSON boundary.

use serde_json::Value;

use crate::{Error, Result};

pub(super) fn positive(value: &Value, op: &'static str, path: &str) -> Result<u64> {
    value
        .as_u64()
        .filter(|id| *id > 0)
        .ok_or_else(|| Error::decode(op, path))
}

/// Strict positive integer or pure ASCII-digit string; never coerces via `f64`.
pub(crate) fn positive_id(value: &Value) -> Option<u64> {
    match value {
        Value::Number(n) => n.as_u64().filter(|&id| id > 0),
        Value::String(s) => {
            let trimmed = s.trim();
            if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            trimmed.parse::<u64>().ok().filter(|&id| id > 0)
        }
        _ => None,
    }
}

/// Trimmed string rejecting NUL / non-whitespace control characters for GTK safety.
pub(crate) fn clean_text(value: Option<&Value>) -> String {
    let Some(raw) = value.and_then(Value::as_str) else {
        return String::new();
    };
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().any(|c| c.is_control()) {
        return String::new();
    }
    trimmed.to_owned()
}

pub(super) fn optional_number(
    value: Option<&Value>,
    op: &'static str,
    path: &str,
) -> Result<Option<u64>> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| Error::decode(op, path)),
    }
}

pub(super) fn text(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or("").to_owned()
}

pub(super) fn object<'a>(value: &'a Value, op: &'static str, path: &str) -> Result<&'a Value> {
    if value.is_object() {
        Ok(value)
    } else {
        Err(Error::decode(op, path))
    }
}

pub(super) fn array<'a>(
    value: Option<&'a Value>,
    op: &'static str,
    path: &str,
) -> Result<&'a [Value]> {
    match value {
        None | Some(Value::Null) => Ok(&[]),
        Some(value) => value
            .as_array()
            .map(Vec::as_slice)
            .ok_or_else(|| Error::decode(op, path)),
    }
}

pub(super) fn media_url(value: &Value, op: &'static str, path: &str) -> Result<String> {
    let raw = value.as_str().ok_or_else(|| Error::decode(op, path))?;
    if raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(Error::decode(op, path));
    }
    let url = url::Url::parse(raw).map_err(|_| Error::decode(op, path))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(Error::decode(op, path));
    }
    Ok(raw.to_owned())
}
