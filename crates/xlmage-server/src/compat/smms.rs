//! SM.MS v2 API compatibility adapter (`compat/smms/api/v2/*` and optional `/api/v2/*` root mount).
//!
//! Authentication accepts raw `Authorization: <token>` headers without a `Bearer ` prefix;
//! header normalization is strictly confined to this module so native auth parsing is unchanged.

use axum::Json;
use axum::extract::{Multipart, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::json;
use xlmage_core::security::{constant_time_eq, join_public_url, sha256_hex};
use xlmage_core::{CoreError, DeleteImageOutcome, ImageFilter, Pagination, now_utc_ms};
use xlmage_shared::{ApiErrorCode, Permission, ShortId, mime_to_extension};

use super::{format_bytes_human, format_datetime_utc};
use crate::api::images::delete_grace_ms;
use crate::auth::{require_auth, resolve_optional_auth};
use crate::error::{AppError, trace_id_from_ext};
use crate::middleware::ClientIp;
use crate::state::AppState;
use crate::upload::execute_upload;
use crate::urls::{image_primary_url, image_viewer_url};

const COMPAT_PREFIX: &str = "compat/smms/api/v2";
const ROOT_PREFIX: &str = "api/v2";

/// Normalizes SM.MS raw `Authorization: <token>` headers into `Authorization: Bearer <token>`
/// strictly for internal delegation into `resolve_optional_auth` / `execute_upload`.
/// Rejects empty/whitespace-only `Authorization` headers explicitly with `Err`.
fn normalize_smms_headers(headers: &HeaderMap) -> Result<HeaderMap, &'static str> {
    let mut cloned = headers.clone();
    if let Some(raw_val) = headers.get(header::AUTHORIZATION) {
        let raw_str = raw_val
            .to_str()
            .map_err(|_| "invalid Authorization header")?
            .trim();
        if raw_str.is_empty() {
            return Err("empty Authorization header");
        }
        let token = if let Some((scheme, rest)) = raw_str.split_once(' ')
            && scheme.eq_ignore_ascii_case("bearer")
        {
            rest.trim()
        } else {
            raw_str
        };
        if token.is_empty() || token.contains(char::is_whitespace) {
            return Err("invalid Authorization token");
        }
        let bearer = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "invalid Authorization header")?;
        cloned.insert(header::AUTHORIZATION, bearer);
    }
    Ok(cloned)
}

fn smms_err(status: StatusCode, code: &str, message: impl Into<String>, trace_id: &str) -> Response {
    (
        status,
        Json(json!({
            "success": false,
            "code": code,
            "message": message.into(),
            "RequestId": trace_id,
        })),
    )
        .into_response()
}

fn map_error_code(code: ApiErrorCode) -> &'static str {
    match code {
        ApiErrorCode::Unauthorized
        | ApiErrorCode::Forbidden
        | ApiErrorCode::GuestUploadDisabled
        | ApiErrorCode::CsrfInvalid => "unauthorized",
        ApiErrorCode::FileTooLarge => "file_too_large",
        ApiErrorCode::RateLimited => "flood",
        ApiErrorCode::NotFound => "image_not_found",
        ApiErrorCode::MimeNotAllowed
        | ApiErrorCode::InvalidImage
        | ApiErrorCode::ImageLimitExceeded
        | ApiErrorCode::InvalidRequest => "invalid_file",
        _ => "error",
    }
}

