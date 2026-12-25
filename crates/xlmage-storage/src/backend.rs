//! Unified [`OpenDalBackend`] implementing [`xlmage_core::storage::StorageBackend`].

use std::future::Future;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;
use opendal::{Buffer, BufferStream, ErrorKind, Operator, Writer};
use xlmage_core::storage::{
    ByteStream, ObjectMetadata, PresignedUrl, PutObjectRequest, StorageBackend, StorageCapability,
};
use xlmage_core::{CoreError, now_utc_ms};
use xlmage_shared::{StorageDriver, StorageDriverConfig};

use crate::builder::{BackendOptions, build_operator};
use crate::error::map_opendal_error;
use crate::key::validate_object_key;

/// Single storage backend instance wrapping an `opendal::Operator` and its probed capabilities.
#[derive(Clone)]
pub struct OpenDalBackend {
    strategy_id: i64,
    driver: StorageDriver,
    op: Operator,
    capability: StorageCapability,
    write_multi_max_bytes: Option<u64>,
    options: BackendOptions,
}

impl std::fmt::Debug for OpenDalBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenDalBackend")
            .field("strategy_id", &self.strategy_id)
            .field("driver", &self.driver)
            .field("scheme", &self.op.info().scheme())
            .field("capability", &self.capability)
            .field("options", &self.options)
            .finish()
    }
}

impl OpenDalBackend {
    /// Constructs a backend from a typed storage configuration, probing runtime capabilities
    /// without issuing network I/O.
    pub fn from_config(
        strategy_id: i64,
        driver: StorageDriver,
        config: &StorageDriverConfig,
        options: BackendOptions,
    ) -> Result<Self, CoreError> {
        let op = build_operator(driver, config, &options)?;
        Ok(Self::from_operator(strategy_id, driver, op, options))
    }

    /// Wraps an already-constructed `opendal::Operator`, probing `op.info().capability()`.
    pub fn from_operator(
        strategy_id: i64,
        driver: StorageDriver,
        op: Operator,
        options: BackendOptions,
    ) -> Self {
        let cap = op.info().capability();
        let capability = StorageCapability {
            supports_presign_get: cap.presign_read(),
            supports_presign_put: cap.presign_write(),
            multipart_min_part_bytes: cap.write_multi_min_size(),
        };
        Self {
            strategy_id,
            driver,
            op,
            capability,
            write_multi_max_bytes: cap.write_multi_max_size(),
            options,
        }
    }

    /// Returns a reference to the underlying `opendal::Operator`.
    pub fn operator(&self) -> &Operator {
        &self.op
    }

    /// Returns the effective buffered write chunk size clamped to backend multipart limits.
    pub fn effective_chunk_bytes(&self) -> usize {
        let mut chunk = self.options.write_chunk_bytes.max(1);
        if let Some(min) = self.capability.multipart_min_part_bytes {
            let min_usize = usize::try_from(min).unwrap_or(usize::MAX);
            if chunk < min_usize {
                chunk = min_usize;
            }
        }
        if let Some(max) = self.write_multi_max_bytes {
            let max_usize = usize::try_from(max).unwrap_or(usize::MAX);
            if chunk > max_usize {
                chunk = max_usize;
            }
        }
        chunk
    }

    fn effective_concurrent(&self) -> usize {
        self.options.write_concurrent.max(1)
    }

    async fn open_stream_range(
        &self,
        key: &str,
        range: Option<(u64, u64)>,
    ) -> Result<ByteStream, CoreError> {
        validate_object_key(key)?;
        if let Some((start, end_inclusive)) = range
            && start > end_inclusive
        {
            return Err(CoreError::InvalidRequest(format!(
                "invalid byte range {start}-{end_inclusive}"
            )));
        }

        let reader = self
            .run_with_timeout(
                self.options.request_timeout,
                "open_reader",
                Some(key),
                self.op.reader(key),
            )
            .await?;

        let stream = match range {
            Some((start, end_inclusive)) => {
                self.run_with_timeout(
                    self.options.request_timeout,
                    "get_range_stream",
                    Some(key),
                    reader.into_stream(start..=end_inclusive),
                )
                .await?
            }
            None => {
                self.run_with_timeout(
                    self.options.request_timeout,
                    "get_stream",
                    Some(key),
                    reader.into_stream(..),
                )
                .await?
            }
        };

        Ok(Box::pin(OpenDalByteStream {
            stream,
            current: Buffer::new(),
            key: key.to_string(),
            strategy_id: self.strategy_id,
            driver: self.driver,
        }))
    }

