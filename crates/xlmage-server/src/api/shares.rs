//! Share link CRUD (`/api/v1/shares`, `/api/v1/shares/{code}`).
//!
//! Security invariant: `POST /api/v1/shares` strictly validates that `target_id` exists and
//! belongs to the caller (unless `admin`).

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use xlmage_core::security::{generate_share_code, hash_password};
use xlmage_core::{CoreError, NewShareLink, Pagination, now_utc_ms};
use xlmage_shared::{
    ApiResponse, CreateShareLinkRequest, DEFAULT_SHARE_CODE_LEN, PageQuery, PageResponse,
    Permission, ShareCode, ShareTargetType, ShortId,
};

use crate::auth::{require_auth, require_auth_mut};
use crate::error::{AppError, trace_id_from_ext};
use crate::middleware::ClientIp;
use crate::state::AppState;
use crate::urls::to_share_link_dto;

const MAX_PAGE_SIZE: u32 = 100;

/// `GET /api/v1/shares`
pub async fn list_shares(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Query(page_q): Query<PageQuery>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/shares";

    let auth = match require_auth(&state, &headers, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = auth.require_permission(Permission::Read) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }

    let (page_num, page_size) = page_q.normalized(MAX_PAGE_SIZE);
    let (limit, offset) = page_q.limit_offset(MAX_PAGE_SIZE);
    let page = match state
        .repos
        .share_links
        .list_for_owner(auth.user.id, Pagination::new(limit, offset))
        .await
    {
        Ok(p) => p,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let mut image_ids = Vec::new();
    let mut album_ids = Vec::new();
    for link in &page.items {
        match link.target_type {
            ShareTargetType::Image => image_ids.push(link.target_id),
            ShareTargetType::Album => album_ids.push(link.target_id),
        }
    }
    let image_short_ids = state
        .repos
        .images
        .find_short_ids_by_ids(&image_ids)
        .await
        .unwrap_or_default();
    let album_short_ids = state
        .repos
        .albums
        .find_short_ids_by_ids(&album_ids)
        .await
        .unwrap_or_default();

    let base = &state.config.server.public_base_url;
    let mut items = Vec::with_capacity(page.items.len());
    for link in &page.items {
        let target_short_id = match link.target_type {
            ShareTargetType::Image => image_short_ids.get(&link.target_id).cloned(),
            ShareTargetType::Album => album_short_ids.get(&link.target_id).cloned(),
        }
        .unwrap_or_else(|| ShortId::parse("deleted").expect("valid fallback"));
        match to_share_link_dto(base, link, target_short_id) {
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

/// `POST /api/v1/shares` — creates a share link after verifying `target_id` ownership.
pub async fn create_share(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<CreateShareLinkRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/shares";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::ManageShares, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };

    let target_db_id = match req.target_type {
        ShareTargetType::Image => {
            let img = match state.repos.images.find_by_short_id(req.target_id.as_str()).await {
                Ok(Some(i)) => i,
                Ok(None) => {
                    return AppError::from_core(
                        CoreError::NotFound("target image not found".to_string()),
                        instance,
                        trace_id,
                    )
                    .into_response();
                }
                Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
            };
            if !auth.is_admin() && img.owner_id != Some(auth.user.id) {
                return AppError::from_core(
                    CoreError::NotFound("target image not found".to_string()),
                    instance,
                    trace_id,
                )
                .into_response();
            }
            img.id
        }
        ShareTargetType::Album => {
            let alb = match state.repos.albums.find_by_short_id(req.target_id.as_str()).await {
                Ok(Some(a)) => a,
                Ok(None) => {
                    return AppError::from_core(
                        CoreError::NotFound("target album not found".to_string()),
                        instance,
                        trace_id,
                    )
                    .into_response();
                }
                Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
            };
            if !auth.is_admin() && alb.owner_id != auth.user.id {
                return AppError::from_core(
                    CoreError::NotFound("target album not found".to_string()),
                    instance,
                    trace_id,
                )
                .into_response();
            }
            alb.id
        }
    };

    let password_hash = match req.password.filter(|p| !p.is_empty()) {
        Some(pw) => match state.run_argon2(move || hash_password(&pw)).await {
            Ok(h) => Some(h),
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        },
        None => None,
    };

    let now_ms = now_utc_ms();
    let expires_at = req
        .expires_in_seconds
        .filter(|&s| s > 0)
        .map(|s| now_ms.saturating_add((s as i64).saturating_mul(1_000)));
    let code = match generate_share_code(DEFAULT_SHARE_CODE_LEN) {
        Ok(c) => c,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let created = match state
        .repos
        .share_links
        .create(NewShareLink {
            code,
            target_type: req.target_type,
            target_id: target_db_id,
            owner_id: auth.user.id,
            password_hash,
            expires_at,
            now_ms,
        })
        .await
    {
        Ok(l) => l,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    state
        .record_audit(
            Some(auth.user.id),
            "share.create",
            Some("share_link"),
            Some(created.code.as_str()),
            Some(&client_ip),
            serde_json::json!({
                "target_type": created.target_type.as_str(),
                "has_password": created.password_hash.is_some(),
            }),
        )
        .await;

    match to_share_link_dto(&state.config.server.public_base_url, &created, req.target_id) {
        Ok(dto) => (StatusCode::CREATED, Json(ApiResponse::ok("created", dto))).into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}

/// `DELETE /api/v1/shares/{code}` — revokes share link immediately.
pub async fn revoke_share(
    State(state): State<AppState>,
    Path(raw_code): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/shares/{raw_code}");
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::ManageShares, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let Ok(code) = ShareCode::parse(&raw_code) else {
        return AppError::from_core(
            CoreError::NotFound("share link not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    };
    let existing = match state.repos.share_links.find_by_code(code.as_str()).await {
        Ok(Some(l)) => l,
        Ok(None) => {
            return AppError::from_core(
                CoreError::NotFound("share link not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    if !auth.is_admin() && existing.owner_id != auth.user.id {
        return AppError::from_core(
            CoreError::NotFound("share link not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    match state
        .repos
        .share_links
        .revoke(existing.id, auth.owner_scope(), now_utc_ms())
        .await
    {
        Ok(true) => {
            state
                .record_audit(
                    Some(auth.user.id),
                    "share.revoke",
                    Some("share_link"),
                    Some(code.as_str()),
                    Some(&client_ip),
                    serde_json::json!({}),
                )
                .await;
            Json(ApiResponse::ok("revoked", serde_json::json!({ "code": code.as_str() })))
                .into_response()
        }
        Ok(false) => AppError::from_core(
            CoreError::NotFound("share link not found".to_string()),
            instance,
            trace_id,
        )
        .into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}
