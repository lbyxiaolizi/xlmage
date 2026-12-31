//! Single-flight in-memory byte cache loader for hot public objects `<= 512 KiB`.

use std::sync::Arc;

use bytes::Bytes;
use moka::future::Cache;
use xlmage_core::{CoreError, StorageBackend};

use crate::metrics::{CacheMetric, global as metrics_global};
use crate::state::{CacheBundle, MEDIA_RAM_CACHE_MAX_BYTES};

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
pub(crate) async fn load_or_populate_ram_cache(
    cache: &Cache<String, Bytes>,
    backend: &dyn StorageBackend,
    strategy_id: i64,
    object_key: &str,
    known_size: Option<u64>,
) -> Result<Option<Bytes>, CoreError> {
    let key = CacheBundle::media_bytes_key(strategy_id, object_key);
    if let Some(bytes) = cache.get(&key).await {
        metrics_global().record_cache_lookup(CacheMetric::MediaBytes, true);
        return Ok(Some(bytes));
    }
    metrics_global().record_cache_lookup(CacheMetric::MediaBytes, false);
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

#[cfg(test)]
mod tests {
    use super::load_or_populate_ram_cache;
    use crate::state::{CacheBundle, MEDIA_RAM_CACHE_MAX_BYTES};
    use async_trait::async_trait;
    use bytes::Bytes;
    use futures_core::Stream;
    use moka::future::Cache;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::task::{Context, Poll};
    use std::time::Duration;
    use xlmage_core::CoreError;
    use xlmage_core::storage::{
        ByteStream, ObjectMetadata, PresignedUrl, PutObjectRequest, StorageBackend,
        StorageCapability,
    };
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
            assert!(
                matches!(err, CoreError::Storage(_)),
                "unexpected error: {err:?}"
            );
        }
        assert_eq!(backend.calls(), 1);
        let key = CacheBundle::media_bytes_key(1, "err/key.png");
        assert!(cache.get(&key).await.is_none());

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
