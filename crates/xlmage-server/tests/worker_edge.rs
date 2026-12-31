//! Edge-case integration tests for background worker orphan-variant cleanup and lease handling.

use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use image::{ImageFormat, Rgba, RgbaImage};
use tokio::sync::Notify;
use xlmage_core::config::{
    AppConfig, DatabaseConfig, MediaConfig, SecurityConfig, ServerConfig, WorkerConfig,
};
use xlmage_core::media::{
    DetectedMedia, GeneratedVariant, ImageDimensions, MediaLimits, MediaProcessor,
    ProcessImageOptions, ProcessedImage, VariantSpec,
};
use xlmage_core::model::{
    DecrementRefOutcome, ImageVariant, Job, JobFailureOutcome, JobPayload, NewImageVariant, NewJob,
    NewStorageObject, NewStorageStrategy, Page, Pagination, StorageObject,
};
use xlmage_core::repo::{ImageVariantRepo, JobRepo, StorageObjectRepo};
use xlmage_core::security::{blake3_hex, generate_master_key_base64, sha256_hex};
use xlmage_core::storage::PutObjectRequest;
use xlmage_core::{CoreError, TimestampMs, now_utc_ms};
use xlmage_server::{AppState, init_state, worker};
use xlmage_shared::{
    JobState, JobType, KeyTemplate, LocalStorageConfig, StorageDriver, StorageDriverConfig,
    VariantKey,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xlmage-worker-edge-{name}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp workspace");
        Self { root }
    }

    fn db_url(&self) -> String {
        format!(
            "sqlite://{}/xlmage.db?mode=rwc",
            self.root.to_str().expect("utf8 path")
        )
    }

    fn temp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    fn storage_root(&self) -> PathBuf {
        self.root.join("storage")
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn make_test_png(width: u32, height: u32) -> Bytes {
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = Rgba([(x % 256) as u8, (y % 256) as u8, 128, 255]);
    }
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png).expect("encode png");
    Bytes::from(buf.into_inner())
}

async fn setup_state_with_object(name: &str) -> (TempWorkspace, AppState, StorageObject) {
    let ws = TempWorkspace::new(name);
    std::fs::create_dir_all(ws.storage_root()).expect("create storage root");
    let master_key = generate_master_key_base64().expect("keygen");

    let config = AppConfig {
        server: ServerConfig {
            bind: "127.0.0.1:0".to_string(),
            public_base_url: "http://127.0.0.1:0".to_string(),
            trusted_proxies: vec!["127.0.0.1/32".to_string()],
            global_max_body_bytes: 10 * 1024 * 1024,
            request_timeout_secs: 30,
            ..ServerConfig::default()
        },
        security: SecurityConfig {
            master_key: Some((*master_key).clone()),
            master_key_file: None,
            allow_registration: false,
            allow_url_fetch: false,
            allow_svg_upload: false,
            secure_cookies: false,
        },
        database: DatabaseConfig {
            url: ws.db_url(),
            max_connections: 4,
        },
        media: MediaConfig {
            temp_dir: ws.temp_dir(),
            decode_concurrency: 2,
            max_image_pixels: 25_000_000,
            thumb_max_px: 120,
            medium_max_px: 300,
        },
        worker: WorkerConfig {
            enabled: false,
            concurrency: 1,
            ttl_sweep_interval_secs: 60,
            delete_grace_period_secs: 0,
        },
        ..AppConfig::default()
    };

    let state = init_state(config).await.expect("init_state");
    let now = now_utc_ms();
    let cfg = StorageDriverConfig::Local(LocalStorageConfig {
        root: ws.storage_root().to_str().unwrap().to_string(),
    });
    let config_enc = state.encrypt_strategy_config(&cfg).expect("encrypt config");
    let strat = state
        .repos
        .storage_strategies
        .create(NewStorageStrategy {
            name: "local-test".to_string(),
            driver: StorageDriver::Local,
            config_enc,
            key_version: 1,
            public_url_base: Some("http://127.0.0.1:0".to_string()),
            url_query_suffix: None,
            key_template: KeyTemplate::default(),
            is_enabled: true,
            is_default: true,
            now_ms: now,
        })
        .await
        .expect("create strategy");
    state.storage.reload_all().await.expect("reload storage");

    let png = make_test_png(640, 480);
    let orig_key = "orig/test.png".to_string();
    let backend = state.storage.get(strat.id).expect("backend loaded");
    backend
        .put_bytes(
            PutObjectRequest {
                key: orig_key.clone(),
                content_type: "image/png".to_string(),
                cache_control: None,
                content_length: Some(png.len() as u64),
            },
            png.clone(),
        )
        .await
        .expect("put orig");

    let obj = state
        .repos
        .storage_objects
        .create(NewStorageObject {
            owner_id: None,
            strategy_id: strat.id,
            object_key: orig_key,
            blake3: blake3_hex(&png),
            sha256: sha256_hex(&png),
            size_bytes: png.len() as i64,
            mime: "image/png".to_string(),
            width: Some(640),
            height: Some(480),
            is_animated: false,
            now_ms: now,
        })
        .await
        .expect("create object");

    (ws, state, obj)
}

