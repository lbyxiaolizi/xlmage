//! Mapping from `opendal::Error` to domain `CoreError` with secret redaction.

use opendal::ErrorKind;
use xlmage_core::CoreError;

/// Scrubs any configured secret substrings from an error message before logging or returning.
pub(crate) fn redact_secrets(message: &str, secrets: &[&str]) -> String {
    let mut sanitized = message.to_string();
    for secret in secrets {
        if !secret.is_empty() && sanitized.contains(secret) {
            sanitized = sanitized.replace(secret, "[REDACTED]");
        }
    }
    sanitized
}

/// Maps an `opendal::Error` into `CoreError`, preserving operational context without
/// leaking secrets.
pub(crate) fn map_opendal_error(err: opendal::Error, op: &str, key: Option<&str>) -> CoreError {
    let detail = match key {
        Some(k) => format!("{op} ({k}): {} ({})", err.kind(), err.message()),
        None => format!("{op}: {} ({})", err.kind(), err.message()),
    };
    match err.kind() {
        ErrorKind::NotFound => CoreError::NotFound(detail),
        ErrorKind::PermissionDenied => CoreError::Forbidden(detail),
        ErrorKind::RateLimited => CoreError::RateLimited {
            retry_after_secs: 1,
        },
        ErrorKind::ConfigInvalid => CoreError::Config(detail),
        ErrorKind::Conflict | ErrorKind::AlreadyExists | ErrorKind::ConditionNotMatch => {
            CoreError::Conflict(detail)
        }
        ErrorKind::IsADirectory
        | ErrorKind::NotADirectory
        | ErrorKind::RangeNotSatisfied
        | ErrorKind::IsSameFile => CoreError::InvalidRequest(detail),
        _ => CoreError::Storage(detail),
    }
}

/// Maps an operator-builder error into `CoreError::Config`, scrubbing any secret strings.
#[allow(dead_code)]
pub(crate) fn map_builder_error(driver: &str, err: opendal::Error, secrets: &[&str]) -> CoreError {
    let raw = format!("{driver} builder failed: {} ({})", err.kind(), err.message());
    CoreError::Config(redact_secrets(&raw, secrets))
}
