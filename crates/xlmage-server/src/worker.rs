//! Background persistent `jobs` consumer and TTL expiration sweep loops.
//!
//! Handles:
//! - `generate_variants`: creates `thumb` and `medium` WebP derivatives with race check against deletion.
//! - `delete_object`: idempotently deletes all variant keys + original object key, then marks `deleted`.
//! - Lease recovery (`requeue_expired_leases`) on startup and periodically.
//! - Periodic TTL sweep (`sweep_expired_images` + reference-count release).

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use tokio::task::{JoinHandle, JoinSet};
use xlmage_core::security::generate_object_uuid;
use xlmage_core::{
    ByteStream, CoreError, DeleteImageOutcome, Job, JobPayload, JobRepo, NewImageVariant,
    PutObjectRequest, VariantSpec, compute_job_backoff_ms, now_utc_ms,
};
use xlmage_shared::{StorageObjectState, VariantKey, is_svg_mime};

use crate::state::{AppState, CachedVariant};

/// Default job lease duration (120s, `docs/design.md` 6.4).
pub const JOB_LEASE_MS: i64 = 120_000;

/// Maximum graceful drain duration on shutdown (`docs/design.md` 6.4).
pub const WORKER_DRAIN_TIMEOUT: Duration = Duration::from_secs(15);

/// Poll interval when no runnable jobs are available.
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Interval between expired-lease recovery sweeps.
const LEASE_SWEEP_INTERVAL: Duration = Duration::from_secs(30);

/// Lower bound for periodic job lease renewal heartbeats.
const MIN_LEASE_RENEW_INTERVAL: Duration = Duration::from_millis(20);

fn lease_renew_interval(lease_ms: i64) -> Duration {
    let third_ms = (lease_ms.max(1) / 3).max(1) as u64;
    Duration::from_millis(third_ms).max(MIN_LEASE_RENEW_INTERVAL)
}

/// Drop guard that aborts the background lease-renewal heartbeat task when dropped.
struct LeaseRenewalGuard {
    handle: Option<JoinHandle<()>>,
}

impl LeaseRenewalGuard {
    fn spawn(jobs: Arc<dyn JobRepo>, job_id: i64, worker_id: String, lease_ms: i64) -> Self {
        let period = lease_renew_interval(lease_ms);
        let handle = tokio::spawn(async move {
            let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + period, period);
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                ticker.tick().await;
                let now_ms = now_utc_ms();
                match jobs.renew_lease(job_id, &worker_id, now_ms, lease_ms).await {
                    Ok(true) => {}
                    Ok(false) => {
                        tracing::warn!(
                            job_id,
                            worker_id = %worker_id,
                            "job lease renewal returned false (lease lost or job no longer running)"
                        );
                        break;
                    }
                    Err(err) => {
                        tracing::warn!(
                            job_id,
                            worker_id = %worker_id,
                            error = %err,
                            "job lease renewal failed"
                        );
                    }
                }
            }
        });
        Self {
            handle: Some(handle),
        }
    }

    async fn stop(mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
            let _ = handle.await;
        }
    }
}

impl Drop for LeaseRenewalGuard {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            handle.abort();
        }
    }
}

/// Spawns configured job worker tasks and the TTL expiration sweep task.
pub fn spawn_background_workers(state: AppState) -> Vec<JoinHandle<()>> {
    if !state.config.worker.enabled {
        return Vec::new();
    }

    let mut handles = Vec::new();
    let count = state.config.worker.concurrency.max(1);
    for idx in 0..count {
        let s = state.clone();
        let worker_id = format!("xlmage-worker-{idx}-{}", &generate_object_uuid()[..8]);
        let run_lease_recovery = idx == 0;
        handles.push(tokio::spawn(async move {
            run_job_worker_loop(s, worker_id, run_lease_recovery).await;
        }));
    }

    let sweep_state = state.clone();
    handles.push(tokio::spawn(async move {
        run_ttl_sweep_loop(sweep_state).await;
    }));

    handles
}