fn smms_app_error(err: AppError, trace_id: &str) -> Response {
    let status =
        StatusCode::from_u16(err.code.http_status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let smms_code = map_error_code(err.code);
    let msg = if smms_code == "unauthorized" && err.code == ApiErrorCode::Unauthorized {
        "Unauthorized".to_string()
    } else {
        err.detail
    };
    smms_err(status, smms_code, msg, trace_id)
}

/// `POST /compat/smms/api/v2/upload`
pub async fn upload_compat(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    multipart: Multipart,
) -> Response {
    upload_with_prefix(state, headers, ext, multipart, COMPAT_PREFIX).await
}

/// `POST /api/v2/upload` when `mount_at_root = "smms-v2"`.
pub async fn upload_root(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    multipart: Multipart,
) -> Response {
    upload_with_prefix(state, headers, ext, multipart, ROOT_PREFIX).await
}

async fn upload_with_prefix(
    state: AppState,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    multipart: Multipart,
    prefix: &str,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/{prefix}/upload");
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let normalized = match normalize_smms_headers(&headers) {
        Ok(h) => h,
        Err(_) => return smms_err(StatusCode::UNAUTHORIZED, "unauthorized", "Unauthorized", &trace_id),
    };

    match execute_upload(&state, &normalized, &client_ip, multipart, &instance, &trace_id, false)
        .await
    {
        Ok(data) => {
            if data.deduplicated {
                return (
                    StatusCode::OK,
                    Json(json!({
                        "success": false,
                        "code": "image_repeated",
                        "message": format!("Image upload repeated limit, this image exists at: {}", data.url),
                        "images": data.url,
                        "RequestId": trace_id,
                    })),
                )
                    .into_response();
            }

            let ext_str = mime_to_extension(&data.mime).unwrap_or("bin");
            let hash = data.delete_hash.unwrap_or_default();
            let delete_url = join_public_url(
                &state.config.server.public_base_url,
                &format!("/{prefix}/delete/{hash}"),
            )
            .unwrap_or_else(|_| format!("/{prefix}/delete/{hash}"));

            (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "code": "success",
                    "message": "Upload success.",
                    "data": {
                        "file_id": 0,
                        "width": data.width.unwrap_or(0),
                        "height": data.height.unwrap_or(0),
                        "filename": data.filename,
                        "storename": format!("{}.{ext_str}", data.id.as_str()),
                        "size": data.size,
                        "path": format!("/r/{}", data.id.as_str()),
                        "hash": hash,
                        "url": data.url,
                        "delete": delete_url,
                        "page": data.viewer_url,
                    },
                    "RequestId": trace_id,
                })),
            )
                .into_response()
        }
        Err(err) => smms_app_error(err, &trace_id),
    }
}

#[derive(Debug, Deserialize)]
pub struct SmmsHistoryQuery {
    pub page: Option<u32>,
}

/// `GET /compat/smms/api/v2/upload_history`
pub async fn upload_history_compat(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Query(query): Query<SmmsHistoryQuery>,
) -> Response {
    upload_history_with_prefix(state, headers, ext, query, COMPAT_PREFIX).await
}

/// `GET /api/v2/upload_history` when `mount_at_root = "smms-v2"`.
pub async fn upload_history_root(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Query(query): Query<SmmsHistoryQuery>,
) -> Response {
    upload_history_with_prefix(state, headers, ext, query, ROOT_PREFIX).await
}

async fn upload_history_with_prefix(
    state: AppState,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    query: SmmsHistoryQuery,
    prefix: &str,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/{prefix}/upload_history");
    let normalized = match normalize_smms_headers(&headers) {
        Ok(h) => h,
        Err(_) => return smms_err(StatusCode::UNAUTHORIZED, "unauthorized", "Unauthorized", &trace_id),
    };
    let auth = match require_auth(&state, &normalized, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return smms_app_error(err, &trace_id),
    };
    if let Err(err) = auth.require_permission(Permission::Read) {
        return smms_app_error(AppError::from_core(err, instance, &trace_id), &trace_id);
    }

    let page_num = query.page.unwrap_or(1).max(1);
    let per_page: u32 = 30;
    let offset = (u64::from(page_num - 1) * u64::from(per_page)) as i64;
    let filter = ImageFilter {
        owner_id: Some(auth.user.id),
        exclude_deleted: true,
        ..Default::default()
    };

    let page = match state
        .repos
        .images
        .list(&filter, Pagination::new(i64::from(per_page), offset))
        .await
    {
        Ok(p) => p,
        Err(_) => {
            return smms_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error",
                "Failed to load upload history.",
                &trace_id,
            );
        }
    };

    let base = &state.config.server.public_base_url;
    let strategies = state.cached_strategies();
    let mut items = Vec::with_capacity(page.items.len());
    for item in &page.items {
        let strat = strategies.get(&item.object.strategy_id);
        let sid = item.image.short_id.as_str();
        let url = match image_primary_url(base, strat, item) {
            Ok(u) => u,
            Err(_) => {
                return smms_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "error",
                    "Internal error.",
                    &trace_id,
                );
            }
        };
        let viewer_url = image_viewer_url(base, sid).unwrap_or_else(|_| format!("/i/{sid}"));
        let delete_url = join_public_url(base, &format!("/{prefix}/delete/{sid}"))
            .unwrap_or_else(|_| format!("/{prefix}/delete/{sid}"));
        let ext_str = mime_to_extension(&item.object.mime).unwrap_or("bin");

        // Security invariant: emit short_id as `hash`, NEVER the DB `delete_token_hash` column.
        items.push(json!({
            "file_id": 0,
            "width": item.object.width.unwrap_or(0).max(0),
            "height": item.object.height.unwrap_or(0).max(0),
            "size": item.object.size_bytes.max(0) as u64,
            "path": format!("/r/{sid}"),
            "storename": format!("{sid}.{ext_str}"),
            "filename": item.image.original_filename,
            "hash": sid,
            "url": url,
            "delete": delete_url,
            "page": viewer_url,
            "created_at": format_datetime_utc(item.image.created_at),
        }));
    }

    let count = items.len();
    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "code": "success",
            "message": "success",
            "data": items,
            "Current Page": page_num,
            "Count": count,
            "RequestId": trace_id,
        })),
    )
        .into_response()
}

