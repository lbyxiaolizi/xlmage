//! Media delivery gateway (`GET/HEAD /r/{short_id}` and `/r/{short_id}/{variant}`).
//!
//! Enforces unified read authorization (`authorize_image_read`), real DB MIME `Content-Type`,
//! SVG `attachment` + `sandbox` CSP, private `no-store` caching, `ETag`/`If-None-Match`,
//! RFC 9110 §13.1.5 `If-Range`, zero-DB/zero-auth public cache fast-paths, coalesced hot RAM
//! cache for public objects `<= 512 KiB`, `HEAD` zero-IO responses, HTTP `Range` (`206` / `416`),
//! and short-lived presigned redirects for public objects when supported by the backend.

mod access;
mod cache;
mod conditional;
mod range;
mod response;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, Method};
use axum::response::{IntoResponse, Response};
use xlmage_core::{CoreError, now_utc_ms};
use xlmage_shared::{MediaVariant, ShortId};

use crate::error::{AppError, safe_instance_path, trace_id_from_ext};
use crate::state::AppState;

pub use access::{AccessMode, DeliveryMode, MediaRequest};
pub use response::{stream_object_or_variant, stream_object_or_variant_with_head};

/// TTL for short-lived presigned read redirects (seconds, `docs/design.md` 5.3).
pub const PRESIGN_GET_TTL_SECS: u64 = 300;

pub async fn get_original(
    State(state): State<AppState>,
    method: Method,
    Path(raw_short_id): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = safe_instance_path(&format!("/r/{raw_short_id}"));
    serve_image(
        &state,
        &raw_short_id,
        MediaVariant::Orig,
        &headers,
        method == Method::HEAD,
        &instance,
        &trace_id,
    )
    .await
}

pub async fn get_variant(
    State(state): State<AppState>,
    method: Method,
    Path((raw_short_id, raw_variant)): Path<(String, String)>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = safe_instance_path(&format!("/r/{raw_short_id}/{raw_variant}"));
    let variant = match raw_variant.parse::<MediaVariant>() {
        Ok(v) => v,
        Err(_) => {
            return AppError::from_core(
                CoreError::NotFound("unknown media variant".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
    };
    serve_image(
        &state,
        &raw_short_id,
        variant,
        &headers,
        method == Method::HEAD,
        &instance,
        &trace_id,
    )
    .await
}

async fn serve_image(
    state: &AppState,
    raw_short_id: &str,
    variant: MediaVariant,
    headers: &HeaderMap,
    head_only: bool,
    instance: &str,
    trace_id: &str,
) -> Response {
    let short_id = match ShortId::parse(raw_short_id) {
        Ok(id) => id,
        Err(_) => {
            return AppError::from_core(
                CoreError::NotFound("image not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
    };

    let resolved = match access::resolve_gateway_access(state, &short_id, headers, now_utc_ms()).await
    {
        Ok(res) => res,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    stream_object_or_variant_with_head(MediaRequest {
        state,
        item: &resolved.item,
        variant,
        headers,
        access: resolved.access,
        delivery: DeliveryMode::AllowPresign,
        head_only,
        instance,
        trace_id,
    })
    .await
}