    async fn run_with_timeout<T>(
        &self,
        timeout: Duration,
        op_name: &str,
        key: Option<&str>,
        fut: impl Future<Output = Result<T, opendal::Error>>,
    ) -> Result<T, CoreError> {
        match tokio::time::timeout(timeout, fut).await {
            Ok(Ok(val)) => Ok(val),
            Ok(Err(err)) => Err(map_opendal_error(err, op_name, key)),
            Err(_) => Err(CoreError::Storage(match key {
                Some(k) => format!("{op_name} ({k}) timed out after {timeout:?}"),
                None => format!("{op_name} timed out after {timeout:?}"),
            })),
        }
    }

    async fn retry_idempotent<T, F, Fut>(
        &self,
        op_name: &str,
        key: Option<&str>,
        mut f: F,
    ) -> Result<T, CoreError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, opendal::Error>>,
    {
        let mut attempt = 0_usize;
        loop {
            match tokio::time::timeout(self.options.request_timeout, f()).await {
                Ok(Ok(val)) => return Ok(val),
                Ok(Err(err)) => {
                    if err.is_temporary() && attempt < self.options.max_retries {
                        let delay = self
                            .options
                            .retry_base_backoff
                            .saturating_mul(1_u32 << attempt.min(6));
                        tracing::warn!(
                            strategy_id = self.strategy_id,
                            driver = self.driver.as_str(),
                            operation = op_name,
                            object_key = key.unwrap_or(""),
                            error_kind = %err.kind(),
                            attempt = attempt + 1,
                            "transient storage error, retrying"
                        );
                        tokio::time::sleep(delay).await;
                        attempt += 1;
                        continue;
                    }
                    tracing::debug!(
                        strategy_id = self.strategy_id,
                        driver = self.driver.as_str(),
                        operation = op_name,
                        object_key = key.unwrap_or(""),
                        error_kind = %err.kind(),
                        "storage operation failed"
                    );
                    return Err(map_opendal_error(err, op_name, key));
                }
                Err(_) => {
                    if attempt < self.options.max_retries {
                        let delay = self
                            .options
                            .retry_base_backoff
                            .saturating_mul(1_u32 << attempt.min(6));
                        tracing::warn!(
                            strategy_id = self.strategy_id,
                            driver = self.driver.as_str(),
                            operation = op_name,
                            object_key = key.unwrap_or(""),
                            attempt = attempt + 1,
                            "storage operation timed out, retrying"
                        );
                        tokio::time::sleep(delay).await;
                        attempt += 1;
                        continue;
                    }
                    return Err(CoreError::Storage(match key {
                        Some(k) => {
                            format!("{op_name} ({k}) timed out after {:?}", self.options.request_timeout)
                        }
                        None => format!("{op_name} timed out after {:?}", self.options.request_timeout),
                    }));
                }
            }
        }
    }

    async fn abort_writer_quietly(&self, writer: &mut Writer, key: &str) {
        match tokio::time::timeout(self.options.stream_timeout, writer.abort()).await {
            Ok(Ok(())) => {}
            Ok(Err(abort_err)) => {
                tracing::warn!(
                    strategy_id = self.strategy_id,
                    driver = self.driver.as_str(),
                    object_key = key,
                    error_kind = %abort_err.kind(),
                    "failed to abort storage writer after upload error"
                );
            }
            Err(_) => {
                tracing::warn!(
                    strategy_id = self.strategy_id,
                    driver = self.driver.as_str(),
                    object_key = key,
                    "timed out aborting storage writer after upload error"
                );
            }
        }
    }
}