async fn run_job_worker_loop(state: AppState, worker_id: String, run_lease_recovery: bool) {
    // Only worker 0 runs startup and periodic lease recovery to avoid redundant write contention.
    if run_lease_recovery
        && let Err(err) = state.repos.jobs.requeue_expired_leases(now_utc_ms()).await
    {
        tracing::warn!(worker_id = %worker_id, error = %err, "initial lease recovery failed");
    }

    let mut last_lease_sweep = std::time::Instant::now();

    loop {
        if state.shutdown.is_cancelled() {
            tracing::info!(worker_id = %worker_id, "job worker shutting down");
            break;
        }

        if run_lease_recovery && last_lease_sweep.elapsed() >= LEASE_SWEEP_INTERVAL {
            if let Err(err) = state.repos.jobs.requeue_expired_leases(now_utc_ms()).await {
                tracing::warn!(worker_id = %worker_id, error = %err, "periodic lease recovery failed");
            }
            last_lease_sweep = std::time::Instant::now();
        }

        let claimed = match state
            .repos
            .jobs
            .claim_next_jobs(&worker_id, 1, JOB_LEASE_MS, now_utc_ms())
            .await
        {
            Ok(jobs) => jobs,
            Err(err) => {
                tracing::warn!(worker_id = %worker_id, error = %err, "failed to claim jobs");
                tokio::select! {
                    _ = state.shutdown.cancelled() => break,
                    _ = tokio::time::sleep(IDLE_POLL_INTERVAL) => continue,
                }
            }
        };

        if claimed.is_empty() {
            tokio::select! {
                _ = state.shutdown.cancelled() => break,
                _ = state.job_notify.notified() => continue,
                _ = tokio::time::sleep(IDLE_POLL_INTERVAL) => continue,
            }
        }

        for job in claimed {
            process_single_job(&state, &worker_id, &job).await;
        }
    }
}

async fn process_single_job(state: &AppState, worker_id: &str, job: &Job) {
    process_single_job_with_lease(state, worker_id, job, JOB_LEASE_MS).await;
}

/// Executes a claimed job while periodically renewing its lease until execution finishes.
pub async fn process_single_job_with_lease(
    state: &AppState,
    worker_id: &str,
    job: &Job,
    lease_ms: i64,
) {
    let lease_guard = LeaseRenewalGuard::spawn(
        state.repos.jobs.clone(),
        job.id,
        worker_id.to_string(),
        lease_ms,
    );

    let result = match serde_json::from_value::<JobPayload>(job.payload_json.clone()) {
        Ok(JobPayload::GenerateVariants { object_id }) => {
            handle_generate_variants(state, object_id).await
        }
        Ok(JobPayload::DeleteObject { object_id }) => {
            handle_delete_object(state, object_id).await
        }
        Err(err) => Err(CoreError::InvalidRequest(format!("invalid job payload: {err}"))),
    };

    // Stop renewal before transitioning the job out of `running`.
    lease_guard.stop().await;

    let now_ms = now_utc_ms();
    match result {
        Ok(()) => {
            crate::metrics::global().record_worker_job(job.job_type, true);
            if let Err(err) = state.repos.jobs.complete(job.id, worker_id, now_ms).await {
                tracing::warn!(job_id = job.id, error = %err, "failed marking job done");
            }
        }
        Err(err) => {
            crate::metrics::global().record_worker_job(job.job_type, false);
            let jitter = (job.id.unsigned_abs() * 137) % 1_000;
            let delay = compute_job_backoff_ms(job.attempts, jitter);
            let next_run = now_ms.saturating_add(delay);
            let msg = err.to_string();
            tracing::warn!(job_id = job.id, job_type = job.job_type.as_str(), error = %msg, "job execution failed");
            if let Err(db_err) = state
                .repos
                .jobs
                .fail_with_backoff(job.id, worker_id, &msg, next_run, now_ms)
                .await
            {
                tracing::warn!(job_id = job.id, error = %db_err, "failed updating failed job backoff");
            }
        }
    }
}

