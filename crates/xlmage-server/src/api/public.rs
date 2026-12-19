//! Anonymous public gallery API (`GET /api/v1/public/images`).
//!
//! Strictly gated by `SystemSettings.allow_public_gallery`, rate-limited per client IP,
//! filters `public` + `active` + unexpired rows in SQL with defense-in-depth re-checks
//! in Rust, and emits sanitized [`PublicImageDto`] items only.

use std::collections::HashMap;
use std::str::FromStr;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderValue, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use xlmage_core::{
    CoreError, ImageFilter, Pagination, RateLimitDecision, RateLimitQuota, now_utc_ms,
};
use xlmage_shared::{ApiResponse, ImageSort, ImageState, ImageVisibility, PageResponse};

use crate::error::{AppError, trace_id_from_ext};
use crate::middleware::ClientIp;
use crate::state::AppState;
use crate::urls::to_public_image_dto;

const DEFAULT_PUBLIC_PAGE_SIZE: u32 = 24;
const MAX_PUBLIC_PAGE_SIZE: u32 = 60;
const MAX_PUBLIC_QUERY_CHARS: usize = 100;

/// Flat query DTO for `GET /api/v1/public/images` (never uses `#[serde(flatten)]`).
#[derive(Debug, Default, Deserialize)]
pub struct PublicImagesQuery {
    pub page: Option<u32>,
    pub page_size: Option<u32>,
    pub q: Option<String>,
    pub mime: Option<String>,
    pub sort: Option<String>,
}

fn parse_mime_filter(raw: &str) -> Result<(Option<String>, bool), CoreError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "" | "all" => Ok((None, false)),
        "animated" => Ok((None, true)),
        "jpeg" | "jpg" | "image/jpeg" => Ok((Some("image/jpeg".to_string()), false)),
        "png" | "image/png" => Ok((Some("image/png".to_string()), false)),
        "gif" | "image/gif" => Ok((Some("image/gif".to_string()), false)),
        "webp" | "image/webp" => Ok((Some("image/webp".to_string()), false)),
        "avif" | "image/avif" => Ok((Some("image/avif".to_string()), false)),
        "svg" | "image/svg+xml" => Ok((Some("image/svg+xml".to_string()), false)),
        other => Err(CoreError::InvalidRequest(format!(
            "unsupported mime filter '{other}'"
        ))),
    }
}

/// `GET /api/v1/public/images` — paginated, searchable, filterable public gallery.
pub async fn list_public_images(
    State(state): State<AppState>,
    Query(query): Query<PublicImagesQuery>,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/public/images";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let settings = match state.system_settings().await {
        Ok(s) => s,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    if !settings.allow_public_gallery {
        return AppError::from_core(
            CoreError::Forbidden("public gallery is disabled".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let rl_key = format!("public_gallery:{client_ip}");
    let quota = RateLimitQuota {
        per_minute: 120,
        per_hour: 1_200,
        per_day: 10_000,
    };
    if let RateLimitDecision::Limited {
        retry_after_secs, ..
    } = state.rate_limiter.check(&rl_key, quota)
    {
        return AppError::rate_limited(retry_after_secs, instance, trace_id).into_response();
    }

    let page_num = query.page.unwrap_or(1).max(1);
    let page_size = query
        .page_size
        .unwrap_or(DEFAULT_PUBLIC_PAGE_SIZE)
        .clamp(1, MAX_PUBLIC_PAGE_SIZE);
    let offset = (u64::from(page_num - 1) * u64::from(page_size)) as i64;

    let filename_contains = match query.q.as_deref().map(str::trim) {
        Some("") | None => None,
        Some(q) => {
            if q.chars().count() > MAX_PUBLIC_QUERY_CHARS {
                return AppError::from_core(
                    CoreError::InvalidRequest("query 'q' must be at most 100 characters".to_string()),
                    instance,
                    trace_id,
                )
                .into_response();
            }
            Some(q.to_string())
        }
    };

    let (mime_eq, animated_only) = match query.mime.as_deref() {
        Some(raw) => match parse_mime_filter(raw) {
            Ok(parsed) => parsed,
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        },
        None => (None, false),
    };

    let sort = match query.sort.as_deref().map(str::trim) {
        Some("") | None => ImageSort::Newest,
        Some(raw) => match ImageSort::from_str(&raw.to_ascii_lowercase()) {
            Ok(s) => s,
            Err(()) => {
                return AppError::from_core(
                    CoreError::InvalidRequest(format!("unsupported sort order '{raw}'")),
                    instance,
                    trace_id,
                )
                .into_response();
            }
        },
    };

    let now_ms = now_utc_ms();
    let filter = ImageFilter {
        visibility: Some(ImageVisibility::Public),
        state: Some(ImageState::Active),
        exclude_deleted: true,
        unexpired_at_ms: Some(now_ms),
        filename_contains,
        mime_eq,
        animated_only,
        sort,
        ..ImageFilter::default()
    };

    let page = match state
        .repos
        .images
        .list(&filter, Pagination::new(i64::from(page_size), offset))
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
    let strat_map: HashMap<i64, _> = strategies.iter().map(|s| (s.id, s)).collect();

    // Defense-in-depth: re-verify public + active + unexpired strictly in Rust.
    let mut items = Vec::with_capacity(page.items.len());
    for it in page.items {
        if it.image.visibility != ImageVisibility::Public
            || it.image.state != ImageState::Active
            || it.image.expires_at.is_some_and(|exp| exp <= now_ms)
        {
            continue;
        }
        match to_public_image_dto(
            &state.config.server.public_base_url,
            strat_map.get(&it.object.strategy_id).copied(),
            &it,
        ) {
            Ok(dto) => items.push(dto),
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        }
    }

    let mut resp = Json(ApiResponse::ok(
        "ok",
        PageResponse::new(items, page.total.max(0) as u64, page_num, page_size),
    ))
    .into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    resp
}
