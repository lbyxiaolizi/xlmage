//! Storage write and atomic DB persistence for new, deduplicated, and instant uploads.

use bytes::Bytes;
use xlmage_core::security::{KeyTemplateContext, generate_object_uuid, render_key_template};
use xlmage_core::{
    CoreError, ImageRecord, JobPayload, NewImageRecord, NewJob, NewStorageObject, PutObjectRequest,
    StorageStrategy,
};
use xlmage_shared::{ImageState, ImageVisibility, ShortId};

use crate::state::AppState;

pub(super) struct PersistUploadInput<'a> {
    pub strategy: &'a StorageStrategy,
    pub owner_id: Option<i64>,
    pub short_id: ShortId,
    pub original_filename: String,
    pub visibility: ImageVisibility,
    pub delete_token_hash: String,
    pub expires_at: Option<i64>,
    pub album_db_id: Option<i64>,
    pub now_ms: i64,
    pub final_bytes: Bytes,
    pub final_mime: String,
    pub final_ext: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub is_animated: bool,
    pub final_blake3: String,
    pub final_sha256: String,
    pub enqueue_variants: bool,
}

pub(super) struct PersistedUpload {
    pub image: ImageRecord,
    pub object_key: String,
    pub deduplicated: bool,
}

/// Executes Steps 7–9 of `docs/design.md` §6.1: per-tenant dedup lookup + atomic DB transaction
/// (including optional `album_images` insertion) with race retry and storage rollback on failure.
pub(super) async fn persist_uploaded_image(
    state: &AppState,
    input: PersistUploadInput<'_>,
) -> Result<PersistedUpload, CoreError> {
    let backend = state.storage.get(input.strategy.id).ok_or_else(|| {
        CoreError::Storage(format!(
            "storage strategy {} is not loaded",
            input.strategy.id
        ))
    })?;

    let final_size = input.final_bytes.len() as u64;
    let mut deduplicated = false;
    let mut created_image = None;
    let mut persisted_object_key = String::new();
    let mut spawned_variant_job = false;

    for attempt in 0..2 {
        // Step 7: Per-tenant dedup lookup (NEVER for guests where owner_id is None).
        if let Some(uid) = input.owner_id
            && let Some(existing) = state
                .repos
                .storage_objects
                .find_active_by_dedup(uid, input.strategy.id, &input.final_blake3)
                .await?
        {
            let img_rec = NewImageRecord {
                short_id: input.short_id.clone(),
                object_id: existing.id,
                owner_id: input.owner_id,
                original_filename: input.original_filename.clone(),
                visibility: input.visibility,
                state: ImageState::Active,
                delete_token_hash: Some(input.delete_token_hash.clone()),
                expires_at: input.expires_at,
                now_ms: input.now_ms,
            };
            // Atomic ref_count bump + optional album association guarded by state = 'active'.
            if let Some(inserted) = state
                .repos
                .images
                .create_deduplicated_image(existing.id, img_rec, input.album_db_id, input.now_ms)
                .await?
            {
                deduplicated = true;
                persisted_object_key = existing.object_key;
                created_image = Some(inserted);
                break;
            }
            // Race: object transitioned to 'deleting' concurrently; fall through to Step 8.
        }

        // Step 8: Render safe object key (always contains {uuid}) and upload to object storage.
        let object_key = render_key_template(
            &input.strategy.key_template,
            &KeyTemplateContext {
                timestamp_ms: input.now_ms,
                uuid: generate_object_uuid(),
                ext: input.final_ext.clone(),
                blake3_hex: Some(input.final_blake3.clone()),
            },
        )?;

        let cache_control = if input.visibility == ImageVisibility::Public {
            Some("public, max-age=31536000, immutable".to_string())
        } else {
            Some("private, no-store".to_string())
        };
        let put_req = PutObjectRequest {
            key: object_key.clone(),
            content_type: input.final_mime.clone(),
            cache_control,
            content_length: Some(final_size),
        };
        backend.put_bytes(put_req, input.final_bytes.clone()).await?;

        // Step 9: DB transaction inserting storage_objects + images + optional album_images + job.
        let new_obj = NewStorageObject {
            owner_id: input.owner_id,
            strategy_id: input.strategy.id,
            object_key: object_key.clone(),
            blake3: input.final_blake3.clone(),
            sha256: input.final_sha256.clone(),
            size_bytes: final_size as i64,
            mime: input.final_mime.clone(),
            width: input.width.map(|w| w as i32),
            height: input.height.map(|h| h as i32),
            is_animated: input.is_animated,
            now_ms: input.now_ms,
        };
        let new_img = NewImageRecord {
            short_id: input.short_id.clone(),
            object_id: 0, // populated inside create_with_new_object
            owner_id: input.owner_id,
            original_filename: input.original_filename.clone(),
            visibility: input.visibility,
            state: ImageState::Active,
            delete_token_hash: Some(input.delete_token_hash.clone()),
            expires_at: input.expires_at,
            now_ms: input.now_ms,
        };
        let variant_job = if input.enqueue_variants {
            Some(NewJob::from_payload(
                &JobPayload::GenerateVariants { object_id: 0 },
                5,
                input.now_ms,
                input.now_ms,
            ))
        } else {
            None
        };

        match state
            .repos
            .images
            .create_with_new_object(new_obj, new_img, variant_job, input.album_db_id)
            .await
        {
            Ok((_obj, img, job)) => {
                persisted_object_key = object_key;
                spawned_variant_job = job.is_some();
                created_image = Some(img);
                break;
            }
            Err(CoreError::Conflict(_)) if attempt == 0 => {
                // Concurrent dedup unique-index race: safely delete our redundant UUID-keyed object and retry Step 7.
                if let Err(del_err) = backend.delete(&object_key).await {
                    tracing::warn!(error = %del_err, "failed removing redundant object after dedup conflict");
                }
                continue;
            }
            Err(err) => {
                if let Err(del_err) = backend.delete(&object_key).await {
                    tracing::warn!(error = %del_err, "failed rolling back object after DB error");
                }
                return Err(err);
            }
        }
    }

    if spawned_variant_job {
        state.job_notify.notify_one();
    }

    let image = created_image.ok_or_else(|| {
        CoreError::Conflict("upload conflicted with concurrent deduplication".to_string())
    })?;

    Ok(PersistedUpload {
        image,
        object_key: persisted_object_key,
        deduplicated,
    })
}

/// Atomically increments `ref_count`, creates the new image record, and attaches optional `album_id`.
pub(super) async fn persist_instant_image(
    state: &AppState,
    object_id: i64,
    img_rec: NewImageRecord,
    album_db_id: Option<i64>,
    now_ms: i64,
) -> Result<ImageRecord, CoreError> {
    state
        .repos
        .images
        .create_deduplicated_image(object_id, img_rec, album_db_id, now_ms)
        .await?
        .ok_or_else(|| {
            CoreError::Conflict(
                "existing object is no longer active; direct upload required".to_string(),
            )
        })
}
