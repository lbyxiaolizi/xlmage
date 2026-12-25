//! Zero-JS Askama SSR public pages (`POST /upload`, `/i/{short_id}`, `/s/{code}`,
//! `/s/{code}/unlock`, `/s/{code}/media/{short_id}[/{variant}]`, `/oembed`, and
//! `GET /api/v1/images/by-token/{token}`).

use askama::Template;
use axum::Form;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Redirect, Response};
use serde::Deserialize;
use url::Url;
use xlmage_core::security::{constant_time_eq, generate_base62, sha256_hex, verify_password};
use xlmage_core::{CoreError, Pagination, RateLimitQuota, now_utc_ms};
use xlmage_shared::{
    ImageState, ImageVisibility, MediaVariant, OEmbedResponse, ShareCode, ShareTargetType,
    ShortId,
};

use crate::auth::{
    build_delete_csrf_cookie, build_share_cookie_header, compute_delete_confirm_csrf,
    resolve_optional_auth, sign_share_cookie_value, verify_share_cookie,
};
use crate::error::{AppError, html_error_response, safe_instance_path, trace_id_from_ext};
use crate::gateway::{AccessMode, DeliveryMode, MediaRequest, stream_object_or_variant_with_head};
use crate::middleware::{ClientIp, apply_ssr_security_headers};
use crate::state::{AppState, SHARE_COOKIE_TTL_MS};
use crate::upload::execute_upload;
use crate::urls::{
    authorize_image_read, build_image_links, image_primary_url, image_variant_url,
    image_viewer_url, load_image_with_object,
};

#[derive(Template)]
#[template(path = "viewer.html")]
pub struct ViewerTemplate {
    pub site_name: String,
    pub title: String,
    pub short_id: String,
    pub image_url: String,
    pub og_image_url: String,
    pub oembed_url: String,
    pub mime: String,
    pub size_label: String,
    pub has_dimensions: bool,
    pub width: u32,
    pub height: u32,
    pub markdown: String,
    pub html_code: String,
    pub bbcode: String,
}

pub struct ShareMediaItem {
    pub short_id: String,
    pub filename: String,
    pub media_url: String,
    pub thumb_url: String,
    pub mime: String,
    pub size_label: String,
}

#[derive(Template)]
#[template(path = "share_album.html")]
pub struct ShareAlbumTemplate {
    pub site_name: String,
    pub title: String,
    pub is_album: bool,
    pub items: Vec<ShareMediaItem>,
}

#[derive(Template)]
#[template(path = "share_password.html")]
pub struct SharePasswordTemplate {
    pub site_name: String,
    pub code: String,
    pub has_error: bool,
    pub error_message: String,
}

#[derive(Template)]
#[template(path = "delete_confirm.html")]
pub struct DeleteConfirmTemplate {
    pub site_name: String,
    pub token: String,
    pub short_id: String,
    pub filename: String,
    pub csrf_token: String,
}

#[derive(Deserialize)]
pub struct OEmbedQuery {
    pub url: String,
}

#[derive(Deserialize)]
pub struct UnlockForm {
    pub password: String,
}

fn format_bytes(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    if b < 1024.0 {
        format!("{} B", bytes.max(0))
    } else if b < 1024.0 * 1024.0 {
        format!("{:.1} KiB", b / 1024.0)
    } else {
        format!("{:.2} MiB", b / (1024.0 * 1024.0))
    }
}

fn render_html_with_cache(status: StatusCode, body: String, cache_control: &'static str) -> Response {
    let mut resp = Response::new(axum::body::Body::from(body));
    *resp.status_mut() = status;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(cache_control));
    apply_ssr_security_headers(&mut resp);
    resp
}

fn render_html(status: StatusCode, body: String, private_no_store: bool) -> Response {
    if private_no_store {
        let mut resp = render_html_with_cache(status, body, "private, no-store");
        resp.headers_mut().insert(
            header::VARY,
            HeaderValue::from_static("Cookie, Authorization"),
        );
        resp
    } else {
        render_html_with_cache(status, body, "public, max-age=60")
    }
}

