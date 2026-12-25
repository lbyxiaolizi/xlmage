//! Storage backend and multi-instance registry trait abstractions (`docs/design.md` chapter 5).

use std::pin::Pin;
use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use futures_core::Stream;
use xlmage_shared::{StorageDriver, StorageDriverConfig, TimestampMs};

use crate::error::CoreError;

/// Boxed asynchronous byte stream used for streaming upload/download without buffering whole objects.
pub type ByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, CoreError>> + Send>>;

/// Runtime capability metadata probed from the underlying storage backend (`opendal::Capability`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct StorageCapability {
    pub supports_presign_get: bool,
    pub supports_presign_put: bool,
    pub multipart_min_part_bytes: Option<u64>,
}

/// Parameters for writing an object into storage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PutObjectRequest {
    pub key: String,
    pub content_type: String,
    pub cache_control: Option<String>,
    pub content_length: Option<u64>,
}

impl PutObjectRequest {
    pub fn new(key: impl Into<String>, content_type: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            content_type: content_type.into(),
            cache_control: None,
            content_length: None,
        }
    }
}

/// Metadata returned by `StorageBackend::head`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObjectMetadata {
    pub size_bytes: u64,
    pub content_type: Option<String>,
    pub etag: Option<String>,
}

/// Short-lived presigned URL returned when the backend supports native presigning.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PresignedUrl {
    pub url: String,
    pub expires_at: TimestampMs,
}

/// Single configured storage backend instance (e.g. one S3 bucket, R2 bucket, or local directory).
#[async_trait]
pub trait StorageBackend: Send + Sync {
    fn strategy_id(&self) -> i64;
    fn driver(&self) -> StorageDriver;
    fn capability(&self) -> StorageCapability;

    async fn put_stream(&self, req: PutObjectRequest, stream: ByteStream) -> Result<(), CoreError>;
    async fn put_bytes(&self, req: PutObjectRequest, data: Bytes) -> Result<(), CoreError>;
    async fn get_stream(&self, key: &str) -> Result<ByteStream, CoreError>;
    /// Reads an inclusive byte range `[start, end_inclusive]` as an asynchronous stream.
    async fn get_range_stream(
        &self,
        key: &str,
        start: u64,
        end_inclusive: u64,
    ) -> Result<ByteStream, CoreError> {
        let _ = (key, start, end_inclusive);
        Err(CoreError::Storage(
            "byte range streaming is not supported by this storage backend".to_string(),
        ))
    }
    async fn head(&self, key: &str) -> Result<Option<ObjectMetadata>, CoreError>;
    /// Deletes an object idempotently (`NotFound` must succeed).
    async fn delete(&self, key: &str) -> Result<(), CoreError>;

    /// Returns `Ok(None)` when the backend does not support presigned reads (proxy fallback).
    async fn presign_get(
        &self,
        key: &str,
        expires_secs: u64,
        response_content_type: Option<&str>,
    ) -> Result<Option<PresignedUrl>, CoreError>;

    /// Returns `Ok(None)` when the backend does not support presigned writes.
    async fn presign_put(
        &self,
        req: PutObjectRequest,
        expires_secs: u64,
    ) -> Result<Option<PresignedUrl>, CoreError>;

    async fn health_check(&self) -> Result<(), CoreError>;
}

/// Non-singleton runtime registry holding active storage backends keyed by `storage_strategies.id`.
#[async_trait]
pub trait StorageRegistry: Send + Sync {
    fn get(&self, strategy_id: i64) -> Option<Arc<dyn StorageBackend>>;
    fn list_ids(&self) -> Vec<i64>;
    async fn reload_strategy(&self, strategy_id: i64) -> Result<(), CoreError>;
    fn remove_strategy(&self, strategy_id: i64);
    /// Tests connectivity and returns probed capabilities without registering the backend.
    async fn test_config(
        &self,
        driver: StorageDriver,
        config: &StorageDriverConfig,
    ) -> Result<StorageCapability, CoreError>;
}