/// `GET /compat/smms/api/v2/delete/{hash}`
pub async fn delete_image_compat(
    State(state): State<AppState>,
    axum::extract::Path(hash): axum::extract::Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    delete_image_impl(state, hash, headers, ext).await
}

/// `GET /api/v2/delete/{hash}` when `mount_at_root = "smms-v2"`.
pub async fn delete_image_root(
    State(state): State<AppState>,
    axum::extract::Path(hash): axum::extract::Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    delete_image_impl(state, hash, headers, ext).await
}

async fn delete_image_impl(
    state: AppState,
    hash: String,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    // 1. Try plaintext delete token hash lookup (constant-time verify; works unauthenticated).
    if hash.len() >= 16
        && hash.len() <= 256
        && let Ok(Some(img)) = state
            .repos
            .images
            .find_by_delete_token_hash(&sha256_hex(hash.as_bytes()))
            .await
    {
        let digest = sha256_hex(hash.as_bytes());
        if let Some(stored_hash) = img.delete_token_hash.as_deref()
            && constant_time_eq(digest.as_bytes(), stored_hash.to_ascii_lowercase().as_bytes())
        {
            return match state
                .repos
                .images
                .soft_delete_with_grace(img.id, None, now_utc_ms(), delete_grace_ms(&state))
                .await
            {
                Ok(DeleteImageOutcome::Deleted {
                    object_id,
                    object_marked_deleting,
                    ..
                }) => {
                    state
                        .caches
                        .invalidate_public_meta(img.short_id.as_str())
                        .await;
                    state.caches.invalidate_stats();
                    if object_marked_deleting {
                        state.caches.invalidate_object_variants(object_id).await;
                        state.job_notify.notify_one();
                    }
                    state
                        .record_audit(
                            img.owner_id,
                            "image.delete_by_token",
                            Some("image"),
                            Some(img.short_id.as_str()),
                            Some(&client_ip),
                            json!({ "object_marked_deleting": object_marked_deleting, "source": "compat_smms" }),
                        )
                        .await;
                    (
                        StatusCode::OK,
                        Json(json!({
                            "success": true,
                            "code": "success",
                            "message": "File delete success.",
                            "RequestId": trace_id,
                        })),
                    )
                        .into_response()
                }
                Ok(DeleteImageOutcome::NotFoundOrInvalidState) => smms_err(
                    StatusCode::NOT_FOUND,
                    "image_not_found",
                    "File already deleted or does not exist.",
                    &trace_id,
                ),
                Err(_) => smms_err(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "error",
                    "Failed to delete file.",
                    &trace_id,
                ),
            };
        }
    }

    // 2. Fallback: authenticated ShortId owner delete (handles upload_history delete links safely).
    let normalized = match normalize_smms_headers(&headers) {
        Ok(h) => h,
        Err(_) => return smms_err(StatusCode::UNAUTHORIZED, "unauthorized", "Unauthorized", &trace_id),
    };
    let auth = match resolve_optional_auth(&state, &normalized).await {
        Ok(Some(a)) => a,
        Ok(None) => {
            return smms_err(
                StatusCode::NOT_FOUND,
                "image_not_found",
                "File already deleted or does not exist.",
                &trace_id,
            );
        }
        Err(err) => {
            return smms_app_error(
                AppError::from_core(err, "/compat/smms/api/v2/delete", &trace_id),
                &trace_id,
            );
        }
    };
    if let Err(err) = auth.require_permission(Permission::Delete) {
        return smms_app_error(
            AppError::from_core(err, "/compat/smms/api/v2/delete", &trace_id),
            &trace_id,
        );
    }

    let Ok(short_id) = ShortId::parse(&hash) else {
        return smms_err(
            StatusCode::NOT_FOUND,
            "image_not_found",
            "File already deleted or does not exist.",
            &trace_id,
        );
    };
    let existing = match state.repos.images.find_by_short_id(short_id.as_str()).await {
        Ok(Some(i)) => i,
        Ok(None) => {
            return smms_err(
                StatusCode::NOT_FOUND,
                "image_not_found",
                "File already deleted or does not exist.",
                &trace_id,
            );
        }
        Err(_) => {
            return smms_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error",
                "Failed to delete file.",
                &trace_id,
            );
        }
    };
    if !auth.is_admin() && existing.owner_id != Some(auth.user.id) {
        return smms_err(
            StatusCode::NOT_FOUND,
            "image_not_found",
            "File already deleted or does not exist.",
            &trace_id,
        );
    }

    match state
        .repos
        .images
        .soft_delete_with_grace(
            existing.id,
            auth.owner_scope(),
            now_utc_ms(),
            delete_grace_ms(&state),
        )
        .await
    {
        Ok(DeleteImageOutcome::Deleted {
            object_id,
            object_marked_deleting,
            ..
        }) => {
            state.caches.invalidate_public_meta(short_id.as_str()).await;
            state.caches.invalidate_stats();
            if object_marked_deleting {
                state.caches.invalidate_object_variants(object_id).await;
                state.job_notify.notify_one();
            }
            state
                .record_audit(
                    Some(auth.user.id),
                    "image.delete",
                    Some("image"),
                    Some(short_id.as_str()),
                    Some(&client_ip),
                    json!({ "object_marked_deleting": object_marked_deleting, "source": "compat_smms" }),
                )
                .await;
            (
                StatusCode::OK,
                Json(json!({
                    "success": true,
                    "code": "success",
                    "message": "File delete success.",
                    "RequestId": trace_id,
                })),
            )
                .into_response()
        }
        Ok(DeleteImageOutcome::NotFoundOrInvalidState) | Err(CoreError::NotFound(_)) => smms_err(
            StatusCode::NOT_FOUND,
            "image_not_found",
            "File already deleted or does not exist.",
            &trace_id,
        ),
        Err(_) => smms_err(
            StatusCode::INTERNAL_SERVER_ERROR,
            "error",
            "Failed to delete file.",
            &trace_id,
        ),
    }
}

