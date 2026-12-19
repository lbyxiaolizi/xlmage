//! Safe renderer for `storage_strategies.key_template` (`docs/design.md` 5.4).

use xlmage_shared::{KeyTemplate, TimestampMs, timestamp_to_ymd, validate_key_template};

use crate::error::CoreError;

const BLAKE3_PREFIX_LEN: usize = 12;

/// Values substituted into a validated [`KeyTemplate`].
///
/// `{original_filename}` is intentionally absent to prevent path traversal and injection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyTemplateContext {
    pub timestamp_ms: TimestampMs,
    pub uuid: String,
    pub ext: String,
    pub blake3_hex: Option<String>,
}

/// Renders a validated [`KeyTemplate`] into a sanitized, relative object key.
///
/// Re-validates the template structure (`{uuid}` required) and checks every substituted value
/// and the final rendered path against traversal (`..`), absolute paths, backslashes, and control chars.
pub fn render_key_template(
    template: &KeyTemplate,
    ctx: &KeyTemplateContext,
) -> Result<String, CoreError> {
    validate_key_template(template.as_str())?;

    let uuid = sanitize_uuid(&ctx.uuid)?;
    let ext = sanitize_ext(&ctx.ext)?;
    let blake3_prefix = match ctx.blake3_hex.as_deref() {
        Some(hash) => sanitize_blake3_prefix(hash)?,
        None => {
            if template.as_str().contains("{blake3_prefix}") {
                return Err(CoreError::InvalidRequest(
                    "key_template requires {blake3_prefix} but no blake3 hash was provided"
                        .to_string(),
                ));
            }
            String::new()
        }
    };

    let (year, month, day) = timestamp_to_ymd(ctx.timestamp_ms);
    let year_str = format!("{year:04}");
    let month_str = format!("{month:02}");
    let day_str = format!("{day:02}");

    let raw = template.as_str();
    let mut rendered = String::with_capacity(raw.len() + uuid.len() + ext.len());
    let mut rest = raw;

    while let Some(open) = rest.find('{') {
        rendered.push_str(&rest[..open]);
        let after_open = &rest[open + 1..];
        let Some(close) = after_open.find('}') else {
            return Err(CoreError::InvalidRequest(
                "unclosed placeholder in key_template".to_string(),
            ));
        };
        let var = &after_open[..close];
        match var {
            "year" => rendered.push_str(&year_str),
            "month" => rendered.push_str(&month_str),
            "day" => rendered.push_str(&day_str),
            "uuid" => rendered.push_str(&uuid),
            "ext" => rendered.push_str(&ext),
            "blake3_prefix" => rendered.push_str(&blake3_prefix),
            other => {
                return Err(CoreError::InvalidRequest(format!(
                    "disallowed key_template variable '{{{other}}}'"
                )));
            }
        }
        rest = &after_open[close + 1..];
    }
    rendered.push_str(rest);

    validate_rendered_object_key(&rendered)?;
    Ok(rendered)
}

fn sanitize_uuid(raw: &str) -> Result<String, CoreError> {
    if raw.is_empty()
        || raw.len() > 64
        || !raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(CoreError::InvalidRequest(
            "key_template uuid value must be non-empty ASCII alphanumeric/hyphen".to_string(),
        ));
    }
    Ok(raw.to_ascii_lowercase())
}

fn sanitize_ext(raw: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim().trim_start_matches('.').to_ascii_lowercase();
    if trimmed.is_empty()
        || trimmed.len() > 16
        || !trimmed.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(CoreError::InvalidRequest(
            "key_template ext value must be 1..=16 ASCII alphanumeric characters".to_string(),
        ));
    }
    Ok(trimmed)
}

fn sanitize_blake3_prefix(raw: &str) -> Result<String, CoreError> {
    let lower = raw.trim().to_ascii_lowercase();
    if lower.len() < BLAKE3_PREFIX_LEN
        || !lower.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(CoreError::InvalidRequest(
            "key_template blake3 value must be valid hex of at least 12 characters".to_string(),
        ));
    }
    Ok(lower[..BLAKE3_PREFIX_LEN].to_string())
}

fn validate_rendered_object_key(key: &str) -> Result<(), CoreError> {
    if key.is_empty()
        || key.starts_with('/')
        || key.ends_with('/')
        || key.contains("..")
        || key.contains("//")
        || key.contains('\\')
        || key
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '?' | '#'))
    {
        return Err(CoreError::InvalidRequest(
            "rendered object key failed path safety validation".to_string(),
        ));
    }
    for segment in key.split('/') {
        if segment.is_empty() || segment == "." || segment.starts_with('.') {
            return Err(CoreError::InvalidRequest(
                "rendered object key contains unsafe path segment".to_string(),
            ));
        }
    }
    Ok(())
}
