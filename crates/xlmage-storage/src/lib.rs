//! Multi-instance object storage registry and backend gateway built on `opendal 0.60.0`.
//!
//! Feature isolation:
//! - `local` (`opendal/services-fs`) is always compiled in.
//! - `storage-s3`, `storage-r2`, `storage-oss`, `storage-cos` independently gate their
//!   corresponding `opendal/services-*` features.
//! - Qiniu Kodo is supported via `storage-s3` (`services-s3`) using its S3-compatible endpoint;
//!   Apache OpenDAL Issue #2640 has no built-in native Kodo service in `0.60.0`.

pub use xlmage_core;
pub use xlmage_shared;

pub mod backend;
pub mod builder;
pub mod error;
pub mod key;
pub mod registry;

pub use backend::OpenDalBackend;
pub use builder::{
    BackendOptions, DEFAULT_MAX_RETRIES, DEFAULT_REQUEST_TIMEOUT, DEFAULT_RETRY_BASE_BACKOFF,
    DEFAULT_STREAM_TIMEOUT, DEFAULT_WRITE_CHUNK_BYTES, DEFAULT_WRITE_CONCURRENT, build_operator,
};
pub use key::validate_object_key;
pub use registry::{OpenDalStorageRegistry, StrategyConfigLoader, StrategyEntry};

