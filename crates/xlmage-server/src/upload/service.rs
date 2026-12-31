//! Upload business logic decoupled from HTTP multipart extraction.

use axum::extract::Multipart;
use axum::http::HeaderMap;
use bytes::Bytes;
use xlmage_core::security::{generate_opaque_token, generate_short_id, sha256_hex};
use xlmage_core::{
    Album, CoreError, NewImageRecord, PrecomputedHashes, ProcessImageOptions, RateLimitDecision,
    RateLimitQuota, RoleGroup, StorageStrategy, now_utc_ms,
};
use xlmage_shared::{
    DEFAULT_SHORT_ID_LEN, ImageState, ImageVisibility, Permission, ShortId, UploadDataDto,
    UploadInstantRequest, UploadPrecheckRequest, UploadPrecheckResponse, is_svg_mime,
    sanitize_display_filename,
};

use crate::auth::{AuthContext, load_guest_group, require_auth_mut, resolve_optional_auth};
use crate::error::AppError;
use crate::state::AppState;

use super::MAX_EXPIRES_IN_SECONDS;
use super::MAX_SNIFF_HEADER_BYTES;
use super::multipart::parse_upload_multipart;
use super::persistence::{PersistUploadInput, persist_instant_image, persist_uploaded_image};
use super::response::{UploadResponseParams, build_upload_response};
use super::staging::StagedUpload;

struct ProcessedUpload {
    bytes: Bytes,
    mime: String,
    ext: String,
    width: Option<u32>,
    height: Option<u32>,
    is_animated: bool,
    blake3: String,
    sha256: String,
    enqueue_variants: bool,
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
    multipart: Multipart,
    instance: &str,
    trace_id: &str,
    guest_only: bool,
) -> Result<UploadDataDto, AppError> {
    execute_upload_inner(
        state,
        headers,
        client_ip,
        multipart,
        instance,
        trace_id,
        guest_only,
        false,
    )
    .await
}

