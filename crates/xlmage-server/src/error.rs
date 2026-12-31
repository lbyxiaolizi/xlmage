//! RFC 9457 Problem Details error handling and HTML error page rendering.

use askama::Template;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use xlmage_core::CoreError;
use xlmage_shared::{ApiErrorCode, ProblemDetails};

use crate::middleware::TraceId;

pub const PROBLEM_JSON_CONTENT_TYPE: &str = "application/problem+json";

/// SSR HTML error template (`templates/error.html`).
#[derive(Template)]
#[template(path = "error.html")]
pub struct ErrorTemplate<'a> {
    pub status: u16,
    pub title: &'a str,
    pub detail: &'a str,
}

/// API error converted deterministically into RFC 9457 `application/problem+json`.
#[derive(Debug)]
pub struct AppError {
    pub code: ApiErrorCode,
    pub detail: String,
    pub instance: String,
    pub trace_id: String,
    pub retry_after_secs: Option<u64>,
}

impl AppError {
    pub fn from_core(err: CoreError, instance: impl Into<String>, trace_id: impl Into<String>) -> Self {
        let code = err.code();
        let detail = err.public_detail();
        let retry_after_secs = err.retry_after_secs();
        if matches!(
            err,
            CoreError::Database(_) | CoreError::Crypto(_) | CoreError::Config(_) | CoreError::Internal(_)
        ) {
            tracing::error!(code = code.as_str(), error = %err, "internal server error");
        } else if matches!(err, CoreError::Storage(_)) {
            tracing::warn!(code = code.as_str(), error = %err, "storage backend error");
        }
        Self {
            code,
            detail,
            instance: instance.into(),
            trace_id: trace_id.into(),
            retry_after_secs,
        }
    }

    pub fn new(
        code: ApiErrorCode,
        detail: impl Into<String>,
        instance: impl Into<String>,
        trace_id: impl Into<String>,
    ) -> Self {
        Self {
            code,
            detail: detail.into(),
            instance: instance.into(),
            trace_id: trace_id.into(),
            retry_after_secs: None,
        }
    }

    pub fn rate_limited(
        retry_after_secs: u64,
        instance: impl Into<String>,
        trace_id: impl Into<String>,
    ) -> Self {
        Self {
            code: ApiErrorCode::RateLimited,
            detail: format!("rate limited; retry after {retry_after_secs}s"),
            instance: instance.into(),
            trace_id: trace_id.into(),
            retry_after_secs: Some(retry_after_secs.max(1)),
        }
    }

    pub fn overloaded(
        retry_after_secs: u64,
        instance: impl Into<String>,
        trace_id: impl Into<String>,
    ) -> Self {
        Self {
            code: ApiErrorCode::ServiceUnavailable,
            detail: "server is at capacity; please retry shortly".to_string(),
            instance: instance.into(),
            trace_id: trace_id.into(),
            retry_after_secs: Some(retry_after_secs.max(1)),
        }
    }

    pub fn into_problem_details(self) -> (StatusCode, ProblemDetails, Option<u64>) {
        let status = StatusCode::from_u16(self.code.http_status())
            .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        let problem = ProblemDetails::new(self.code, self.detail, self.instance, self.trace_id);
        (status, problem, self.retry_after_secs)
    }
}

impl IntoResponse for AppError {
    fn into_response(self) -> Response {
        let trace_id = self.trace_id.clone();
        let (status, problem, retry_after) = self.into_problem_details();
        let body = serde_json::to_vec(&problem).unwrap_or_else(|_| {
            br#"{"type":"https://xlmage.local/problems/internal-error","title":"Internal Server Error","status":500,"detail":"Serialization error","instance":"/","code":"internal_error","trace_id":""}"#.to_vec()
        });

        let mut resp = Response::new(axum::body::Body::from(body));
        *resp.status_mut() = status;
        resp.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static(PROBLEM_JSON_CONTENT_TYPE),
        );
        if let Ok(val) = HeaderValue::from_str(&trace_id) {
            resp.headers_mut().insert("x-trace-id", val);
        }
        if let Some(secs) = retry_after
            && let Ok(val) = HeaderValue::from_str(&secs.to_string())
        {
            resp.headers_mut().insert(header::RETRY_AFTER, val);
        }
        resp
    }
}

/// Renders an SSR HTML error response with strict zero-script CSP headers.
pub fn html_error_response(status: StatusCode, title: &str, detail: &str, trace_id: &str) -> Response {
    let html = ErrorTemplate {
        status: status.as_u16(),
        title,
        detail,
    }
    .render()
    .unwrap_or_else(|_| format!("<!doctype html><html><body><h1>{}</h1></body></html>", status.as_u16()));

    let mut resp = Response::new(axum::body::Body::from(html));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    resp.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; style-src 'unsafe-inline'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    if let Ok(val) = HeaderValue::from_str(trace_id) {
        resp.headers_mut().insert("x-trace-id", val);
    }
    resp
}

/// Extracts `trace_id` from request extensions, generating a fallback if middleware was bypassed.
pub fn trace_id_from_ext(ext: &axum::http::Extensions) -> String {
    ext.get::<TraceId>()
        .map(|t| t.0.clone())
        .unwrap_or_else(xlmage_core::generate_trace_id)
}

/// Sanitizes an error-instance path so sensitive delete tokens are never echoed back.
pub fn safe_instance_path(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/api/v1/images/by-token/") {
        if rest.ends_with("/confirm") {
            return "/api/v1/images/by-token/[REDACTED]/confirm".to_string();
        }
        return "/api/v1/images/by-token/[REDACTED]".to_string();
    }
    path.to_string()
}
