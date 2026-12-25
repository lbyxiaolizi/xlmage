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

    // Handle HTTP byte Range requests when total object size is known and If-Range passes.
    if let Some(total) = known_size
        && matches_if_range(headers, &etag)
    {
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

/// Validates RFC 9110 §13.1.5 `If-Range` using strong ETag comparison.
///
/// Returns `true` when no `If-Range` header is present or when its single value is a
/// strong entity-tag equal to `etag`. Weak entity-tags (`W/...`), mismatching ETags,
/// HTTP-dates (no `Last-Modified` validator is emitted for immutable media), and
/// malformed/multiple `If-Range` headers return `false`, instructing the caller to
/// ignore `Range` and return full `200 OK`.
fn matches_if_range(headers: &HeaderMap, etag: &str) -> bool {
    let mut values = headers.get_all(header::IF_RANGE).iter();
    let Some(first) = values.next() else {
        return true;
    };
    if values.next().is_some() {
        return false;
    }
    let Ok(raw) = first.to_str() else {
        return false;
    };
    let candidate = raw.trim();
    let target = etag.trim();
    if !is_strong_etag(candidate) || !is_strong_etag(target) {
        return false;
    }
    candidate == target
}

fn is_strong_etag(value: &str) -> bool {
    value.len() >= 2 && value.starts_with('"') && value.ends_with('"')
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
    use super::{
        RangeParse, load_or_populate_ram_cache, matches_if_range, parse_single_byte_range,
    };
    use crate::state::{CacheBundle, MEDIA_RAM_CACHE_MAX_BYTES};
    use async_trait::async_trait;
    use axum::http::{HeaderMap, HeaderValue, header};
    use bytes::Bytes;
    use futures_core::Stream;
    use moka::future::Cache;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::task::{Context, Poll};
    use std::time::Duration;
    use xlmage_core::storage::{
        ByteStream, ObjectMetadata, PresignedUrl, PutObjectRequest, StorageBackend,
        StorageCapability,
    };
    use xlmage_core::CoreError;
    use xlmage_shared::StorageDriver;

    struct SliceStream {
        chunks: Vec<Result<Bytes, CoreError>>,
        index: usize,
    }

    impl Stream for SliceStream {
        type Item = Result<Bytes, CoreError>;

        fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            let idx = self.index;
            if idx < self.chunks.len() {
                let item = std::mem::replace(&mut self.chunks[idx], Ok(Bytes::new()));
                self.index = idx + 1;
                Poll::Ready(Some(item))
            } else {
                Poll::Ready(None)
            }
        }
    }

    struct CountingBackend {
        payload: Bytes,
        chunk_size: usize,
        delay: Duration,
        fail_next: AtomicBool,
        get_stream_calls: AtomicUsize,
    }

    impl CountingBackend {
        fn new(payload: Bytes, chunk_size: usize, delay: Duration) -> Self {
            Self {
                payload,
                chunk_size: chunk_size.max(1),
                delay,
                fail_next: AtomicBool::new(false),
                get_stream_calls: AtomicUsize::new(0),
            }
        }

        fn calls(&self) -> usize {
            self.get_stream_calls.load(Ordering::SeqCst)
        }
    }

    #[async_trait]
    impl StorageBackend for CountingBackend {
        fn strategy_id(&self) -> i64 {
            1
        }

        fn driver(&self) -> StorageDriver {
            StorageDriver::Local
        }

        fn capability(&self) -> StorageCapability {
            StorageCapability::default()
        }

        async fn put_stream(
            &self,
            _req: PutObjectRequest,
            _stream: ByteStream,
        ) -> Result<(), CoreError> {
            unimplemented!()
        }

        async fn put_bytes(&self, _req: PutObjectRequest, _data: Bytes) -> Result<(), CoreError> {
            unimplemented!()
        }

        async fn get_stream(&self, _key: &str) -> Result<ByteStream, CoreError> {
            self.get_stream_calls.fetch_add(1, Ordering::SeqCst);
            if !self.delay.is_zero() {
                tokio::time::sleep(self.delay).await;
            }
            if self.fail_next.swap(false, Ordering::SeqCst) {
                return Err(CoreError::Storage("transient read failure".to_string()));
            }
            let mut chunks = Vec::new();
            let mut offset = 0;
            while offset < self.payload.len() {
                let end = (offset + self.chunk_size).min(self.payload.len());
                chunks.push(Ok(self.payload.slice(offset..end)));
                offset = end;
            }
            Ok(Box::pin(SliceStream { chunks, index: 0 }))
        }

        async fn head(&self, _key: &str) -> Result<Option<ObjectMetadata>, CoreError> {
            Ok(Some(ObjectMetadata {
                size_bytes: self.payload.len() as u64,
                content_type: Some("image/png".to_string()),
                etag: None,
            }))
        }

        async fn delete(&self, _key: &str) -> Result<(), CoreError> {
            Ok(())
        }

        async fn presign_get(
            &self,
            _key: &str,
            _expires_secs: u64,
            _response_content_type: Option<&str>,
        ) -> Result<Option<PresignedUrl>, CoreError> {
            Ok(None)
        }

        async fn presign_put(
            &self,
            _req: PutObjectRequest,
            _expires_secs: u64,
        ) -> Result<Option<PresignedUrl>, CoreError> {
            Ok(None)
        }

        async fn health_check(&self) -> Result<(), CoreError> {
            Ok(())
        }
    }

    fn test_media_cache() -> Cache<String, Bytes> {
        Cache::builder()
            .max_capacity(4 * 1024 * 1024)
            .weigher(|_k: &String, v: &Bytes| v.len().clamp(1, u32::MAX as usize) as u32)
            .build()
    }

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

        h.insert(header::RANGE, HeaderValue::from_static("bytes=99-99"));
        assert_eq!(
            parse_single_byte_range(&h, 100),
            RangeParse::Single { start: 99, end: 99 }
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

        h.insert(header::RANGE, HeaderValue::from_static("bytes=-9999"));
        assert_eq!(
            parse_single_byte_range(&h, 100),
            RangeParse::Single { start: 0, end: 99 }
        );

        h.insert(header::RANGE, HeaderValue::from_static("bytes=-0"));
        assert_eq!(parse_single_byte_range(&h, 100), RangeParse::Unsatisfiable);

        h.insert(header::RANGE, HeaderValue::from_static("bytes=0-0"));
        assert_eq!(parse_single_byte_range(&h, 0), RangeParse::Unsatisfiable);

        h.insert(header::RANGE, HeaderValue::from_static("bytes=100-105"));
        assert_eq!(parse_single_byte_range(&h, 100), RangeParse::Unsatisfiable);

        h.insert(header::RANGE, HeaderValue::from_static("bytes=20-10"));
        assert_eq!(parse_single_byte_range(&h, 100), RangeParse::Unsatisfiable);

        h.insert(header::RANGE, HeaderValue::from_static("bytes=0-1, 4-5"));
        assert_eq!(parse_single_byte_range(&h, 100), RangeParse::Ignore);

        h.append(header::RANGE, HeaderValue::from_static("bytes=2-3"));
        assert_eq!(parse_single_byte_range(&h, 100), RangeParse::Ignore);
    }

    #[test]
    fn matches_if_range_enforces_strong_etag_comparison() {
        let etag = "\"abc123def456\"";

        let h_absent = HeaderMap::new();
        assert!(matches_if_range(&h_absent, etag));

        let mut h = HeaderMap::new();
        h.insert(header::IF_RANGE, HeaderValue::from_static(r#" "abc123def456" "#));
        assert!(matches_if_range(&h, etag));

        h.insert(header::IF_RANGE, HeaderValue::from_static(r#""other""#));
        assert!(!matches_if_range(&h, etag));

        h.insert(
            header::IF_RANGE,
            HeaderValue::from_static(r#"W/"abc123def456""#),
        );
        assert!(!matches_if_range(&h, etag));

        h.insert(
            header::IF_RANGE,
            HeaderValue::from_static(r#"w/"abc123def456""#),
        );
        assert!(!matches_if_range(&h, etag));

        h.insert(
            header::IF_RANGE,
            HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
        );
        assert!(!matches_if_range(&h, etag));

        h.insert(header::IF_RANGE, HeaderValue::from_static("*"));
        assert!(!matches_if_range(&h, etag));

        h.insert(header::IF_RANGE, HeaderValue::from_static("abc123def456"));
        assert!(!matches_if_range(&h, etag));

        // Weak resource ETag must never match strong comparison.
        h.insert(header::IF_RANGE, HeaderValue::from_static(r#""abc123def456""#));
        assert!(!matches_if_range(&h, r#"W/"abc123def456""#));

        // Multiple If-Range headers are invalid per RFC 9110.
        h.append(header::IF_RANGE, HeaderValue::from_static(r#""abc123def456""#));
        assert!(!matches_if_range(&h, etag));

        // Non-UTF-8 header value fails closed.
        let mut h_bin = HeaderMap::new();
        h_bin.insert(
            header::IF_RANGE,
            HeaderValue::from_bytes(b"\xff\xfe").unwrap(),
        );
        assert!(!matches_if_range(&h_bin, etag));
    }

    #[tokio::test]
    async fn concurrent_ram_cache_cold_misses_coalesce_to_single_fetch() {
        let payload = Bytes::from(vec![0x5a_u8; 4096]);
        let backend = Arc::new(CountingBackend::new(
            payload.clone(),
            512,
            Duration::from_millis(30),
        ));
        let cache = test_media_cache();
        let barrier = Arc::new(tokio::sync::Barrier::new(16));

        let mut handles = Vec::with_capacity(16);
        for _ in 0..16 {
            let cache = cache.clone();
            let backend = backend.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                load_or_populate_ram_cache(&cache, backend.as_ref(), 1, "cold/key.png", Some(4096))
                    .await
            }));
        }

        for h in handles {
            let res = h.await.expect("task join").expect("cache load");
            assert_eq!(res.as_ref(), Some(&payload));
        }

        assert_eq!(backend.calls(), 1);
        let key = CacheBundle::media_bytes_key(1, "cold/key.png");
        assert_eq!(cache.get(&key).await.as_ref(), Some(&payload));
    }

    #[tokio::test]
    async fn ram_cache_does_not_cache_errors_and_preserves_concurrent_failures() {
        let payload = Bytes::from_static(b"recovered-payload");
        let backend = Arc::new(CountingBackend::new(
            payload.clone(),
            64,
            Duration::from_millis(20),
        ));
        backend.fail_next.store(true, Ordering::SeqCst);
        let cache = test_media_cache();
        let barrier = Arc::new(tokio::sync::Barrier::new(4));

        let mut handles = Vec::with_capacity(4);
        for _ in 0..4 {
            let cache = cache.clone();
            let backend = backend.clone();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                load_or_populate_ram_cache(&cache, backend.as_ref(), 1, "err/key.png", None).await
            }));
        }

        for h in handles {
            let err = h.await.expect("task join").expect_err("expected error");
            assert!(matches!(err, CoreError::Storage(_)), "unexpected error: {err:?}");
        }
        assert_eq!(backend.calls(), 1);
        let key = CacheBundle::media_bytes_key(1, "err/key.png");
        assert!(cache.get(&key).await.is_none());

        // Next attempt re-fetches and populates the cache.
        let recovered = load_or_populate_ram_cache(&cache, backend.as_ref(), 1, "err/key.png", None)
            .await
            .expect("retry ok");
        assert_eq!(recovered.as_ref(), Some(&payload));
        assert_eq!(backend.calls(), 2);
        assert_eq!(cache.get(&key).await.as_ref(), Some(&payload));
    }

    #[tokio::test]
    async fn ram_cache_enforces_exact_max_bytes_and_bypasses_oversized_payload() {
        let exact = Bytes::from(vec![0x11_u8; MEDIA_RAM_CACHE_MAX_BYTES as usize]);
        let exact_backend = CountingBackend::new(exact.clone(), 64 * 1024, Duration::ZERO);
        let cache = test_media_cache();

        let first = load_or_populate_ram_cache(
            &cache,
            &exact_backend,
            1,
            "size/exact.png",
            Some(MEDIA_RAM_CACHE_MAX_BYTES),
        )
        .await
        .expect("exact ok");
        assert_eq!(first.as_ref(), Some(&exact));
        let second = load_or_populate_ram_cache(
            &cache,
            &exact_backend,
            1,
            "size/exact.png",
            Some(MEDIA_RAM_CACHE_MAX_BYTES),
        )
        .await
        .expect("exact cached ok");
        assert_eq!(second.as_ref(), Some(&exact));
        assert_eq!(exact_backend.calls(), 1);

        let oversized = Bytes::from(vec![0x22_u8; MEDIA_RAM_CACHE_MAX_BYTES as usize + 1]);
        let over_backend = CountingBackend::new(oversized, 64 * 1024, Duration::ZERO);
        let over_first = load_or_populate_ram_cache(
            &cache,
            &over_backend,
            1,
            "size/over.png",
            Some(MEDIA_RAM_CACHE_MAX_BYTES),
        )
        .await
        .expect("oversized bypasses cleanly");
        assert!(over_first.is_none());
        let over_key = CacheBundle::media_bytes_key(1, "size/over.png");
        assert!(cache.get(&over_key).await.is_none());

        let over_second = load_or_populate_ram_cache(
            &cache,
            &over_backend,
            1,
            "size/over.png",
            Some(MEDIA_RAM_CACHE_MAX_BYTES),
        )
        .await
        .expect("oversized second bypasses cleanly");
        assert!(over_second.is_none());
        assert_eq!(over_backend.calls(), 2);
    }
}