async fn next_chunk(stream: &mut ByteStream) -> Option<Result<Bytes, CoreError>> {
    std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await
}

struct OpenDalByteStream {
    stream: BufferStream,
    current: Buffer,
    key: String,
    strategy_id: i64,
    driver: StorageDriver,
}

impl Stream for OpenDalByteStream {
    type Item = Result<Bytes, CoreError>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        loop {
            if let Some(bytes) = Iterator::next(&mut this.current) {
                return Poll::Ready(Some(Ok(bytes)));
            }
            match Pin::new(&mut this.stream).poll_next(cx) {
                Poll::Ready(Some(Ok(buf))) => {
                    this.current = buf;
                }
                Poll::Ready(Some(Err(err))) => {
                    tracing::debug!(
                        strategy_id = this.strategy_id,
                        driver = this.driver.as_str(),
                        object_key = %this.key,
                        error_kind = %err.kind(),
                        "storage read stream failed"
                    );
                    return Poll::Ready(Some(Err(map_opendal_error(
                        err,
                        "get_stream",
                        Some(&this.key),
                    ))));
                }
                Poll::Ready(None) => return Poll::Ready(None),
                Poll::Pending => return Poll::Pending,
            }
        }
    }
}

#[async_trait]
impl StorageBackend for OpenDalBackend {
    fn strategy_id(&self) -> i64 {
        self.strategy_id
    }

    fn driver(&self) -> StorageDriver {
        self.driver
    }

    fn capability(&self) -> StorageCapability {
        self.capability
    }

    async fn put_stream(&self, req: PutObjectRequest, mut stream: ByteStream) -> Result<(), CoreError> {
        validate_object_key(&req.key)?;

        let chunk = self.effective_chunk_bytes();
        let concurrent = self.effective_concurrent();

        let mut writer_future = self
            .op
            .writer_with(&req.key)
            .chunk(chunk)
            .concurrent(concurrent);
        if !req.content_type.is_empty() {
            // OpenDAL 0.60 treats content_type / cache_control as best-effort metadata
            // and ignores them silently on backends that do not support them (e.g. fs).
            writer_future = writer_future.content_type(&req.content_type);
        }
        if let Some(cache_control) = req.cache_control.as_deref() {
            writer_future = writer_future.cache_control(cache_control);
        }

        let mut writer = self
            .run_with_timeout(
                self.options.request_timeout,
                "open_writer",
                Some(&req.key),
                async move { writer_future.await },
            )
            .await?;

        let mut written: u64 = 0;
        while let Some(item) = next_chunk(&mut stream).await {
            let bytes = match item {
                Ok(b) => b,
                Err(stream_err) => {
                    self.abort_writer_quietly(&mut writer, &req.key).await;
                    return Err(stream_err);
                }
            };
            if bytes.is_empty() {
                continue;
            }
            let chunk_len = bytes.len() as u64;
            if let Err(err) = self
                .run_with_timeout(
                    self.options.stream_timeout,
                    "write_chunk",
                    Some(&req.key),
                    writer.write(bytes),
                )
                .await
            {
                self.abort_writer_quietly(&mut writer, &req.key).await;
                return Err(err);
            }
            written = written.saturating_add(chunk_len);
            if let Some(expected) = req.content_length
                && written > expected
            {
                self.abort_writer_quietly(&mut writer, &req.key).await;
                return Err(CoreError::InvalidRequest(format!(
                    "upload stream exceeded declared content_length ({written} > {expected})"
                )));
            }
        }

        if let Some(expected) = req.content_length
            && written != expected
        {
            self.abort_writer_quietly(&mut writer, &req.key).await;
            return Err(CoreError::InvalidRequest(format!(
                "upload stream size mismatch ({written} != {expected})"
            )));
        }

        if let Err(err) = self
            .run_with_timeout(
                self.options.stream_timeout,
                "close_writer",
                Some(&req.key),
                writer.close(),
            )
            .await
        {
            self.abort_writer_quietly(&mut writer, &req.key).await;
            return Err(err);
        }

        Ok(())
    }