/// Returns enabled storage driver names compiled into this build.
/// `local` (`services-fs`) is always enabled.
pub fn enabled_drivers() -> Vec<&'static str> {
    #[allow(unused_mut)]
    let mut drivers = vec!["local"];
    #[cfg(feature = "storage-s3")]
    drivers.push("s3");
    #[cfg(feature = "storage-r2")]
    drivers.push("r2");
    #[cfg(feature = "storage-oss")]
    drivers.push("oss");
    #[cfg(feature = "storage-cos")]
    drivers.push("cos");
    drivers
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::pin::Pin;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::task::{Context, Poll};

    use bytes::Bytes;
    use futures_core::Stream;
    use xlmage_core::CoreError;
    use xlmage_core::storage::{ByteStream, PutObjectRequest, StorageBackend, StorageRegistry};
    use xlmage_shared::{LocalStorageConfig, StorageDriver, StorageDriverConfig};

    use super::*;
    use crate::key::LOCAL_ATOMIC_STAGING_DIR;

    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(prefix: &str) -> Self {
            let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "xlmage-storage-test-{prefix}-{}-{seq}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self { path }
        }

        fn path_str(&self) -> String {
            self.path.to_str().expect("utf8 path").to_string()
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.path);
        }
    }

    struct VecStream {
        items: std::vec::IntoIter<Result<Bytes, CoreError>>,
    }

    impl Stream for VecStream {
        type Item = Result<Bytes, CoreError>;

        fn poll_next(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            Poll::Ready(self.get_mut().items.next())
        }
    }

    fn make_stream(items: Vec<Result<Bytes, CoreError>>) -> ByteStream {
        Box::pin(VecStream {
            items: items.into_iter(),
        })
    }

    async fn collect_stream(mut stream: ByteStream) -> Result<Vec<u8>, CoreError> {
        let mut out = Vec::new();
        while let Some(item) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            out.extend_from_slice(&item?);
        }
        Ok(out)
    }

    #[test]
    fn local_driver_always_enabled() {
        assert!(enabled_drivers().contains(&"local"));
    }

    #[tokio::test]
    async fn local_backend_full_lifecycle_and_idempotent_delete() {
        let dir = TempDir::new("lifecycle");
        let cfg = StorageDriverConfig::Local(LocalStorageConfig {
            root: dir.path.join("nested/root").to_str().unwrap().to_string(),
        });
        let backend = OpenDalBackend::from_config(7, StorageDriver::Local, &cfg, BackendOptions::default())
            .expect("build local backend");

        assert_eq!(backend.strategy_id(), 7);
        assert_eq!(backend.driver(), StorageDriver::Local);
        assert_eq!(backend.effective_chunk_bytes(), DEFAULT_WRITE_CHUNK_BYTES);
        assert!(!backend.capability().supports_presign_get);
        assert!(!backend.capability().supports_presign_put);
        backend.health_check().await.expect("health check");

        // put_bytes -> head -> get_stream -> delete -> delete again (idempotent)
        let key = "2026/12/18/sample-01.png";
        let payload = Bytes::from_static(b"\x89PNG\r\n\x1a\nhello-xlmage");
        let req = PutObjectRequest {
            key: key.to_string(),
            content_type: "image/png".to_string(),
            cache_control: Some("public, max-age=31536000, immutable".to_string()),
            content_length: Some(payload.len() as u64),
        };
        backend
            .put_bytes(req.clone(), payload.clone())
            .await
            .expect("put_bytes");

        let meta = backend.head(key).await.expect("head").expect("exists");
        assert_eq!(meta.size_bytes, payload.len() as u64);

        let downloaded = collect_stream(backend.get_stream(key).await.expect("get_stream"))
            .await
            .expect("read stream");
        assert_eq!(downloaded, payload.as_ref());

        // presign falls back cleanly to Ok(None) without panicking.
        assert_eq!(
            backend.presign_get(key, 60, Some("image/png")).await.expect("presign_get"),
            None
        );
        assert_eq!(backend.presign_put(req.clone(), 60).await.expect("presign_put"), None);
        assert!(backend.presign_get(key, 0, None).await.is_err());
        assert!(backend.presign_put(req, 0).await.is_err());

        // delete + idempotent delete
        backend.delete(key).await.expect("delete 1");
        assert_eq!(backend.head(key).await.expect("head after delete"), None);
        backend.delete(key).await.expect("delete 2 idempotent");

        // Reading missing key returns CoreError::NotFound.
        let err = match backend.get_stream(key).await {
            Ok(stream) => collect_stream(stream).await.expect_err("must fail"),
            Err(e) => e,
        };
        assert!(matches!(err, CoreError::NotFound(_)), "got: {err:?}");
    }

    #[tokio::test]
    async fn local_backend_put_stream_multipart_and_abort_cleanup() {
        let dir = TempDir::new("stream");
        let cfg = StorageDriverConfig::Local(LocalStorageConfig {
            root: dir.path_str(),
        });
        let opts = BackendOptions {
            write_chunk_bytes: 64 * 1024,
            write_concurrent: 2,
            ..BackendOptions::default()
        };
        let backend = OpenDalBackend::from_config(1, StorageDriver::Local, &cfg, opts)
            .expect("build local backend");

        // Multi-chunk streaming upload spanning multiple buffered chunks.
        let chunk_a = Bytes::from(vec![b'A'; 100 * 1024]);
        let chunk_b = Bytes::from(vec![b'B'; 100 * 1024]);
        let chunk_c = Bytes::from(vec![b'C'; 37 * 1024]);
        let expected_len = chunk_a.len() + chunk_b.len() + chunk_c.len();
        let req = PutObjectRequest {
            key: "multi/part.bin".to_string(),
            content_type: "application/octet-stream".to_string(),
            cache_control: None,
            content_length: Some(expected_len as u64),
        };
        let stream = make_stream(vec![
            Ok(chunk_a.clone()),
            Ok(Bytes::new()), // empty chunk skipped
            Ok(chunk_b.clone()),
            Ok(chunk_c.clone()),
        ]);
        backend.put_stream(req, stream).await.expect("put_stream");

        let meta = backend.head("multi/part.bin").await.unwrap().unwrap();
        assert_eq!(meta.size_bytes, expected_len as u64);
        let got = collect_stream(backend.get_stream("multi/part.bin").await.unwrap())
            .await
            .unwrap();
        assert_eq!(got.len(), expected_len);
        assert!(got[..100 * 1024].iter().all(|&b| b == b'A'));
        assert!(got[100 * 1024..200 * 1024].iter().all(|&b| b == b'B'));
        assert!(got[200 * 1024..].iter().all(|&b| b == b'C'));

        // Stream error mid-upload must abort cleanly and leave no target file or staging debris.
        let failing_stream = make_stream(vec![
            Ok(Bytes::from(vec![b'X'; 80 * 1024])),
            Err(CoreError::InvalidImage("simulated stream failure".to_string())),
        ]);
        let err = backend
            .put_stream(
                PutObjectRequest::new("multi/aborted.bin", "application/octet-stream"),
                failing_stream,
            )
            .await
            .expect_err("must propagate stream error");
        assert!(matches!(err, CoreError::InvalidImage(_)));
        assert_eq!(backend.head("multi/aborted.bin").await.unwrap(), None);

        let staging_dir = dir.path.join(LOCAL_ATOMIC_STAGING_DIR);
        let leftover: Vec<_> = std::fs::read_dir(&staging_dir)
            .expect("read staging dir")
            .collect();
        assert!(leftover.is_empty(), "expected clean staging dir, got: {leftover:?}");
    }

    #[tokio::test]
    async fn local_backend_default_8mib_chunk_stream_succeeds() {
        let dir = TempDir::new("default-chunk");
        let cfg = StorageDriverConfig::Local(LocalStorageConfig {
            root: dir.path_str(),
        });
        let backend = OpenDalBackend::from_config(
            3,
            StorageDriver::Local,
            &cfg,
            BackendOptions::default(),
        )
        .expect("build local backend");
        assert_eq!(backend.effective_chunk_bytes(), 8 * 1024 * 1024);

        let part1 = Bytes::from(vec![0x11_u8; 5 * 1024 * 1024]);
        let part2 = Bytes::from(vec![0x22_u8; 4 * 1024 * 1024]);
        let total = part1.len() + part2.len();
        backend
            .put_stream(
                PutObjectRequest {
                    key: "large/9mib.bin".to_string(),
                    content_type: "application/octet-stream".to_string(),
                    cache_control: None,
                    content_length: Some(total as u64),
                },
                make_stream(vec![Ok(part1), Ok(part2)]),
            )
            .await
            .expect("9 MiB stream with default chunk(8MiB).concurrent(2)");

        let meta = backend.head("large/9mib.bin").await.unwrap().unwrap();
        assert_eq!(meta.size_bytes, total as u64);
    }

    #[test]
    fn error_mapping_and_secret_redaction_work() {
        use opendal::{Error as OdError, ErrorKind};

        assert!(matches!(
            crate::error::map_opendal_error(OdError::new(ErrorKind::NotFound, "missing"), "head", Some("a.png")),
            CoreError::NotFound(_)
        ));
        assert!(matches!(
            crate::error::map_opendal_error(OdError::new(ErrorKind::PermissionDenied, "denied"), "head", None),
            CoreError::Forbidden(_)
        ));
        assert!(matches!(
            crate::error::map_opendal_error(OdError::new(ErrorKind::RateLimited, "slow down"), "put", None),
            CoreError::RateLimited { .. }
        ));
        assert!(matches!(
            crate::error::map_opendal_error(OdError::new(ErrorKind::ConfigInvalid, "bad"), "init", None),
            CoreError::Config(_)
        ));
        let leaked = OdError::new(ErrorKind::ConfigInvalid, "bad key top-secret-xyz");
        let redacted = crate::error::map_builder_error("s3", leaked, &["top-secret-xyz"]);
        assert!(!redacted.to_string().contains("top-secret-xyz"));
        assert!(redacted.to_string().contains("[REDACTED]"));
    }

    #[cfg(not(feature = "storage-s3"))]
    #[test]
    fn disabled_s3_feature_returns_config_error() {
        use xlmage_shared::S3StorageConfig;

        let cfg = StorageDriverConfig::S3(S3StorageConfig {
            bucket: "b".to_string(),
            region: "us-east-1".to_string(),
            endpoint: None,
            root: None,
            access_key_id: "ak".to_string(),
            secret_access_key: "sk".to_string(),
            session_token: None,
            path_style: false,
        });
        let err = OpenDalBackend::from_config(1, StorageDriver::S3, &cfg, BackendOptions::default())
            .unwrap_err();
        assert!(matches!(err, CoreError::Config(_)));
        assert!(!err.to_string().contains("sk"));
    }

    #[tokio::test]
    async fn local_backend_rejects_path_traversal_on_all_ops() {
        let dir = TempDir::new("traversal");
        let cfg = StorageDriverConfig::Local(LocalStorageConfig {
            root: dir.path_str(),
        });
        let backend = OpenDalBackend::from_config(2, StorageDriver::Local, &cfg, BackendOptions::default())
            .expect("build local backend");

        for bad in ["../etc/passwd", "/abs", "a\\b", "a\0b", ".xlmage_tmp/x", ""] {
            assert!(
                backend
                    .put_bytes(PutObjectRequest::new(bad, "image/png"), Bytes::from_static(b"x"))
                    .await
                    .is_err(),
                "put_bytes must reject {bad:?}"
            );
            assert!(
                backend
                    .put_stream(
                        PutObjectRequest::new(bad, "image/png"),
                        make_stream(vec![Ok(Bytes::from_static(b"x"))]),
                    )
                    .await
                    .is_err(),
                "put_stream must reject {bad:?}"
            );
            assert!(backend.get_stream(bad).await.is_err(), "get_stream must reject {bad:?}");
            assert!(backend.head(bad).await.is_err(), "head must reject {bad:?}");
            assert!(backend.delete(bad).await.is_err(), "delete must reject {bad:?}");
            assert!(
                backend.presign_get(bad, 60, None).await.is_err(),
                "presign_get must reject {bad:?}"
            );
            assert!(
                backend
                    .presign_put(PutObjectRequest::new(bad, "image/png"), 60)
                    .await
                    .is_err(),
                "presign_put must reject {bad:?}"
            );
        }
    }

    #[tokio::test]
    async fn registry_concurrent_hot_reload_and_isolation() {
        let dir1 = TempDir::new("reg1");
        let dir2 = TempDir::new("reg2");
        let dir3 = TempDir::new("reg3");
        let registry = Arc::new(OpenDalStorageRegistry::new());

        let cfg1 = StorageDriverConfig::Local(LocalStorageConfig { root: dir1.path_str() });
        let cfg2 = StorageDriverConfig::Local(LocalStorageConfig { root: dir2.path_str() });
        let cfg3 = StorageDriverConfig::Local(LocalStorageConfig { root: dir3.path_str() });

        // Test config does not register the backend.
        let cap = registry
            .test_config(StorageDriver::Local, &cfg1)
            .await
            .expect("test_config");
        assert!(!cap.supports_presign_get);
        assert!(registry.list_ids().is_empty());

        // Concurrent upserts must not lose updates.
        let mut handles = Vec::new();
        for (id, cfg) in [(1_i64, cfg1.clone()), (2, cfg2.clone()), (3, cfg3.clone())] {
            let reg = registry.clone();
            handles.push(tokio::spawn(async move {
                reg.upsert_strategy(id, StorageDriver::Local, &cfg)
                    .await
                    .expect("upsert");
            }));
        }
        for h in handles {
            h.await.unwrap();
        }
        assert_eq!(registry.list_ids(), vec![1, 2, 3]);

        // Each instance is isolated even though all share StorageDriver::Local.
        let b1 = registry.get(1).unwrap();
        let b2 = registry.get(2).unwrap();
        b1.put_bytes(
            PutObjectRequest::new("same-key.txt", "text/plain"),
            Bytes::from_static(b"one"),
        )
        .await
        .unwrap();
        assert_eq!(b2.head("same-key.txt").await.unwrap(), None);

        // Hot swap strategy 1 to point at dir3 while removing strategy 2 concurrently.
        let reg_a = registry.clone();
        let reg_b = registry.clone();
        let t1 = tokio::spawn(async move {
            reg_a
                .upsert_strategy(1, StorageDriver::Local, &cfg3)
                .await
                .unwrap();
        });
        let t2 = tokio::spawn(async move {
            reg_b.remove_strategy(2);
        });
        t1.await.unwrap();
        t2.await.unwrap();

        assert_eq!(registry.list_ids(), vec![1, 3]);
        // Old handle `b1` still sees dir1; newly loaded strategy 1 sees dir3 (empty).
        assert!(b1.head("same-key.txt").await.unwrap().is_some());
        assert_eq!(
            registry.get(1).unwrap().head("same-key.txt").await.unwrap(),
            None
        );

        // Atomic reload_all_entries disables missing/disabled strategies.
        let count = registry
            .reload_all_entries(vec![
                StrategyEntry {
                    strategy_id: 10,
                    driver: StorageDriver::Local,
                    config: cfg1,
                    is_enabled: true,
                },
                StrategyEntry {
                    strategy_id: 11,
                    driver: StorageDriver::Local,
                    config: cfg2,
                    is_enabled: false,
                },
            ])
            .await
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(registry.list_ids(), vec![10]);

        // Failing reload_all_entries leaves prior snapshot untouched.
        let bad_cfg = StorageDriverConfig::Local(LocalStorageConfig {
            root: String::new(),
        });
        assert!(
            registry
                .reload_all_entries(vec![StrategyEntry {
                    strategy_id: 99,
                    driver: StorageDriver::Local,
                    config: bad_cfg,
                    is_enabled: true,
                }])
                .await
                .is_err()
        );
        assert_eq!(registry.list_ids(), vec![10]);
    }

    #[cfg(feature = "storage-s3")]
    #[test]
    fn s3_builder_validation_and_secret_redaction() {
        use xlmage_shared::S3StorageConfig;

        let secret = "super-secret-s3-key-XYZ";
        let token = "super-secret-session-TOKEN";
        let valid = StorageDriverConfig::S3(S3StorageConfig {
            bucket: "my-bucket".to_string(),
            region: "us-east-1".to_string(),
            endpoint: Some("http://127.0.0.1:9000".to_string()),
            root: Some("xlmage".to_string()),
            access_key_id: "AKIAEXAMPLE".to_string(),
            secret_access_key: secret.to_string(),
            session_token: Some(token.to_string()),
            path_style: true,
        });
        let backend = OpenDalBackend::from_config(
            10,
            StorageDriver::S3,
            &valid,
            BackendOptions::default(),
        )
        .expect("build s3 backend without network");
        assert!(backend.capability().supports_presign_get);
        assert!(backend.capability().supports_presign_put);
        assert_eq!(backend.capability().multipart_min_part_bytes, Some(5 * 1024 * 1024));
        assert_eq!(backend.effective_chunk_bytes(), DEFAULT_WRITE_CHUNK_BYTES);

        let dbg = format!("{backend:?}");
        assert!(!dbg.contains(secret));
        assert!(!dbg.contains(token));

        // Missing bucket, missing region, invalid endpoint, partial creds must fail cleanly.
        let mut missing_bucket = valid.clone();
        if let StorageDriverConfig::S3(ref mut c) = missing_bucket {
            c.bucket.clear();
        }
        let err = OpenDalBackend::from_config(10, StorageDriver::S3, &missing_bucket, BackendOptions::default())
            .unwrap_err();
        assert!(matches!(err, CoreError::Config(_)));
        assert!(!err.to_string().contains(secret));

        let mut missing_region = valid.clone();
        if let StorageDriverConfig::S3(ref mut c) = missing_region {
            c.region.clear();
        }
        let err = OpenDalBackend::from_config(10, StorageDriver::S3, &missing_region, BackendOptions::default())
            .unwrap_err();
        assert!(matches!(err, CoreError::Config(_)));
        assert!(!err.to_string().contains(secret));

        let mut partial_creds = valid;
        if let StorageDriverConfig::S3(ref mut c) = partial_creds {
            c.access_key_id.clear();
        }
        let err = OpenDalBackend::from_config(10, StorageDriver::S3, &partial_creds, BackendOptions::default())
            .unwrap_err();
        assert!(matches!(err, CoreError::Config(_)));
        assert!(!err.to_string().contains(secret));
    }

    #[cfg(feature = "storage-r2")]
    #[test]
    fn r2_builder_validation_and_secret_redaction() {
        use xlmage_shared::R2StorageConfig;

        let secret = "super-secret-r2-key-XYZ";
        let valid = StorageDriverConfig::R2(R2StorageConfig {
            account_id: "acct12345".to_string(),
            bucket: "my-r2-bucket".to_string(),
            jurisdiction: Some("eu".to_string()),
            root: Some("images".to_string()),
            access_key_id: "R2AK".to_string(),
            secret_access_key: secret.to_string(),
        });
        let backend = OpenDalBackend::from_config(
            20,
            StorageDriver::R2,
            &valid,
            BackendOptions::default(),
        )
        .expect("build r2 backend without network");
        assert!(backend.capability().supports_presign_get);
        assert!(backend.capability().supports_presign_put);
        assert!(!format!("{backend:?}").contains(secret));

        let mut bad_jurisdiction = valid.clone();
        if let StorageDriverConfig::R2(ref mut c) = bad_jurisdiction {
            c.jurisdiction = Some("mars".to_string());
        }
        let err = OpenDalBackend::from_config(20, StorageDriver::R2, &bad_jurisdiction, BackendOptions::default())
            .unwrap_err();
        assert!(matches!(err, CoreError::Config(_)));
        assert!(!err.to_string().contains(secret));

        let mut missing_acct = valid;
        if let StorageDriverConfig::R2(ref mut c) = missing_acct {
            c.account_id.clear();
        }
        let err = OpenDalBackend::from_config(20, StorageDriver::R2, &missing_acct, BackendOptions::default())
            .unwrap_err();
        assert!(matches!(err, CoreError::Config(_)));
        assert!(!err.to_string().contains(secret));
    }

    #[cfg(feature = "storage-oss")]
    #[test]
    fn oss_builder_validation_and_secret_redaction() {
        use xlmage_shared::OssStorageConfig;

        let secret = "super-secret-oss-key-XYZ";
        let valid = StorageDriverConfig::Oss(OssStorageConfig {
            bucket: "my-oss-bucket".to_string(),
            endpoint: "https://oss-cn-hangzhou.aliyuncs.com".to_string(),
            root: None,
            access_key_id: "OSSAK".to_string(),
            access_key_secret: secret.to_string(),
        });
        let backend = OpenDalBackend::from_config(
            30,
            StorageDriver::Oss,
            &valid,
            BackendOptions::default(),
        )
        .expect("build oss backend without network");
        assert!(backend.capability().supports_presign_get);
        assert!(backend.capability().supports_presign_put);
        assert!(!format!("{backend:?}").contains(secret));

        let mut missing_ep = valid;
        if let StorageDriverConfig::Oss(ref mut c) = missing_ep {
            c.endpoint.clear();
        }
        let err = OpenDalBackend::from_config(30, StorageDriver::Oss, &missing_ep, BackendOptions::default())
            .unwrap_err();
        assert!(matches!(err, CoreError::Config(_)));
        assert!(!err.to_string().contains(secret));
    }

    #[cfg(feature = "storage-cos")]
    #[test]
    fn cos_builder_validation_and_secret_redaction() {
        use xlmage_shared::CosStorageConfig;

        let secret = "super-secret-cos-key-XYZ";
        let valid = StorageDriverConfig::Cos(CosStorageConfig {
            bucket: "my-bucket-1250000000".to_string(),
            endpoint: "https://cos.ap-guangzhou.myqcloud.com".to_string(),
            root: None,
            secret_id: "COSID".to_string(),
            secret_key: secret.to_string(),
        });
        let backend = OpenDalBackend::from_config(
            40,
            StorageDriver::Cos,
            &valid,
            BackendOptions::default(),
        )
        .expect("build cos backend without network");
        assert!(backend.capability().supports_presign_get);
        assert!(backend.capability().supports_presign_put);
        assert!(!format!("{backend:?}").contains(secret));

        let mut missing_ep = valid;
        if let StorageDriverConfig::Cos(ref mut c) = missing_ep {
            c.endpoint.clear();
        }
        let err = OpenDalBackend::from_config(40, StorageDriver::Cos, &missing_ep, BackendOptions::default())
            .unwrap_err();
        assert!(matches!(err, CoreError::Config(_)));
        assert!(!err.to_string().contains(secret));
    }
}