/// Processes `generate_variants` for a single physical storage object.
pub async fn handle_generate_variants(state: &AppState, object_id: i64) -> Result<(), CoreError> {
    let Some(obj) = state.repos.storage_objects.find_by_id(object_id).await? else {
        return Ok(());
    };
    if obj.state != StorageObjectState::Active {
        return Ok(());
    }
    if is_svg_mime(&obj.mime) || obj.mime == "image/avif" {
        return Ok(());
    }

    let backend = state.storage.get(obj.strategy_id).ok_or_else(|| {
        CoreError::Storage(format!("storage strategy {} not loaded", obj.strategy_id))
    })?;

    let original_bytes = collect_stream(backend.get_stream(&obj.object_key).await?).await?;
    let specs = vec![
        VariantSpec {
            variant_key: VariantKey::Medium,
            max_px: state.config.media.medium_max_px,
            quality: 82,
        },
        VariantSpec {
            variant_key: VariantKey::Thumb,
            max_px: state.config.media.thumb_max_px,
            quality: 80,
        },
    ];

    let generated_variants = state
        .media
        .generate_variants_batch(original_bytes, specs, &state.media_limits)
        .await?;

    // Upload all generated variants concurrently to object storage.
    let mut prepared = Vec::with_capacity(generated_variants.len());
    let mut join_set = JoinSet::new();
    for generated in generated_variants {
        let variant_object_key = format!(
            "variants/{}/{}.{}",
            generate_object_uuid(),
            generated.variant_key.as_str(),
            generated.ext
        );
        let req = PutObjectRequest {
            key: variant_object_key.clone(),
            content_type: generated.mime.clone(),
            cache_control: Some("public, max-age=31536000, immutable".to_string()),
            content_length: Some(generated.bytes.len() as u64),
        };
        let bytes = generated.bytes.clone();
        let backend_c = backend.clone();
        join_set.spawn(async move {
            backend_c.put_bytes(req, bytes).await?;
            Ok::<_, CoreError>(())
        });
        prepared.push((variant_object_key, generated));
    }

    let mut upload_err: Option<CoreError> = None;
    while let Some(res) = join_set.join_next().await {
        match res {
            Ok(Ok(())) => {}
            Ok(Err(err)) if upload_err.is_none() => upload_err = Some(err),
            Err(join_err) if upload_err.is_none() => {
                upload_err = Some(CoreError::Internal(format!(
                    "variant upload task failed: {join_err}"
                )));
            }
            _ => {}
        }
    }
    if let Some(err) = upload_err {
        cleanup_uploaded_keys(&*backend, &prepared).await;
        return Err(err);
    }

    // Guard against race where object was marked deleting while resizing/uploading ran.
    let still_active = match state.repos.storage_objects.find_by_id(object_id).await {
        Ok(obj_opt) => obj_opt.is_some_and(|fresh| fresh.state == StorageObjectState::Active),
        Err(err) => {
            cleanup_uploaded_keys(&*backend, &prepared).await;
            return Err(err);
        }
    };
    if !still_active {
        cleanup_uploaded_keys(&*backend, &prepared).await;
        return Ok(());
    }

    let now_ms = now_utc_ms();
    let batch_inputs: Vec<NewImageVariant> = prepared
        .iter()
        .map(|(variant_object_key, generated)| NewImageVariant {
            object_id,
            variant_key: generated.variant_key,
            object_key: variant_object_key.clone(),
            mime: generated.mime.clone(),
            width: generated.width as i32,
            height: generated.height as i32,
            size_bytes: generated.bytes.len() as i64,
            now_ms,
        })
        .collect();

    let (persisted, replaced_keys) = match state
        .repos
        .image_variants
        .upsert_batch_returning_replaced(batch_inputs)
        .await
    {
        Ok(result) => result,
        Err(err) => {
            cleanup_uploaded_keys(&*backend, &prepared).await;
            return Err(err);
        }
    };

    for variant in persisted {
        state
            .caches
            .variant_meta
            .insert(
                (object_id, variant.variant_key),
                CachedVariant::Ready(variant),
            )
            .await;
    }
    for old_key in replaced_keys {
        state
            .caches
            .invalidate_media_bytes(obj.strategy_id, &old_key)
            .await;
        if let Err(err) = backend.delete(&old_key).await {
            tracing::warn!(
                object_id,
                object_key = %old_key,
                error = %err,
                "failed deleting superseded variant object"
            );
        }
    }

    Ok(())
}

async fn cleanup_uploaded_keys(
    backend: &dyn xlmage_core::StorageBackend,
    prepared: &[(String, xlmage_core::GeneratedVariant)],
) {
    for (key, _) in prepared {
        if let Err(err) = backend.delete(key).await {
            tracing::warn!(object_key = %key, error = %err, "failed cleaning up orphan variant object");
        }
    }
}

