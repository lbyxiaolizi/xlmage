//! Image management endpoints and token-based deletion (`POST .../confirm` and `DELETE`).

use std::collections::HashSet;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Form, Json};
use serde::Deserialize;
use xlmage_core::security::{constant_time_eq, sha256_hex};
use xlmage_core::{
    CoreError, DeleteImageOutcome, ImageFilter, Pagination, RestoreImageOutcome, UpdateImageRecord,
    now_utc_ms,
};
use xlmage_shared::{
    ApiResponse, BatchImageIdsRequest, BatchOperationResponse, BatchUpdateImagesRequest,
    ExpiryUpdate, ImageState, ImageVisibility, MAX_BATCH_IDS, PageQuery, PageResponse,
    Permission, ShortId, UpdateImageRequest, sanitize_display_filename,
};

use crate::auth::{require_auth, require_auth_mut, verify_delete_confirm_csrf};
use crate::error::{AppError, html_error_response, safe_instance_path, trace_id_from_ext};
use crate::middleware::ClientIp;
use crate::state::AppState;
use crate::urls::{to_image_detail_dto, to_image_summary_dto};

const MAX_PAGE_SIZE: u32 = 100;

const fn default_page() -> u32 {
    1
}

const fn default_page_size() -> u32 {
    24
}

/// Flat query parameters avoiding `#[serde(flatten)]`, which breaks typed numeric
/// deserialization (`u32`/`i64`) under `serde_urlencoded`.
#[derive(Debug, Deserialize)]
pub struct ListImagesQueryParams {
    #[serde(default = "default_page")]
    pub page: u32,
    #[serde(default = "default_page_size")]
    pub page_size: u32,
    pub visibility: Option<ImageVisibility>,
    pub state: Option<ImageState>,
    pub album_id: Option<ShortId>,
    pub strategy_id: Option<i64>,
    pub query: Option<String>,
}

impl ListImagesQueryParams {
    fn to_page_query(&self) -> PageQuery {
        PageQuery {
            page: self.page,
            page_size: self.page_size,
        }
    }
}

#[derive(Deserialize)]
pub struct DeleteConfirmForm {
    pub csrf_token: String,
}