    async fn put_bytes(&self, req: PutObjectRequest, data: Bytes) -> Result<(), CoreError> {
        validate_object_key(&req.key)?;

        if let Some(expected) = req.content_length
            && (data.len() as u64) != expected
        {
            return Err(CoreError::InvalidRequest(format!(
                "upload payload size mismatch ({} != {expected})",
                data.len()
            )));
        }

        let chunk = self.effective_chunk_bytes();
        let concurrent = self.effective_concurrent();

        let _meta = self
            .retry_idempotent("put_bytes", Some(&req.key), || {
                let mut fut = self
                    .op
                    .write_with(&req.key, data.clone())
                    .chunk(chunk)
                    .concurrent(concurrent);
                if !req.content_type.is_empty() {
                    fut = fut.content_type(&req.content_type);
                }
                if let Some(cache_control) = req.cache_control.as_deref() {
                    fut = fut.cache_control(cache_control);
                }
                async move { fut.await }
            })
            .await?;

        Ok(())
    }

    async fn get_stream(&self, key: &str) -> Result<ByteStream, CoreError> {
        self.open_stream_range(key, None).await
    }

    async fn get_range_stream(
        &self,
        key: &str,
        start: u64,
        end_inclusive: u64,
    ) -> Result<ByteStream, CoreError> {
        self.open_stream_range(key, Some((start, end_inclusive))).await
    }

