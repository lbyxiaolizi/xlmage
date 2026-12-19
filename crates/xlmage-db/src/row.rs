//! Shared dialect-agnostic row parsing and input validation helpers.

#![allow(dead_code)]

use std::str::FromStr;

use serde::Serialize;
use serde::de::DeserializeOwned;
use xlmage_core::CoreError;
use xlmage_shared::{ImageVisibility, KeyTemplate, ShareCode, ShortId};

/// Maximum length stored for `jobs.last_error` to prevent unbounded row growth.
pub(crate) const MAX_JOB_ERROR_LEN: usize = 4096;

pub(crate) fn clamp_pagination(limit: i64, offset: i64) -> (i64, i64) {
    (limit.clamp(1, 500), offset.max(0))
}

pub(crate) fn clamp_limit(limit: i64) -> i64 {
    limit.clamp(1, 500)
}

pub(crate) fn escape_like_pattern(input: &str) -> String {
    let mut out = String::with_capacity(input.len() + 2);
    out.push('%');
    for ch in input.chars() {
        match ch {
            '\\' | '%' | '_' => {
                out.push('\\');
                out.push(ch);
            }
            _ => out.push(ch),
        }
    }
    out.push('%');
    out
}

pub(crate) fn truncate_job_error(msg: &str) -> &str {
    if msg.len() <= MAX_JOB_ERROR_LEN {
        return msg;
    }
    let mut end = MAX_JOB_ERROR_LEN;
    while end > 0 && !msg.is_char_boundary(end) {
        end -= 1;
    }
    &msg[..end]
}

pub(crate) fn parse_enum<T: FromStr>(field: &str, raw: &str) -> Result<T, CoreError>
where
    T::Err: std::fmt::Display,
{
    T::from_str(raw).map_err(|e| CoreError::Database(format!("invalid {field} '{raw}': {e}")))
}

pub(crate) fn parse_short_id(field: &str, raw: String) -> Result<ShortId, CoreError> {
    ShortId::parse(raw).map_err(|e| CoreError::Database(format!("invalid {field}: {e}")))
}

pub(crate) fn parse_share_code(field: &str, raw: String) -> Result<ShareCode, CoreError> {
    ShareCode::parse(raw).map_err(|e| CoreError::Database(format!("invalid {field}: {e}")))
}

pub(crate) fn parse_key_template(field: &str, raw: String) -> Result<KeyTemplate, CoreError> {
    KeyTemplate::parse(raw).map_err(|e| CoreError::Database(format!("invalid {field}: {e}")))
}

pub(crate) fn parse_json_str<T: DeserializeOwned>(field: &str, raw: &str) -> Result<T, CoreError> {
    serde_json::from_str(raw)
        .map_err(|e| CoreError::Database(format!("invalid JSON in {field}: {e}")))
}

pub(crate) fn parse_json_value<T: DeserializeOwned>(
    field: &str,
    raw: serde_json::Value,
) -> Result<T, CoreError> {
    serde_json::from_value(raw)
        .map_err(|e| CoreError::Database(format!("invalid JSON in {field}: {e}")))
}

pub(crate) fn to_json_string<T: Serialize>(field: &str, value: &T) -> Result<String, CoreError> {
    serde_json::to_string(value)
        .map_err(|e| CoreError::InvalidRequest(format!("failed to serialize {field}: {e}")))
}

pub(crate) fn to_json_value<T: Serialize>(
    field: &str,
    value: &T,
) -> Result<serde_json::Value, CoreError> {
    serde_json::to_value(value)
        .map_err(|e| CoreError::InvalidRequest(format!("failed to serialize {field}: {e}")))
}

pub(crate) fn to_u8_quality(raw: i64) -> Result<u8, CoreError> {
    u8::try_from(raw).map_err(|_| CoreError::Database(format!("invalid save_quality: {raw}")))
}

pub(crate) fn validate_save_quality(quality: u8) -> Result<i32, CoreError> {
    if !(1..=100).contains(&quality) {
        return Err(CoreError::InvalidRequest(
            "save_quality must be between 1 and 100".to_string(),
        ));
    }
    Ok(i32::from(quality))
}

pub(crate) fn validate_mvp_image_visibility(vis: ImageVisibility) -> Result<(), CoreError> {
    if !vis.is_mvp_db_supported() {
        return Err(CoreError::InvalidRequest(format!(
            "image visibility '{}' is not supported by MVP schema",
            vis.as_str()
        )));
    }
    Ok(())
}

/// Replaces placeholder `object_id: 0` in `generate_variants` payloads created atomically
/// alongside a brand new `storage_objects` row.
pub(crate) fn bind_variant_job_object_id(
    job_type: xlmage_shared::JobType,
    payload: &serde_json::Value,
    object_id: i64,
) -> serde_json::Value {
    if job_type != xlmage_shared::JobType::GenerateVariants {
        return payload.clone();
    }
    let mut patched = payload.clone();
    if let Some(obj) = patched.as_object_mut()
        && obj.get("object_id").and_then(|v| v.as_i64()) == Some(0)
    {
        obj.insert("object_id".to_string(), serde_json::json!(object_id));
    }
    patched
}
