//! Core domain error type mapped to HTTP status codes and RFC 9457 `ProblemDetails`.

use thiserror::Error;
use xlmage_shared::{ApiErrorCode, ProblemDetails, ValidationError};

/// Domain and abstraction-layer error for `xlmage-core`.
#[derive(Debug, Error)]
pub enum CoreError {
    #[error("validation error: {0}")]
    Validation(#[from] ValidationError),
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    #[error("invalid strategy: {0}")]
    InvalidStrategy(String),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("guest upload is disabled")]
    GuestUploadDisabled,
    #[error("invalid CSRF token")]
    CsrfInvalid,
    #[error("not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("expired: {0}")]
    Expired(String),
    #[error("file too large: {actual} bytes exceeds limit {limit} bytes")]
    FileTooLarge { actual: u64, limit: u64 },
    #[error("mime type not allowed: {0}")]
    MimeNotAllowed(String),
    #[error("invalid image: {0}")]
    InvalidImage(String),
    #[error("image limit exceeded: {0}")]
    ImageLimitExceeded(String),
    #[error("outbound URL blocked by SSRF policy: {0}")]
    SsrfBlocked(String),
    #[error("rate limited; retry after {retry_after_secs}s")]
    RateLimited { retry_after_secs: u64 },
    #[error("storage error: {0}")]
    Storage(String),
    #[error("database error: {0}")]
    Database(String),
    #[error("crypto error: {0}")]
    Crypto(String),
    #[error("configuration error: {0}")]
    Config(String),
    #[error("invalid state: {0}")]
    InvalidState(String),
    #[error("service unavailable: {0}")]
    ServiceUnavailable(String),
    #[error("internal error: {0}")]
    Internal(String),
    #[error("api error: {0}")]
    Shared(#[from] ApiErrorCode),
}

impl CoreError {
    pub const fn code(&self) -> ApiErrorCode {
        match self {
            Self::Validation(_) | Self::InvalidRequest(_) | Self::InvalidState(_) => {
                ApiErrorCode::InvalidRequest
            }
            Self::InvalidStrategy(_) => ApiErrorCode::InvalidStrategy,
            Self::Unauthorized(_) => ApiErrorCode::Unauthorized,
            Self::Forbidden(_) => ApiErrorCode::Forbidden,
            Self::GuestUploadDisabled => ApiErrorCode::GuestUploadDisabled,
            Self::CsrfInvalid => ApiErrorCode::CsrfInvalid,
            Self::NotFound(_) => ApiErrorCode::NotFound,
            Self::Conflict(_) => ApiErrorCode::Conflict,
            Self::Expired(_) => ApiErrorCode::Expired,
            Self::FileTooLarge { .. } => ApiErrorCode::FileTooLarge,
            Self::MimeNotAllowed(_) => ApiErrorCode::MimeNotAllowed,
            Self::InvalidImage(_) => ApiErrorCode::InvalidImage,
            Self::ImageLimitExceeded(_) => ApiErrorCode::ImageLimitExceeded,
            Self::SsrfBlocked(_) => ApiErrorCode::SsrfBlocked,
            Self::RateLimited { .. } => ApiErrorCode::RateLimited,
            Self::Storage(_) => ApiErrorCode::StorageError,
            Self::Database(_) | Self::Crypto(_) | Self::Config(_) | Self::Internal(_) => {
                ApiErrorCode::InternalError
            }
            Self::ServiceUnavailable(_) => ApiErrorCode::ServiceUnavailable,
            Self::Shared(code) => *code,
        }
    }

    pub const fn status_code(&self) -> u16 {
        self.code().http_status()
    }

    /// Returns a client-safe error detail string that never leaks internal SQL/crypto/storage details.
    pub fn public_detail(&self) -> String {
        match self {
            Self::Database(_) | Self::Crypto(_) | Self::Config(_) | Self::Internal(_) => {
                "An internal server error occurred.".to_string()
            }
            Self::Storage(_) => "Storage backend operation failed.".to_string(),
            Self::ServiceUnavailable(_) => "Service is temporarily unavailable.".to_string(),
            other => other.to_string(),
        }
    }

    pub fn to_problem_details(
        &self,
        instance: impl Into<String>,
        trace_id: impl Into<String>,
    ) -> ProblemDetails {
        ProblemDetails::new(self.code(), self.public_detail(), instance, trace_id)
    }

    /// Optional `Retry-After` header value in seconds when rate limited.
    pub const fn retry_after_secs(&self) -> Option<u64> {
        match self {
            Self::RateLimited { retry_after_secs } => Some(*retry_after_secs),
            _ => None,
        }
    }
}
