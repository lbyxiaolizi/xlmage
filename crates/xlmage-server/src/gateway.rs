//! Media delivery gateway (`GET /r/{short_id}` and `GET /r/{short_id}/{variant}`).
//!
//! Enforces unified read authorization (`authorize_image_read`), real DB MIME `Content-Type`,
//! SVG `attachment` + `sandbox` CSP, private `no-store` caching, `ETag`/`If-None-Match`,
//! and short-lived presigned redirects for public objects when supported by the backend.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_core::Stream;
use std::pin::Pin;
use std::task::{Context, Poll};
use xlmage_core::{CoreError, ImageWithObject, now_utc_ms};
use xlmage_shared::{ImageVisibility, MediaVariant, ShortId, VariantKey, is_svg_mime};

use crate::auth::resolve_optional_auth;
use crate::error::{AppError, safe_instance_path, trace_id_from_ext};
use crate::state::AppState;
use crate::urls::{apply_media_response_headers, authorize_image_read, load_image_with_object};

/// TTL for short-lived presigned read redirects (seconds, `docs/design.md` 5.3).
pub const PRESIGN_GET_TTL_SECS: u64 = 300;

/// Adapts `xlmage_core::ByteStream` to an `axum::body::Body` stream.
struct CoreByteStreamAdapter {
    inner: xlmage_core::ByteStream,
}

impl Stream for CoreByteStreamAdapter {
    type Item = Result<bytes::Bytes, std::io::Error>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        match self.get_mut().inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(bytes))) => Poll::Ready(Some(Ok(bytes))),
            Poll::Ready(Some(Err(err))) => {
                tracing::warn!(error = %err, "error streaming object bytes to client");
                Poll::Ready(Some(Err(std::io::Error::other("storage stream error"))))
            }
            Poll::Ready(None) => Poll::Ready(None),
            Poll::Pending => Poll::Pending,
        }
    }
}

pub async fn get_original(
    State(state): State<AppState>,
    Path(raw_short_id): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = safe_instance_path(&format!("/r/{raw_short_id}"));
    serve_image(&state, &raw_short_id, MediaVariant::Orig, &headers, &instance, &trace_id).await
}

pub async fn get_variant(
    State(state): State<AppState>,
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
    serve_image(&state, &raw_short_id, variant, &headers, &instance, &trace_id).await
}

async fn serve_image(
    state: &AppState,
    raw_short_id: &str,
    variant: MediaVariant,
    headers: &HeaderMap,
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

    // Optional auth: if the user presents an invalid cookie/token on a public image, ignore
    // invalid creds only? NO — wait: browsers might carry a stale session cookie when viewing
    // a public image in <img>! So treat invalid auth on read-gateway as anonymous (None) so
    // stale cookies never break public image viewing, while private images still fail closed (404)!
    let auth = resolve_optional_auth(state, headers).await.unwrap_or_default();

    let item = match load_image_with_object(state, short_id.as_str()).await {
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

    let is_private = item.image.visibility != ImageVisibility::Public;
    stream_object_or_variant(state, &item, variant, headers, is_private, true, instance, trace_id)
        .await
}

/// Resolves the target object key (or falls back to original when variant isn't ready yet),
/// checks `ETag` / `If-None-Match`, optionally redirects to short-lived presigned URL for
/// public non-SVG objects, or streams directly from OpenDAL.
#[allow(clippy::too_many_arguments)]
pub async fn stream_object_or_variant(
    state: &AppState,
    item: &ImageWithObject,
    variant: MediaVariant,
    headers: &HeaderMap,
    is_private_or_share: bool,
    allow_presign_redirect: bool,
    instance: &str,
    trace_id: &str,
) -> Response {
    let mut object_key = item.object.object_key.clone();
    let mut mime = item.object.mime.clone();
    let mut etag = format!("\"{}\"", item.object.blake3);
    let mut fallback_no_store = false;

    if let Some(variant_key) = variant.to_variant_key() {
        match state
            .repos
            .image_variants
            .find_by_object_and_key(item.object.id, variant_key)
            .await
        {
            Ok(Some(v)) => {
                object_key = v.object_key;
                mime = v.mime;
                etag = format!(
                    "\"{}-{}\"",
                    item.object.blake3,
                    match variant_key {
                        VariantKey::Thumb => "thumb",
                        VariantKey::Medium => "medium",
                    }
                );
            }
            Ok(None) => {
                // Variant not generated yet (or skipped for SVG/AVIF): serve original with no-store
                // so clients never see a broken 404 image while background worker runs.
                fallback_no_store = true;
            }
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        }
    }

    // Handle ETag / If-None-Match conditional GET cleanly.
    if !fallback_no_store
        && !is_private_or_share
        && if_none_match_hits(headers, &etag)
    {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        apply_media_response_headers(&mut resp, &mime, &etag, is_private_or_share, false);
        return resp;
    }

    let Some(backend) = state.storage.get(item.object.strategy_id) else {
        return AppError::from_core(
            CoreError::Storage(format!(
                "storage strategy {} not loaded",
                item.object.strategy_id
            )),
            instance,
            trace_id,
        )
        .into_response();
    };

    // For public, non-SVG, ready objects on backends supporting native presign, issue a 307
    // redirect with explicit response Content-Type override. Private/share/SVG images are
    // always proxied so revocation and sandbox/attachment headers are enforced unconditionally.
    if allow_presign_redirect
        && !is_private_or_share
        && !fallback_no_store
        && !is_svg_mime(&mime)
        && backend.capability().supports_presign_get
    {
        match backend
            .presign_get(&object_key, PRESIGN_GET_TTL_SECS, Some(&mime))
            .await
        {
            Ok(Some(presigned)) => {
                if let Ok(loc) = HeaderValue::from_str(&presigned.url) {
                    let mut resp = StatusCode::TEMPORARY_REDIRECT.into_response();
                    resp.headers_mut().insert(header::LOCATION, loc);
                    resp.headers_mut().insert(
                        header::CACHE_CONTROL,
                        HeaderValue::from_static("private, max-age=60"),
                    );
                    resp.headers_mut().insert(
                        header::X_CONTENT_TYPE_OPTIONS,
                        HeaderValue::from_static("nosniff"),
                    );
                    return resp;
                }
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    strategy_id = item.object.strategy_id,
                    error = %err,
                    "presign_get failed, falling back to proxy stream"
                );
            }
        }
    }

    let stream = match backend.get_stream(&object_key).await {
        Ok(s) => s,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let mut resp = Response::new(Body::from_stream(CoreByteStreamAdapter { inner: stream }));
    *resp.status_mut() = StatusCode::OK;
    apply_media_response_headers(&mut resp, &mime, &etag, is_private_or_share, fallback_no_store);
    resp
}

fn if_none_match_hits(headers: &HeaderMap, etag: &str) -> bool {
    let Some(val) = headers.get(header::IF_NONE_MATCH).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    val.split(',')
        .map(str::trim)
        .any(|candidate| candidate == "*" || candidate == etag || candidate == etag.trim_matches('"'))
}
