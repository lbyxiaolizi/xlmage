//! Lsky Pro v1 API compatibility adapter (`compat/lsky/api/v1/*` and optional root mount).

use axum::Json;
use axum::body::Bytes;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use xlmage_core::security::{
    generate_opaque_token, join_public_url, sha256_hex, token_display_prefix, verify_password,
};
use xlmage_core::{
    CoreError, DeleteImageOutcome, ImageFilter, NewApiToken, Pagination, RateLimitDecision,
    RateLimitQuota, now_utc_ms,
};
use xlmage_shared::{
    Permission, PermissionSet, ShortId, UserStatus, format_timestamp_rfc3339, mime_to_extension,
};

use super::format_datetime_utc;
use crate::api::images::delete_grace_ms;
use crate::auth::require_auth;
use crate::error::trace_id_from_ext;
use crate::middleware::ClientIp;
use crate::state::AppState;
use crate::upload::execute_upload_compat;
use crate::urls::{image_primary_url, image_variant_url};

const COMPAT_PREFIX: &str = "compat/lsky/api/v1";
const ROOT_PREFIX: &str = "api/v1";

fn lsky_ok(message: &str, data: Value) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "status": true,
            "message": message,
            "data": data,
        })),
    )
        .into_response()
}

fn lsky_err(status: StatusCode, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({
            "status": false,
            "message": message.into(),
            "data": Value::Null,
        })),
    )
        .into_response()
}

#[derive(Deserialize)]
struct LskyTokenRequest {
    email: String,
    password: String,
}

fn parse_token_request(headers: &HeaderMap, body: &[u8]) -> Result<LskyTokenRequest, String> {
    let ct = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_ascii_lowercase();
    if ct.contains("application/x-www-form-urlencoded") {
        let mut email = None;
        let mut password = None;
        for (k, v) in url::form_urlencoded::parse(body) {
            match k.as_ref() {
                "email" => email = Some(v.into_owned()),
                "password" => password = Some(v.into_owned()),
                _ => {}
            }
        }
        match (email, password) {
            (Some(email), Some(password)) => Ok(LskyTokenRequest { email, password }),
            _ => Err("email and password are required".to_string()),
        }
    } else {
        serde_json::from_slice::<LskyTokenRequest>(body)
            .map_err(|_| "invalid token request payload".to_string())
    }
}