/// `GET /api/v1/images` — scoped to caller unless `admin`.
pub async fn list_images(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Query(query): Query<ListImagesQueryParams>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/images";

    let auth = match require_auth(&state, &headers, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = auth.require_permission(Permission::Read) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }

    let album_db_id = match query.album_id {
        Some(ref sid) => {
            let alb = match state.repos.albums.find_by_short_id(sid.as_str()).await {
                Ok(Some(a)) => a,
                Ok(None) => {
                    return AppError::from_core(
                        CoreError::NotFound("album not found".to_string()),
                        instance,
                        trace_id,
                    )
                    .into_response();
                }
                Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
            };
            if !auth.is_admin() && alb.owner_id != auth.user.id {
                return AppError::from_core(
                    CoreError::NotFound("album not found".to_string()),
                    instance,
                    trace_id,
                )
                .into_response();
            }
            Some(alb.id)
        }
        None => None,
    };

    let page_q = query.to_page_query();
    let (page_num, page_size) = page_q.normalized(MAX_PAGE_SIZE);
    let (limit, offset) = page_q.limit_offset(MAX_PAGE_SIZE);
    let filter = ImageFilter {
        owner_id: auth.owner_scope(),
        visibility: query.visibility,
        state: query.state,
        album_id: album_db_id,
        strategy_id: query.strategy_id,
        filename_contains: query.query.filter(|q| !q.trim().is_empty()),
        exclude_deleted: query.state.is_none(),
        ..Default::default()
    };

    let page = match state
        .repos
        .images
        .list(&filter, Pagination::new(limit, offset))
        .await
    {
        Ok(p) => p,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let strategies = state.cached_strategies();
    let base = &state.config.server.public_base_url;
    let mut items = Vec::with_capacity(page.items.len());
    for item in &page.items {
        let strat = strategies.get(&item.object.strategy_id);
        match to_image_summary_dto(base, strat, item) {
            Ok(dto) => items.push(dto),
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        }
    }

    Json(ApiResponse::ok(
        "ok",
        PageResponse::new(items, page.total.max(0) as u64, page_num, page_size),
    ))
    .into_response()
}

/// `GET /api/v1/images/{short_id}` — owner or admin only.
pub async fn get_image(
    State(state): State<AppState>,
    Path(raw_short_id): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/images/{raw_short_id}");

    let auth = match require_auth(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = auth.require_permission(Permission::Read) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    let Ok(short_id) = ShortId::parse(&raw_short_id) else {
        return AppError::from_core(
            CoreError::NotFound("image not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    };

    let item = match state
        .repos
        .images
        .find_with_object_by_short_id(short_id.as_str())
        .await
    {
        Ok(Some(it)) => it,
        Ok(None) => {
            return AppError::from_core(
                CoreError::NotFound("image not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    if !auth.is_admin() && item.image.owner_id != Some(auth.user.id) {
        return AppError::from_core(
            CoreError::NotFound("image not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let variants = state
        .repos
        .image_variants
        .list_by_object(item.object.id)
        .await
        .unwrap_or_default();
    let album_short_ids = state
        .repos
        .albums
        .list_short_ids_for_image(item.image.id)
        .await
        .unwrap_or_default();
    let strategy = state.cached_strategy(item.object.strategy_id);

    match to_image_detail_dto(
        &state.config.server.public_base_url,
        strategy.as_ref(),
        &item,
        &variants,
        album_short_ids,
    ) {
        Ok(dto) => Json(ApiResponse::ok("ok", dto)).into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}

/// `PATCH /api/v1/images/{short_id}` — owner or admin, invalidates `public_meta` immediately.
pub async fn update_image(
    State(state): State<AppState>,
    Path(raw_short_id): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<UpdateImageRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/images/{raw_short_id}");
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::Upload, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let Ok(short_id) = ShortId::parse(&raw_short_id) else {
        return AppError::from_core(
            CoreError::NotFound("image not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    };
    if let Some(vis) = req.visibility
        && !vis.is_mvp_db_supported()
    {
        return AppError::from_core(
            CoreError::InvalidRequest("visibility 'unlisted' is not supported in MVP".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let existing = match state.repos.images.find_by_short_id(short_id.as_str()).await {
        Ok(Some(it)) => it,
        Ok(None) => {
            return AppError::from_core(
                CoreError::NotFound("image not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    if !auth.is_admin() && existing.owner_id != Some(auth.user.id) {
        return AppError::from_core(
            CoreError::NotFound("image not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let now_ms = now_utc_ms();
    let patch = UpdateImageRecord {
        original_filename: req
            .original_filename
            .map(|f| sanitize_display_filename(&f)),
        visibility: req.visibility,
        state: None,
        expires_at: req
            .expires_in_seconds
            .map(|opt| opt.map(|s| now_ms.saturating_add((s as i64).saturating_mul(1_000)))),
    };
    let updated = match state
        .repos
        .images
        .update(existing.id, auth.owner_scope(), patch, now_ms)
        .await
    {
        Ok(Some(img)) => img,
        Ok(None) => {
            return AppError::from_core(
                CoreError::NotFound("image not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    state.caches.invalidate_public_meta(short_id.as_str()).await;
    state
        .record_audit(
            Some(auth.user.id),
            "image.update",
            Some("image"),
            Some(short_id.as_str()),
            Some(&client_ip),
            serde_json::json!({ "visibility": updated.visibility.as_str() }),
        )
        .await;

    let item = match state
        .repos
        .images
        .find_with_object_by_short_id(short_id.as_str())
        .await
    {
        Ok(Some(it)) => it,
        Ok(None) => {
            return AppError::from_core(
                CoreError::NotFound("image not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let strategy = state.cached_strategy(item.object.strategy_id);
    let variants = state
        .repos
        .image_variants
        .list_by_object(item.object.id)
        .await
        .unwrap_or_default();
    if updated.visibility != ImageVisibility::Public {
        state
            .caches
            .invalidate_media_bytes(item.object.strategy_id, &item.object.object_key)
            .await;
        for v in &variants {
            state
                .caches
                .invalidate_media_bytes(item.object.strategy_id, &v.object_key)
                .await;
        }
    }
    match to_image_detail_dto(
        &state.config.server.public_base_url,
        strategy.as_ref(),
        &item,
        &variants,
        Vec::new(),
    ) {
        Ok(dto) => Json(ApiResponse::ok("updated", dto)).into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}

/// Converts `worker.delete_grace_period_secs` to milliseconds without overflowing `i64`.
pub(crate) fn delete_grace_ms(state: &AppState) -> i64 {
    i64::try_from(state.config.worker.delete_grace_period_secs)
        .unwrap_or(i64::MAX / 1_000)
        .saturating_mul(1_000)
}

/// `DELETE /api/v1/images/{short_id}` — atomic soft-delete, share revoke & ref-count release.
pub async fn delete_image(
    State(state): State<AppState>,
    Path(raw_short_id): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/images/{raw_short_id}");
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::Delete, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let Ok(short_id) = ShortId::parse(&raw_short_id) else {
        return AppError::from_core(
            CoreError::NotFound("image not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    };

    let existing = match state.repos.images.find_by_short_id(short_id.as_str()).await {
        Ok(Some(it)) => it,
        Ok(None) => {
            return AppError::from_core(
                CoreError::NotFound("image not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    if !auth.is_admin() && existing.owner_id != Some(auth.user.id) {
        return AppError::from_core(
            CoreError::NotFound("image not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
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
                    serde_json::json!({ "object_marked_deleting": object_marked_deleting }),
                )
                .await;
            Json(ApiResponse::ok(
                "deleted",
                serde_json::json!({
                    "id": short_id.as_str(),
                    "object_marked_deleting": object_marked_deleting
                }),
            ))
            .into_response()
        }
        Ok(DeleteImageOutcome::NotFoundOrInvalidState) => AppError::from_core(
            CoreError::NotFound("image not found".to_string()),
            instance,
            trace_id,
        )
        .into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}

/// `POST /api/v1/images/{short_id}/restore` — atomically restores a soft-deleted image
/// within the grace window, cancelling queued/failed `delete_object` jobs or repointing on dedup collision.
pub async fn restore_image(
    State(state): State<AppState>,
    Path(raw_short_id): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/images/{raw_short_id}/restore");
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::Delete, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let Ok(short_id) = ShortId::parse(&raw_short_id) else {
        return AppError::from_core(
            CoreError::NotFound("image not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    };

    let existing = match state.repos.images.find_by_short_id(short_id.as_str()).await {
        Ok(Some(it)) => it,
        Ok(None) => {
            return AppError::from_core(
                CoreError::NotFound("image not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    if !auth.is_admin() && existing.owner_id != Some(auth.user.id) {
        return AppError::from_core(
            CoreError::NotFound("image not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    match state
        .repos
        .images
        .restore_image(existing.id, auth.owner_scope(), now_utc_ms())
        .await
    {
        Ok(RestoreImageOutcome::Restored {
            object_reactivated,
            job_cancelled,
            ..
        }) => {
            state.caches.invalidate_public_meta(short_id.as_str()).await;
            state.caches.invalidate_stats();
            state
                .record_audit(
                    Some(auth.user.id),
                    "image.restore",
                    Some("image"),
                    Some(short_id.as_str()),
                    Some(&client_ip),
                    serde_json::json!({
                        "object_reactivated": object_reactivated,
                        "job_cancelled": job_cancelled,
                    }),
                )
                .await;
            Json(ApiResponse::ok(
                "restored",
                serde_json::json!({
                    "id": short_id.as_str(),
                    "object_reactivated": object_reactivated,
                    "job_cancelled": job_cancelled,
                }),
            ))
            .into_response()
        }
        Ok(RestoreImageOutcome::NotFoundOrInvalidState) => AppError::from_core(
            CoreError::NotFound("deleted image not found".to_string()),
            instance,
            trace_id,
        )
        .into_response(),
        Ok(RestoreImageOutcome::ObjectUnavailable) => AppError::from_core(
            CoreError::Conflict("underlying storage object is no longer available".to_string()),
            instance,
            trace_id,
        )
        .into_response(),
        Ok(RestoreImageOutcome::ObjectDeletionInProgress) => AppError::from_core(
            CoreError::Conflict(
                "underlying storage object deletion is already in progress".to_string(),
            ),
            instance,
            trace_id,
        )
        .into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}

/// `POST /api/v1/images/batch-restore` — restores up to 100 soft-deleted images owned by the caller.
/// Missing, foreign, non-deleted, unavailable, or in-progress IDs are placed in `skipped_ids`.
pub async fn batch_restore_images(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<BatchImageIdsRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/images/batch-restore";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::Delete, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let ids = match dedup_and_validate_batch_ids(&req.image_ids, "image_ids") {
        Ok(v) => v,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let now_ms = now_utc_ms();
    let mut succeeded_ids = Vec::with_capacity(ids.len());
    let mut skipped_ids = Vec::new();

    for short_id in &ids {
        let existing = match state.repos.images.find_by_short_id(short_id.as_str()).await {
            Ok(Some(it)) => it,
            Ok(None) => {
                skipped_ids.push(short_id.clone());
                continue;
            }
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        };
        if !auth.is_admin() && existing.owner_id != Some(auth.user.id) {
            skipped_ids.push(short_id.clone());
            continue;
        }
        match state
            .repos
            .images
            .restore_image(existing.id, auth.owner_scope(), now_ms)
            .await
        {
            Ok(RestoreImageOutcome::Restored { .. }) => {
                state.caches.invalidate_public_meta(short_id.as_str()).await;
                succeeded_ids.push(short_id.clone());
            }
            Ok(
                RestoreImageOutcome::NotFoundOrInvalidState
                | RestoreImageOutcome::ObjectUnavailable
                | RestoreImageOutcome::ObjectDeletionInProgress,
            ) => {
                skipped_ids.push(short_id.clone());
            }
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        }
    }

    if !succeeded_ids.is_empty() {
        state.caches.invalidate_stats();
    }
    let res = BatchOperationResponse {
        requested: ids.len(),
        succeeded: succeeded_ids.len(),
        skipped: skipped_ids.len(),
        succeeded_ids,
        skipped_ids,
    };
    state
        .record_audit(
            Some(auth.user.id),
            "image.batch_restore",
            Some("image"),
            None,
            Some(&client_ip),
            serde_json::json!({
                "requested": res.requested,
                "succeeded": res.succeeded,
                "skipped": res.skipped,
                "succeeded_ids": res.succeeded_ids,
            }),
        )
        .await;
    Json(ApiResponse::ok("restored", res)).into_response()
}

/// Deduplicates batch target IDs preserving order and enforces `1..=MAX_BATCH_IDS`.
pub(crate) fn dedup_and_validate_batch_ids(
    raw: &[ShortId],
    field: &str,
) -> Result<Vec<ShortId>, CoreError> {
    let mut seen = HashSet::with_capacity(raw.len());
    let mut deduped = Vec::with_capacity(raw.len());
    for id in raw {
        if seen.insert(id.as_str().to_string()) {
            deduped.push(id.clone());
        }
    }
    if deduped.is_empty() {
        return Err(CoreError::InvalidRequest(format!(
            "{field} must contain at least 1 ID"
        )));
    }
    if deduped.len() > MAX_BATCH_IDS {
        return Err(CoreError::InvalidRequest(format!(
            "{field} exceeds maximum batch size of {MAX_BATCH_IDS}"
        )));
    }
    Ok(deduped)
}

/// `POST /api/v1/images/batch-update` — updates visibility and/or expiration across up to 100 images.
/// Missing and unauthorized IDs are both placed into `skipped_ids` to prevent enumeration.
pub async fn batch_update_images(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<BatchUpdateImagesRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/images/batch-update";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::Upload, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let ids = match dedup_and_validate_batch_ids(&req.image_ids, "image_ids") {
        Ok(v) => v,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    if req.visibility.is_none() && matches!(req.expiry, ExpiryUpdate::Unchanged) {
        return AppError::from_core(
            CoreError::InvalidRequest(
                "at least one of visibility or expiry change must be specified".to_string(),
            ),
            instance,
            trace_id,
        )
        .into_response();
    }
    if let Some(vis) = req.visibility
        && !vis.is_mvp_db_supported()
    {
        return AppError::from_core(
            CoreError::InvalidRequest("visibility 'unlisted' is not supported in MVP".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    if matches!(req.expiry, ExpiryUpdate::SetSeconds { seconds: 0 }) {
        return AppError::from_core(
            CoreError::InvalidRequest("expiry seconds must be > 0".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let now_ms = now_utc_ms();
    let expires_at = match req.expiry {
        ExpiryUpdate::Unchanged => None,
        ExpiryUpdate::Clear => Some(None),
        ExpiryUpdate::SetSeconds { seconds } => {
            Some(Some(now_ms.saturating_add((seconds as i64).saturating_mul(1_000))))
        }
    };

    let mut succeeded_ids = Vec::with_capacity(ids.len());
    let mut skipped_ids = Vec::new();
    for short_id in &ids {
        let existing = match state.repos.images.find_by_short_id(short_id.as_str()).await {
            Ok(Some(it)) => it,
            Ok(None) => {
                skipped_ids.push(short_id.clone());
                continue;
            }
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        };
        if !auth.is_admin() && existing.owner_id != Some(auth.user.id) {
            skipped_ids.push(short_id.clone());
            continue;
        }
        let patch = UpdateImageRecord {
            original_filename: None,
            visibility: req.visibility,
            state: None,
            expires_at,
        };
        let updated = match state
            .repos
            .images
            .update(existing.id, auth.owner_scope(), patch, now_ms)
            .await
        {
            Ok(Some(img)) => img,
            Ok(None) => {
                skipped_ids.push(short_id.clone());
                continue;
            }
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        };

        state.caches.invalidate_public_meta(short_id.as_str()).await;
        if updated.visibility != ImageVisibility::Public
            && let Ok(Some(item)) = state
                .repos
                .images
                .find_with_object_by_short_id(short_id.as_str())
                .await
        {
            let variants = state
                .repos
                .image_variants
                .list_by_object(item.object.id)
                .await
                .unwrap_or_default();
            state
                .caches
                .invalidate_media_bytes(item.object.strategy_id, &item.object.object_key)
                .await;
            for v in &variants {
                state
                    .caches
                    .invalidate_media_bytes(item.object.strategy_id, &v.object_key)
                    .await;
            }
        }
        succeeded_ids.push(short_id.clone());
    }

    let res = BatchOperationResponse {
        requested: ids.len(),
        succeeded: succeeded_ids.len(),
        skipped: skipped_ids.len(),
        succeeded_ids,
        skipped_ids,
    };
    state
        .record_audit(
            Some(auth.user.id),
            "image.batch_update",
            Some("image"),
            None,
            Some(&client_ip),
            serde_json::json!({
                "requested": res.requested,
                "succeeded": res.succeeded,
                "skipped": res.skipped,
                "visibility": req.visibility.map(|v| v.as_str()),
                "expiry": req.expiry,
                "succeeded_ids": res.succeeded_ids,
            }),
        )
        .await;
    Json(ApiResponse::ok("updated", res)).into_response()
}

/// `POST /api/v1/images/batch-delete` — atomically soft-deletes each accessible image,
/// revokes share links, evicts caches, and wakes background object cleanup when needed.
pub async fn batch_delete_images(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<BatchImageIdsRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/images/batch-delete";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::Delete, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let ids = match dedup_and_validate_batch_ids(&req.image_ids, "image_ids") {
        Ok(v) => v,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let now_ms = now_utc_ms();
    let mut succeeded_ids = Vec::with_capacity(ids.len());
    let mut skipped_ids = Vec::new();
    let mut marked_deleting_count: usize = 0;

    for short_id in &ids {
        let item = match state
            .repos
            .images
            .find_with_object_by_short_id(short_id.as_str())
            .await
        {
            Ok(Some(it)) => it,
            Ok(None) => {
                skipped_ids.push(short_id.clone());
                continue;
            }
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        };
        if !auth.is_admin() && item.image.owner_id != Some(auth.user.id) {
            skipped_ids.push(short_id.clone());
            continue;
        }
        let variants = state
            .repos
            .image_variants
            .list_by_object(item.object.id)
            .await
            .unwrap_or_default();

        match state
            .repos
            .images
            .soft_delete_with_grace(
                item.image.id,
                auth.owner_scope(),
                now_ms,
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
                state
                    .caches
                    .invalidate_media_bytes(item.object.strategy_id, &item.object.object_key)
                    .await;
                for v in &variants {
                    state
                        .caches
                        .invalidate_media_bytes(item.object.strategy_id, &v.object_key)
                        .await;
                }
                if object_marked_deleting {
                    state.caches.invalidate_object_variants(object_id).await;
                    marked_deleting_count += 1;
                }
                succeeded_ids.push(short_id.clone());
            }
            Ok(DeleteImageOutcome::NotFoundOrInvalidState) => {
                skipped_ids.push(short_id.clone());
            }
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        }
    }

    if !succeeded_ids.is_empty() {
        state.caches.invalidate_stats();
    }
    if marked_deleting_count > 1 {
        state.job_notify.notify_waiters();
        state.job_notify.notify_one();
    } else if marked_deleting_count == 1 {
        state.job_notify.notify_one();
    }

    let res = BatchOperationResponse {
        requested: ids.len(),
        succeeded: succeeded_ids.len(),
        skipped: skipped_ids.len(),
        succeeded_ids,
        skipped_ids,
    };
    state
        .record_audit(
            Some(auth.user.id),
            "image.batch_delete",
            Some("image"),
            None,
            Some(&client_ip),
            serde_json::json!({
                "requested": res.requested,
                "succeeded": res.succeeded,
                "skipped": res.skipped,
                "succeeded_ids": res.succeeded_ids,
            }),
        )
        .await;
    Json(ApiResponse::ok("deleted", res)).into_response()
}

/// `DELETE /api/v1/images/by-token/{token}` — constant-time token hash verification and deletion.
pub async fn delete_image_by_token(
    State(state): State<AppState>,
    Path(raw_token): Path<String>,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = safe_instance_path(&format!("/api/v1/images/by-token/{raw_token}"));
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    match execute_delete_by_token(&state, &raw_token, &client_ip).await {
        Ok((short_id, object_marked_deleting)) => Json(ApiResponse::ok(
            "deleted",
            serde_json::json!({
                "id": short_id,
                "object_marked_deleting": object_marked_deleting
            }),
        ))
        .into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}

/// `POST /api/v1/images/by-token/{token}/confirm` — browser confirmation endpoint with CSRF check.
pub async fn confirm_delete_image_by_token(
    State(state): State<AppState>,
    Path(raw_token): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Form(form): Form<DeleteConfirmForm>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    if raw_token.len() < 16 || raw_token.len() > 256 {
        return html_error_response(
            StatusCode::NOT_FOUND,
            "Not Found",
            "Invalid deletion token.",
            &trace_id,
        );
    }
    let digest = sha256_hex(raw_token.as_bytes());
    let img = match state.repos.images.find_by_delete_token_hash(&digest).await {
        Ok(Some(i)) => i,
        Ok(None) => {
            return html_error_response(
                StatusCode::NOT_FOUND,
                "Not Found",
                "Deletion link is invalid or already used.",
                &trace_id,
            );
        }
        Err(_) => {
            return html_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                "Failed to verify deletion link.",
                &trace_id,
            );
        }
    };
    let Some(stored_hash) = img.delete_token_hash.as_deref() else {
        return html_error_response(StatusCode::NOT_FOUND, "Not Found", "Invalid token.", &trace_id);
    };
    if !constant_time_eq(digest.as_bytes(), stored_hash.to_ascii_lowercase().as_bytes()) {
        return html_error_response(StatusCode::NOT_FOUND, "Not Found", "Invalid token.", &trace_id);
    }
    if !verify_delete_confirm_csrf(&state, &headers, stored_hash, &form.csrf_token) {
        return html_error_response(
            StatusCode::FORBIDDEN,
            "Forbidden",
            "Invalid CSRF confirmation token.",
            &trace_id,
        );
    }

    match execute_delete_by_token(&state, &raw_token, &client_ip).await {
        Ok((short_id, _)) => html_error_response(
            StatusCode::OK,
            "Image Deleted",
            &format!("Image {short_id} has been deleted."),
            &trace_id,
        ),
        Err(CoreError::NotFound(_)) => html_error_response(
            StatusCode::NOT_FOUND,
            "Not Found",
            "Image was already deleted or not found.",
            &trace_id,
        ),
        Err(_) => html_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
            "Failed to delete image.",
            &trace_id,
        ),
    }
}

async fn execute_delete_by_token(
    state: &AppState,
    raw_token: &str,
    client_ip: &str,
) -> Result<(String, bool), CoreError> {
    if raw_token.len() < 16 || raw_token.len() > 256 {
        return Err(CoreError::NotFound("invalid delete token".to_string()));
    }
    let digest = sha256_hex(raw_token.as_bytes());
    let img = state
        .repos
        .images
        .find_by_delete_token_hash(&digest)
        .await?
        .ok_or_else(|| CoreError::NotFound("invalid delete token".to_string()))?;

    let stored_hash = img
        .delete_token_hash
        .as_deref()
        .ok_or_else(|| CoreError::NotFound("invalid delete token".to_string()))?;
    if !constant_time_eq(digest.as_bytes(), stored_hash.to_ascii_lowercase().as_bytes()) {
        return Err(CoreError::NotFound("invalid delete token".to_string()));
    }

    match state
        .repos
        .images
        .soft_delete_with_grace(img.id, None, now_utc_ms(), delete_grace_ms(state))
        .await?
    {
        DeleteImageOutcome::Deleted {
            object_id,
            object_marked_deleting,
            ..
        } => {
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
                    Some(client_ip),
                    serde_json::json!({ "object_marked_deleting": object_marked_deleting }),
                )
                .await;
            Ok((img.short_id.to_string(), object_marked_deleting))
        }
        DeleteImageOutcome::NotFoundOrInvalidState => {
            Err(CoreError::NotFound("image already deleted".to_string()))
        }
    }
}