    async fn head(&self, key: &str) -> Result<Option<ObjectMetadata>, CoreError> {
        validate_object_key(key)?;

        let mut attempt = 0_usize;
        loop {
            match tokio::time::timeout(self.options.request_timeout, self.op.stat(key)).await {
                Ok(Ok(meta)) => {
                    if !meta.is_file() {
                        return Ok(None);
                    }
                    return Ok(Some(ObjectMetadata {
                        size_bytes: meta.content_length(),
                        content_type: meta.content_type().map(str::to_string),
                        etag: meta.etag().map(str::to_string),
                    }));
                }
                Ok(Err(err)) if err.kind() == ErrorKind::NotFound => return Ok(None),
                Ok(Err(err)) if err.is_temporary() && attempt < self.options.max_retries => {
                    let delay = self
                        .options
                        .retry_base_backoff
                        .saturating_mul(1_u32 << attempt.min(6));
                    tracing::warn!(
                        strategy_id = self.strategy_id,
                        driver = self.driver.as_str(),
                        operation = "head",
                        object_key = key,
                        error_kind = %err.kind(),
                        attempt = attempt + 1,
                        "transient stat error, retrying"
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
                Ok(Err(err)) => return Err(map_opendal_error(err, "head", Some(key))),
                Err(_) if attempt < self.options.max_retries => {
                    let delay = self
                        .options
                        .retry_base_backoff
                        .saturating_mul(1_u32 << attempt.min(6));
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
                Err(_) => {
                    return Err(CoreError::Storage(format!(
                        "head ({key}) timed out after {:?}",
                        self.options.request_timeout
                    )));
                }
            }
        }
    }

    async fn delete(&self, key: &str) -> Result<(), CoreError> {
        validate_object_key(key)?;

        let mut attempt = 0_usize;
        loop {
            match tokio::time::timeout(self.options.request_timeout, self.op.delete(key)).await {
                Ok(Ok(())) => return Ok(()),
                Ok(Err(err)) if err.kind() == ErrorKind::NotFound => return Ok(()),
                Ok(Err(err)) if err.is_temporary() && attempt < self.options.max_retries => {
                    let delay = self
                        .options
                        .retry_base_backoff
                        .saturating_mul(1_u32 << attempt.min(6));
                    tracing::warn!(
                        strategy_id = self.strategy_id,
                        driver = self.driver.as_str(),
                        operation = "delete",
                        object_key = key,
                        error_kind = %err.kind(),
                        attempt = attempt + 1,
                        "transient delete error, retrying"
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
                Ok(Err(err)) => return Err(map_opendal_error(err, "delete", Some(key))),
                Err(_) if attempt < self.options.max_retries => {
                    let delay = self
                        .options
                        .retry_base_backoff
                        .saturating_mul(1_u32 << attempt.min(6));
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
                Err(_) => {
                    return Err(CoreError::Storage(format!(
                        "delete ({key}) timed out after {:?}",
                        self.options.request_timeout
                    )));
                }
            }
        }
    }

    async fn presign_get(
        &self,
        key: &str,
        expires_secs: u64,
        response_content_type: Option<&str>,
    ) -> Result<Option<PresignedUrl>, CoreError> {
        validate_object_key(key)?;
        if expires_secs == 0 {
            return Err(CoreError::InvalidRequest(
                "presign_get expires_secs must be greater than 0".to_string(),
            ));
        }
        // Per `StorageBackend::presign_get` contract (`docs/design.md` 5.3), return `Ok(None)`
        // when the backend lacks native presign support so callers fall back to proxy streaming.
        if !self.capability.supports_presign_get {
            return Ok(None);
        }

        let mut fut = self
            .op
            .presign_read_with(key, Duration::from_secs(expires_secs));
        if let Some(ct) = response_content_type.filter(|s| !s.is_empty()) {
            fut = fut.override_content_type(ct);
        }

        let presigned = match tokio::time::timeout(self.options.request_timeout, fut).await {
            Ok(Ok(req)) => req,
            Ok(Err(err)) if err.kind() == ErrorKind::Unsupported => return Ok(None),
            Ok(Err(err)) => return Err(map_opendal_error(err, "presign_get", Some(key))),
            Err(_) => {
                return Err(CoreError::Storage(format!(
                    "presign_get ({key}) timed out after {:?}",
                    self.options.request_timeout
                )));
            }
        };

        let ttl_ms = i64::try_from(expires_secs)
            .unwrap_or(i64::MAX)
            .saturating_mul(1000);
        Ok(Some(PresignedUrl {
            url: presigned.uri().to_string(),
            expires_at: now_utc_ms().saturating_add(ttl_ms),
        }))
    }

    async fn presign_put(
        &self,
        req: PutObjectRequest,
        expires_secs: u64,
    ) -> Result<Option<PresignedUrl>, CoreError> {
        validate_object_key(&req.key)?;
        if expires_secs == 0 {
            return Err(CoreError::InvalidRequest(
                "presign_put expires_secs must be greater than 0".to_string(),
            ));
        }
        if !self.capability.supports_presign_put {
            return Ok(None);
        }

        let mut fut = self
            .op
            .presign_write_with(&req.key, Duration::from_secs(expires_secs));
        if !req.content_type.is_empty() {
            fut = fut.content_type(&req.content_type);
        }
        if let Some(cc) = req.cache_control.as_deref() {
            fut = fut.cache_control(cc);
        }

        let presigned = match tokio::time::timeout(self.options.request_timeout, fut).await {
            Ok(Ok(req)) => req,
            Ok(Err(err)) if err.kind() == ErrorKind::Unsupported => return Ok(None),
            Ok(Err(err)) => return Err(map_opendal_error(err, "presign_put", Some(&req.key))),
            Err(_) => {
                return Err(CoreError::Storage(format!(
                    "presign_put ({}) timed out after {:?}",
                    req.key, self.options.request_timeout
                )));
            }
        };

        let ttl_ms = i64::try_from(expires_secs)
            .unwrap_or(i64::MAX)
            .saturating_mul(1000);
        Ok(Some(PresignedUrl {
            url: presigned.uri().to_string(),
            expires_at: now_utc_ms().saturating_add(ttl_ms),
        }))
    }

    async fn health_check(&self) -> Result<(), CoreError> {
        self.retry_idempotent("health_check", None, || self.op.check())
            .await
    }
}
