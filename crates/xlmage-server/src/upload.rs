//! Primary upload pipeline (`POST /api/v1/upload`), read-only precheck
//! (`POST /api/v1/upload/precheck`), and policy-checked instant-upload commit
//! (`POST /api/v1/upload/instant`), implementing `docs/design.md` section 6.1.

use std::path::{Path, PathBuf};
use std::str::FromStr;

use axum::Json;
use axum::extract::{Multipart, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use bytes::Bytes;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use xlmage_core::security::{
    KeyTemplateContext, generate_object_uuid, generate_opaque_token, generate_short_id,
    hex_encode_lower, render_key_template, sha256_hex,
};
use xlmage_core::{
    CoreError, JobPayload, NewImageRecord, NewJob, NewStorageObject, PrecomputedHashes,
    ProcessImageOptions, PutObjectRequest, RateLimitDecision, RateLimitQuota, RoleGroup,
    StorageStrategy, now_utc_ms,
};
use xlmage_shared::{
    ApiResponse, DEFAULT_SHORT_ID_LEN, ImageState, ImageVisibility, Permission, ShortId,
    UploadDataDto, UploadInstantRequest, UploadPrecheckRequest, UploadPrecheckResponse,
    format_timestamp_rfc3339, is_svg_mime, sanitize_display_filename,
};

use crate::auth::{AuthContext, load_guest_group, require_auth_mut, resolve_optional_auth};
use crate::error::{AppError, trace_id_from_ext};
use crate::middleware::ClientIp;
use crate::state::AppState;
use crate::urls::{
    build_image_links, image_delete_url, image_primary_url_parts, image_variant_url,
    image_viewer_url,
};

const MAX_SNIFF_HEADER_BYTES: usize = 64 * 1024;
const IN_MEMORY_SPOOL_LIMIT: usize = 4 * 1024 * 1024;
const MAX_EXPIRES_IN_SECONDS: u64 = 10 * 365 * 24 * 3600; // 10 years

/// RAII guard guaranteeing temporary upload files are deleted exactly once on every exit path.
struct TempFileGuard {
    path: Option<PathBuf>,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &Path {
        self.path
            .as_deref()
            .expect("TempFileGuard path already cleaned up")
    }

    async fn cleanup(mut self) {
        if let Some(path) = self.path.take() {
            let _ = tokio::fs::remove_file(path).await;
        }
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

enum StagedPayload {
    Memory(Bytes),
    File(TempFileGuard),
}

impl StagedPayload {
    async fn cleanup(self) {
        if let Self::File(guard) = self {
            guard.cleanup().await;
        }
    }
}

struct StagedUpload {
    payload: StagedPayload,
    original_filename: String,
    blake3_hex: String,
    sha256_hex: String,
}

impl StagedUpload {
    async fn cleanup(self) {
        self.payload.cleanup().await;
    }
}

#[derive(Default)]
struct UploadFormFields {
    strategy_id: Option<i64>,
    album_id: Option<ShortId>,
    visibility: Option<ImageVisibility>,
    expires_in_seconds: Option<u64>,
}

/// `POST /api/v1/upload` — streaming multipart upload with magic sniffing, SVG quarantine,
/// bomb limits, EXIF orientation + strip, per-tenant dedup, storage persistence, and async variants.
pub async fn upload_image(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    multipart: Multipart,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/upload";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    match execute_upload(&state, &headers, &client_ip, multipart, instance, &trace_id, false).await {
        Ok(data) => (
            StatusCode::CREATED,
            Json(ApiResponse::ok("uploaded", data)),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

/// Core streaming upload pipeline shared by `POST /api/v1/upload` and zero-JS guest form `POST /upload`.
///
/// When `guest_only` is `true`, all authentication headers/cookies and override form fields
/// (`strategy_id`, `album_id`, `visibility`, `expires_in_seconds`) are ignored so the upload
/// runs strictly under the guest role group (`id = 0`) policy with no CSRF bypass or elevation.
/// When `auth.is_none()` on `POST /api/v1/upload`, `visibility` is forced to `Public` and
/// `strategy_id`/`album_id` are ignored while `expires_in_seconds` remains supported for TTL.
pub(crate) async fn execute_upload(
    state: &AppState,
    headers: &HeaderMap,
    client_ip: &str,
    mut multipart: Multipart,
    instance: &str,
    trace_id: &str,
    guest_only: bool,
) -> Result<UploadDataDto, AppError> {
    // Step 1: Authentication & role group resolution.
    let auth: Option<AuthContext> = if guest_only {
        None
    } else {
        resolve_optional_auth(state, headers)
            .await
            .map_err(|err| AppError::from_core(err, instance, trace_id))?
    };

    let group: RoleGroup = if let Some(ref a) = auth {
        a.verify_csrf_if_session(headers)
            .map_err(|err| AppError::from_core(err, instance, trace_id))?;
        a.require_permission(Permission::Upload)
            .map_err(|err| AppError::from_core(err, instance, trace_id))?;
        if !a.group.can_upload {
            return Err(AppError::from_core(
                CoreError::Forbidden("upload is disabled for your role group".to_string()),
                instance,
                trace_id,
            ));
        }
        a.group.clone()
    } else {
        let guest = load_guest_group(state)
            .await
            .map_err(|err| AppError::from_core(err, instance, trace_id))?;
        if !guest.can_upload {
            return Err(AppError::from_core(
                CoreError::GuestUploadDisabled,
                instance,
                trace_id,
            ));
        }
        guest
    };

    // Step 2: Rate limit & concurrency guard.
    let rl_key = match &auth {
        Some(a) => format!("upload:user:{}", a.user.id),
        None => format!("upload:ip:{client_ip}"),
    };
    let quota = RateLimitQuota::from_role_group(&group.config());
    if let RateLimitDecision::Limited {
        retry_after_secs, ..
    } = state.rate_limiter.check(&rl_key, quota)
    {
        return Err(AppError::rate_limited(retry_after_secs, instance, trace_id));
    }

    let Some(_concurrency_permit) = state.try_acquire_upload_permit(&group) else {
        return Err(AppError::rate_limited(2, instance, trace_id));
    };

    let max_bytes =
        (group.max_file_bytes.max(1) as u64).min(state.config.server.global_max_body_bytes);

    // Step 3: Stream multipart fields into a UUID-named temp file while computing BLAKE3 + SHA-256.
    let mut staged: Option<StagedUpload> = None;
    let mut form = UploadFormFields::default();

    let parse_res: Result<(), AppError> = async {
        loop {
            let field = match multipart.next_field().await {
                Ok(Some(f)) => f,
                Ok(None) => break,
                Err(err) => {
                    let msg = err.body_text();
                    if msg.to_ascii_lowercase().contains("length limit") {
                        return Err(AppError::from_core(
                            CoreError::FileTooLarge {
                                actual: max_bytes.saturating_add(1),
                                limit: max_bytes,
                            },
                            instance,
                            trace_id,
                        ));
                    }
                    return Err(AppError::from_core(
                        CoreError::InvalidRequest(format!("invalid multipart payload: {msg}")),
                        instance,
                        trace_id,
                    ));
                }
            };

            let name = field.name().unwrap_or("").to_string();
            match name.as_str() {
                "file" | "image" | "smfile" => {
                    if staged.is_some() {
                        return Err(AppError::from_core(
                            CoreError::InvalidRequest(
                                "only one file field is permitted".to_string(),
                            ),
                            instance,
                            trace_id,
                        ));
                    }
                    let raw_filename = field.file_name().unwrap_or("image").to_string();
                    let safe_filename = sanitize_display_filename(&raw_filename);
                    let s = stream_field_to_temp(state, field, safe_filename, max_bytes)
                        .await
                        .map_err(|err| AppError::from_core(err, instance, trace_id))?;
                    staged = Some(s);
                }
                "strategy_id" if !guest_only && auth.is_some() => {
                    let txt = field.text().await.unwrap_or_default();
                    let trimmed = txt.trim();
                    if !trimmed.is_empty() {
                        match trimmed.parse::<i64>() {
                            Ok(id) => form.strategy_id = Some(id),
                            Err(_) => {
                                return Err(AppError::from_core(
                                    CoreError::InvalidStrategy(
                                        "strategy_id must be an integer".to_string(),
                                    ),
                                    instance,
                                    trace_id,
                                ));
                            }
                        }
                    }
                }
                "album_id" if !guest_only && auth.is_some() => {
                    let txt = field.text().await.unwrap_or_default();
                    let trimmed = txt.trim();
                    if !trimmed.is_empty() {
                        let id = ShortId::parse(trimmed).map_err(|e| {
                            AppError::from_core(CoreError::from(e), instance, trace_id)
                        })?;
                        form.album_id = Some(id);
                    }
                }
                "visibility" if !guest_only && auth.is_some() => {
                    let txt = field.text().await.unwrap_or_default();
                    let trimmed = txt.trim();
                    if !trimmed.is_empty() {
                        let vis = ImageVisibility::from_str(trimmed).map_err(|e| {
                            AppError::from_core(CoreError::from(e), instance, trace_id)
                        })?;
                        form.visibility = Some(vis);
                    }
                }
                "expires_in_seconds" if !guest_only => {
                    let txt = field.text().await.unwrap_or_default();
                    let trimmed = txt.trim();
                    if !trimmed.is_empty() {
                        match trimmed.parse::<u64>() {
                            Ok(secs) if secs > 0 && secs <= MAX_EXPIRES_IN_SECONDS => {
                                form.expires_in_seconds = Some(secs);
                            }
                            _ => {
                                return Err(AppError::from_core(
                                    CoreError::InvalidRequest(
                                        "expires_in_seconds must be a positive integer (max 10 years)"
                                            .to_string(),
                                    ),
                                    instance,
                                    trace_id,
                                ));
                            }
                        }
                    }
                }
                _ => {
                    // Ignore unknown metadata fields safely without buffering indefinitely.
                }
            }
        }
        Ok(())
    }
    .await;

    if let Err(err) = parse_res {
        if let Some(s) = staged {
            s.cleanup().await;
        }
        return Err(err);
    }

    let Some(staged) = staged else {
        return Err(AppError::from_core(
            CoreError::InvalidRequest(
                "missing file field (expected 'file', 'image', or 'smfile')".to_string(),
            ),
            instance,
            trace_id,
        ));
    };

    let validated = async {
        let visibility = if auth.is_some() {
            form.visibility.unwrap_or(ImageVisibility::Public)
        } else {
            ImageVisibility::Public
        };
        if !visibility.is_mvp_db_supported() {
            return Err(CoreError::InvalidRequest(
                "visibility 'unlisted' is not supported in MVP".to_string(),
            ));
        }

        let strategy = resolve_group_strategy(state, group.id, form.strategy_id).await?;
        let target_album = validate_target_album(state, auth.as_ref(), form.album_id.as_ref()).await?;

        Ok((visibility, strategy, target_album))
    }
    .await;

    let (visibility, strategy, target_album) = match validated {
        Ok(v) => v,
        Err(err) => {
            staged.cleanup().await;
            return Err(AppError::from_core(err, instance, trace_id));
        }
    };

    complete_staged_upload(
        state,
        staged,
        auth.as_ref(),
        &group,
        &strategy,
        visibility,
        form.expires_in_seconds,
        target_album.as_ref().map(|a| a.id),
        client_ip,
    )
    .await
    .map_err(|err| AppError::from_core(err, instance, trace_id))
}

async fn stream_field_to_temp(
    state: &AppState,
    mut field: axum::extract::multipart::Field<'_>,
    original_filename: String,
    max_bytes: u64,
) -> Result<StagedUpload, CoreError> {
    let mut mem_buf: Vec<u8> = Vec::new();
    let mut spilled: Option<(TempFileGuard, tokio::fs::File)> = None;
    let mut blake3_hasher = blake3::Hasher::new();
    let mut sha256_hasher = Sha256::new();
    let mut total: u64 = 0;

    let stream_res: Result<StagedPayload, CoreError> = async {
        while let Some(chunk) = field.chunk().await.map_err(|e| {
            CoreError::InvalidRequest(format!("failed reading upload stream: {}", e.body_text()))
        })? {
            total = total.saturating_add(chunk.len() as u64);
            if total > max_bytes {
                return Err(CoreError::FileTooLarge {
                    actual: total,
                    limit: max_bytes,
                });
            }
            blake3_hasher.update(&chunk);
            sha256_hasher.update(&chunk);

            if let Some((_, ref mut file)) = spilled {
                file.write_all(&chunk).await.map_err(|e| {
                    CoreError::Internal(format!("failed writing upload temp file: {e}"))
                })?;
            } else if mem_buf.len().saturating_add(chunk.len()) <= IN_MEMORY_SPOOL_LIMIT {
                if mem_buf.is_empty() {
                    mem_buf.reserve(chunk.len().clamp(16 * 1024, IN_MEMORY_SPOOL_LIMIT));
                }
                mem_buf.extend_from_slice(&chunk);
            } else {
                let temp_path = state
                    .config
                    .media
                    .temp_dir
                    .join(format!("{}.upload", generate_object_uuid()));
                let guard = TempFileGuard::new(temp_path.clone());
                let file_res = tokio::fs::File::create(&temp_path).await;
                let mut file = match file_res {
                    Ok(f) => f,
                    Err(e) => {
                        guard.cleanup().await;
                        return Err(CoreError::Internal(format!(
                            "failed to create upload temp file: {e}"
                        )));
                    }
                };
                if !mem_buf.is_empty() {
                    if let Err(e) = file.write_all(&mem_buf).await {
                        drop(file);
                        guard.cleanup().await;
                        return Err(CoreError::Internal(format!(
                            "failed spilling upload buffer: {e}"
                        )));
                    }
                    mem_buf = Vec::new();
                }
                if let Err(e) = file.write_all(&chunk).await {
                    drop(file);
                    guard.cleanup().await;
                    return Err(CoreError::Internal(format!(
                        "failed writing upload temp file: {e}"
                    )));
                }
                spilled = Some((guard, file));
            }
        }

        if let Some((guard, mut file)) = spilled.take() {
            if let Err(e) = file.flush().await {
                drop(file);
                guard.cleanup().await;
                return Err(CoreError::Internal(format!(
                    "failed flushing upload temp file: {e}"
                )));
            }
            drop(file);
            Ok(StagedPayload::File(guard))
        } else {
            if total == 0 {
                return Err(CoreError::InvalidRequest("uploaded file is empty".to_string()));
            }
            Ok(StagedPayload::Memory(Bytes::from(mem_buf)))
        }
    }
    .await;

    let payload = match stream_res {
        Ok(p) => p,
        Err(err) => {
            if let Some((guard, file)) = spilled.take() {
                drop(file);
                guard.cleanup().await;
            }
            return Err(err);
        }
    };

    let b3 = blake3_hasher.finalize().to_hex().to_string();
    let s256 = hex_encode_lower(sha256_hasher.finalize().as_slice());

    Ok(StagedUpload {
        payload,
        original_filename,
        blake3_hex: b3,
        sha256_hex: s256,
    })
}

#[allow(clippy::too_many_arguments)]
async fn complete_staged_upload(
    state: &AppState,
    staged: StagedUpload,
    auth: Option<&AuthContext>,
    group: &RoleGroup,
    strategy: &StorageStrategy,
    visibility: ImageVisibility,
    expires_in_seconds: Option<u64>,
    album_db_id: Option<i64>,
    client_ip: &str,
) -> Result<UploadDataDto, CoreError> {
    let settings = state.system_settings().await?;

    // Step 4: Magic-byte sniffing from leading <= 64 KiB (never trust client Content-Type).
    let detected_res = async {
        let detected = match &staged.payload {
            StagedPayload::Memory(mem) => {
                let len = MAX_SNIFF_HEADER_BYTES.min(mem.len());
                state.media.detect_media(&mem[..len])?
            }
            StagedPayload::File(guard) => {
                let mut header_buf = vec![0u8; MAX_SNIFF_HEADER_BYTES];
                let mut f = tokio::fs::File::open(guard.path())
                    .await
                    .map_err(|e| CoreError::Internal(format!("failed reopening temp file: {e}")))?;
                let n = f.read(&mut header_buf).await.map_err(|e| {
                    CoreError::Internal(format!("failed reading temp file header: {e}"))
                })?;
                header_buf.truncate(n);
                state.media.detect_media(&header_buf)?
            }
        };

        if is_svg_mime(&detected.mime) && !settings.allow_svg_upload {
            return Err(CoreError::MimeNotAllowed(
                "Magic byte sniffing detected 'image/svg+xml', which is disallowed by policy."
                    .to_string(),
            ));
        }
        if !group.config().allows_mime(&detected.mime) {
            return Err(CoreError::MimeNotAllowed(format!(
                "MIME type '{}' is not allowed for this role group",
                detected.mime
            )));
        }
        Ok(detected)
    }
    .await;

    let detected = match detected_res {
        Ok(d) => d,
        Err(err) => {
            staged.cleanup().await;
            return Err(err);
        }
    };

    // Load staged bytes (zero-copy move from RAM spool, or single read from disk above 4 MiB).
    let raw_bytes = match staged.payload {
        StagedPayload::Memory(mem) => mem,
        StagedPayload::File(guard) => {
            let read_res = tokio::fs::read(guard.path()).await;
            guard.cleanup().await;
            Bytes::from(
                read_res
                    .map_err(|e| CoreError::Internal(format!("failed reading temp upload: {e}")))?,
            )
        }
    };

    // Step 5 & Step 6: Validate dimensions & normalize (EXIF orientation BEFORE strip, keep animations).
    let is_svg = is_svg_mime(&detected.mime);
    let is_avif = detected.mime == "image/avif";
    let (final_bytes, final_mime, final_ext, width, height, is_animated, final_blake3, final_sha256, enqueue_variants) =
        if is_svg || is_avif {
            // SVG is sandboxed as attachment; AVIF decoder isn't compiled into the MVP `image` crate.
            (
                raw_bytes,
                detected.mime,
                detected.ext,
                None,
                None,
                false,
                staged.blake3_hex,
                staged.sha256_hex,
                false,
            )
        } else {
            // Re-run detection beyond 64 KiB when needed so animated APNG/WebP/GIF markers are caught.
            let full_detected = if raw_bytes.len() <= MAX_SNIFF_HEADER_BYTES {
                detected
            } else {
                state.media.detect_media(&raw_bytes)?
            };
            let processed = state
                .media
                .process_upload_with_hashes(
                    raw_bytes,
                    ProcessImageOptions {
                        strip_exif: group.strip_exif,
                        save_format: group.save_format,
                        save_quality: group.save_quality,
                        is_animated: full_detected.is_animated,
                        limits: state.media_limits,
                    },
                    Some(PrecomputedHashes {
                        blake3: staged.blake3_hex,
                        sha256: staged.sha256_hex,
                    }),
                )
                .await?;
            (
                processed.bytes,
                processed.mime,
                processed.ext,
                Some(processed.width),
                Some(processed.height),
                full_detected.is_animated,
                processed.blake3,
                processed.sha256,
                true,
            )
        };

    let now_ms = now_utc_ms();
    let expires_at = expires_in_seconds.map(|s| now_ms.saturating_add((s as i64).saturating_mul(1_000)));
    let owner_id = auth.map(|a| a.user.id);
    let short_id = generate_short_id(DEFAULT_SHORT_ID_LEN)?;
    let delete_token = generate_opaque_token("del_", 32)?;
    let delete_token_hash = sha256_hex(delete_token.as_bytes());
    let final_size = final_bytes.len() as u64;

    let backend = state.storage.get(strategy.id).ok_or_else(|| {
        CoreError::Storage(format!("storage strategy {} is not loaded", strategy.id))
    })?;

    // Steps 7-9: Tenant-scoped dedup with race retry loop.
    let mut deduplicated = false;
    let mut created_image = None;
    let mut persisted_object_key = String::new();
    let mut spawned_variant_job = false;

    for attempt in 0..2 {
        // Step 7: Per-tenant dedup lookup (NEVER for guests where owner_id is None).
        if let Some(uid) = owner_id
            && let Some(existing) = state
                .repos
                .storage_objects
                .find_active_by_dedup(uid, strategy.id, &final_blake3)
                .await?
        {
            let img_rec = NewImageRecord {
                short_id: short_id.clone(),
                object_id: existing.id,
                owner_id,
                original_filename: staged.original_filename.clone(),
                visibility,
                state: ImageState::Active,
                delete_token_hash: Some(delete_token_hash.clone()),
                expires_at,
                now_ms,
            };
            // Atomic ref_count bump + optional album association guarded by state = 'active'.
            if let Some(inserted) = state
                .repos
                .images
                .create_deduplicated_image(existing.id, img_rec, album_db_id, now_ms)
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
            &strategy.key_template,
            &KeyTemplateContext {
                timestamp_ms: now_ms,
                uuid: generate_object_uuid(),
                ext: final_ext.clone(),
                blake3_hex: Some(final_blake3.clone()),
            },
        )?;

        let cache_control = if visibility == ImageVisibility::Public {
            Some("public, max-age=31536000, immutable".to_string())
        } else {
            Some("private, no-store".to_string())
        };
        let put_req = PutObjectRequest {
            key: object_key.clone(),
            content_type: final_mime.clone(),
            cache_control,
            content_length: Some(final_size),
        };
        backend.put_bytes(put_req, final_bytes.clone()).await?;

        // Step 9: DB transaction inserting storage_objects + images + optional generate_variants job.
        let new_obj = NewStorageObject {
            owner_id,
            strategy_id: strategy.id,
            object_key: object_key.clone(),
            blake3: final_blake3.clone(),
            sha256: final_sha256.clone(),
            size_bytes: final_size as i64,
            mime: final_mime.clone(),
            width: width.map(|w| w as i32),
            height: height.map(|h| h as i32),
            is_animated,
            now_ms,
        };
        let new_img = NewImageRecord {
            short_id: short_id.clone(),
            object_id: 0, // populated inside create_with_new_object
            owner_id,
            original_filename: staged.original_filename.clone(),
            visibility,
            state: ImageState::Active,
            delete_token_hash: Some(delete_token_hash.clone()),
            expires_at,
            now_ms,
        };
        let variant_job = if enqueue_variants {
            Some(NewJob::from_payload(
                &JobPayload::GenerateVariants { object_id: 0 },
                5,
                now_ms,
                now_ms,
            ))
        } else {
            None
        };

        match state
            .repos
            .images
            .create_with_new_object(new_obj, new_img, variant_job, album_db_id)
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

    let image = created_image
        .ok_or_else(|| CoreError::Conflict("upload conflicted with concurrent deduplication".to_string()))?;

    state
        .record_audit(
            owner_id,
            "image.upload",
            Some("image"),
            Some(image.short_id.as_str()),
            Some(client_ip),
            serde_json::json!({
                "strategy_id": strategy.id,
                "mime": final_mime,
                "size": final_size,
                "deduplicated": deduplicated,
                "visibility": visibility.as_str(),
            }),
        )
        .await;

    build_upload_response(
        state,
        strategy,
        &image,
        &persisted_object_key,
        &delete_token,
        &final_mime,
        final_size,
        width,
        height,
        is_animated,
        &final_blake3,
        &final_sha256,
        deduplicated,
        visibility,
        expires_at,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_upload_response(
    state: &AppState,
    strategy: &StorageStrategy,
    image: &xlmage_core::ImageRecord,
    persisted_object_key: &str,
    delete_token: &str,
    final_mime: &str,
    final_size: u64,
    width: Option<u32>,
    height: Option<u32>,
    is_animated: bool,
    final_blake3: &str,
    final_sha256: &str,
    deduplicated: bool,
    visibility: ImageVisibility,
    expires_at: Option<i64>,
) -> Result<UploadDataDto, CoreError> {
    let base = &state.config.server.public_base_url;
    let strategy_for_url = if visibility == ImageVisibility::Public {
        Some(strategy)
    } else {
        None
    };
    let url = image_primary_url_parts(
        base,
        strategy_for_url,
        image.short_id.as_str(),
        visibility,
        persisted_object_key,
    )?;
    let viewer_url = image_viewer_url(base, image.short_id.as_str())?;
    let thumb_url = image_variant_url(base, image.short_id.as_str(), "thumb")?;
    let medium_url = image_variant_url(base, image.short_id.as_str(), "medium")?;
    let del_url = image_delete_url(base, delete_token)?;

    let links = build_image_links(&url, &image.original_filename);
    Ok(UploadDataDto {
        id: image.short_id.clone(),
        url,
        viewer_url,
        thumbnail_url: thumb_url,
        medium_url,
        deletion_url: Some(del_url),
        delete_hash: Some(delete_token.to_string()),
        filename: image.original_filename.clone(),
        mime: final_mime.to_string(),
        size: final_size,
        width,
        height,
        is_animated,
        blake3: final_blake3.to_string(),
        sha256: final_sha256.to_string(),
        deduplicated,
        visibility,
        expires_at: expires_at.map(format_timestamp_rfc3339),
        links,
    })
}

fn validate_blake3_hex(raw: &str) -> Result<String, CoreError> {
    let hash_lower = raw.trim().to_ascii_lowercase();
    if hash_lower.len() != 64 || !hash_lower.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(CoreError::InvalidRequest(
            "blake3 must be a 64-character hex string".to_string(),
        ));
    }
    Ok(hash_lower)
}

async fn validate_target_album(
    state: &AppState,
    auth: Option<&AuthContext>,
    album_short_id: Option<&ShortId>,
) -> Result<Option<xlmage_core::Album>, CoreError> {
    let Some(album_short_id) = album_short_id else {
        return Ok(None);
    };
    let Some(a) = auth else {
        return Err(CoreError::Forbidden(
            "authentication required to upload into an album".to_string(),
        ));
    };
    let album = state
        .repos
        .albums
        .find_by_short_id(album_short_id.as_str())
        .await?
        .ok_or_else(|| CoreError::NotFound("album not found".to_string()))?;
    if !a.is_admin() && album.owner_id != a.user.id {
        return Err(CoreError::NotFound("album not found".to_string()));
    }
    Ok(Some(album))
}

/// `POST /api/v1/upload/precheck` — read-only per-tenant BLAKE3 instant-upload check.
///
/// Only reports hits for authenticated callers on non-mutating policies; never exposes
/// objects belonging to other users or guests.
pub async fn upload_precheck(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<UploadPrecheckRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/upload/precheck";

    let auth = match require_auth_mut(&state, &headers, Permission::Upload, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };

    let hash_lower = match validate_blake3_hex(&req.blake3) {
        Ok(h) => h,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let strategy = match resolve_group_strategy(&state, auth.group.id, req.strategy_id).await {
        Ok(s) => s,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let policy_mutates_bytes = auth.group.policy_mutates_bytes();
    if policy_mutates_bytes {
        return Json(ApiResponse::ok(
            "policy mutates uploaded bytes; direct upload required",
            UploadPrecheckResponse {
                hit: false,
                policy_mutates_bytes: true,
            },
        ))
        .into_response();
    }

    let hit = match state
        .repos
        .storage_objects
        .find_active_by_dedup(auth.user.id, strategy.id, &hash_lower)
        .await
    {
        Ok(found) => found.is_some(),
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    Json(ApiResponse::ok(
        "ok",
        UploadPrecheckResponse {
            hit,
            policy_mutates_bytes: false,
        },
    ))
    .into_response()
}

/// `POST /api/v1/upload/instant` — commits a new logical image record against the authenticated
/// caller's OWN active `storage_objects` row after a precheck hit, avoiding full file re-upload.
pub async fn upload_instant(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<UploadInstantRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/upload/instant";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    match execute_instant_upload(&state, &headers, &client_ip, req, instance, &trace_id).await {
        Ok(data) => (
            StatusCode::CREATED,
            Json(ApiResponse::ok("uploaded", data)),
        )
            .into_response(),
        Err(err) => err.into_response(),
    }
}

async fn execute_instant_upload(
    state: &AppState,
    headers: &HeaderMap,
    client_ip: &str,
    req: UploadInstantRequest,
    instance: &str,
    trace_id: &str,
) -> Result<UploadDataDto, AppError> {
    // Strictly authenticated + CSRF checked + Upload scope required (guests can never instant-upload).
    let auth = require_auth_mut(state, headers, Permission::Upload, instance, trace_id).await?;
    if !auth.group.can_upload {
        return Err(AppError::from_core(
            CoreError::Forbidden("upload is disabled for your role group".to_string()),
            instance,
            trace_id,
        ));
    }

    let rl_key = format!("upload:user:{}", auth.user.id);
    let quota = RateLimitQuota::from_role_group(&auth.group.config());
    if let RateLimitDecision::Limited {
        retry_after_secs, ..
    } = state.rate_limiter.check(&rl_key, quota)
    {
        return Err(AppError::rate_limited(retry_after_secs, instance, trace_id));
    }

    let Some(_concurrency_permit) = state.try_acquire_upload_permit(&auth.group) else {
        return Err(AppError::rate_limited(2, instance, trace_id));
    };

    let hash_lower = validate_blake3_hex(&req.blake3)
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;

    let visibility = req.visibility.unwrap_or(ImageVisibility::Public);
    if !visibility.is_mvp_db_supported() {
        return Err(AppError::from_core(
            CoreError::InvalidRequest("visibility 'unlisted' is not supported in MVP".to_string()),
            instance,
            trace_id,
        ));
    }

    if let Some(secs) = req.expires_in_seconds
        && (secs == 0 || secs > MAX_EXPIRES_IN_SECONDS)
    {
        return Err(AppError::from_core(
            CoreError::InvalidRequest(
                "expires_in_seconds must be a positive integer (max 10 years)".to_string(),
            ),
            instance,
            trace_id,
        ));
    }

    let strategy = resolve_group_strategy(state, auth.group.id, req.strategy_id)
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;

    // Reject mutating policies BEFORE probing the dedup index.
    if auth.group.policy_mutates_bytes() {
        return Err(AppError::from_core(
            CoreError::Conflict(
                "active role group policy mutates uploaded bytes; direct upload required"
                    .to_string(),
            ),
            instance,
            trace_id,
        ));
    }

    let target_album = validate_target_album(state, Some(&auth), req.album_id.as_ref())
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;

    // Strictly scoped to the authenticated caller's OWN active object on the resolved strategy.
    // Identical 404 for nonexistent, cross-tenant, and guest objects (zero existence oracle).
    let existing = state
        .repos
        .storage_objects
        .find_active_by_dedup(auth.user.id, strategy.id, &hash_lower)
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?
        .ok_or_else(|| {
            AppError::from_core(
                CoreError::NotFound("no matching active object found for instant upload".to_string()),
                instance,
                trace_id,
            )
        })?;

    // Re-enforce current runtime policy against the existing server-verified object.
    let settings = state
        .system_settings()
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;
    if is_svg_mime(&existing.mime) && !settings.allow_svg_upload {
        return Err(AppError::from_core(
            CoreError::MimeNotAllowed(
                "SVG uploads are currently disallowed by policy.".to_string(),
            ),
            instance,
            trace_id,
        ));
    }
    if !auth.group.config().allows_mime(&existing.mime) {
        return Err(AppError::from_core(
            CoreError::MimeNotAllowed(format!(
                "MIME type '{}' is not allowed for this role group",
                existing.mime
            )),
            instance,
            trace_id,
        ));
    }

    let max_bytes =
        (auth.group.max_file_bytes.max(1) as u64).min(state.config.server.global_max_body_bytes);
    let existing_size = existing.size_bytes.max(0) as u64;
    if existing_size > max_bytes {
        return Err(AppError::from_core(
            CoreError::FileTooLarge {
                actual: existing_size,
                limit: max_bytes,
            },
            instance,
            trace_id,
        ));
    }
    if let Some(expected_size) = req.size
        && expected_size != existing_size
    {
        return Err(AppError::from_core(
            CoreError::Conflict(
                "reported file size does not match existing object; direct upload required"
                    .to_string(),
            ),
            instance,
            trace_id,
        ));
    }

    let safe_filename = sanitize_display_filename(req.filename.as_deref().unwrap_or("image"));
    let now_ms = now_utc_ms();
    let expires_at = req
        .expires_in_seconds
        .map(|s| now_ms.saturating_add((s as i64).saturating_mul(1_000)));
    let short_id = generate_short_id(DEFAULT_SHORT_ID_LEN)
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;
    let delete_token = generate_opaque_token("del_", 32)
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;
    let delete_token_hash = sha256_hex(delete_token.as_bytes());

    let img_rec = NewImageRecord {
        short_id,
        object_id: existing.id,
        owner_id: Some(auth.user.id),
        original_filename: safe_filename,
        visibility,
        state: ImageState::Active,
        delete_token_hash: Some(delete_token_hash),
        expires_at,
        now_ms,
    };

    let image = state
        .repos
        .images
        .create_deduplicated_image(
            existing.id,
            img_rec,
            target_album.as_ref().map(|a| a.id),
            now_ms,
        )
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?
        .ok_or_else(|| {
            AppError::from_core(
                CoreError::Conflict(
                    "existing object is no longer active; direct upload required".to_string(),
                ),
                instance,
                trace_id,
            )
        })?;

    state
        .record_audit(
            Some(auth.user.id),
            "image.upload",
            Some("image"),
            Some(image.short_id.as_str()),
            Some(client_ip),
            serde_json::json!({
                "strategy_id": strategy.id,
                "mime": existing.mime,
                "size": existing_size,
                "deduplicated": true,
                "instant": true,
                "visibility": visibility.as_str(),
            }),
        )
        .await;

    build_upload_response(
        state,
        &strategy,
        &image,
        &existing.object_key,
        &delete_token,
        &existing.mime,
        existing_size,
        existing.width.map(|w| w.max(0) as u32),
        existing.height.map(|h| h.max(0) as u32),
        existing.is_animated,
        &existing.blake3,
        &existing.sha256,
        true,
        visibility,
        expires_at,
    )
    .map_err(|err| AppError::from_core(err, instance, trace_id))
}

/// Resolves an enabled storage strategy bound to `group_id`.
pub async fn resolve_group_strategy(
    state: &AppState,
    group_id: i64,
    requested_id: Option<i64>,
) -> Result<StorageStrategy, CoreError> {
    let bound = state
        .repos
        .role_groups
        .list_strategies_for_group(group_id)
        .await?;
    let enabled: Vec<StorageStrategy> = bound
        .into_iter()
        .map(|(s, _prio)| s)
        .filter(|s| s.is_enabled)
        .collect();

    if let Some(target_id) = requested_id {
        if let Some(found) = enabled.into_iter().find(|s| s.id == target_id) {
            return Ok(found);
        }
        return Err(CoreError::Forbidden(
            "requested storage strategy is not enabled or not permitted for this role group"
                .to_string(),
        ));
    }

    enabled.into_iter().next().ok_or_else(|| {
        CoreError::InvalidStrategy(
            "no enabled storage strategy is bound to this role group".to_string(),
        )
    })
}
