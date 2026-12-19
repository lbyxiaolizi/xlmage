//! Album CRUD and image membership management (`/api/v1/albums/*`).

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use xlmage_core::security::generate_short_id;
use xlmage_core::{CoreError, NewAlbum, Pagination, UpdateAlbum, now_utc_ms};
use xlmage_shared::{
    AlbumImageModifyRequest, ApiResponse, CreateAlbumRequest, DEFAULT_SHORT_ID_LEN, PageQuery,
    PageResponse, Permission, ShortId, UpdateAlbumRequest,
};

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

    let mut items = Vec::with_capacity(page.items.len());
    for album in &page.items {
        let count = state.repos.albums.count_images(album.id).await.unwrap_or(0);
        items.push(to_album_dto(album, count));
    }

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

    let strategies = state
        .repos
        .storage_strategies
        .list_all()
        .await
        .unwrap_or_default();
    let base = &state.config.server.public_base_url;
    let mut items = Vec::with_capacity(page.items.len());
    for item in &page.items {
        let strat = strategies.iter().find(|s| s.id == item.object.strategy_id);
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

    let mut image_ids = Vec::with_capacity(req.image_ids.len());
    for sid in &req.image_ids {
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
