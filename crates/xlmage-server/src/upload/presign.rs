//! Direct-to-object-storage presigned PUT upload and HMAC-ticketed completion flow
//! (`POST /api/v1/upload/presign` and `POST /api/v1/upload/presign/complete`).
//!
//! Security invariants:
//! - Both endpoints require authentication + CSRF (if session) + `Permission::Upload` + `group.can_upload`.
//! - Only permitted for non-mutating role group policies (`!policy_mutates_bytes()`) and storage
//!   strategies whose backend advertises `supports_presign_put`.
//! - Object keys are generated strictly server-side from the strategy key template (no raw filename).
//! - Tickets are HMAC-SHA256-signed with the HKDF-derived `KeyContext::MediaHmac` subkey and a
//!   distinct `"presign-ticket-v1:"` domain prefix, verified in constant time, expiry-checked,
//!   and bound to `user_id`, `strategy_id`, `object_key`, `expected_mime`, and `max_size`.
//! - Completion verifies `head()`, streams `get_stream()` under the hard byte cap into [`StagedWriter`],
//!   validates real magic-byte MIME (must match `expected_mime`, `group.allows_mime`, and `allow_svg_upload`),
//!   probes image dimensions against bomb limits, computes real `blake3` + `sha256`, deletes invalid or
//!   dedup-redundant objects from storage, and guards against ticket replay.

use std::collections::BTreeMap;
use std::sync::Arc;

use axum::http::HeaderMap;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use xlmage_core::security::{
    KeyContext, KeyTemplateContext, constant_time_eq, generate_object_uuid, generate_opaque_token,
    generate_short_id, render_key_template, sha256_hex,
};
use xlmage_core::{
    CoreError, PutObjectRequest, RateLimitDecision, RateLimitQuota, StorageBackend, now_utc_ms,
};
use xlmage_shared::{
    CompletePresignUploadRequest, DEFAULT_SHORT_ID_LEN, ImageVisibility, Permission,
    PresignUploadRequest, PresignUploadResponse, ShortId, UploadDataDto,
    format_timestamp_rfc3339, is_svg_mime, is_valid_mime, mime_to_extension,
    sanitize_display_filename,
};

use crate::auth::{hmac_sha256, require_auth_mut};
use crate::error::AppError;
use crate::state::AppState;

use super::persistence::{PersistPresignedInput, persist_presigned_image};
use super::response::{UploadResponseParams, build_upload_response};
use super::service::{
    effective_max_file_bytes, resolve_group_strategy, sniff_and_check_policy,
    validate_target_album,
};
use super::staging::StagedWriter;
use super::{MAX_EXPIRES_IN_SECONDS, MAX_SNIFF_HEADER_BYTES};

/// Presigned PUT URL and completion ticket lifetime (15 minutes).
pub const PRESIGN_TTL_SECS: u64 = 900;

const TICKET_VERSION: u8 = 1;
const TICKET_DOMAIN_PREFIX: &[u8] = b"presign-ticket-v1:";

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PresignTicketPayload {
    v: u8,
    user_id: i64,
    strategy_id: i64,
    object_key: String,
    filename: String,
    expected_mime: String,
    max_size: u64,
    visibility: ImageVisibility,
    album_id: Option<ShortId>,
    expires_in_seconds: Option<u64>,
    exp: i64,
}