/// Upload pipeline variant enabling Lsky Pro v1 `permission` (`1` = public, `0` = private)
/// mapping for authenticated callers while preserving every security invariant of [`execute_upload`].
pub(crate) async fn execute_upload_compat(
    state: &AppState,
    headers: &HeaderMap,
    client_ip: &str,
    multipart: Multipart,
    instance: &str,
    trace_id: &str,
    allow_lsky_permission: bool,
) -> Result<UploadDataDto, AppError> {
    execute_upload_inner(
        state,
        headers,
        client_ip,
        multipart,
        instance,
        trace_id,
        false,
        allow_lsky_permission,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn execute_upload_inner(
    state: &AppState,
    headers: &HeaderMap,
    client_ip: &str,
    multipart: Multipart,
    instance: &str,
    trace_id: &str,
    guest_only: bool,
    allow_lsky_permission: bool,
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
    let _concurrency_permit =
        enforce_upload_quota_and_permit(state, &group, &rl_key, instance, trace_id)?;

    let max_bytes = effective_max_file_bytes(state, &group);

    // Step 3: Decoupled HTTP multipart extraction + streaming RAM/disk spooling & dual hashing.
    let parsed = parse_upload_multipart(
        &state.config.media.temp_dir,
        multipart,
        !guest_only && auth.is_some(),
        !guest_only,
        allow_lsky_permission,
        max_bytes,
    )
    .await
    .map_err(|err| AppError::from_core(err, instance, trace_id))?;

    let validated = async {
        let visibility = if auth.is_some() {
            parsed.form.visibility.unwrap_or(ImageVisibility::Public)
        } else {
            ImageVisibility::Public
        };
        if !visibility.is_mvp_db_supported() {
            return Err(CoreError::InvalidRequest(
                "visibility 'unlisted' is not supported in MVP".to_string(),
            ));
        }

        let strategy = resolve_group_strategy(state, group.id, parsed.form.strategy_id).await?;
        let target_album =
            validate_target_album(state, auth.as_ref(), parsed.form.album_id.as_ref()).await?;
        Ok((visibility, strategy, target_album))
    }
    .await;

    let (visibility, strategy, target_album) = match validated {
        Ok(v) => v,
        Err(err) => {
            parsed.staged.cleanup().await;
            return Err(AppError::from_core(err, instance, trace_id));
        }
    };

    complete_staged_upload(
        state,
        parsed.staged,
        auth.as_ref(),
        &group,
        &strategy,
        visibility,
        parsed.form.expires_in_seconds,
        target_album.as_ref().map(|a| a.id),
        client_ip,
        None,
    )
    .await
    .map_err(|err| AppError::from_core(err, instance, trace_id))
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn complete_staged_upload(
    state: &AppState,
    staged: StagedUpload,
    auth: Option<&AuthContext>,
    group: &RoleGroup,
    strategy: &StorageStrategy,
    visibility: ImageVisibility,
    expires_in_seconds: Option<u64>,
    album_db_id: Option<i64>,
    client_ip: &str,
    audit_source: Option<&str>,
) -> Result<UploadDataDto, CoreError> {
    let settings = state.system_settings().await?;

    // Step 4: Magic-byte sniffing from leading <= 64 KiB (never trust client Content-Type).
    let detected = match sniff_and_check_policy(state, &staged, group, settings.allow_svg_upload)
        .await
    {
        Ok(d) => d,
        Err(err) => {
            staged.cleanup().await;
            return Err(err);
        }
    };

    let original_filename = staged.original_filename.clone();
    let staged_blake3 = staged.blake3_hex.clone();
    let staged_sha256 = staged.sha256_hex.clone();
    let raw_bytes = staged.into_bytes().await?;

    // Steps 5–6: Validate dimensions & normalize (EXIF orientation BEFORE strip, keep animations).
    let processed =
        process_upload_bytes(state, group, raw_bytes, detected, staged_blake3, staged_sha256)
            .await?;

    let now_ms = now_utc_ms();
    let expires_at =
        expires_in_seconds.map(|s| now_ms.saturating_add((s as i64).saturating_mul(1_000)));
    let owner_id = auth.map(|a| a.user.id);
    let short_id = generate_short_id(DEFAULT_SHORT_ID_LEN)?;
    let delete_token = generate_opaque_token("del_", 32)?;
    let delete_token_hash = sha256_hex(delete_token.as_bytes());
    let final_size = processed.bytes.len() as u64;

    let persisted = persist_uploaded_image(
        state,
        PersistUploadInput {
            strategy,
            owner_id,
            short_id,
            original_filename,
            visibility,
            delete_token_hash,
            expires_at,
            album_db_id,
            now_ms,
            final_bytes: processed.bytes,
            final_mime: processed.mime.clone(),
            final_ext: processed.ext,
            width: processed.width,
            height: processed.height,
            is_animated: processed.is_animated,
            final_blake3: processed.blake3.clone(),
            final_sha256: processed.sha256.clone(),
            enqueue_variants: processed.enqueue_variants,
        },
    )
    .await?;

    let mut details = serde_json::json!({
        "strategy_id": strategy.id,
        "mime": processed.mime,
        "size": final_size,
        "deduplicated": persisted.deduplicated,
        "visibility": visibility.as_str(),
    });
    if let Some(source) = audit_source
        && let Some(obj) = details.as_object_mut()
    {
        obj.insert("source".to_string(), serde_json::json!(source));
    }

    state
        .record_audit(
            owner_id,
            "image.upload",
            Some("image"),
            Some(persisted.image.short_id.as_str()),
            Some(client_ip),
            details,
        )
        .await;

    build_upload_response(
        state,
        UploadResponseParams {
            strategy,
            image: &persisted.image,
            object_key: &persisted.object_key,
            delete_token: &delete_token,
            mime: &processed.mime,
            size: final_size,
            width: processed.width,
            height: processed.height,
            is_animated: processed.is_animated,
            blake3: &processed.blake3,
            sha256: &processed.sha256,
            deduplicated: persisted.deduplicated,
            visibility,
            expires_at,
        },
    )
}

pub(super) async fn sniff_and_check_policy(
    state: &AppState,
    staged: &StagedUpload,
    group: &RoleGroup,
    allow_svg_upload: bool,
) -> Result<xlmage_core::DetectedMedia, CoreError> {
    let header_buf = staged.read_header(MAX_SNIFF_HEADER_BYTES).await?;
    let detected = state.media.detect_media(&header_buf)?;
    if is_svg_mime(&detected.mime) && !allow_svg_upload {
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

async fn process_upload_bytes(
    state: &AppState,
    group: &RoleGroup,
    raw_bytes: Bytes,
    detected: xlmage_core::DetectedMedia,
    staged_blake3: String,
    staged_sha256: String,
) -> Result<ProcessedUpload, CoreError> {
    let is_svg = is_svg_mime(&detected.mime);
    let is_avif = detected.mime == "image/avif";
    if is_svg || is_avif {
        // SVG is sandboxed as attachment; AVIF decoder isn't compiled into the MVP `image` crate.
        return Ok(ProcessedUpload {
            bytes: raw_bytes,
            mime: detected.mime,
            ext: detected.ext,
            width: None,
            height: None,
            is_animated: false,
            blake3: staged_blake3,
            sha256: staged_sha256,
            enqueue_variants: false,
        });
    }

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
                blake3: staged_blake3,
                sha256: staged_sha256,
            }),
        )
        .await?;

    Ok(ProcessedUpload {
        bytes: processed.bytes,
        mime: processed.mime,
        ext: processed.ext,
        width: Some(processed.width),
        height: Some(processed.height),
        is_animated: full_detected.is_animated,
        blake3: processed.blake3,
        sha256: processed.sha256,
        enqueue_variants: true,
    })
}

pub(super) async fn execute_precheck(
    state: &AppState,
    headers: &HeaderMap,
    req: UploadPrecheckRequest,
    instance: &str,
    trace_id: &str,
) -> Result<(&'static str, UploadPrecheckResponse), AppError> {
    let auth = require_auth_mut(state, headers, Permission::Upload, instance, trace_id).await?;
    let hash_lower = validate_blake3_hex(&req.blake3)
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;
    let strategy = resolve_group_strategy(state, auth.group.id, req.strategy_id)
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;

    if auth.group.policy_mutates_bytes() {
        return Ok((
            "policy mutates uploaded bytes; direct upload required",
            UploadPrecheckResponse {
                hit: false,
                policy_mutates_bytes: true,
            },
        ));
    }

    let hit = state
        .repos
        .storage_objects
        .find_active_by_dedup(auth.user.id, strategy.id, &hash_lower)
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?
        .is_some();

    Ok((
        "ok",
        UploadPrecheckResponse {
            hit,
            policy_mutates_bytes: false,
        },
    ))
}

pub(super) async fn execute_instant_upload(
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
    let _concurrency_permit =
        enforce_upload_quota_and_permit(state, &auth.group, &rl_key, instance, trace_id)?;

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
                CoreError::NotFound(
                    "no matching active object found for instant upload".to_string(),
                ),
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

    let max_bytes = effective_max_file_bytes(state, &auth.group);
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

    let image = persist_instant_image(
        state,
        existing.id,
        img_rec,
        target_album.as_ref().map(|a| a.id),
        now_ms,
    )
    .await
    .map_err(|err| AppError::from_core(err, instance, trace_id))?;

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
        UploadResponseParams {
            strategy: &strategy,
            image: &image,
            object_key: &existing.object_key,
            delete_token: &delete_token,
            mime: &existing.mime,
            size: existing_size,
            width: existing.width.map(|w| w.max(0) as u32),
            height: existing.height.map(|h| h.max(0) as u32),
            is_animated: existing.is_animated,
            blake3: &existing.blake3,
            sha256: &existing.sha256,
            deduplicated: true,
            visibility,
            expires_at,
        },
    )
    .map_err(|err| AppError::from_core(err, instance, trace_id))
}

pub(super) fn enforce_upload_quota_and_permit(
    state: &AppState,
    group: &RoleGroup,
    rl_key: &str,
    instance: &str,
    trace_id: &str,
) -> Result<tokio::sync::OwnedSemaphorePermit, AppError> {
    let quota = RateLimitQuota::from_role_group(&group.config());
    if let RateLimitDecision::Limited {
        retry_after_secs, ..
    } = state.rate_limiter.check(rl_key, quota)
    {
        return Err(AppError::rate_limited(retry_after_secs, instance, trace_id));
    }
    state
        .try_acquire_upload_permit(group)
        .ok_or_else(|| AppError::rate_limited(2, instance, trace_id))
}

pub(super) fn effective_max_file_bytes(state: &AppState, group: &RoleGroup) -> u64 {
    (group.max_file_bytes.max(1) as u64).min(state.config.server.global_max_body_bytes)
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

pub(super) async fn validate_target_album(
    state: &AppState,
    auth: Option<&AuthContext>,
    album_short_id: Option<&ShortId>,
) -> Result<Option<Album>, CoreError> {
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