/// `POST /upload` — zero-JS public guest upload form handler.
///
/// Strictly enforces guest role group (`id = 0`) policy by ignoring cookies, API keys, and
/// override form fields inside `upload::execute_upload`.
pub async fn guest_upload_form(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    multipart: Multipart,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    match execute_upload(&state, &headers, &client_ip, multipart, "/upload", &trace_id, true).await
    {
        Ok(data) => {
            let mut resp = Redirect::to(&format!("/i/{}", data.id)).into_response();
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            resp
        }
        Err(err) => {
            let retry_after = err.retry_after_secs;
            let (status, problem, _) = err.into_problem_details();
            let mut resp = html_error_response(status, &problem.title, &problem.detail, &trace_id);
            if let Some(secs) = retry_after
                && let Ok(val) = HeaderValue::from_str(&secs.to_string())
            {
                resp.headers_mut().insert(header::RETRY_AFTER, val);
            }
            resp
        }
    }
}

/// `GET /i/{short_id}` — zero-JS public viewer with dynamic OG & oEmbed discovery tags.
pub async fn viewer_page(
    State(state): State<AppState>,
    Path(raw_short_id): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let Ok(short_id) = ShortId::parse(&raw_short_id) else {
        return html_error_response(StatusCode::NOT_FOUND, "Not Found", "Image not found.", &trace_id);
    };

    let auth = resolve_optional_auth(&state, &headers).await.ok().flatten();
    let item = match load_image_with_object(&state, short_id.as_str()).await {
        Ok(Some(it)) => it,
        Ok(None) => {
            return html_error_response(StatusCode::NOT_FOUND, "Not Found", "Image not found.", &trace_id);
        }
        Err(_) => {
            return html_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                "Failed to load image.",
                &trace_id,
            );
        }
    };

    if let Err(err) = authorize_image_read(&item, auth.as_ref(), now_utc_ms()) {
        return match err {
            CoreError::Expired(_) => {
                html_error_response(StatusCode::GONE, "Expired", "This image has expired.", &trace_id)
            }
            _ => html_error_response(StatusCode::NOT_FOUND, "Not Found", "Image not found.", &trace_id),
        };
    }

    let settings = state.system_settings().await.unwrap_or_default();
    let strategy = state
        .repos
        .storage_strategies
        .find_by_id(item.object.strategy_id)
        .await
        .ok()
        .flatten();
    let base = &state.config.server.public_base_url;
    let image_url = match image_primary_url(base, strategy.as_ref(), &item) {
        Ok(u) => u,
        Err(_) => {
            return html_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                "Failed to construct image URL.",
                &trace_id,
            );
        }
    };
    let viewer_url = image_viewer_url(base, short_id.as_str()).unwrap_or_default();
    let og_image_url = if item.object.mime == "image/svg+xml" {
        image_url.clone()
    } else {
        image_variant_url(base, short_id.as_str(), "medium").unwrap_or_else(|_| image_url.clone())
    };
    let oembed_url = format!(
        "{base}/oembed?url={}",
        url::form_urlencoded::byte_serialize(viewer_url.as_bytes()).collect::<String>()
    );
    let links = build_image_links(&image_url, &item.image.original_filename);
    let (has_dimensions, width, height) = match (item.object.width, item.object.height) {
        (Some(w), Some(h)) if w > 0 && h > 0 => (true, w as u32, h as u32),
        _ => (false, 0, 0),
    };

    let tpl = ViewerTemplate {
        site_name: settings.site_name,
        title: item.image.original_filename.clone(),
        short_id: short_id.to_string(),
        image_url,
        og_image_url,
        oembed_url,
        mime: item.object.mime.clone(),
        size_label: format_bytes(item.object.size_bytes),
        has_dimensions,
        width,
        height,
        markdown: links.markdown,
        html_code: links.html,
        bbcode: links.bbcode,
    };

    let body = match tpl.render() {
        Ok(b) => b,
        Err(_) => {
            return html_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                "Failed to render page.",
                &trace_id,
            );
        }
    };
    let is_private = item.image.visibility != ImageVisibility::Public;
    render_html(StatusCode::OK, body, is_private)
}