fn sign_ticket(state: &AppState, payload: &PresignTicketPayload) -> Result<String, CoreError> {
    let json = serde_json::to_vec(payload)
        .map_err(|e| CoreError::Internal(format!("failed serializing upload ticket: {e}")))?;
    let payload_b64 = URL_SAFE_NO_PAD.encode(json);
    let subkey = state.secret_box.derive_subkey(KeyContext::MediaHmac)?;
    let mut msg = Vec::with_capacity(TICKET_DOMAIN_PREFIX.len() + payload_b64.len());
    msg.extend_from_slice(TICKET_DOMAIN_PREFIX);
    msg.extend_from_slice(payload_b64.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(hmac_sha256(&*subkey, &msg));
    Ok(format!("{payload_b64}.{sig_b64}"))
}

fn verify_ticket(state: &AppState, raw_ticket: &str) -> Result<PresignTicketPayload, CoreError> {
    let trimmed = raw_ticket.trim();
    let Some((payload_b64, sig_b64)) = trimmed.split_once('.') else {
        return Err(CoreError::Forbidden("invalid upload ticket".to_string()));
    };
    if payload_b64.is_empty() || sig_b64.is_empty() || sig_b64.contains('.') {
        return Err(CoreError::Forbidden("invalid upload ticket".to_string()));
    }

    let subkey = state.secret_box.derive_subkey(KeyContext::MediaHmac)?;
    let mut msg = Vec::with_capacity(TICKET_DOMAIN_PREFIX.len() + payload_b64.len());
    msg.extend_from_slice(TICKET_DOMAIN_PREFIX);
    msg.extend_from_slice(payload_b64.as_bytes());
    let expected_sig = URL_SAFE_NO_PAD.encode(hmac_sha256(&*subkey, &msg));
    if !constant_time_eq(sig_b64.as_bytes(), expected_sig.as_bytes()) {
        return Err(CoreError::Forbidden("invalid upload ticket".to_string()));
    }

    let payload_bytes = URL_SAFE_NO_PAD
        .decode(payload_b64.as_bytes())
        .map_err(|_| CoreError::Forbidden("invalid upload ticket".to_string()))?;
    let payload: PresignTicketPayload = serde_json::from_slice(&payload_bytes)
        .map_err(|_| CoreError::Forbidden("invalid upload ticket".to_string()))?;

    if payload.v != TICKET_VERSION {
        return Err(CoreError::Forbidden("invalid upload ticket".to_string()));
    }
    if payload.exp <= now_utc_ms() {
        return Err(CoreError::Expired("upload ticket has expired".to_string()));
    }
    validate_ticket_object_key(&payload.object_key)?;
    Ok(payload)
}

fn validate_ticket_object_key(key: &str) -> Result<(), CoreError> {
    if key.is_empty()
        || key.starts_with('/')
        || key.ends_with('/')
        || key.contains("..")
        || key.contains("//")
        || key.contains('\\')
        || key
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '?' | '#'))
    {
        return Err(CoreError::Forbidden("invalid upload ticket".to_string()));
    }
    Ok(())
}

/// Executes `POST /api/v1/upload/presign` against the live storage registry.
pub(super) async fn execute_presign(
    state: &AppState,
    headers: &HeaderMap,
    req: PresignUploadRequest,
    instance: &str,
    trace_id: &str,
) -> Result<PresignUploadResponse, AppError> {
    execute_presign_inner(state, headers, req, instance, trace_id, None).await
}

/// Executes the presign pipeline using a caller-supplied backend (for testing mock presign-capable
/// backends against real DB/auth/HMAC ticket logic).
pub async fn execute_presign_with_backend(
    state: &AppState,
    headers: &HeaderMap,
    req: PresignUploadRequest,
    instance: &str,
    trace_id: &str,
    backend: Arc<dyn StorageBackend>,
) -> Result<PresignUploadResponse, AppError> {
    execute_presign_inner(state, headers, req, instance, trace_id, Some(backend)).await
}

