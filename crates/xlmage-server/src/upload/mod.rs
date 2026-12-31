//! Primary upload pipeline (`POST /api/v1/upload`), read-only precheck
//! (`POST /api/v1/upload/precheck`), and policy-checked instant-upload commit
//! (`POST /api/v1/upload/instant`), implementing `docs/design.md` section 6.1.

mod multipart;
mod persistence;
pub mod presign;
mod response;
mod service;
mod staging;
pub mod url_fetch;

use axum::Json;
use axum::extract::{Multipart, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use xlmage_shared::{
    ApiResponse, CompletePresignUploadRequest, PresignUploadRequest, UploadFromUrlRequest,
    UploadInstantRequest, UploadPrecheckRequest,
};

use crate::error::trace_id_from_ext;
use crate::middleware::ClientIp;
use crate::state::AppState;

pub(super) const MAX_SNIFF_HEADER_BYTES: usize = 64 * 1024;
pub(super) const IN_MEMORY_SPOOL_LIMIT: usize = 4 * 1024 * 1024;
pub(super) const MAX_EXPIRES_IN_SECONDS: u64 = 10 * 365 * 24 * 3600; // 10 years

pub(crate) use service::{execute_upload, execute_upload_compat};
pub use service::resolve_group_strategy;

/// `POST /api/v1/upload` — streaming multipart upload with magic sniffing, SVG quarantine,
/// bomb limits, EXIF orientation + strip, per-tenant dedup, storage persistence, and async variants.
pub async fn upload_image(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    multipart: Multipart,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/upload";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    match execute_upload(&state, &headers, &client_ip, multipart, instance, &trace_id, false).await {
        Ok(data) => (
            StatusCode::CREATED,
            Json(ApiResponse::ok("uploaded", data)),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `POST /api/v1/upload/precheck` — read-only per-tenant BLAKE3 instant-upload check.
///
/// Only reports hits for authenticated callers on non-mutating policies; never exposes
/// objects belonging to other users or guests.
pub async fn upload_precheck(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<UploadPrecheckRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/upload/precheck";

    match service::execute_precheck(&state, &headers, req, instance, &trace_id).await {
        Ok((message, data)) => Json(ApiResponse::ok(message, data)).into_response(),
        Err(err) => err.into_response(),
    }
}

/// `POST /api/v1/upload/instant` — commits a new logical image record against the authenticated
/// caller's OWN active `storage_objects` row after a precheck hit, avoiding full file re-upload.
pub async fn upload_instant(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<UploadInstantRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/upload/instant";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    match service::execute_instant_upload(&state, &headers, &client_ip, req, instance, &trace_id)
        .await
    {
        Ok(data) => (
            StatusCode::CREATED,
            Json(ApiResponse::ok("uploaded", data)),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `POST /api/v1/upload/from-url` — SSRF-hardened remote URL fetch through the standard upload pipeline.
pub async fn upload_from_url(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<UploadFromUrlRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/upload/from-url";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    match url_fetch::execute_upload_from_url(&state, &headers, &client_ip, req, instance, &trace_id)
        .await
    {
        Ok(data) => (
            StatusCode::CREATED,
            Json(ApiResponse::ok("uploaded", data)),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// `POST /api/v1/upload/presign` — issues a short-lived presigned PUT URL and HMAC-signed ticket.
pub async fn presign_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<PresignUploadRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/upload/presign";

    match presign::execute_presign(&state, &headers, req, instance, &trace_id).await {
        Ok(data) => Json(ApiResponse::ok("ok", data)).into_response(),
        Err(err) => err.into_response(),
    }
}

/// `POST /api/v1/upload/presign/complete` — verifies an uploaded presigned object and commits it.
pub async fn presign_upload_complete(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<CompletePresignUploadRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/upload/presign/complete";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    match presign::execute_presign_complete(&state, &headers, &client_ip, req, instance, &trace_id)
        .await
    {
        Ok(data) => (
            StatusCode::CREATED,
            Json(ApiResponse::ok("uploaded", data)),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}
