//! Background persistent `jobs` consumer and TTL expiration sweep loops.
//!
//! Handles:
//! - `generate_variants`: creates `thumb` and `medium` WebP derivatives with race check against deletion.
//! - `delete_object`: idempotently deletes all variant keys + original object key, then marks `deleted`.
//! - Lease recovery (`requeue_expired_leases`) on startup and periodically.
//! - Periodic TTL sweep (`sweep_expired_images` + reference-count release).

use std::time::Duration;

use bytes::Bytes;
use tokio::task::JoinHandle;
use xlmage_core::security::generate_object_uuid;
use xlmage_core::{
    ByteStream, CoreError, Job, JobPayload, NewImageVariant, PutObjectRequest,
    compute_job_backoff_ms, now_utc_ms,
};
use xlmage_shared::{StorageObjectState, VariantKey, is_svg_mime};

use crate::state::AppState;

/// Default job lease duration (120s, `docs/design.md` 6.4).
pub const JOB_LEASE_MS: i64 = 120_000;

/// Maximum graceful drain duration on shutdown (`docs/design.md` 6.4).
pub const WORKER_DRAIN_TIMEOUT: Duration = Duration::from_secs(15);

/// Poll interval when no runnable jobs are available.
const IDLE_POLL_INTERVAL: Duration = Duration::from_millis(500);

/// Interval between expired-lease recovery sweeps.
const LEASE_SWEEP_INTERVAL: Duration = Duration::from_secs(30);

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
        handles.push(tokio::spawn(async move {
            run_job_worker_loop(s, worker_id).await;
        }));
    }

    let sweep_state = state.clone();
    handles.push(tokio::spawn(async move {
        run_ttl_sweep_loop(sweep_state).await;
    }));

    handles
}

async fn run_job_worker_loop(state: AppState, worker_id: String) {
    // Reclaim any stale leases left behind by a previous crashed process immediately.
    if let Err(err) = state.repos.jobs.requeue_expired_leases(now_utc_ms()).await {
        tracing::warn!(worker_id = %worker_id, error = %err, "initial lease recovery failed");
    }

    let mut last_lease_sweep = std::time::Instant::now();

    loop {
        if state.shutdown.is_cancelled() {
            tracing::info!(worker_id = %worker_id, "job worker shutting down");
            break;
        }

        if last_lease_sweep.elapsed() >= LEASE_SWEEP_INTERVAL {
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
                _ = tokio::time::sleep(IDLE_POLL_INTERVAL) => continue,
            }
        }

        for job in claimed {
            process_single_job(&state, &worker_id, &job).await;
        }
    }
}

async fn process_single_job(state: &AppState, worker_id: &str, job: &Job) {
    let result = match serde_json::from_value::<JobPayload>(job.payload_json.clone()) {
        Ok(JobPayload::GenerateVariants { object_id }) => {
            handle_generate_variants(state, object_id).await
        }
        Ok(JobPayload::DeleteObject { object_id }) => {
            handle_delete_object(state, object_id).await
        }
        Err(err) => Err(CoreError::InvalidRequest(format!("invalid job payload: {err}"))),
    };

    let now_ms = now_utc_ms();
    match result {
        Ok(()) => {
            if let Err(err) = state.repos.jobs.complete(job.id, worker_id, now_ms).await {
                tracing::warn!(job_id = job.id, error = %err, "failed marking job done");
            }
        }
        Err(err) => {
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
    let specs = [
        (VariantKey::Thumb, state.config.media.thumb_max_px, 80_u8),
        (VariantKey::Medium, state.config.media.medium_max_px, 82_u8),
    ];

    for (variant_key, max_px, quality) in specs {
        let generated = state
            .media
            .generate_variant(
                original_bytes.clone(),
                variant_key,
                max_px,
                quality,
                &state.media_limits,
            )
            .await?;

        let variant_object_key = format!(
            "variants/{}/{}.{}",
            generate_object_uuid(),
            variant_key.as_str(),
            generated.ext
        );
        let req = PutObjectRequest {
            key: variant_object_key.clone(),
            content_type: generated.mime.clone(),
            cache_control: Some("public, max-age=31536000, immutable".to_string()),
            content_length: Some(generated.bytes.len() as u64),
        };
        backend.put_bytes(req, generated.bytes.clone()).await?;

        // Guard against race where object was marked deleting while resizing ran.
        let still_active = state
            .repos
            .storage_objects
            .find_by_id(object_id)
            .await?
            .is_some_and(|fresh| fresh.state == StorageObjectState::Active);
        if !still_active {
            let _ = backend.delete(&variant_object_key).await;
            return Ok(());
        }

        let new_var = NewImageVariant {
            object_id,
            variant_key,
            object_key: variant_object_key.clone(),
            mime: generated.mime,
            width: generated.width as i32,
            height: generated.height as i32,
            size_bytes: generated.bytes.len() as i64,
            now_ms: now_utc_ms(),
        };
        if let Err(err) = state.repos.image_variants.upsert(new_var).await {
            let _ = backend.delete(&variant_object_key).await;
            return Err(err);
        }
    }

    Ok(())
}

/// Processes `delete_object`: idempotently deletes variants then original, then marks `deleted`.
pub async fn handle_delete_object(state: &AppState, object_id: i64) -> Result<(), CoreError> {
    let Some(obj) = state.repos.storage_objects.find_by_id(object_id).await? else {
        return Ok(());
    };
    if obj.state == StorageObjectState::Deleted {
        return Ok(());
    }

    let backend = state.storage.get(obj.strategy_id).ok_or_else(|| {
        CoreError::Storage(format!("storage strategy {} not loaded", obj.strategy_id))
    })?;

    let variants = state.repos.image_variants.list_by_object(object_id).await?;
    for v in variants {
        backend.delete(&v.object_key).await?;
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
    for id in &cleanup_ids {
        let _ = state
            .repos
            .images
            .soft_delete_and_release_object(*id, None, now_ms)
            .await?;
    }

    let _ = state.repos.sessions.purge_expired(now_ms).await;
    Ok(expired_ids.len())
}
