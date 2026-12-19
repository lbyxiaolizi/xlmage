//! Object key, storage root prefix, and endpoint URL safety validators.

use url::Url;
use xlmage_core::CoreError;

/// Internal same-filesystem staging directory inside Local storage `root_dir`
/// used by OpenDAL `Fs` atomic writes and abort cleanup.
pub(crate) const LOCAL_ATOMIC_STAGING_DIR: &str = ".xlmage_tmp";

/// Validates an object key before every read, write, head, delete, or presign operation.
///
/// Rejects empty keys, leading/trailing `/`, repeated `//`, `..` traversal sequences,
/// backslashes, control characters (including NUL), query/fragment delimiters (`?`, `#`),
/// and hidden/dot path segments (`.` and `.*`, which also isolates `.xlmage_tmp`).
pub fn validate_object_key(key: &str) -> Result<(), CoreError> {
    if key.is_empty() {
        return Err(CoreError::InvalidRequest(
            "object key must not be empty".to_string(),
        ));
    }
    if key.starts_with('/') || key.ends_with('/') {
        return Err(CoreError::InvalidRequest(
            "object key must be relative and must not start or end with '/'".to_string(),
        ));
    }
    if key.contains("..") {
        return Err(CoreError::InvalidRequest(
            "object key must not contain '..'".to_string(),
        ));
    }
    if key.contains("//") {
        return Err(CoreError::InvalidRequest(
            "object key must not contain empty path segments ('//')".to_string(),
        ));
    }
    if key.contains('\\') {
        return Err(CoreError::InvalidRequest(
            "object key must not contain backslashes".to_string(),
        ));
    }
    if key
        .chars()
        .any(|c| c.is_control() || matches!(c, '?' | '#'))
    {
        return Err(CoreError::InvalidRequest(
            "object key contains disallowed control or delimiter characters".to_string(),
        ));
    }
    for segment in key.split('/') {
        if segment.is_empty() || segment == "." || segment.starts_with('.') {
            return Err(CoreError::InvalidRequest(
                "object key contains unsafe path segment".to_string(),
            ));
        }
    }
    Ok(())
}

/// Validates and normalizes an optional bucket/object-store root prefix.
///
/// Leading and trailing `/` are trimmed; returns `Ok(None)` when unset or empty.
#[allow(dead_code)]
pub(crate) fn normalize_optional_root(root: Option<&str>) -> Result<Option<String>, CoreError> {
    let Some(raw) = root else {
        return Ok(None);
    };
    if raw.chars().any(char::is_control) || raw.contains('\\') || raw.contains("..") {
        return Err(CoreError::Config(
            "storage root prefix contains unsafe characters or '..'".to_string(),
        ));
    }
    let trimmed = raw.trim().trim_matches('/');
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.contains("//") {
        return Err(CoreError::Config(
            "storage root prefix must not contain empty segments ('//')".to_string(),
        ));
    }
    for segment in trimmed.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(CoreError::Config(
                "storage root prefix contains unsafe path segment".to_string(),
            ));
        }
    }
    Ok(Some(trimmed.to_string()))
}

/// Validates an admin-configured HTTP(S) storage endpoint URL without applying
/// public-only SSRF IP blocking (so self-hosted MinIO / LAN endpoints remain usable).
///
/// Rejects userinfo credentials to prevent leaking secrets in URLs or logs.
#[allow(dead_code)]
pub(crate) fn validate_endpoint_url(raw: &str, field_name: &str) -> Result<String, CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Config(format!(
            "{field_name} must not be empty"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::Config(format!(
            "{field_name} contains control characters"
        )));
    }
    let parsed = Url::parse(trimmed)
        .map_err(|_| CoreError::Config(format!("{field_name} is not a valid URL")))?;
    match parsed.scheme() {
        "http" | "https" => {}
        _ => {
            return Err(CoreError::Config(format!(
                "{field_name} must use http or https scheme"
            )));
        }
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(CoreError::Config(format!(
            "{field_name} must not contain embedded userinfo credentials"
        )));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(CoreError::Config(format!(
            "{field_name} must include a non-empty host"
        )));
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err(CoreError::Config(format!(
            "{field_name} must not contain query parameters or fragments"
        )));
    }
    Ok(trimmed.trim_end_matches('/').to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn valid_object_keys_pass() {
        for key in [
            "a.png",
            "2026/12/18/abcdef123456-01jfx.png",
            "variants/thumb/foo_bar-baz.webp",
        ] {
            assert!(validate_object_key(key).is_ok(), "should allow: {key}");
        }
    }

    #[test]
    fn traversal_and_unsafe_keys_are_rejected() {
        for bad in [
            "",
            "/",
            "/abs",
            "/etc/passwd",
            "../etc/passwd",
            "a/../b",
            "a/..",
            "..",
            "a\\b",
            "a\\..\\b",
            "a\0b",
            "a\nb",
            "a\rb",
            "a\tb",
            "a\x1fb",
            "a//b",
            "dir/",
            ".",
            "./a",
            "a/./b",
            ".hidden",
            ".xlmage_tmp/staging",
            "a?token=1",
            "a#frag",
        ] {
            assert!(validate_object_key(bad).is_err(), "should reject: {bad:?}");
        }
    }

    #[test]
    fn endpoint_and_root_validation() {
        assert_eq!(normalize_optional_root(None).unwrap(), None);
        assert_eq!(normalize_optional_root(Some("  /  ")).unwrap(), None);
        assert_eq!(
            normalize_optional_root(Some("/uploads/img/")).unwrap(),
            Some("uploads/img".to_string())
        );
        assert!(normalize_optional_root(Some("../escape")).is_err());
        assert!(normalize_optional_root(Some("a\\b")).is_err());
        assert!(normalize_optional_root(Some("a\0b")).is_err());

        assert_eq!(
            validate_endpoint_url("http://127.0.0.1:9000/", "endpoint").unwrap(),
            "http://127.0.0.1:9000"
        );
        assert!(validate_endpoint_url("ftp://example.com", "endpoint").is_err());
        assert!(validate_endpoint_url("https://ak:sk@example.com", "endpoint").is_err());
        assert!(validate_endpoint_url("https://example.com?x=1", "endpoint").is_err());
    }
}
