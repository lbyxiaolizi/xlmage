//! Response assembly for full streams, `HEAD`, `304`, `307` presign redirects, RAM cache
//! slices, and HTTP `206 Partial Content` / `416` byte-range responses.

use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use futures_core::Stream;
use xlmage_core::{ByteStream, CoreError, StorageBackend};
use xlmage_shared::{VariantKey, is_svg_mime};

use crate::error::AppError;
use crate::metrics::{CacheMetric, global as metrics_global};
use crate::state::{CachedVariant, MEDIA_RAM_CACHE_MAX_BYTES, unwrap_arc_core_error};
use crate::urls::apply_media_response_headers;

use super::PRESIGN_GET_TTL_SECS;
use super::access::MediaRequest;
use super::cache::load_or_populate_ram_cache;
use super::conditional::{matches_if_none_match, matches_if_range};
use super::range::{
    RangeParse, apply_length_and_range_headers, parse_single_byte_range,
    range_not_satisfiable_response,
};

/// Adapts `xlmage_core::ByteStream` to an `axum::body::Body` stream.
struct CoreByteStreamAdapter {
    inner: ByteStream,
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

const VARIANT_PENDING_NEGATIVE_TTL: Duration = Duration::from_secs(2);

struct ResolvedTarget {
    object_key: String,
    mime: String,
    etag: String,
    known_size: Option<u64>,
    fallback_no_store: bool,
}

async fn resolve_target(req: &MediaRequest<'_>) -> Result<ResolvedTarget, CoreError> {
    let mut target = ResolvedTarget {
        object_key: req.item.object.object_key.clone(),
        mime: req.item.object.mime.clone(),
        etag: format!("\"{}\"", req.item.object.blake3),
        known_size: u64::try_from(req.item.object.size_bytes)
            .ok()
            .filter(|&n| n > 0),
        fallback_no_store: false,
    };

    if let Some(variant_key) = req.variant.to_variant_key() {
        let cache_key = (req.item.object.id, variant_key);
        let cached_var = match req.state.caches.variant_meta.get(&cache_key).await {
            Some(CachedVariant::Ready(v)) => {
                metrics_global().record_cache_lookup(CacheMetric::VariantMeta, true);
                Some(Some(v))
            }
            Some(CachedVariant::Pending(ts)) if ts.elapsed() < VARIANT_PENDING_NEGATIVE_TTL => {
                metrics_global().record_cache_lookup(CacheMetric::VariantMeta, true);
                Some(None)
            }
            Some(CachedVariant::Pending(_)) => {
                req.state.caches.variant_meta.invalidate(&cache_key).await;
                None
            }
            None => None,
        };

        let resolved_variant = match cached_var {
            Some(opt) => opt,
            None => {
                metrics_global().record_cache_lookup(CacheMetric::VariantMeta, false);
                let repos = &req.state.repos;
                let loaded = req
                    .state
                    .caches
                    .variant_meta
                    .try_get_with(cache_key, async {
                        match repos
                            .image_variants
                            .find_by_object_and_key(cache_key.0, cache_key.1)
                            .await?
                        {
                            Some(v) => Ok::<_, CoreError>(CachedVariant::Ready(v)),
                            None => Ok(CachedVariant::Pending(Instant::now())),
                        }
                    })
                    .await
                    .map_err(unwrap_arc_core_error)?;
                match loaded {
                    CachedVariant::Ready(v) => Some(v),
                    CachedVariant::Pending(_) => None,
                }
            }
        };

        match resolved_variant {
            Some(v) => {
                target.object_key = v.object_key;
                target.mime = v.mime;
                target.known_size = u64::try_from(v.size_bytes).ok().filter(|&n| n > 0);
                target.etag = format!(
                    "\"{}-{}\"",
                    req.item.object.blake3,
                    match variant_key {
                        VariantKey::Thumb => "thumb",
                        VariantKey::Medium => "medium",
                    }
                );
            }
            None => {
                // Variant not generated yet (or skipped for SVG/AVIF): serve original with no-store
                // so clients never see a broken 404 image while background worker runs.
                target.fallback_no_store = true;
            }
        }
    }

    Ok(target)
}

async fn try_presign_redirect(
    backend: &dyn StorageBackend,
    strategy_id: i64,
    target: &ResolvedTarget,
) -> Option<Response> {
    match backend
        .presign_get(&target.object_key, PRESIGN_GET_TTL_SECS, Some(&target.mime))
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
                return Some(resp);
            }
        }
        Ok(None) => {}
        Err(err) => {
            tracing::warn!(
                strategy_id,
                error = %err,
                "presign_get failed, falling back to proxy stream"
            );
        }
    }
    None
}

/// Backward-compatible wrapper forcing `head_only = false`.
pub async fn stream_object_or_variant(mut req: MediaRequest<'_>) -> Response {
    req.head_only = false;
    stream_object_or_variant_with_head(req).await
}

