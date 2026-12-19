//! Pure, WASM-safe validation primitives (`ShortId`, `ShareCode`, `KeyTemplate`, MIME helpers).

use std::fmt;
use std::ops::Deref;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};
use thiserror::Error;

/// Reserved global role group ID for anonymous guests (SQLite & PostgreSQL).
pub const GUEST_GROUP_ID: i64 = 0;

/// Default registered user role group ID seeded in `0001_mvp_init.sql`.
pub const DEFAULT_USER_GROUP_ID: i64 = 1;

/// Default length of Base62 CSPRNG `short_id` values (~71 bits of entropy).
pub const DEFAULT_SHORT_ID_LEN: usize = 12;

/// Default length of Base62 CSPRNG `share_code` values (~71 bits of entropy).
pub const DEFAULT_SHARE_CODE_LEN: usize = 12;

pub const MIN_PUBLIC_ID_LEN: usize = 6;
pub const MAX_PUBLIC_ID_LEN: usize = 32;

/// Default storage object key template.
pub const DEFAULT_KEY_TEMPLATE: &str = "{year}/{month}/{day}/{uuid}.{ext}";

/// Maximum allowed length for a `key_template`.
pub const MAX_KEY_TEMPLATE_LEN: usize = 256;

/// Allowed placeholders inside `storage_strategies.key_template`.
/// `{original_filename}` is intentionally forbidden to prevent path traversal and injection.
pub const ALLOWED_KEY_TEMPLATE_VARS: &[&str] =
    &["year", "month", "day", "uuid", "ext", "blake3_prefix"];

/// Pure validation errors shared between backend and WASM frontend.
#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ValidationError {
    #[error("invalid {type_name} value: {value}")]
    InvalidEnumValue {
        type_name: &'static str,
        value: String,
    },
    #[error("{field} must be between {min} and {max} ASCII Base62 characters")]
    InvalidPublicId {
        field: &'static str,
        min: usize,
        max: usize,
    },
    #[error("invalid key_template: {0}")]
    InvalidKeyTemplate(String),
    #[error("invalid role group config: {0}")]
    InvalidRoleGroupConfig(String),
    #[error("invalid MIME type: {0}")]
    InvalidMimeType(String),
}

fn validate_base62_id(field: &'static str, value: &str) -> Result<(), ValidationError> {
    let len = value.len();
    if !(MIN_PUBLIC_ID_LEN..=MAX_PUBLIC_ID_LEN).contains(&len)
        || !value.bytes().all(|b| b.is_ascii_alphanumeric())
    {
        return Err(ValidationError::InvalidPublicId {
            field,
            min: MIN_PUBLIC_ID_LEN,
            max: MAX_PUBLIC_ID_LEN,
        });
    }
    Ok(())
}

/// Validated public Base62 identifier for images and albums.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ShortId(String);

