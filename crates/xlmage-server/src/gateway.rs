//! Media delivery gateway (`GET/HEAD /r/{short_id}` and `/r/{short_id}/{variant}`).
//!
//! Enforces unified read authorization (`authorize_image_read`), real DB MIME `Content-Type`,
//! SVG `attachment` + `sandbox` CSP, private `no-store` caching, `ETag`/`If-None-Match`,
//! zero-DB/zero-auth public cache fast-paths, hot RAM cache for public objects `<= 512 KiB`,
//! `HEAD` zero-IO responses, HTTP `Range` (`206 Partial Content` / `416`), and short-lived
//! presigned redirects for public objects when supported by the backend.

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_core::Stream;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use moka::future::Cache;
use xlmage_core::{CoreError, ImageWithObject, now_utc_ms};
use xlmage_shared::{ImageState, ImageVisibility, MediaVariant, ShortId, VariantKey, is_svg_mime};

use crate::auth::resolve_optional_auth;
use crate::error::{AppError, safe_instance_path, trace_id_from_ext};
use crate::state::{AppState, CacheBundle, MEDIA_RAM_CACHE_MAX_BYTES};
use crate::static_assets::matches_if_none_match;
use crate::urls::{apply_media_response_headers, authorize_image_read, load_image_with_object};

/// TTL for short-lived presigned read redirects (seconds, `docs/design.md` 5.3).
pub const PRESIGN_GET_TTL_SECS: u64 = 300;

/// Adapts `xlmage_core::ByteStream` to an `axum::body::Body` stream.
struct CoreByteStreamAdapter {
    inner: xlmage_core::ByteStream,
}

impl Stream for CoreByteStreamAdapter {
    type Item = Result<Bytes, std::io::Error>;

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

    let now_ms = now_utc_ms();

    // Fast-path: active, unexpired public images in memory skip auth resolution & DB lookup.
    let cached_public = state
        .caches
        .public_meta
        .get(short_id.as_str())
        .await
        .filter(|it| {
            it.image.state == ImageState::Active
                && it.image.visibility == ImageVisibility::Public
                && it.image.expires_at.is_none_or(|exp| exp > now_ms)
        });

    let (item, is_private) = if let Some(it) = cached_public {
        (it, false)
    } else {
        // Browsers may carry a stale session cookie when viewing a public image in <img>;
        // treat invalid auth on read-gateway as anonymous so public assets stay readable,
        // while private images still fail closed (404).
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

        if let Err(err) = authorize_image_read(&item, auth.as_ref(), now_ms) {
            return AppError::from_core(err, instance, trace_id).into_response();
        }

        let priv_flag = item.image.visibility != ImageVisibility::Public;
        (item, priv_flag)
    };

    stream_object_or_variant_with_head(
        state,
        &item,
        variant,
        headers,
        is_private,
        true,
        head_only,
        instance,
        trace_id,
    )
    .await
}

/// Backward-compatible wrapper defaulting `head_only` to `false`.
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
    stream_object_or_variant_with_head(
        state,
        item,
        variant,
        headers,
        is_private_or_share,
        allow_presign_redirect,
        false,
        instance,
        trace_id,
    )
    .await
}