fn collect_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if !dir.exists() {
        return out;
    }
    for entry in std::fs::read_dir(dir).expect("read_dir") {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            out.extend(collect_files(&path));
        } else if path.is_file() {
            out.push(path);
        }
    }
    out.sort();
    out
}

struct FailNthFindStorageObjectRepo {
    inner: Arc<dyn StorageObjectRepo>,
    calls: AtomicUsize,
    fail_on_call: usize,
}

#[async_trait]
impl StorageObjectRepo for FailNthFindStorageObjectRepo {
    async fn find_by_id(&self, id: i64) -> Result<Option<StorageObject>, CoreError> {
        let call = self.calls.fetch_add(1, Ordering::SeqCst) + 1;
        if call == self.fail_on_call {
            return Err(CoreError::Database("injected find_by_id failure".to_string()));
        }
        self.inner.find_by_id(id).await
    }

    async fn find_active_by_dedup(
        &self,
        owner_id: i64,
        strategy_id: i64,
        blake3: &str,
    ) -> Result<Option<StorageObject>, CoreError> {
        self.inner
            .find_active_by_dedup(owner_id, strategy_id, blake3)
            .await
    }

    async fn create(&self, input: NewStorageObject) -> Result<StorageObject, CoreError> {
        self.inner.create(input).await
    }

    async fn increment_active_object_ref(
        &self,
        object_id: i64,
        now_ms: TimestampMs,
    ) -> Result<bool, CoreError> {
        self.inner
            .increment_active_object_ref(object_id, now_ms)
            .await
    }

    async fn decrement_object_ref_if_active(
        &self,
        object_id: i64,
        now_ms: TimestampMs,
    ) -> Result<DecrementRefOutcome, CoreError> {
        self.inner
            .decrement_object_ref_if_active(object_id, now_ms)
            .await
    }

    async fn mark_deleted(&self, object_id: i64, now_ms: TimestampMs) -> Result<bool, CoreError> {
        self.inner.mark_deleted(object_id, now_ms).await
    }

    async fn list_pending_cleanup(&self, limit: i64) -> Result<Vec<StorageObject>, CoreError> {
        self.inner.list_pending_cleanup(limit).await
    }
}

struct FailBatchUpsertVariantRepo {
    inner: Arc<dyn ImageVariantRepo>,
}

#[async_trait]
impl ImageVariantRepo for FailBatchUpsertVariantRepo {
    async fn upsert(&self, input: NewImageVariant) -> Result<ImageVariant, CoreError> {
        self.inner.upsert(input).await
    }

    async fn upsert_batch_returning_replaced(
        &self,
        _inputs: Vec<NewImageVariant>,
    ) -> Result<(Vec<ImageVariant>, Vec<String>), CoreError> {
        Err(CoreError::Database("injected upsert batch failure".to_string()))
    }

    async fn find_by_object_and_key(
        &self,
        object_id: i64,
        variant_key: VariantKey,
    ) -> Result<Option<ImageVariant>, CoreError> {
        self.inner
            .find_by_object_and_key(object_id, variant_key)
            .await
    }

    async fn list_by_object(&self, object_id: i64) -> Result<Vec<ImageVariant>, CoreError> {
        self.inner.list_by_object(object_id).await
    }

    async fn delete_by_object(&self, object_id: i64) -> Result<u64, CoreError> {
        self.inner.delete_by_object(object_id).await
    }
}