/// Resolves target object key (or falls back to original when variant isn't ready yet),
/// consults `variant_meta` cache, short-circuits `304` and `HEAD`, optionally redirects
/// via presigned URLs, serves hot small public objects from RAM `media_bytes`, validates
/// `If-Range`, and supports single-range HTTP `206 Partial Content` / `416`.
pub async fn stream_object_or_variant_with_head(req: MediaRequest<'_>) -> Response {
    let target = match resolve_target(&req).await {
        Ok(t) => t,
        Err(err) => {
            return AppError::from_core(err, req.instance, req.trace_id).into_response();
        }
    };
    let is_private_or_share = req.access.is_private_or_share();

    // Handle ETag / If-None-Match conditional GET before any storage/presign/DB work.
    if !target.fallback_no_store
        && req.access.cacheable()
        && matches_if_none_match(req.headers, &target.etag)
    {
        let mut resp = StatusCode::NOT_MODIFIED.into_response();
        apply_media_response_headers(&mut resp, &target.mime, &target.etag, is_private_or_share, false);
        return resp;
    }

    let Some(backend) = req.state.storage.get(req.item.object.strategy_id) else {
        return AppError::from_core(
            CoreError::Storage(format!(
                "storage strategy {} not loaded",
                req.item.object.strategy_id
            )),
            req.instance,
            req.trace_id,
        )
        .into_response();
    };

    // For public, non-SVG, ready objects on backends supporting native presign, issue a 307
    // redirect with explicit response Content-Type override. Private/share/SVG images are
    // always proxied so revocation and sandbox/attachment headers are enforced unconditionally.
    if req.delivery.allow_presign()
        && req.access.allow_presign()
        && !target.fallback_no_store
        && !is_svg_mime(&target.mime)
        && backend.capability().supports_presign_get
        && let Some(resp) =
            try_presign_redirect(backend.as_ref(), req.item.object.strategy_id, &target).await
    {
        return resp;
    }

    // Zero-IO HEAD response when object metadata/size is already resolved.
    if req.head_only {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::OK;
        apply_length_and_range_headers(&mut resp, target.known_size, None);
        apply_media_response_headers(
            &mut resp,
            &target.mime,
            &target.etag,
            is_private_or_share,
            target.fallback_no_store,
        );
        return resp;
    }

    // Security invariant: ONLY public, non-fallback, non-private, non-share objects <= 512 KiB
    // may ever enter or be served from the in-memory byte cache.
    let ram_cache_eligible = req.access.cacheable()
        && !target.fallback_no_store
        && target
            .known_size
            .is_some_and(|n| n <= MEDIA_RAM_CACHE_MAX_BYTES);

    // Handle HTTP byte Range requests when total object size is known and If-Range passes.
    if let Some(total) = target.known_size
        && matches_if_range(req.headers, &target.etag)
    {
        match parse_single_byte_range(req.headers, total) {
            RangeParse::Unsatisfiable => return range_not_satisfiable_response(total),
            RangeParse::Single { start, end } => {
                let len = end - start + 1;
                if ram_cache_eligible {
                    match load_or_populate_ram_cache(
                        &req.state.caches.media_bytes,
                        backend.as_ref(),
                        req.item.object.strategy_id,
                        &target.object_key,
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
                                    &target.mime,
                                    &target.etag,
                                    is_private_or_share,
                                    target.fallback_no_store,
                                );
                                return resp;
                            }
                        }
                        Ok(None) => {}
                        Err(err) => {
                            return AppError::from_core(err, req.instance, req.trace_id)
                                .into_response();
                        }
                    }
                }

                let stream = match backend
                    .get_range_stream(&target.object_key, start, end)
                    .await
                {
                    Ok(s) => s,
                    Err(err) => {
                        return AppError::from_core(err, req.instance, req.trace_id)
                            .into_response();
                    }
                };
                let mut resp =
                    Response::new(Body::from_stream(CoreByteStreamAdapter { inner: stream }));
                *resp.status_mut() = StatusCode::PARTIAL_CONTENT;
                apply_length_and_range_headers(&mut resp, Some(len), Some((start, end, total)));
                apply_media_response_headers(
                    &mut resp,
                    &target.mime,
                    &target.etag,
                    is_private_or_share,
                    target.fallback_no_store,
                );
                return resp;
            }
            RangeParse::None | RangeParse::Ignore => {}
        }
    }

    if ram_cache_eligible {
        match load_or_populate_ram_cache(
            &req.state.caches.media_bytes,
            backend.as_ref(),
            req.item.object.strategy_id,
            &target.object_key,
            target.known_size,
        )
        .await
        {
            Ok(Some(bytes)) => {
                let mut resp = Response::new(Body::from(bytes.clone()));
                *resp.status_mut() = StatusCode::OK;
                apply_length_and_range_headers(&mut resp, Some(bytes.len() as u64), None);
                apply_media_response_headers(
                    &mut resp,
                    &target.mime,
                    &target.etag,
                    is_private_or_share,
                    target.fallback_no_store,
                );
                return resp;
            }
            Ok(None) => {}
            Err(err) => {
                return AppError::from_core(err, req.instance, req.trace_id).into_response();
            }
        }
    }

    let stream = match backend.get_stream(&target.object_key).await {
        Ok(s) => s,
        Err(err) => return AppError::from_core(err, req.instance, req.trace_id).into_response(),
    };

    let mut resp = Response::new(Body::from_stream(CoreByteStreamAdapter { inner: stream }));
    *resp.status_mut() = StatusCode::OK;
    apply_length_and_range_headers(&mut resp, target.known_size, None);
    apply_media_response_headers(
        &mut resp,
        &target.mime,
        &target.etag,
        is_private_or_share,
        target.fallback_no_store,
    );
    resp
}