/// Processes `delete_object`: idempotently deletes variants then original, invalidates caches,
/// and marks `deleted`.
pub async fn handle_delete_object(state: &AppState, object_id: i64) -> Result<(), CoreError> {
    let Some(obj) = state.repos.storage_objects.find_by_id(object_id).await? else {
        return Ok(());
    };
    if obj.state != StorageObjectState::Deleting {
        return Ok(());
    }

    let backend = state.storage.get(obj.strategy_id).ok_or_else(|| {
        CoreError::Storage(format!("storage strategy {} not loaded", obj.strategy_id))
    })?;

    state.caches.invalidate_object_variants(object_id).await;
    state
        .caches
        .invalidate_media_bytes(obj.strategy_id, &obj.object_key)
        .await;

    let variants = state.repos.image_variants.list_by_object(object_id).await?;
    let mut delete_set = JoinSet::new();
    for v in variants {
        state
            .caches
            .invalidate_media_bytes(obj.strategy_id, &v.object_key)
            .await;
        let backend_c = backend.clone();
        let key = v.object_key;
        delete_set.spawn(async move { backend_c.delete(&key).await });
    }
    let mut delete_err: Option<CoreError> = None;
    while let Some(res) = delete_set.join_next().await {
        match res {
            Ok(Ok(())) => {}
            Ok(Err(err)) if delete_err.is_none() => delete_err = Some(err),
            Err(join_err) if delete_err.is_none() => {
                delete_err = Some(CoreError::Internal(format!(
                    "variant delete task failed: {join_err}"
                )));
            }
            _ => {}
        }
    }
    if let Some(err) = delete_err {
        return Err(err);
    }
    backend.delete(&obj.object_key).await?;

    let _ = state
        .repos
        .storage_objects
        .mark_deleted(object_id, now_utc_ms())
        .await?;
    Ok(())
}

async fn collect_stream(mut stream: ByteStream) -> Result<Bytes, CoreError> {
    let mut out = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        out.extend_from_slice(&chunk?);
    }
    Ok(Bytes::from(out))
}

async fn run_ttl_sweep_loop(state: AppState) {
    let interval = Duration::from_secs(state.config.worker.ttl_sweep_interval_secs.max(1));
    loop {
        tokio::select! {
            _ = state.shutdown.cancelled() => {
                tracing::info!("TTL sweep worker shutting down");
                break;
            }
            _ = tokio::time::sleep(interval) => {
                if let Err(err) = run_ttl_sweep_once(&state).await {
                    tracing::warn!(error = %err, "TTL expiration sweep failed");
                }
            }
        }
    }
}

/// Runs a single TTL expiration sweep and releases object refs for expired images.
pub async fn run_ttl_sweep_once(state: &AppState) -> Result<usize, CoreError> {
    let now_ms = now_utc_ms();
    let expired_ids = state.repos.images.sweep_expired_images(now_ms, 100).await?;
    for id in &expired_ids {
        if let Ok(Some(img)) = state.repos.images.find_by_id(*id).await {
            state.caches.invalidate_public_meta(img.short_id.as_str()).await;
        }
    }

    let cleanup_ids = state.repos.images.list_expired_for_cleanup(100).await?;
    let mut woke_delete_count: usize = 0;
    let mut stats_dirty = !expired_ids.is_empty();
    for id in &cleanup_ids {
        if let DeleteImageOutcome::Deleted {
            object_id,
            object_marked_deleting: true,
            ..
        } = state
            .repos
            .images
            .soft_delete_and_release_object(*id, None, now_ms)
            .await?
        {
            state.caches.invalidate_object_variants(object_id).await;
            woke_delete_count += 1;
            stats_dirty = true;
        }
    }
    if stats_dirty {
        state.caches.invalidate_stats();
    }
    if woke_delete_count > 1 {
        state.job_notify.notify_waiters();
        state.job_notify.notify_one();
    } else if woke_delete_count == 1 {
        state.job_notify.notify_one();
    }

    let _ = state.repos.sessions.purge_expired(now_ms).await;
    Ok(expired_ids.len())
}