/// `POST` / `GET .../api/v2/profile`
pub async fn profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/compat/smms/api/v2/profile";
    let normalized = match normalize_smms_headers(&headers) {
        Ok(h) => h,
        Err(_) => return smms_err(StatusCode::UNAUTHORIZED, "unauthorized", "Unauthorized", &trace_id),
    };
    let auth = match require_auth(&state, &normalized, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return smms_app_error(err, &trace_id),
    };
    if let Err(err) = auth.require_permission(Permission::Read) {
        return smms_app_error(AppError::from_core(err, instance, &trace_id), &trace_id);
    }

    let stats = match state.storage_stats(Some(auth.user.id)).await {
        Ok(s) => s,
        Err(_) => {
            return smms_err(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error",
                "Failed to load profile.",
                &trace_id,
            );
        }
    };
    let usage_raw = stats.physical_bytes.max(0) as u64;

    (
        StatusCode::OK,
        Json(json!({
            "success": true,
            "code": "success",
            "message": "Get user profile success.",
            "data": {
                "username": auth.user.username,
                "email": auth.user.email,
                "role": auth.user.role.as_str(),
                "group_expire": "0000-00-00",
                "email_verified": 1,
                "disk_usage": format_bytes_human(usage_raw),
                "disk_limit": "Unlimited",
                "disk_usage_raw": usage_raw,
                "disk_limit_raw": 0,
            },
            "RequestId": trace_id,
        })),
    )
        .into_response()
}