async fn execute_presign_inner(
    state: &AppState,
    headers: &HeaderMap,
    req: PresignUploadRequest,
    instance: &str,
    trace_id: &str,
    backend_override: Option<Arc<dyn StorageBackend>>,
) -> Result<PresignUploadResponse, AppError> {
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

    // Reject mutating policies (same predicate as instant upload).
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

    let mime = req.mime.trim().to_ascii_lowercase();
    if !is_valid_mime(&mime) {
        return Err(AppError::from_core(
            CoreError::MimeNotAllowed(format!("invalid MIME type '{mime}'")),
            instance,
            trace_id,
        ));
    }
    let settings = state
        .system_settings()
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;
    if is_svg_mime(&mime) && !settings.allow_svg_upload {
        return Err(AppError::from_core(
            CoreError::MimeNotAllowed("SVG uploads are currently disallowed by policy.".to_string()),
            instance,
            trace_id,
        ));
    }
    if !auth.group.config().allows_mime(&mime) {
        return Err(AppError::from_core(
            CoreError::MimeNotAllowed(format!(
                "MIME type '{mime}' is not allowed for this role group"
            )),
            instance,
            trace_id,
        ));
    }
    let ext = mime_to_extension(&mime).ok_or_else(|| {
        AppError::from_core(
            CoreError::MimeNotAllowed(format!("unsupported image MIME type '{mime}'")),
            instance,
            trace_id,
        )
    })?;

    let max_bytes = effective_max_file_bytes(state, &auth.group);
    if req.size == 0 {
        return Err(AppError::from_core(
            CoreError::InvalidRequest("file size must be greater than 0".to_string()),
            instance,
            trace_id,
        ));
    }
    if req.size > max_bytes {
        return Err(AppError::from_core(
            CoreError::FileTooLarge {
                actual: req.size,
                limit: max_bytes,
            },
            instance,
            trace_id,
        ));
    }

    let strategy = resolve_group_strategy(state, auth.group.id, req.strategy_id)
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;

    let backend = match backend_override {
        Some(b) => b,
        None => state.storage.get(strategy.id).ok_or_else(|| {
            AppError::from_core(
                CoreError::Storage(format!("storage strategy {} is not loaded", strategy.id)),
                instance,
                trace_id,
            )
        })?,
    };
    if !backend.capability().supports_presign_put {
        return Err(AppError::from_core(
            CoreError::Conflict(
                "selected storage strategy does not support presigned PUT uploads".to_string(),
            ),
            instance,
            trace_id,
        ));
    }

    if strategy.key_template.as_str().contains("{blake3_prefix}") {
        return Err(AppError::from_core(
            CoreError::Conflict(
                "storage key template requires {blake3_prefix}, which is incompatible with presigned PUT uploads"
                    .to_string(),
            ),
            instance,
            trace_id,
        ));
    }

    // Verify album ownership before issuing any presigned URL.
    let _target_album = validate_target_album(state, Some(&auth), req.album_id.as_ref())
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;

    let now_ms = now_utc_ms();
    let object_key = render_key_template(
        &strategy.key_template,
        &KeyTemplateContext {
            timestamp_ms: now_ms,
            uuid: generate_object_uuid(),
            ext: ext.to_string(),
            blake3_hex: None,
        },
    )
    .map_err(|err| AppError::from_core(err, instance, trace_id))?;

    let cache_control = if visibility == ImageVisibility::Public {
        "public, max-age=31536000, immutable".to_string()
    } else {
        "private, no-store".to_string()
    };

    let put_req = PutObjectRequest {
        key: object_key.clone(),
        content_type: mime.clone(),
        cache_control: Some(cache_control.clone()),
        content_length: Some(req.size),
    };
    let presigned = backend
        .presign_put(put_req, PRESIGN_TTL_SECS)
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?
        .ok_or_else(|| {
            AppError::from_core(
                CoreError::Conflict(
                    "selected storage strategy does not support presigned PUT uploads".to_string(),
                ),
                instance,
                trace_id,
            )
        })?;

    let safe_filename = sanitize_display_filename(&req.filename);
    let ticket_payload = PresignTicketPayload {
        v: TICKET_VERSION,
        user_id: auth.user.id,
        strategy_id: strategy.id,
        object_key,
        filename: safe_filename,
        expected_mime: mime.clone(),
        max_size: max_bytes,
        visibility,
        album_id: req.album_id,
        expires_in_seconds: req.expires_in_seconds,
        exp: presigned.expires_at,
    };
    let upload_ticket =
        sign_ticket(state, &ticket_payload).map_err(|err| AppError::from_core(err, instance, trace_id))?;

    let mut out_headers = BTreeMap::new();
    out_headers.insert("Content-Type".to_string(), mime);
    out_headers.insert("Cache-Control".to_string(), cache_control);

    Ok(PresignUploadResponse {
        upload_url: presigned.url,
        method: "PUT".to_string(),
        headers: out_headers,
        upload_ticket,
        expires_at: format_timestamp_rfc3339(presigned.expires_at),
    })
}

/// Executes `POST /api/v1/upload/presign/complete` against the live storage registry.
pub(super) async fn execute_presign_complete(
    state: &AppState,
    headers: &HeaderMap,
    client_ip: &str,
    req: CompletePresignUploadRequest,
    instance: &str,
    trace_id: &str,
) -> Result<UploadDataDto, AppError> {
    execute_presign_complete_inner(state, headers, client_ip, req, instance, trace_id, None).await
}

/// Executes the presign completion pipeline using a caller-supplied backend (for testing mock
/// presign-capable backends against real DB/auth/HMAC ticket logic).
pub async fn execute_presign_complete_with_backend(
    state: &AppState,
    headers: &HeaderMap,
    client_ip: &str,
    req: CompletePresignUploadRequest,
    instance: &str,
    trace_id: &str,
    backend: Arc<dyn StorageBackend>,
) -> Result<UploadDataDto, AppError> {
    execute_presign_complete_inner(
        state,
        headers,
        client_ip,
        req,
        instance,
        trace_id,
        Some(backend),
    )
    .await
}

