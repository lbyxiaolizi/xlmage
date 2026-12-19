//! API error codes and RFC 9457 Problem Details payload (`application/problem+json`).

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Shared API error codes aligned with `docs/design.md` section 7.3.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Error)]
#[serde(rename_all = "snake_case")]
pub enum ApiErrorCode {
    #[error("invalid_request")]
    InvalidRequest,
    #[error("invalid_strategy")]
    InvalidStrategy,
    #[error("unauthorized")]
    Unauthorized,
    #[error("forbidden")]
    Forbidden,
    #[error("guest_upload_disabled")]
    GuestUploadDisabled,
    #[error("csrf_invalid")]
    CsrfInvalid,
    #[error("not_found")]
    NotFound,
    #[error("conflict")]
    Conflict,
    #[error("expired")]
    Expired,
    #[error("file_too_large")]
    FileTooLarge,
    #[error("mime_not_allowed")]
    MimeNotAllowed,
    #[error("invalid_image")]
    InvalidImage,
    #[error("image_limit_exceeded")]
    ImageLimitExceeded,
    #[error("ssrf_blocked")]
    SsrfBlocked,
    #[error("rate_limited")]
    RateLimited,
    #[error("internal_error")]
    InternalError,
    #[error("storage_error")]
    StorageError,
    #[error("service_unavailable")]
    ServiceUnavailable,
}

/// Compatibility alias for early workspace stubs referencing `xlmage_shared::ErrorCode`.
pub type ErrorCode = ApiErrorCode;

impl ApiErrorCode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::InvalidRequest => "invalid_request",
            Self::InvalidStrategy => "invalid_strategy",
            Self::Unauthorized => "unauthorized",
            Self::Forbidden => "forbidden",
            Self::GuestUploadDisabled => "guest_upload_disabled",
            Self::CsrfInvalid => "csrf_invalid",
            Self::NotFound => "not_found",
            Self::Conflict => "conflict",
            Self::Expired => "expired",
            Self::FileTooLarge => "file_too_large",
            Self::MimeNotAllowed => "mime_not_allowed",
            Self::InvalidImage => "invalid_image",
            Self::ImageLimitExceeded => "image_limit_exceeded",
            Self::SsrfBlocked => "ssrf_blocked",
            Self::RateLimited => "rate_limited",
            Self::InternalError => "internal_error",
            Self::StorageError => "storage_error",
            Self::ServiceUnavailable => "service_unavailable",
        }
    }

    pub const fn http_status(self) -> u16 {
        match self {
            Self::InvalidRequest | Self::InvalidStrategy => 400,
            Self::Unauthorized => 401,
            Self::Forbidden | Self::GuestUploadDisabled | Self::CsrfInvalid => 403,
            Self::NotFound => 404,
            Self::Conflict => 409,
            Self::Expired => 410,
            Self::FileTooLarge => 413,
            Self::MimeNotAllowed => 415,
            Self::InvalidImage | Self::ImageLimitExceeded | Self::SsrfBlocked => 422,
            Self::RateLimited => 429,
            Self::InternalError => 500,
            Self::StorageError => 502,
            Self::ServiceUnavailable => 503,
        }
    }

    pub const fn default_title(self) -> &'static str {
        match self {
            Self::InvalidRequest => "Bad Request",
            Self::InvalidStrategy => "Invalid Storage Strategy",
            Self::Unauthorized => "Unauthorized",
            Self::Forbidden => "Forbidden",
            Self::GuestUploadDisabled => "Guest Upload Disabled",
            Self::CsrfInvalid => "Invalid CSRF Token",
            Self::NotFound => "Not Found",
            Self::Conflict => "Conflict",
            Self::Expired => "Resource Expired",
            Self::FileTooLarge => "Payload Too Large",
            Self::MimeNotAllowed => "Unsupported Media Type",
            Self::InvalidImage => "Invalid Image",
            Self::ImageLimitExceeded => "Image Limit Exceeded",
            Self::SsrfBlocked => "Outbound URL Blocked",
            Self::RateLimited => "Too Many Requests",
            Self::InternalError => "Internal Server Error",
            Self::StorageError => "Storage Backend Error",
            Self::ServiceUnavailable => "Service Unavailable",
        }
    }

    pub fn problem_type(self) -> String {
        let slug = self.as_str().replace('_', "-");
        format!("https://xlmage.local/problems/{slug}")
    }
}

/// RFC 9457 Problem Details response body (`Content-Type: application/problem+json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProblemDetails {
    #[serde(rename = "type")]
    pub problem_type: String,
    pub title: String,
    pub status: u16,
    pub detail: String,
    pub instance: String,
    pub code: ApiErrorCode,
    pub trace_id: String,
}

impl ProblemDetails {
    pub fn new(
        code: ApiErrorCode,
        detail: impl Into<String>,
        instance: impl Into<String>,
        trace_id: impl Into<String>,
    ) -> Self {
        Self {
            problem_type: code.problem_type(),
            title: code.default_title().to_string(),
            status: code.http_status(),
            detail: detail.into(),
            instance: instance.into(),
            code,
            trace_id: trace_id.into(),
        }
    }

    pub fn with_title(mut self, title: impl Into<String>) -> Self {
        self.title = title.into();
        self
    }
}