impl ShortId {
    pub fn parse(value: impl Into<String>) -> Result<Self, ValidationError> {
        let s = value.into();
        validate_base62_id("short_id", &s)?;
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl Deref for ShortId {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<str> for ShortId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ShortId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ShortId {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for ShortId {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl Serialize for ShortId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ShortId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

/// Validated public Base62 code for share links (`/s/:code`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ShareCode(String);

impl ShareCode {
    pub fn parse(value: impl Into<String>) -> Result<Self, ValidationError> {
        let s = value.into();
        validate_base62_id("share_code", &s)?;
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl Deref for ShareCode {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<str> for ShareCode {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for ShareCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for ShareCode {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for ShareCode {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl Serialize for ShareCode {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for ShareCode {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

/// Validated storage object key template.
///
/// Security invariants (docs/design.md 5.4):
/// - Must contain `{uuid}` to prevent concurrent rollback deletion collisions.
/// - Only allows placeholders in [`ALLOWED_KEY_TEMPLATE_VARS`].
/// - Forbids `..`, absolute paths, leading/trailing `/`, empty segments (`//`),
///   backslashes, control characters, whitespace, and query/fragment characters.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct KeyTemplate(String);

impl Default for KeyTemplate {
    fn default() -> Self {
        Self(DEFAULT_KEY_TEMPLATE.to_string())
    }
}

impl KeyTemplate {
    pub fn parse(value: impl Into<String>) -> Result<Self, ValidationError> {
        let s = value.into();
        validate_key_template(&s)?;
        Ok(Self(s))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_inner(self) -> String {
        self.0
    }
}

impl Deref for KeyTemplate {
    type Target = str;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl AsRef<str> for KeyTemplate {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for KeyTemplate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl FromStr for KeyTemplate {
    type Err = ValidationError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for KeyTemplate {
    type Error = ValidationError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(value)
    }
}

impl Serialize for KeyTemplate {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for KeyTemplate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::parse(raw).map_err(serde::de::Error::custom)
    }
}

/// Validates a storage object `key_template` string.
pub fn validate_key_template(template: &str) -> Result<(), ValidationError> {
    if template.is_empty() {
        return Err(ValidationError::InvalidKeyTemplate(
            "template must not be empty".to_string(),
        ));
    }
    if template.len() > MAX_KEY_TEMPLATE_LEN {
        return Err(ValidationError::InvalidKeyTemplate(format!(
            "template exceeds maximum length of {MAX_KEY_TEMPLATE_LEN}"
        )));
    }
    if template
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '?' | '#' | ':'))
    {
        return Err(ValidationError::InvalidKeyTemplate(
            "template contains forbidden control, whitespace, backslash, or URL delimiter characters"
                .to_string(),
        ));
    }
    if template.starts_with('/') || template.ends_with('/') {
        return Err(ValidationError::InvalidKeyTemplate(
            "template must be relative and must not start or end with '/'".to_string(),
        ));
    }
    if template.contains("..") {
        return Err(ValidationError::InvalidKeyTemplate(
            "template must not contain '..'".to_string(),
        ));
    }

    let mut has_uuid = false;
    for segment in template.split('/') {
        if segment.is_empty() {
            return Err(ValidationError::InvalidKeyTemplate(
                "template must not contain empty path segments ('//')".to_string(),
            ));
        }
        if segment == "." || segment.starts_with('.') {
            return Err(ValidationError::InvalidKeyTemplate(
                "path segments must not start with '.'".to_string(),
            ));
        }

        let bytes = segment.as_bytes();
        let mut i = 0;
        while i < bytes.len() {
            match bytes[i] {
                b'{' => {
                    let start = i + 1;
                    let Some(rel_end) = segment[start..].find('}') else {
                        return Err(ValidationError::InvalidKeyTemplate(
                            "unclosed '{' placeholder".to_string(),
                        ));
                    };
                    let end = start + rel_end;
                    let var = &segment[start..end];
                    if var.contains('{') || !ALLOWED_KEY_TEMPLATE_VARS.contains(&var) {
                        return Err(ValidationError::InvalidKeyTemplate(format!(
                            "disallowed placeholder '{{{var}}}'"
                        )));
                    }
                    if var == "uuid" {
                        has_uuid = true;
                    }
                    i = end + 1;
                }
                b'}' => {
                    return Err(ValidationError::InvalidKeyTemplate(
                        "unmatched '}' placeholder delimiter".to_string(),
                    ));
                }
                b if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.') => {
                    i += 1;
                }
                _ => {
                    return Err(ValidationError::InvalidKeyTemplate(format!(
                        "disallowed character in segment '{segment}'"
                    )));
                }
            }
        }
    }

    if !has_uuid {
        return Err(ValidationError::InvalidKeyTemplate(
            "template must include '{uuid}' placeholder".to_string(),
        ));
    }

    Ok(())
}

/// Validates a basic `type/subtype` MIME string (lowercase ASCII, no whitespace or parameters).
pub fn is_valid_mime(mime: &str) -> bool {
    let Some((ty, sub)) = mime.split_once('/') else {
        return false;
    };
    if ty.is_empty() || sub.is_empty() || sub.contains('/') {
        return false;
    }
    let valid_part = |s: &str| {
        s.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'+' | b'.' | b'_')
        })
    };
    valid_part(ty) && valid_part(sub)
}

/// Returns true for SVG MIME types blocked by default to prevent stored XSS.
pub fn is_svg_mime(mime: &str) -> bool {
    let lower = mime.to_ascii_lowercase();
    let essence = lower.split(';').next().unwrap_or("").trim();
    essence == "image/svg+xml" || essence == "image/svg"
}

/// Maps known image MIME types to canonical safe lowercase file extensions.
pub fn mime_to_extension(mime: &str) -> Option<&'static str> {
    match mime {
        "image/jpeg" => Some("jpg"),
        "image/png" => Some("png"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/avif" => Some("avif"),
        "image/svg+xml" => Some("svg"),
        _ => None,
    }
}

/// Sanitizes an uploaded filename strictly for display metadata.
///
/// Never use the returned value to construct filesystem paths or object keys.
pub fn sanitize_display_filename(raw: &str) -> String {
    let base = raw
        .rsplit(['/', '\\'])
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>();
    let trimmed = base.trim().trim_matches('.');
    let clipped: String = trimmed.chars().take(180).collect();
    if clipped.is_empty() {
        "image".to_string()
    } else {
        clipped
    }
}