async fn execute_presign_complete_inner(
    state: &AppState,
    headers: &HeaderMap,
    client_ip: &str,
    req: CompletePresignUploadRequest,
    instance: &str,
    trace_id: &str,
    backend_override: Option<Arc<dyn StorageBackend>>,
) -> Result<UploadDataDto, AppError> {
    let auth = require_auth_mut(state, headers, Permission::Upload, instance, trace_id).await?;
    if !auth.group.can_upload {
        return Err(AppError::from_core(
            CoreError::Forbidden("upload is disabled for your role group".to_string()),
            instance,
            trace_id,
        ));
    }

    let _concurrency_permit = state
        .try_acquire_upload_permit(&auth.group)
        .ok_or_else(|| AppError::rate_limited(2, instance, trace_id))?;

    let ticket =
        verify_ticket(state, &req.upload_ticket).map_err(|err| AppError::from_core(err, instance, trace_id))?;
    if ticket.user_id != auth.user.id {
        return Err(AppError::from_core(
            CoreError::Forbidden("upload ticket does not belong to caller".to_string()),
            instance,
            trace_id,
        ));
    }
    if !ticket.visibility.is_mvp_db_supported() {
        return Err(AppError::from_core(
            CoreError::InvalidRequest("visibility 'unlisted' is not supported in MVP".to_string()),
            instance,
            trace_id,
        ));
    }
    if let Some(secs) = ticket.expires_in_seconds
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

    let strategy = resolve_group_strategy(state, auth.group.id, Some(ticket.strategy_id))
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;
    let backend = match backend_override {
        Some(b) => b,
        None => state.storage.get(strategy.id).ok_or_else(|| {
            AppError::from_core(
                CoreError::Storage(format!("storage strategy {} is not loaded", strategy.id)),
                instance,
                trace_id,
            )
        })?,
    };

    if auth.group.policy_mutates_bytes() {
        delete_best_effort(backend.as_ref(), &ticket.object_key).await;
        return Err(AppError::from_core(
            CoreError::Conflict(
                "active role group policy mutates uploaded bytes; direct upload required"
                    .to_string(),
            ),
            instance,
            trace_id,
        ));
    }

    let target_album = match validate_target_album(state, Some(&auth), ticket.album_id.as_ref()).await
    {
        Ok(album) => album,
        Err(err) => {
            delete_best_effort(backend.as_ref(), &ticket.object_key).await;
            return Err(AppError::from_core(err, instance, trace_id));
        }
    };

    let effective_max = ticket.max_size.min(effective_max_file_bytes(state, &auth.group));
    let meta = backend
        .head(&ticket.object_key)
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?
        .ok_or_else(|| {
            AppError::from_core(
                CoreError::NotFound("uploaded object not found in storage".to_string()),
                instance,
                trace_id,
            )
        })?;

    if meta.size_bytes == 0 {
        delete_best_effort(backend.as_ref(), &ticket.object_key).await;
        return Err(AppError::from_core(
            CoreError::InvalidRequest("uploaded file is empty".to_string()),
            instance,
            trace_id,
        ));
    }
    if meta.size_bytes > effective_max {
        delete_best_effort(backend.as_ref(), &ticket.object_key).await;
        return Err(AppError::from_core(
            CoreError::FileTooLarge {
                actual: meta.size_bytes,
                limit: effective_max,
            },
            instance,
            trace_id,
        ));
    }

    let verified = async {
        let mut stream = backend.get_stream(&ticket.object_key).await?;
        let mut writer = StagedWriter::new(&state.config.media.temp_dir, effective_max);
        let mut actual_size = 0_u64;
        while let Some(item) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            match item {
                Ok(chunk) => {
                    actual_size = actual_size.saturating_add(chunk.len() as u64);
                    writer.push_chunk(&chunk).await?;
                }
                Err(err) => {
                    writer.cleanup().await;
                    return Err(err);
                }
            }
        }
        let staged = writer.finish(ticket.filename.clone()).await?;

        let settings = state.system_settings().await?;
        let detected = match sniff_and_check_policy(
            state,
            &staged,
            &auth.group,
            settings.allow_svg_upload,
        )
        .await
        {
            Ok(d) => d,
            Err(err) => {
                staged.cleanup().await;
                return Err(err);
            }
        };
        if detected.mime != ticket.expected_mime {
            staged.cleanup().await;
            return Err(CoreError::MimeNotAllowed(format!(
                "uploaded content MIME '{}' does not match presigned MIME '{}'",
                detected.mime, ticket.expected_mime
            )));
        }

        let staged_blake3 = staged.blake3_hex.clone();
        let staged_sha256 = staged.sha256_hex.clone();
        let is_svg = is_svg_mime(&detected.mime);
        let is_avif = detected.mime == "image/avif";

        let (width, height, is_animated, enqueue_variants) = if is_svg || is_avif {
            staged.cleanup().await;
            (None, None, false, false)
        } else {
            let raw_bytes = staged.into_bytes().await?;
            let full_detected = if raw_bytes.len() <= MAX_SNIFF_HEADER_BYTES {
                detected
            } else {
                let d = state.media.detect_media(&raw_bytes)?;
                if d.mime != ticket.expected_mime {
                    return Err(CoreError::MimeNotAllowed(format!(
                        "uploaded content MIME '{}' does not match presigned MIME '{}'",
                        d.mime, ticket.expected_mime
                    )));
                }
                d
            };
            let dims = state.media.probe_dimensions(&raw_bytes, &state.media_limits)?;
            (
                Some(dims.width),
                Some(dims.height),
                full_detected.is_animated,
                true,
            )
        };

        Ok((
            actual_size,
            ticket.expected_mime.clone(),
            width,
            height,
            is_animated,
            staged_blake3,
            staged_sha256,
            enqueue_variants,
        ))
    }
    .await;

    let (actual_size, final_mime, width, height, is_animated, final_blake3, final_sha256, enqueue_variants) =
        match verified {
            Ok(v) => v,
            Err(err) => {
                delete_best_effort(backend.as_ref(), &ticket.object_key).await;
                return Err(AppError::from_core(err, instance, trace_id));
            }
        };

    let now_ms = now_utc_ms();
    let expires_at = ticket
        .expires_in_seconds
        .map(|s| now_ms.saturating_add((s as i64).saturating_mul(1_000)));
    let short_id = generate_short_id(DEFAULT_SHORT_ID_LEN)
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;
    let delete_token = generate_opaque_token("del_", 32)
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;
    let delete_token_hash = sha256_hex(delete_token.as_bytes());

    let persisted = persist_presigned_image(
        state,
        PersistPresignedInput {
            strategy: &strategy,
            backend: backend.as_ref(),
            owner_id: auth.user.id,
            object_key: ticket.object_key,
            short_id,
            original_filename: ticket.filename,
            visibility: ticket.visibility,
            delete_token_hash,
            expires_at,
            album_db_id: target_album.as_ref().map(|a| a.id),
            now_ms,
            final_size: actual_size,
            final_mime: final_mime.clone(),
            width,
            height,
            is_animated,
            final_blake3: final_blake3.clone(),
            final_sha256: final_sha256.clone(),
            enqueue_variants,
        },
    )
    .await
    .map_err(|err| AppError::from_core(err, instance, trace_id))?;

    state
        .record_audit(
            Some(auth.user.id),
            "image.upload",
            Some("image"),
            Some(persisted.image.short_id.as_str()),
            Some(client_ip),
            serde_json::json!({
                "strategy_id": strategy.id,
                "mime": final_mime,
                "size": actual_size,
                "deduplicated": persisted.deduplicated,
                "visibility": ticket.visibility.as_str(),
                "source": "presign_put",
            }),
        )
        .await;

    build_upload_response(
        state,
        UploadResponseParams {
            strategy: &strategy,
            image: &persisted.image,
            object_key: &persisted.object_key,
            delete_token: &delete_token,
            mime: &final_mime,
            size: actual_size,
            width,
            height,
            is_animated,
            blake3: &final_blake3,
            sha256: &final_sha256,
            deduplicated: persisted.deduplicated,
            visibility: ticket.visibility,
            expires_at,
        },
    )
    .map_err(|err| AppError::from_core(err, instance, trace_id))
}

async fn delete_best_effort(backend: &dyn StorageBackend, object_key: &str) {
    if let Err(err) = backend.delete(object_key).await {
        tracing::warn!(
            error = %err,
            object_key,
            "failed deleting invalid or rejected presigned object"
        );
    }
}