/// Resolves target object key (or falls back to original when variant isn't ready yet),
/// consults `variant_meta` cache, short-circuits `304` and `HEAD`, optionally redirects
/// via presigned URLs, serves hot small public objects from RAM `media_bytes`, and supports
/// single-range HTTP `206 Partial Content` / `416`.
#[allow(clippy::too_many_arguments)]
pub async fn stream_object_or_variant_with_head(
    state: &AppState,
    item: &ImageWithObject,
    variant: MediaVariant,
    headers: &HeaderMap,
    is_private_or_share: bool,
    allow_presign_redirect: bool,
    head_only: bool,
    instance: &str,
    trace_id: &str,
) -> Response {
    let mut object_key = item.object.object_key.clone();
    let mut mime = item.object.mime.clone();
    let mut etag = format!("\"{}\"", item.object.blake3);
    let mut fallback_no_store = false;
    let mut known_size = u64::try_from(item.object.size_bytes)
        .ok()
        .filter(|&n| n > 0);

    if let Some(variant_key) = variant.to_variant_key() {
        let cached_var = state
            .caches
            .variant_meta
            .get(&(item.object.id, variant_key))
            .await;

        let resolved_variant = match cached_var {
            Some(v) => Some(v),
            None => {
                match state
                    .repos
                    .image_variants
                    .find_by_object_and_key(item.object.id, variant_key)
                    .await
                {
                    Ok(Some(v)) => {
                        state
                            .caches
                            .variant_meta
                            .insert((item.object.id, variant_key), v.clone())
                            .await;
                        Some(v)
                    }
                    Ok(None) => None,
                    Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
                }
            }
        };

        match resolved_variant {
            Some(v) => {
                object_key = v.object_key;
                mime = v.mime;
                known_size = u64::try_from(v.size_bytes).ok().filter(|&n| n > 0);
                etag = format!(
                    "\"{}-{}\"",
                    item.object.blake3,
                    match variant_key {
                        VariantKey::Thumb => "thumb",
                        VariantKey::Medium => "medium",
                    }
                );
            }
            None => {
                // Variant not generated yet (or skipped for SVG/AVIF): serve original with no-store
                // so clients never see a broken 404 image while background worker runs.
                fallback_no_store = true;
            }
        }
    }

    // Handle ETag / If-None-Match conditional GET before any storage/presign/DB work.
    if !fallback_no_store && !is_private_or_share && matches_if_none_match(headers, &etag) {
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

    // Zero-IO HEAD response when object metadata/size is already resolved.
    if head_only {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::OK;
        apply_length_and_range_headers(&mut resp, known_size, None);
        apply_media_response_headers(&mut resp, &mime, &etag, is_private_or_share, fallback_no_store);
        return resp;
    }

    // Security invariant: ONLY public, non-fallback, non-private, non-share objects <= 512 KiB
    // may ever enter or be served from the in-memory byte cache.
    let ram_cache_eligible = !is_private_or_share
        && !fallback_no_store
        && known_size.is_some_and(|n| n <= MEDIA_RAM_CACHE_MAX_BYTES);

    // Handle HTTP byte Range requests when total object size is known.
    if let Some(total) = known_size {
        match parse_single_byte_range(headers, total) {
            RangeParse::Unsatisfiable => return range_not_satisfiable_response(total),
            RangeParse::Single { start, end } => {
                let len = end - start + 1;
                if ram_cache_eligible {
                    match load_or_populate_ram_cache(
                        &state.caches.media_bytes,
                        backend.as_ref(),
                        item.object.strategy_id,
                        &object_key,
                        Some(total),
                    )
                    .await
                    {
                        Ok(Some(full)) => {
                            let s = start as usize;
                            let e = end as usize;
                            if e < full.len() && s <= e {
                                let slice = full.slice(s..=e);
                                let mut resp = Response::new(Body::from(slice));
                                *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
                                apply_length_and_range_headers(
                                    &mut resp,
                                    Some(len),
                                    Some((start, end, total)),
                                );
                                apply_media_response_headers(
                                    &mut resp,
                                    &mime,
                                    &etag,
                                    is_private_or_share,
                                    fallback_no_store,
                                );
                                return resp;
                            }
                        }
                        Ok(None) => {}
                        Err(err) => {
                            return AppError::from_core(err, instance, trace_id).into_response();
                        }
                    }
                }

                let stream = match backend.get_range_stream(&object_key, start, end).await {
                    Ok(s) => s,
                    Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
                };
                let mut resp = Response::new(Body::from_stream(CoreByteStreamAdapter { inner: stream }));
                *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
                apply_length_and_range_headers(&mut resp, Some(len), Some((start, end, total)));
                apply_media_response_headers(
                    &mut resp,
                    &mime,
                    &etag,
                    is_private_or_share,
                    fallback_no_store,
                );
                return resp;
            }
            RangeParse::None | RangeParse::Ignore => {}
        }
    }

    if ram_cache_eligible {
        match load_or_populate_ram_cache(
            &state.caches.media_bytes,
            backend.as_ref(),
            item.object.strategy_id,
            &object_key,
            known_size,
        )
        .await
        {
            Ok(Some(bytes)) => {
                let mut resp = Response::new(Body::from(bytes.clone()));
                *resp.status_mut() = StatusCode::OK;
                apply_length_and_range_headers(&mut resp, Some(bytes.len() as u64), None);
                apply_media_response_headers(
                    &mut resp,
                    &mime,
                    &etag,
                    is_private_or_share,
                    fallback_no_store,
                );
                return resp;
            }
            Ok(None) => {}
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        }
    }

    let stream = match backend.get_stream(&object_key).await {
        Ok(s) => s,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let mut resp = Response::new(Body::from_stream(CoreByteStreamAdapter { inner: stream }));
    *resp.status_mut() = StatusCode::OK;
    apply_length_and_range_headers(&mut resp, known_size, None);
    apply_media_response_headers(&mut resp, &mime, &etag, is_private_or_share, fallback_no_store);
    resp
}

#[derive(Debug)]
enum RamCacheError {
    TooLarge,
    Backend(CoreError),
}

fn clone_backend_error(err: &CoreError) -> CoreError {
    match err {
        CoreError::NotFound(msg) => CoreError::NotFound(msg.clone()),
        CoreError::Expired(msg) => CoreError::Expired(msg.clone()),
        CoreError::Forbidden(msg) => CoreError::Forbidden(msg.clone()),
        CoreError::Unauthorized(msg) => CoreError::Unauthorized(msg.clone()),
        CoreError::Storage(msg) => CoreError::Storage(msg.clone()),
        CoreError::ServiceUnavailable(msg) => CoreError::ServiceUnavailable(msg.clone()),
        other => CoreError::Shared(other.code()),
    }
}

/// Fetches an object into the RAM cache using `moka::future::Cache::try_get_with` so
/// concurrent cold misses on the same `(strategy_id, object_key)` share one backend fetch.
///
/// Never caches errors or payloads exceeding `MEDIA_RAM_CACHE_MAX_BYTES`; returns `Ok(None)`
/// when the stream exceeds `MEDIA_RAM_CACHE_MAX_BYTES` so callers can stream directly.
async fn load_or_populate_ram_cache(
    cache: &Cache<String, Bytes>,
    backend: &dyn xlmage_core::StorageBackend,
    strategy_id: i64,
    object_key: &str,
    known_size: Option<u64>,
) -> Result<Option<Bytes>, CoreError> {
    let key = CacheBundle::media_bytes_key(strategy_id, object_key);
    let result = cache
        .try_get_with(key, async {
            let mut stream = backend
                .get_stream(object_key)
                .await
                .map_err(RamCacheError::Backend)?;
            let cap = known_size.unwrap_or(16 * 1024).min(MEDIA_RAM_CACHE_MAX_BYTES) as usize;
            let mut buf = Vec::with_capacity(cap);
            while let Some(chunk) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
                let chunk = chunk.map_err(RamCacheError::Backend)?;
                let next_len = (buf.len() as u64).saturating_add(chunk.len() as u64);
                if next_len > MEDIA_RAM_CACHE_MAX_BYTES {
                    return Err(RamCacheError::TooLarge);
                }
                buf.extend_from_slice(&chunk);
            }
            Ok::<Bytes, RamCacheError>(Bytes::from(buf))
        })
        .await;

    match result {
        Ok(bytes) => Ok(Some(bytes)),
        Err(arc_err) => match Arc::try_unwrap(arc_err) {
            Ok(RamCacheError::TooLarge) => Ok(None),
            Ok(RamCacheError::Backend(err)) => Err(err),
            Err(shared) => match shared.as_ref() {
                RamCacheError::TooLarge => Ok(None),
                RamCacheError::Backend(err) => Err(clone_backend_error(err)),
            },
        },
    }
}

fn apply_length_and_range_headers(
    resp: &mut Response,
    content_length: Option<u64>,
    content_range: Option<(u64, u64, u64)>,
) {
    let headers = resp.headers_mut();
    if content_length.is_some() || content_range.is_some() {
        headers.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    }
    if let Some(len) = content_length
        && let Ok(val) = HeaderValue::from_str(&len.to_string())
    {
        headers.insert(header::CONTENT_LENGTH, val);
    }
    if let Some((start, end, total)) = content_range
        && let Ok(val) = HeaderValue::from_str(&format!("bytes {start}-{end}/{total}"))
    {
        headers.insert(header::CONTENT_RANGE, val);
    }
}

fn range_not_satisfiable_response(total: u64) -> Response {
    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::RANGE_NOT_SATISFIABLE;
    resp.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(val) = HeaderValue::from_str(&format!("bytes */{total}")) {
        resp.headers_mut().insert(header::CONTENT_RANGE, val);
    }
    resp
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RangeParse {
    None,
    Ignore,
    Unsatisfiable,
    Single { start: u64, end: u64 },
}

fn parse_single_byte_range(headers: &HeaderMap, total: u64) -> RangeParse {
    let mut range_headers = headers.get_all(header::RANGE).iter();
    let Some(first) = range_headers.next() else {
        return RangeParse::None;
    };
    if range_headers.next().is_some() {
        return RangeParse::Ignore;
    }
    let Ok(raw) = first.to_str() else {
        return RangeParse::Unsatisfiable;
    };
    let trimmed = raw.trim();
    let Some((unit, spec)) = trimmed.split_once('=') else {
        return RangeParse::Ignore;
    };
    if !unit.trim().eq_ignore_ascii_case("bytes") {
        return RangeParse::Ignore;
    }
    let spec = spec.trim();
    if spec.contains(',') {
        // Multi-part byte ranges are not required; serve full 200 per RFC 9110.
        return RangeParse::Ignore;
    }
    let Some((start_s, end_s)) = spec.split_once('-') else {
        return RangeParse::Unsatisfiable;
    };
    if total == 0 {
        return RangeParse::Unsatisfiable;
    }
    let start_s = start_s.trim();
    let end_s = end_s.trim();
    if start_s.is_empty() {
        let Ok(suffix) = end_s.parse::<u64>() else {
            return RangeParse::Unsatisfiable;
        };
        if suffix == 0 {
            return RangeParse::Unsatisfiable;
        }
        let start = total.saturating_sub(suffix);
        return RangeParse::Single {
            start,
            end: total - 1,
        };
    }
    let Ok(start) = start_s.parse::<u64>() else {
        return RangeParse::Unsatisfiable;
    };
    if start >= total {
        return RangeParse::Unsatisfiable;
    }
    if end_s.is_empty() {
        return RangeParse::Single {
            start,
            end: total - 1,
        };
    }
    let Ok(raw_end) = end_s.parse::<u64>() else {
        return RangeParse::Unsatisfiable;
    };
    if raw_end < start {
        return RangeParse::Unsatisfiable;
    }
    RangeParse::Single {
        start,
        end: raw_end.min(total - 1),
    }
}

#[cfg(test)]
mod tests {
    use super::{RangeParse, parse_single_byte_range};
    use axum::http::{HeaderMap, HeaderValue, header};

    #[test]
    fn parse_single_byte_range_handles_valid_suffix_and_unsatisfiable() {
        let h_none = HeaderMap::new();
        assert_eq!(parse_single_byte_range(&h_none, 100), RangeParse::None);

        let mut h = HeaderMap::new();
        h.insert(header::RANGE, HeaderValue::from_static("bytes=0-9"));
        assert_eq!(
            parse_single_byte_range(&h, 100),
            RangeParse::Single { start: 0, end: 9 }
        );

        h.insert(header::RANGE, HeaderValue::from_static("bytes=80-999"));
        assert_eq!(
            parse_single_byte_range(&h, 100),
            RangeParse::Single { start: 80, end: 99 }
        );

        h.insert(header::RANGE, HeaderValue::from_static("bytes=50-"));
        assert_eq!(
            parse_single_byte_range(&h, 100),
            RangeParse::Single { start: 50, end: 99 }
        );

        h.insert(header::RANGE, HeaderValue::from_static("bytes=-16"));
        assert_eq!(
            parse_single_byte_range(&h, 100),
            RangeParse::Single { start: 84, end: 99 }
        );

        h.insert(header::RANGE, HeaderValue::from_static("bytes=100-105"));
        assert_eq!(parse_single_byte_range(&h, 100), RangeParse::Unsatisfiable);

        h.insert(header::RANGE, HeaderValue::from_static("bytes=20-10"));
        assert_eq!(parse_single_byte_range(&h, 100), RangeParse::Unsatisfiable);

        h.insert(header::RANGE, HeaderValue::from_static("bytes=0-1, 4-5"));
        assert_eq!(parse_single_byte_range(&h, 100), RangeParse::Ignore);
    }
}