#[tokio::test]
async fn generate_variants_cleans_up_uploaded_files_on_find_by_id_error() {
    let (ws, mut state, obj) = setup_state_with_object("find_by_id_err").await;
    let calls_repo = Arc::new(FailNthFindStorageObjectRepo {
        inner: state.repos.storage_objects.clone(),
        calls: AtomicUsize::new(0),
        fail_on_call: 2,
    });
    state.repos.storage_objects = calls_repo;

    let err = worker::handle_generate_variants(&state, obj.id)
        .await
        .expect_err("must propagate post-upload find_by_id error");
    assert!(err.to_string().contains("injected find_by_id failure"));

    let variant_files = collect_files(&ws.storage_root().join("variants"));
    assert!(
        variant_files.is_empty(),
        "expected no orphan variant files after find_by_id error, found: {variant_files:?}"
    );
    assert!(
        state
            .repos
            .image_variants
            .list_by_object(obj.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(ws.storage_root().join(&obj.object_key).exists());
}

#[tokio::test]
async fn generate_variants_cleans_up_uploaded_files_on_batch_upsert_error() {
    let (ws, mut state, obj) = setup_state_with_object("upsert_batch_err").await;
    state.repos.image_variants = Arc::new(FailBatchUpsertVariantRepo {
        inner: state.repos.image_variants.clone(),
    });

    let err = worker::handle_generate_variants(&state, obj.id)
        .await
        .expect_err("must propagate batch upsert error");
    assert!(err.to_string().contains("injected upsert batch failure"));

    let variant_files = collect_files(&ws.storage_root().join("variants"));
    assert!(
        variant_files.is_empty(),
        "expected no orphan variant files after batch upsert error, found: {variant_files:?}"
    );
    assert!(
        state
            .repos
            .image_variants
            .list_by_object(obj.id)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        state
            .caches
            .variant_meta
            .get(&(obj.id, VariantKey::Thumb))
            .await
            .is_none()
    );
    assert!(
        state
            .caches
            .variant_meta
            .get(&(obj.id, VariantKey::Medium))
            .await
            .is_none()
    );
}

#[tokio::test]
async fn generate_variants_retry_deletes_superseded_keys_and_retains_new_keys() {
    let (ws, state, obj) = setup_state_with_object("retry_overwrite").await;

    worker::handle_generate_variants(&state, obj.id)
        .await
        .expect("first variant generation");
    let first_variants = state
        .repos
        .image_variants
        .list_by_object(obj.id)
        .await
        .expect("list first variants");
    assert_eq!(first_variants.len(), 2);
    for v in &first_variants {
        assert!(ws.storage_root().join(&v.object_key).exists());
        state
            .caches
            .media_bytes
            .insert(
                xlmage_server::state::CacheBundle::media_bytes_key(obj.strategy_id, &v.object_key),
                Bytes::from_static(b"stale"),
            )
            .await;
    }

    worker::handle_generate_variants(&state, obj.id)
        .await
        .expect("retry variant generation");
    let second_variants = state
        .repos
        .image_variants
        .list_by_object(obj.id)
        .await
        .expect("list second variants");
    assert_eq!(second_variants.len(), 2);

    for old in &first_variants {
        assert!(
            !ws.storage_root().join(&old.object_key).exists(),
            "old variant key should have been removed: {}",
            old.object_key
        );
        assert!(
            state
                .caches
                .media_bytes
                .get(&xlmage_server::state::CacheBundle::media_bytes_key(
                    obj.strategy_id,
                    &old.object_key,
                ))
                .await
                .is_none(),
            "old variant bytes cache entry should be invalidated"
        );
    }

    for new_v in &second_variants {
        assert!(
            ws.storage_root().join(&new_v.object_key).exists(),
            "new variant key should remain on disk: {}",
            new_v.object_key
        );
        let cached = state
            .caches
            .variant_meta
            .get(&(obj.id, new_v.variant_key))
            .await
            .expect("variant_meta updated");
        let xlmage_server::state::CachedVariant::Ready(cached_variant) = cached else {
            panic!("expected CachedVariant::Ready after generation, got {cached:?}");
        };
        assert_eq!(cached_variant.object_key, new_v.object_key);
    }

    let variant_files = collect_files(&ws.storage_root().join("variants"));
    assert_eq!(
        variant_files.len(),
        2,
        "only the 2 active variant files should remain, found: {variant_files:?}"
    );
}

struct TrackingJobRepo {
    inner: Arc<dyn JobRepo>,
    renew_calls: AtomicUsize,
    force_false: bool,
    renewed_notify: Arc<Notify>,
}

#[async_trait]
impl JobRepo for TrackingJobRepo {
    async fn enqueue(&self, input: NewJob) -> Result<Job, CoreError> {
        self.inner.enqueue(input).await
    }

    async fn claim_next_jobs(
        &self,
        worker_id: &str,
        limit: usize,
        lease_ms: i64,
        now_ms: TimestampMs,
    ) -> Result<Vec<Job>, CoreError> {
        self.inner
            .claim_next_jobs(worker_id, limit, lease_ms, now_ms)
            .await
    }

    async fn renew_lease(
        &self,
        job_id: i64,
        worker_id: &str,
        now_ms: TimestampMs,
        lease_ms: i64,
    ) -> Result<bool, CoreError> {
        self.renew_calls.fetch_add(1, Ordering::SeqCst);
        let ok = if self.force_false {
            false
        } else {
            self.inner
                .renew_lease(job_id, worker_id, now_ms, lease_ms)
                .await?
        };
        self.renewed_notify.notify_waiters();
        Ok(ok)
    }

    async fn complete(
        &self,
        job_id: i64,
        worker_id: &str,
        now_ms: TimestampMs,
    ) -> Result<bool, CoreError> {
        self.inner.complete(job_id, worker_id, now_ms).await
    }

    async fn fail_with_backoff(
        &self,
        job_id: i64,
        worker_id: &str,
        error_msg: &str,
        next_run_after: TimestampMs,
        now_ms: TimestampMs,
    ) -> Result<JobFailureOutcome, CoreError> {
        self.inner
            .fail_with_backoff(job_id, worker_id, error_msg, next_run_after, now_ms)
            .await
    }

    async fn requeue_expired_leases(&self, now_ms: TimestampMs) -> Result<u64, CoreError> {
        self.inner.requeue_expired_leases(now_ms).await
    }

    async fn retry_failed(
        &self,
        job_id: i64,
        now_ms: TimestampMs,
    ) -> Result<Option<Job>, CoreError> {
        self.inner.retry_failed(job_id, now_ms).await
    }

    async fn find_by_id(&self, job_id: i64) -> Result<Option<Job>, CoreError> {
        self.inner.find_by_id(job_id).await
    }

    async fn list(
        &self,
        state: Option<JobState>,
        job_type: Option<JobType>,
        pagination: Pagination,
    ) -> Result<Page<Job>, CoreError> {
        self.inner.list(state, job_type, pagination).await
    }
}

struct GatedMediaProcessor {
    inner: Arc<dyn MediaProcessor>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl MediaProcessor for GatedMediaProcessor {
    fn detect_media(&self, header: &[u8]) -> Result<DetectedMedia, CoreError> {
        self.inner.detect_media(header)
    }

    fn probe_dimensions(
        &self,
        bytes: &[u8],
        limits: &MediaLimits,
    ) -> Result<ImageDimensions, CoreError> {
        self.inner.probe_dimensions(bytes, limits)
    }

    async fn process_upload(
        &self,
        input: Bytes,
        opts: ProcessImageOptions,
    ) -> Result<ProcessedImage, CoreError> {
        self.inner.process_upload(input, opts).await
    }

    async fn generate_variant(
        &self,
        input: Bytes,
        variant: VariantKey,
        max_px: u32,
        quality: u8,
        limits: &MediaLimits,
    ) -> Result<GeneratedVariant, CoreError> {
        self.inner
            .generate_variant(input, variant, max_px, quality, limits)
            .await
    }

    async fn generate_variants_batch(
        &self,
        input: Bytes,
        specs: Vec<VariantSpec>,
        limits: &MediaLimits,
    ) -> Result<Vec<GeneratedVariant>, CoreError> {
        self.started.notify_waiters();
        self.release.notified().await;
        self.inner
            .generate_variants_batch(input, specs, limits)
            .await
    }
}

#[tokio::test]
async fn worker_renews_job_lease_while_running_and_stops_after_completion() {
    let (_ws, mut state, obj) = setup_state_with_object("lease_renew").await;
    let renewed_notify = Arc::new(Notify::new());
    let tracking_jobs = Arc::new(TrackingJobRepo {
        inner: state.repos.jobs.clone(),
        renew_calls: AtomicUsize::new(0),
        force_false: false,
        renewed_notify: renewed_notify.clone(),
    });
    state.repos.jobs = tracking_jobs.clone();

    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    state.media = Arc::new(GatedMediaProcessor {
        inner: state.media.clone(),
        started: started.clone(),
        release: release.clone(),
    });

    let now = now_utc_ms();
    let lease_ms = 120_i64;
    state
        .repos
        .jobs
        .enqueue(NewJob::from_payload(
            &JobPayload::GenerateVariants { object_id: obj.id },
            3,
            now,
            now,
        ))
        .await
        .expect("enqueue job");
    let claimed = state
        .repos
        .jobs
        .claim_next_jobs("worker-lease-1", 1, lease_ms, now)
        .await
        .expect("claim job");
    let job = claimed[0].clone();
    let initial_locked_until = job.locked_until.expect("initial locked_until");

    let state_task = state.clone();
    let job_task = job.clone();
    let worker_handle = tokio::spawn(async move {
        worker::process_single_job_with_lease(&state_task, "worker-lease-1", &job_task, lease_ms)
            .await;
    });

    started.notified().await;
    // Wait for at least two periodic lease renewals (~80ms with 40ms interval).
    tokio::time::timeout(Duration::from_secs(2), async {
        while tracking_jobs.renew_calls.load(Ordering::SeqCst) < 2 {
            renewed_notify.notified().await;
        }
    })
    .await
    .expect("expected periodic lease renewals while job is running");

    let mid_job = state
        .repos
        .jobs
        .find_by_id(job.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(mid_job.state, JobState::Running);
    assert!(
        mid_job.locked_until.unwrap() > initial_locked_until,
        "expected locked_until ({:?}) to extend beyond initial ({initial_locked_until})",
        mid_job.locked_until
    );

    release.notify_waiters();
    worker_handle.await.expect("worker task finished");

    let finished_job = state
        .repos
        .jobs
        .find_by_id(job.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(finished_job.state, JobState::Done);

    let count_at_completion = tracking_jobs.renew_calls.load(Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(160)).await;
    assert_eq!(
        tracking_jobs.renew_calls.load(Ordering::SeqCst),
        count_at_completion,
        "lease renewal heartbeat must stop immediately after job completion"
    );
}

#[tokio::test]
async fn worker_stops_heartbeat_when_renew_lease_returns_false() {
    let (_ws, mut state, obj) = setup_state_with_object("lease_lost").await;
    let renewed_notify = Arc::new(Notify::new());
    let tracking_jobs = Arc::new(TrackingJobRepo {
        inner: state.repos.jobs.clone(),
        renew_calls: AtomicUsize::new(0),
        force_false: true,
        renewed_notify: renewed_notify.clone(),
    });
    state.repos.jobs = tracking_jobs.clone();

    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    state.media = Arc::new(GatedMediaProcessor {
        inner: state.media.clone(),
        started: started.clone(),
        release: release.clone(),
    });

    let now = now_utc_ms();
    let lease_ms = 90_i64;
    state
        .repos
        .jobs
        .enqueue(NewJob::from_payload(
            &JobPayload::GenerateVariants { object_id: obj.id },
            3,
            now,
            now,
        ))
        .await
        .expect("enqueue job");
    let job = state
        .repos
        .jobs
        .claim_next_jobs("worker-lease-2", 1, lease_ms, now)
        .await
        .expect("claim job")[0]
        .clone();

    let state_task = state.clone();
    let job_task = job.clone();
    let worker_handle = tokio::spawn(async move {
        worker::process_single_job_with_lease(&state_task, "worker-lease-2", &job_task, lease_ms)
            .await;
    });

    started.notified().await;
    tokio::time::timeout(Duration::from_secs(2), renewed_notify.notified())
        .await
        .expect("expected first renewal attempt");
    // Give time for several ticks to confirm the loop exited after Ok(false).
    tokio::time::sleep(Duration::from_millis(120)).await;
    assert_eq!(
        tracking_jobs.renew_calls.load(Ordering::SeqCst),
        1,
        "heartbeat should stop after renew_lease returns false"
    );

    release.notify_waiters();
    worker_handle.await.expect("worker task finished cleanly");
}