/// `GET /oembed?url=...` — strictly shares `authorize_image_read` with `/i/{short_id}`
/// to prevent `GHSA-63v3-87wv-724j` private metadata disclosure.
pub async fn oembed_endpoint(
    State(state): State<AppState>,
    Query(query): Query<OEmbedQuery>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/oembed";

    let Ok(parsed_target) = Url::parse(query.url.trim()) else {
        return AppError::from_core(
            CoreError::InvalidRequest("invalid oembed url parameter".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    };
    let Ok(parsed_base) = Url::parse(&state.config.server.public_base_url) else {
        return AppError::from_core(
            CoreError::Internal("invalid server public_base_url".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    };
    if parsed_target.origin() != parsed_base.origin() {
        return AppError::from_core(
            CoreError::NotFound("resource not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let path = parsed_target.path();
    let candidate = path
        .strip_prefix("/i/")
        .or_else(|| path.strip_prefix("/r/").map(|r| r.split('/').next().unwrap_or("")))
        .unwrap_or("");
    let Ok(short_id) = ShortId::parse(candidate) else {
        return AppError::from_core(
            CoreError::NotFound("resource not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    };

    let auth = resolve_optional_auth(&state, &headers).await.ok().flatten();
    let item = match load_image_with_object(&state, short_id.as_str()).await {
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

    if let Err(err) = authorize_image_read(&item, auth.as_ref(), now_utc_ms()) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }

    let settings = state.system_settings().await.unwrap_or_default();
    let base = &state.config.server.public_base_url;
    let strategy = state
        .repos
        .storage_strategies
        .find_by_id(item.object.strategy_id)
        .await
        .ok()
        .flatten();
    let url = match image_primary_url(base, strategy.as_ref(), &item) {
        Ok(u) => u,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let thumb_url = image_variant_url(base, short_id.as_str(), "thumb").ok();

    let payload = OEmbedResponse {
        kind: "photo".to_string(),
        version: "1.0".to_string(),
        title: item.image.original_filename.clone(),
        provider_name: settings.site_name,
        provider_url: base.clone(),
        url,
        width: item.object.width.map(|v| v.max(0) as u32),
        height: item.object.height.map(|v| v.max(0) as u32),
        thumbnail_url: thumb_url,
    };

    let body = serde_json::to_vec(&payload).unwrap_or_default();
    let mut resp = Response::new(axum::body::Body::from(body));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json; charset=utf-8"),
    );
    if item.image.visibility != ImageVisibility::Public {
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
    }
    resp
}

/// `GET /s/{code}` — public or password-protected share page (image or album).
pub async fn share_page(
    State(state): State<AppState>,
    Path(raw_code): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let Ok(code) = ShareCode::parse(&raw_code) else {
        return html_error_response(StatusCode::NOT_FOUND, "Not Found", "Share link not found.", &trace_id);
    };
    let now_ms = now_utc_ms();

    let link = match state.repos.share_links.find_by_code(code.as_str()).await {
        Ok(Some(l)) => l,
        Ok(None) => {
            return html_error_response(StatusCode::NOT_FOUND, "Not Found", "Share link not found.", &trace_id);
        }
        Err(_) => {
            return html_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                "Failed to load share link.",
                &trace_id,
            );
        }
    };

    if link.revoked_at.is_some() {
        return html_error_response(StatusCode::NOT_FOUND, "Not Found", "Share link has been revoked.", &trace_id);
    }
    if link.expires_at.is_some_and(|exp| exp <= now_ms) {
        return html_error_response(StatusCode::GONE, "Expired", "Share link has expired.", &trace_id);
    }

    let settings = state.system_settings().await.unwrap_or_default();

    // Never leak target title/filename/thumbnail/dimensions before password unlock!
    if link.password_hash.is_some() && !verify_share_cookie(&state, &headers, code.as_str(), now_ms) {
        let tpl = SharePasswordTemplate {
            site_name: settings.site_name,
            code: code.to_string(),
            has_error: false,
            error_message: String::new(),
        };
        let body = tpl.render().unwrap_or_default();
        return render_html(StatusCode::OK, body, true);
    }

    let (title, is_album, items) = match link.target_type {
        ShareTargetType::Image => {
            let Ok(Some(img)) = state.repos.images.find_by_id(link.target_id).await else {
                return html_error_response(StatusCode::NOT_FOUND, "Not Found", "Shared image not found.", &trace_id);
            };
            let Ok(Some(item)) = state.repos.images.find_with_object_by_short_id(img.short_id.as_str()).await else {
                return html_error_response(StatusCode::NOT_FOUND, "Not Found", "Shared image not found.", &trace_id);
            };
            if item.image.state != ImageState::Active
                || item.image.expires_at.is_some_and(|exp| exp <= now_ms)
            {
                return html_error_response(StatusCode::GONE, "Expired", "Shared image is unavailable.", &trace_id);
            }
            let sid = item.image.short_id.to_string();
            let entry = ShareMediaItem {
                media_url: format!("/s/{code}/media/{sid}"),
                thumb_url: format!("/s/{code}/media/{sid}/thumb"),
                short_id: sid,
                filename: item.image.original_filename,
                mime: item.object.mime,
                size_label: format_bytes(item.object.size_bytes),
            };
            (entry.filename.clone(), false, vec![entry])
        }
        ShareTargetType::Album => {
            let Ok(Some(album)) = state.repos.albums.find_by_id(link.target_id).await else {
                return html_error_response(StatusCode::NOT_FOUND, "Not Found", "Shared album not found.", &trace_id);
            };
            let Ok(page) = state
                .repos
                .albums
                .list_images(album.id, Pagination::new(200, 0))
                .await
            else {
                return html_error_response(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "Internal Server Error",
                    "Failed to list album images.",
                    &trace_id,
                );
            };
            let entries: Vec<ShareMediaItem> = page
                .items
                .into_iter()
                .filter(|it| {
                    it.image.state == ImageState::Active
                        && it.image.expires_at.is_none_or(|exp| exp > now_ms)
                })
                .map(|it| {
                    let sid = it.image.short_id.to_string();
                    ShareMediaItem {
                        media_url: format!("/s/{code}/media/{sid}"),
                        thumb_url: format!("/s/{code}/media/{sid}/thumb"),
                        short_id: sid,
                        filename: it.image.original_filename,
                        mime: it.object.mime,
                        size_label: format_bytes(it.object.size_bytes),
                    }
                })
                .collect();
            (album.name, true, entries)
        }
    };

    let tpl = ShareAlbumTemplate {
        site_name: settings.site_name,
        title,
        is_album,
        items,
    };
    let body = tpl.render().unwrap_or_default();
    render_html(StatusCode::OK, body, true)
}

/// `POST /s/{code}/unlock` — Argon2id password check with strict `IP + code` rate limiting
/// and global Argon2 semaphore bounding.
pub async fn unlock_share(
    State(state): State<AppState>,
    Path(raw_code): Path<String>,
    ext: axum::http::Extensions,
    Form(form): Form<UnlockForm>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());
    let Ok(code) = ShareCode::parse(&raw_code) else {
        return html_error_response(StatusCode::NOT_FOUND, "Not Found", "Share link not found.", &trace_id);
    };

    // Strict per-(IP + code) sliding window rate limit against brute-force & Argon2id DoS.
    let rl_key = format!("share_unlock:{client_ip}:{code}");
    let quota = RateLimitQuota {
        per_minute: 5,
        per_hour: 30,
        per_day: 100,
    };
    if let xlmage_core::RateLimitDecision::Limited { retry_after_secs, .. } =
        state.rate_limiter.check(&rl_key, quota)
    {
        let mut resp = html_error_response(
            StatusCode::TOO_MANY_REQUESTS,
            "Too Many Requests",
            "Too many unlock attempts. Please try again later.",
            &trace_id,
        );
        if let Ok(val) = HeaderValue::from_str(&retry_after_secs.to_string()) {
            resp.headers_mut().insert(header::RETRY_AFTER, val);
        }
        return resp;
    }

    let now_ms = now_utc_ms();
    let link = match state.repos.share_links.find_by_code(code.as_str()).await {
        Ok(Some(l)) => l,
        Ok(None) => {
            return html_error_response(StatusCode::NOT_FOUND, "Not Found", "Share link not found.", &trace_id);
        }
        Err(_) => {
            return html_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                "Failed to load share link.",
                &trace_id,
            );
        }
    };

    if link.revoked_at.is_some() {
        return html_error_response(StatusCode::NOT_FOUND, "Not Found", "Share link has been revoked.", &trace_id);
    }
    if link.expires_at.is_some_and(|exp| exp <= now_ms) {
        return html_error_response(StatusCode::GONE, "Expired", "Share link has expired.", &trace_id);
    }

    let Some(pw_hash) = link.password_hash.clone() else {
        return Redirect::to(&format!("/s/{code}")).into_response();
    };

    let candidate = form.password;
    let verified = state
        .run_argon2(move || verify_password(&candidate, &pw_hash))
        .await;

    match verified {
        Ok(true) => {
            let expires_at_ms = link
                .expires_at
                .map(|exp| exp.min(now_ms.saturating_add(SHARE_COOKIE_TTL_MS)))
                .unwrap_or_else(|| now_ms.saturating_add(SHARE_COOKIE_TTL_MS));
            let max_age_secs = ((expires_at_ms - now_ms) / 1_000).max(1);
            let value = match sign_share_cookie_value(&state, code.as_str(), expires_at_ms) {
                Ok(v) => v,
                Err(_) => {
                    return html_error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Internal Server Error",
                        "Failed to issue share cookie.",
                        &trace_id,
                    );
                }
            };
            let cookie = match build_share_cookie_header(
                code.as_str(),
                &value,
                max_age_secs,
                state.config.security.secure_cookies,
            ) {
                Ok(c) => c,
                Err(_) => {
                    return html_error_response(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "Internal Server Error",
                        "Failed to construct cookie header.",
                        &trace_id,
                    );
                }
            };
            let mut resp = Redirect::to(&format!("/s/{code}")).into_response();
            resp.headers_mut().append(header::SET_COOKIE, cookie);
            resp.headers_mut().insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("private, no-store"),
            );
            resp
        }
        Ok(false) => {
            let settings = state.system_settings().await.unwrap_or_default();
            let tpl = SharePasswordTemplate {
                site_name: settings.site_name,
                code: code.to_string(),
                has_error: true,
                error_message: "Incorrect password.".to_string(),
            };
            render_html(StatusCode::UNAUTHORIZED, tpl.render().unwrap_or_default(), true)
        }
        Err(_) => html_error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Internal Server Error",
            "Password verification failed.",
            &trace_id,
        ),
    }
}

/// `GET /s/{code}/media/{short_id}` — live-validated share media proxy.
pub async fn share_media_original(
    State(state): State<AppState>,
    method: Method,
    Path((raw_code, raw_short_id)): Path<(String, String)>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/s/{raw_code}/media/[REDACTED]");
    serve_share_media(
        &state,
        &raw_code,
        &raw_short_id,
        MediaVariant::Orig,
        &headers,
        method == Method::HEAD,
        &instance,
        &trace_id,
    )
    .await
}

/// `GET /s/{code}/media/{short_id}/{variant}` — live-validated share variant proxy.
pub async fn share_media_variant(
    State(state): State<AppState>,
    method: Method,
    Path((raw_code, raw_short_id, raw_variant)): Path<(String, String, String)>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/s/{raw_code}/media/[REDACTED]");
    let Ok(variant) = raw_variant.parse::<MediaVariant>() else {
        return AppError::from_core(
            CoreError::NotFound("unknown media variant".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    };
    serve_share_media(
        &state,
        &raw_code,
        &raw_short_id,
        variant,
        &headers,
        method == Method::HEAD,
        &instance,
        &trace_id,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn serve_share_media(
    state: &AppState,
    raw_code: &str,
    raw_short_id: &str,
    variant: MediaVariant,
    headers: &HeaderMap,
    head_only: bool,
    instance: &str,
    trace_id: &str,
) -> Response {
    let (Ok(code), Ok(short_id)) = (ShareCode::parse(raw_code), ShortId::parse(raw_short_id)) else {
        return AppError::from_core(
            CoreError::NotFound("resource not found".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    };
    let now_ms = now_utc_ms();

    // Always read share_links fresh so revocation takes effect immediately!
    let link = match state.repos.share_links.find_by_code(code.as_str()).await {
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

    if link.revoked_at.is_some() {
        return AppError::from_core(
            CoreError::NotFound("share link revoked".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    if link.expires_at.is_some_and(|exp| exp <= now_ms) {
        return AppError::from_core(
            CoreError::Expired("share link expired".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    if link.password_hash.is_some() && !verify_share_cookie(state, headers, code.as_str(), now_ms) {
        return AppError::from_core(
            CoreError::Forbidden("share link requires password unlock".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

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

    if item.image.state != ImageState::Active
        || item.image.expires_at.is_some_and(|exp| exp <= now_ms)
    {
        return AppError::from_core(
            CoreError::NotFound("image unavailable".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let authorized = match link.target_type {
        ShareTargetType::Image => item.image.id == link.target_id,
        ShareTargetType::Album => state
            .repos
            .albums
            .list_album_ids_for_image(item.image.id)
            .await
            .map(|ids| ids.contains(&link.target_id))
            .unwrap_or(false),
    };
    if !authorized {
        return AppError::from_core(
            CoreError::NotFound("image not part of share".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    // Always proxy share media (never presign redirect) and force private, no-store.
    stream_object_or_variant_with_head(MediaRequest {
        state,
        item: &item,
        variant,
        headers,
        access: AccessMode::Share,
        delivery: DeliveryMode::Proxy,
        head_only,
        instance,
        trace_id,
    })
    .await
}

/// `GET /api/v1/images/by-token/{token}` — safe confirmation HTML page.
///
/// Security invariant (`docs/design.md` 7.1): NEVER delete data on `GET`!
pub async fn delete_confirm_page(
    State(state): State<AppState>,
    Path(raw_token): Path<String>,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let _safe = safe_instance_path(&format!("/api/v1/images/by-token/{raw_token}"));

    if raw_token.len() < 16 || raw_token.len() > 256 {
        return html_error_response(
            StatusCode::NOT_FOUND,
            "Not Found",
            "Deletion link is invalid or expired.",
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
    if !img.state.can_delete() {
        return html_error_response(
            StatusCode::GONE,
            "Already Deleted",
            "This image has already been deleted.",
            &trace_id,
        );
    }

    let nonce = generate_base62(16).unwrap_or_else(|_| "nonce01234567890".to_string());
    let csrf_token = match compute_delete_confirm_csrf(&state, stored_hash, &nonce) {
        Ok(t) => t,
        Err(_) => {
            return html_error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Internal Server Error",
                "Failed to generate CSRF token.",
                &trace_id,
            );
        }
    };
    let settings = state.system_settings().await.unwrap_or_default();
    let tpl = DeleteConfirmTemplate {
        site_name: settings.site_name,
        token: raw_token,
        short_id: img.short_id.to_string(),
        filename: img.original_filename,
        csrf_token: csrf_token.clone(),
    };
    let mut resp = render_html(StatusCode::OK, tpl.render().unwrap_or_default(), true);
    if let Ok(cookie) = build_delete_csrf_cookie(&csrf_token, state.config.security.secure_cookies) {
        resp.headers_mut().append(header::SET_COOKIE, cookie);
    }
    resp.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    resp
}