/// `POST .../api/v1/tokens` — exchanges email + password for a least-privilege API token
/// (`PermissionSet::export_default()` = `upload | read | delete`, never `admin`).
pub async fn create_token(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    body: Bytes,
) -> Response {
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let req = match parse_token_request(&headers, &body) {
        Ok(r) => r,
        Err(msg) => return lsky_err(StatusCode::BAD_REQUEST, msg),
    };
    let email = req.email.trim();
    let rl_key = format!("login:{client_ip}:{}", email.to_ascii_lowercase());
    let quota = RateLimitQuota {
        per_minute: 10,
        per_hour: 60,
        per_day: 200,
    };
    if let RateLimitDecision::Limited {
        retry_after_secs, ..
    } = state.rate_limiter.check(&rl_key, quota)
    {
        let mut resp = lsky_err(
            StatusCode::TOO_MANY_REQUESTS,
            format!("rate limited; retry after {retry_after_secs}s"),
        );
        if let Ok(val) = HeaderValue::from_str(&retry_after_secs.max(1).to_string()) {
            resp.headers_mut().insert(header::RETRY_AFTER, val);
        }
        return resp;
    }

    if email.is_empty() || req.password.is_empty() {
        return lsky_err(StatusCode::UNAUTHORIZED, "invalid credentials");
    }
    let user = match state.repos.users.find_by_email(email).await {
        Ok(Some(u)) => u,
        Ok(None) => return lsky_err(StatusCode::UNAUTHORIZED, "invalid credentials"),
        Err(_) => return lsky_err(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    };
    if user.status != UserStatus::Active {
        return lsky_err(StatusCode::UNAUTHORIZED, "account is disabled");
    }

    let pw = req.password;
    let phc = user.password_hash.clone();
    let ok = match state.run_argon2(move || verify_password(&pw, &phc)).await {
        Ok(v) => v,
        Err(_) => return lsky_err(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    };
    if !ok {
        return lsky_err(StatusCode::UNAUTHORIZED, "invalid credentials");
    }

    let raw_token = match generate_opaque_token("xlm_", 32) {
        Ok(t) => t,
        Err(_) => return lsky_err(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    };
    let prefix = token_display_prefix(&raw_token, 10);
    let token_hash = sha256_hex(raw_token.as_bytes());
    let now_ms = now_utc_ms();

    let created = match state
        .repos
        .api_tokens
        .create(NewApiToken {
            user_id: user.id,
            name: "lsky-compat".to_string(),
            token_prefix: prefix,
            token_hash,
            scopes: PermissionSet::export_default(),
            expires_at: None,
            now_ms,
        })
        .await
    {
        Ok(t) => t,
        Err(_) => return lsky_err(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    };

    state
        .record_audit(
            Some(user.id),
            "token.create",
            Some("api_token"),
            Some(&created.id.to_string()),
            Some(&client_ip),
            json!({ "prefix": created.token_prefix, "source": "compat_lsky" }),
        )
        .await;

    let mut resp = lsky_ok("success", json!({ "token": raw_token }));
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    resp
}

/// `GET .../api/v1/profile`
pub async fn profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let auth = match require_auth(&state, &headers, "/compat/lsky/api/v1/profile", &trace_id).await
    {
        Ok(a) => a,
        Err(err) => {
            let status = StatusCode::from_u16(err.code.http_status())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return lsky_err(status, err.detail);
        }
    };
    if let Err(err) = auth.require_permission(Permission::Read) {
        let status = StatusCode::from_u16(err.code().http_status()).unwrap_or(StatusCode::FORBIDDEN);
        return lsky_err(status, err.public_detail());
    }

    let stats = match state.storage_stats(Some(auth.user.id)).await {
        Ok(s) => s,
        Err(_) => return lsky_err(StatusCode::INTERNAL_SERVER_ERROR, "failed to load profile"),
    };
    let album_num = state
        .repos
        .albums
        .list_for_owner(auth.user.id, Pagination::new(1, 0))
        .await
        .map(|p| p.total.max(0) as u64)
        .unwrap_or(0);
    let size_kb = (stats.physical_bytes.max(0) as f64) / 1024.0;

    lsky_ok(
        "success",
        json!({
            "username": auth.user.username,
            "name": auth.user.username,
            "avatar": "",
            "email": auth.user.email,
            "capacity": 0.0,
            "size": size_kb,
            "image_num": stats.active_images.max(0) as u64,
            "album_num": album_num,
            "url": state.config.server.public_base_url,
            "registered_ip": "",
        }),
    )
}

/// `POST /compat/lsky/api/v1/upload`
pub async fn upload(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    multipart: Multipart,
) -> Response {
    upload_with_instance(state, headers, ext, multipart, "/compat/lsky/api/v1/upload").await
}

/// `POST /api/v1/upload` when `mount_at_root = "lsky-v1"`.
pub async fn upload_root(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    multipart: Multipart,
) -> Response {
    upload_with_instance(state, headers, ext, multipart, "/api/v1/upload").await
}

async fn upload_with_instance(
    state: AppState,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    multipart: Multipart,
    instance: &str,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    match execute_upload_compat(&state, &headers, &client_ip, multipart, instance, &trace_id, true)
        .await
    {
        Ok(data) => {
            let md_alt = data.filename.replace(['[', ']', '\r', '\n'], "");
            let ext_str = mime_to_extension(&data.mime).unwrap_or("bin");
            let size_kb = (data.size as f64) / 1024.0;
            lsky_ok(
                "上传成功",
                json!({
                    "key": data.id.as_str(),
                    "name": data.filename,
                    "pathname": data.id.as_str(),
                    "origin_name": data.filename,
                    "size": size_kb,
                    "mimetype": data.mime,
                    "extension": ext_str,
                    "md5": "",
                    "sha1": "",
                    "sha256": data.sha256,
                    "blake3": data.blake3,
                    "links": {
                        "url": data.links.url,
                        "html": data.links.html,
                        "bbcode": data.links.bbcode,
                        "markdown": data.links.markdown,
                        "markdown_with_link": format!("[![{md_alt}]({})]({})", data.thumbnail_url, data.url),
                        "thumbnail_url": data.thumbnail_url,
                    }
                }),
            )
        }
        Err(err) => {
            let status = StatusCode::from_u16(err.code.http_status())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            lsky_err(status, err.detail)
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct LskyListQuery {
    pub page: Option<u32>,
    pub per_page: Option<u32>,
    pub album_id: Option<ShortId>,
    pub q: Option<String>,
    pub keyword: Option<String>,
}

/// `GET /compat/lsky/api/v1/images`
pub async fn list_images(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Query(query): Query<LskyListQuery>,
) -> Response {
    list_images_with_prefix(state, headers, ext, query, COMPAT_PREFIX).await
}

/// `GET /api/v1/images` when `mount_at_root = "lsky-v1"`.
pub async fn list_images_root(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Query(query): Query<LskyListQuery>,
) -> Response {
    list_images_with_prefix(state, headers, ext, query, ROOT_PREFIX).await
}

async fn list_images_with_prefix(
    state: AppState,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    query: LskyListQuery,
    prefix: &str,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/{prefix}/images");
    let auth = match require_auth(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => {
            let status = StatusCode::from_u16(err.code.http_status())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return lsky_err(status, err.detail);
        }
    };
    if let Err(err) = auth.require_permission(Permission::Read) {
        let status = StatusCode::from_u16(err.code().http_status()).unwrap_or(StatusCode::FORBIDDEN);
        return lsky_err(status, err.public_detail());
    }

    let album_db_id = match query.album_id {
        Some(ref sid) => {
            let alb = match state.repos.albums.find_by_short_id(sid.as_str()).await {
                Ok(Some(a)) => a,
                Ok(None) => return lsky_err(StatusCode::NOT_FOUND, "album not found"),
                Err(_) => return lsky_err(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
            };
            if !auth.is_admin() && alb.owner_id != auth.user.id {
                return lsky_err(StatusCode::NOT_FOUND, "album not found");
            }
            Some(alb.id)
        }
        None => None,
    };

    let page_num = query.page.unwrap_or(1).max(1);
    let per_page = query.per_page.unwrap_or(40).clamp(1, 100);
    let offset = (u64::from(page_num - 1) * u64::from(per_page)) as i64;
    let search = query
        .q
        .or(query.keyword)
        .filter(|s| !s.trim().is_empty());

    let filter = ImageFilter {
        owner_id: Some(auth.user.id),
        album_id: album_db_id,
        filename_contains: search,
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
        Err(_) => return lsky_err(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    };

    let base = &state.config.server.public_base_url;
    let strategies = state.cached_strategies();
    let mut rows = Vec::with_capacity(page.items.len());
    for item in &page.items {
        let strat = strategies.get(&item.object.strategy_id);
        let url = match image_primary_url(base, strat, item) {
            Ok(u) => u,
            Err(_) => return lsky_err(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
        };
        let thumb_url = match image_variant_url(base, item.image.short_id.as_str(), "thumb") {
            Ok(u) => u,
            Err(_) => return lsky_err(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
        };
        let filename = &item.image.original_filename;
        let md_alt = filename.replace(['[', ']', '\r', '\n'], "");
        let ext_str = mime_to_extension(&item.object.mime).unwrap_or("bin");
        let links = crate::urls::build_image_links(&url, filename);
        rows.push(json!({
            "key": item.image.short_id.as_str(),
            "name": filename,
            "origin_name": filename,
            "pathname": item.image.short_id.as_str(),
            "size": (item.object.size_bytes.max(0) as f64) / 1024.0,
            "width": item.object.width.unwrap_or(0).max(0),
            "height": item.object.height.unwrap_or(0).max(0),
            "mimetype": item.object.mime,
            "extension": ext_str,
            "date": format_datetime_utc(item.image.created_at),
            "human_date": format_timestamp_rfc3339(item.image.created_at),
            "links": {
                "url": links.url,
                "html": links.html,
                "bbcode": links.bbcode,
                "markdown": links.markdown,
                "markdown_with_link": format!("[![{md_alt}]({thumb_url})]({url})"),
                "thumbnail_url": thumb_url,
                "delete_url": "",
            }
        }));
    }

    let total = page.total.max(0) as u64;
    let last_page = if total == 0 {
        1
    } else {
        total.div_ceil(u64::from(per_page)) as u32
    };
    let page_url = |p: u32| -> String {
        join_public_url(base, &format!("/{prefix}/images?page={p}"))
            .unwrap_or_else(|_| format!("/{prefix}/images?page={p}"))
    };
    let (from, to) = if rows.is_empty() {
        (Value::Null, Value::Null)
    } else {
        let start = offset as u64 + 1;
        let end = offset as u64 + rows.len() as u64;
        (json!(start), json!(end))
    };
    let next_page_url = if page_num < last_page {
        json!(page_url(page_num + 1))
    } else {
        Value::Null
    };
    let prev_page_url = if page_num > 1 {
        json!(page_url(page_num - 1))
    } else {
        Value::Null
    };

    lsky_ok(
        "success",
        json!({
            "current_page": page_num,
            "data": rows,
            "first_page_url": page_url(1),
            "from": from,
            "last_page": last_page,
            "last_page_url": page_url(last_page),
            "next_page_url": next_page_url,
            "per_page": per_page,
            "prev_page_url": prev_page_url,
            "to": to,
            "total": total,
        }),
    )
}

/// `DELETE .../api/v1/images/{key}`
pub async fn delete_image(
    State(state): State<AppState>,
    Path(raw_key): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/{COMPAT_PREFIX}/images/{raw_key}");
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => {
            let status = StatusCode::from_u16(err.code.http_status())
                .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
            return lsky_err(status, err.detail);
        }
    };
    if let Err(err) = auth.require_permission(Permission::Delete) {
        let status = StatusCode::from_u16(err.code().http_status()).unwrap_or(StatusCode::FORBIDDEN);
        return lsky_err(status, err.public_detail());
    }

    let Ok(short_id) = ShortId::parse(&raw_key) else {
        return lsky_err(StatusCode::NOT_FOUND, "image not found");
    };
    let existing = match state.repos.images.find_by_short_id(short_id.as_str()).await {
        Ok(Some(img)) => img,
        Ok(None) => return lsky_err(StatusCode::NOT_FOUND, "image not found"),
        Err(_) => return lsky_err(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    };
    if !auth.is_admin() && existing.owner_id != Some(auth.user.id) {
        return lsky_err(StatusCode::NOT_FOUND, "image not found");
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
                    json!({ "object_marked_deleting": object_marked_deleting, "source": "compat_lsky" }),
                )
                .await;
            lsky_ok("删除成功", Value::Null)
        }
        Ok(DeleteImageOutcome::NotFoundOrInvalidState) => {
            lsky_err(StatusCode::NOT_FOUND, "image not found")
        }
        Err(CoreError::NotFound(_)) => lsky_err(StatusCode::NOT_FOUND, "image not found"),
        Err(_) => lsky_err(StatusCode::INTERNAL_SERVER_ERROR, "internal error"),
    }
}
