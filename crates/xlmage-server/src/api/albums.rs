//! Album CRUD and image membership management (`/api/v1/albums/*`).

use std::collections::HashSet;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use xlmage_core::security::generate_short_id;
use xlmage_core::{CoreError, NewAlbum, Pagination, UpdateAlbum, now_utc_ms};
use xlmage_shared::{
    AlbumImageModifyRequest, ApiResponse, BatchAlbumIdsRequest, BatchOperationResponse,
    BatchUpdateAlbumsRequest, CreateAlbumRequest, DEFAULT_SHORT_ID_LEN, PageQuery, PageResponse,
    Permission, ShortId, UpdateAlbumRequest,
};

use crate::api::images::dedup_and_validate_batch_ids;

use crate::auth::{require_auth, require_auth_mut};
use crate::error::{AppError, trace_id_from_ext};
use crate::middleware::ClientIp;
use crate::state::AppState;
use crate::urls::{to_album_dto, to_image_summary_dto};

const MAX_PAGE_SIZE: u32 = 100;

/// `GET /api/v1/albums`
pub async fn list_albums(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Query(page_q): Query<PageQuery>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/albums";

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
        .albums
        .list_for_owner(auth.user.id, Pagination::new(limit, offset))
        .await
    {
        Ok(p) => p,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let album_ids: Vec<i64> = page.items.iter().map(|a| a.id).collect();
    let counts = state
        .repos
        .albums
        .count_images_batch(&album_ids)
        .await
        .unwrap_or_default();
    let items = page
        .items
        .iter()
        .map(|album| to_album_dto(album, counts.get(&album.id).copied().unwrap_or(0)))
        .collect();

    Json(ApiResponse::ok(
        "ok",
        PageResponse::new(items, page.total.max(0) as u64, page_num, page_size),
    ))
    .into_response()
}

/// `POST /api/v1/albums`
pub async fn create_album(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<CreateAlbumRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/albums";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::ManageAlbums, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };

    let name = req.name.trim().to_string();
    if name.is_empty() || name.len() > 120 {
        return AppError::from_core(
            CoreError::InvalidRequest("album name must be 1..=120 characters".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let short_id = match generate_short_id(DEFAULT_SHORT_ID_LEN) {
        Ok(id) => id,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let album = match state
        .repos
        .albums
        .create(NewAlbum {
            short_id,
            owner_id: auth.user.id,
            name,
            description: req.description.map(|d| d.trim().to_string()).filter(|d| !d.is_empty()),
            visibility: req.visibility,
            now_ms: now_utc_ms(),
        })
        .await
    {
        Ok(a) => a,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    state
        .record_audit(
            Some(auth.user.id),
            "album.create",
            Some("album"),
            Some(album.short_id.as_str()),
            Some(&client_ip),
            serde_json::json!({}),
        )
        .await;

    (StatusCode::CREATED, Json(ApiResponse::ok("created", to_album_dto(&album, 0)))).into_response()
}

/// `GET /api/v1/albums/{short_id}`
pub async fn get_album(
    State(state): State<AppState>,
    Path(raw_short_id): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/albums/{raw_short_id}");

    let auth = match require_auth(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = auth.require_permission(Permission::Read) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    let album = match load_owned_album(&state, &auth, &raw_short_id).await {
        Ok(a) => a,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let count = state.repos.albums.count_images(album.id).await.unwrap_or(0);
    Json(ApiResponse::ok("ok", to_album_dto(&album, count))).into_response()
}

/// `PATCH /api/v1/albums/{short_id}`
pub async fn update_album(
    State(state): State<AppState>,
    Path(raw_short_id): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<UpdateAlbumRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/albums/{raw_short_id}");

    let auth = match require_auth_mut(&state, &headers, Permission::ManageAlbums, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let existing = match load_owned_album(&state, &auth, &raw_short_id).await {
        Ok(a) => a,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let patch = UpdateAlbum {
        name: req.name.map(|n| n.trim().to_string()).filter(|n| !n.is_empty()),
        description: req
            .description
            .map(|opt| opt.map(|d| d.trim().to_string()).filter(|d| !d.is_empty())),
        visibility: req.visibility,
    };
    let updated = match state
        .repos
        .albums
        .update(existing.id, auth.owner_scope(), patch, now_utc_ms())
        .await
    {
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
    let count = state.repos.albums.count_images(updated.id).await.unwrap_or(0);
    Json(ApiResponse::ok("updated", to_album_dto(&updated, count))).into_response()
}

/// `DELETE /api/v1/albums/{short_id}` — atomically deletes album & revokes its share links.
pub async fn delete_album(
    State(state): State<AppState>,
    Path(raw_short_id): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/albums/{raw_short_id}");
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::ManageAlbums, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let existing = match load_owned_album(&state, &auth, &raw_short_id).await {
        Ok(a) => a,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    match state
        .repos
        .albums
        .delete_and_revoke_shares(existing.id, auth.owner_scope(), now_utc_ms())
        .await
    {
        Ok(true) => {
            state
                .record_audit(
                    Some(auth.user.id),
                    "album.delete",
                    Some("album"),
                    Some(existing.short_id.as_str()),
                    Some(&client_ip),
                    serde_json::json!({}),
                )
                .await;
            Json(ApiResponse::ok("deleted", serde_json::json!({ "id": raw_short_id }))).into_response()
        }
        Ok(false) => AppError::from_core(
            CoreError::NotFound("album not found".to_string()),
            instance,
            trace_id,
        )
        .into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}

/// `GET /api/v1/albums/{short_id}/images`
pub async fn list_album_images(
    State(state): State<AppState>,
    Path(raw_short_id): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Query(page_q): Query<PageQuery>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/albums/{raw_short_id}/images");

    let auth = match require_auth(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = auth.require_permission(Permission::Read) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    let album = match load_owned_album(&state, &auth, &raw_short_id).await {
        Ok(a) => a,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let (page_num, page_size) = page_q.normalized(MAX_PAGE_SIZE);
    let (limit, offset) = page_q.limit_offset(MAX_PAGE_SIZE);
    let page = match state
        .repos
        .albums
        .list_images(album.id, Pagination::new(limit, offset))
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

/// `POST /api/v1/albums/{short_id}/images` — validates ownership of BOTH album and every image.
pub async fn add_album_images(
    State(state): State<AppState>,
    Path(raw_short_id): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<AlbumImageModifyRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/albums/{raw_short_id}/images");

    let auth = match require_auth_mut(&state, &headers, Permission::ManageAlbums, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let album = match load_owned_album(&state, &auth, &raw_short_id).await {
        Ok(a) => a,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let ids = match dedup_and_validate_batch_ids(&req.image_ids, "image_ids") {
        Ok(v) => v,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let mut image_ids = Vec::with_capacity(ids.len());
    for sid in &ids {
        let img = match state.repos.images.find_by_short_id(sid.as_str()).await {
            Ok(Some(i)) => i,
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
        if !auth.is_admin() && img.owner_id != Some(auth.user.id) {
            return AppError::from_core(
                CoreError::NotFound("image not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        image_ids.push(img.id);
    }

    let added = match state
        .repos
        .albums
        .add_images(album.id, &image_ids, now_utc_ms())
        .await
    {
        Ok(n) => n,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    Json(ApiResponse::ok("updated", serde_json::json!({ "added": added }))).into_response()
}

/// `POST /api/v1/albums/batch-update` — batch updates album visibility across up to 100 albums.
pub async fn batch_update_albums(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<BatchUpdateAlbumsRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/albums/batch-update";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::ManageAlbums, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let ids = match dedup_and_validate_batch_ids(&req.album_ids, "album_ids") {
        Ok(v) => v,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let Some(visibility) = req.visibility else {
        return AppError::from_core(
            CoreError::InvalidRequest("visibility must be specified".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    };

    let now_ms = now_utc_ms();
    let mut succeeded_ids = Vec::with_capacity(ids.len());
    let mut skipped_ids = Vec::new();
    for short_id in &ids {
        let album = match state.repos.albums.find_by_short_id(short_id.as_str()).await {
            Ok(Some(a)) => a,
            Ok(None) => {
                skipped_ids.push(short_id.clone());
                continue;
            }
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        };
        if !auth.is_admin() && album.owner_id != auth.user.id {
            skipped_ids.push(short_id.clone());
            continue;
        }
        let patch = UpdateAlbum {
            name: None,
            description: None,
            visibility: Some(visibility),
        };
        match state
            .repos
            .albums
            .update(album.id, auth.owner_scope(), patch, now_ms)
            .await
        {
            Ok(Some(_)) => succeeded_ids.push(short_id.clone()),
            Ok(None) => skipped_ids.push(short_id.clone()),
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        }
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
            "album.batch_update",
            Some("album"),
            None,
            Some(&client_ip),
            serde_json::json!({
                "requested": res.requested,
                "succeeded": res.succeeded,
                "skipped": res.skipped,
                "visibility": visibility.as_str(),
                "succeeded_ids": res.succeeded_ids,
            }),
        )
        .await;
    Json(ApiResponse::ok("updated", res)).into_response()
}

/// `POST /api/v1/albums/batch-delete` — atomically deletes each accessible album and revokes shares.
pub async fn batch_delete_albums(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<BatchAlbumIdsRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/albums/batch-delete";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::ManageAlbums, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let ids = match dedup_and_validate_batch_ids(&req.album_ids, "album_ids") {
        Ok(v) => v,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let now_ms = now_utc_ms();
    let mut succeeded_ids = Vec::with_capacity(ids.len());
    let mut skipped_ids = Vec::new();
    for short_id in &ids {
        let album = match state.repos.albums.find_by_short_id(short_id.as_str()).await {
            Ok(Some(a)) => a,
            Ok(None) => {
                skipped_ids.push(short_id.clone());
                continue;
            }
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        };
        if !auth.is_admin() && album.owner_id != auth.user.id {
            skipped_ids.push(short_id.clone());
            continue;
        }
        match state
            .repos
            .albums
            .delete_and_revoke_shares(album.id, auth.owner_scope(), now_ms)
            .await
        {
            Ok(true) => succeeded_ids.push(short_id.clone()),
            Ok(false) => skipped_ids.push(short_id.clone()),
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        }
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
            "album.batch_delete",
            Some("album"),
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

/// `POST /api/v1/albums/{short_id}/images/remove` — batch removes images from an album.
pub async fn remove_album_images(
    State(state): State<AppState>,
    Path(raw_short_id): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<AlbumImageModifyRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/albums/{raw_short_id}/images/remove");
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth_mut(&state, &headers, Permission::ManageAlbums, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let album = match load_owned_album(&state, &auth, &raw_short_id).await {
        Ok(a) => a,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let ids = match dedup_and_validate_batch_ids(&req.image_ids, "image_ids") {
        Ok(v) => v,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let linked: HashSet<i64> = match state.repos.albums.list_album_links(album.id).await {
        Ok(links) => links.into_iter().map(|l| l.image_id).collect(),
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let mut to_remove_db_ids = Vec::with_capacity(ids.len());
    let mut succeeded_ids = Vec::with_capacity(ids.len());
    let mut skipped_ids = Vec::new();
    for sid in &ids {
        let img = match state.repos.images.find_by_short_id(sid.as_str()).await {
            Ok(Some(i)) => i,
            Ok(None) => {
                skipped_ids.push(sid.clone());
                continue;
            }
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        };
        if (!auth.is_admin() && img.owner_id != Some(auth.user.id)) || !linked.contains(&img.id) {
            skipped_ids.push(sid.clone());
            continue;
        }
        to_remove_db_ids.push(img.id);
        succeeded_ids.push(sid.clone());
    }

    if let Err(err) = state
        .repos
        .albums
        .remove_images(album.id, &to_remove_db_ids)
        .await
    {
        return AppError::from_core(err, instance, trace_id).into_response();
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
            "album.batch_remove_images",
            Some("album"),
            Some(album.short_id.as_str()),
            Some(&client_ip),
            serde_json::json!({
                "requested": res.requested,
                "succeeded": res.succeeded,
                "skipped": res.skipped,
                "succeeded_ids": res.succeeded_ids,
            }),
        )
        .await;
    Json(ApiResponse::ok("removed", res)).into_response()
}

/// `DELETE /api/v1/albums/{short_id}/images/{image_short_id}`
pub async fn remove_album_image(
    State(state): State<AppState>,
    Path((raw_album_id, raw_image_id)): Path<(String, String)>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/albums/{raw_album_id}/images/{raw_image_id}");

    let auth = match require_auth_mut(&state, &headers, Permission::ManageAlbums, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let album = match load_owned_album(&state, &auth, &raw_album_id).await {
        Ok(a) => a,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let Ok(img_sid) = ShortId::parse(&raw_image_id) else {
        return AppError::from_core(
            CoreError::NotFound("image not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    };
    let img = match state.repos.images.find_by_short_id(img_sid.as_str()).await {
        Ok(Some(i)) => i,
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
    if let Err(err) = state.repos.albums.remove_image(album.id, img.id).await {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    Json(ApiResponse::ok("removed", serde_json::json!({ "id": raw_image_id }))).into_response()
}

async fn load_owned_album(
    state: &AppState,
    auth: &crate::auth::AuthContext,
    raw_short_id: &str,
) -> Result<xlmage_core::Album, CoreError> {
    let short_id = ShortId::parse(raw_short_id)
        .map_err(|_| CoreError::NotFound("album not found".to_string()))?;
    let album = state
        .repos
        .albums
        .find_by_short_id(short_id.as_str())
        .await?
        .ok_or_else(|| CoreError::NotFound("album not found".to_string()))?;
    if !auth.is_admin() && album.owner_id != auth.user.id {
        return Err(CoreError::NotFound("album not found".to_string()));
    }
    Ok(album)
}
