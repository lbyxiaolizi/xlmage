//! OpenAPI 3.1 schema generation via `utoipa 6.0.0` (`GET /api/v1/openapi.json`).

use axum::Json;
use axum::extract::State;
use axum::response::{IntoResponse, Response};
use utoipa::openapi::security::{ApiKey, ApiKeyValue, HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi, ToSchema};
use xlmage_core::CoreError;

use crate::error::{AppError, trace_id_from_ext};
use crate::state::AppState;

/// RFC 9457 Problem Details schema exposed in OpenAPI.
#[derive(ToSchema)]
#[allow(dead_code)]
struct ProblemDetailsSchema {
    #[schema(example = "https://xlmage.local/problems/mime-not-allowed")]
    r#type: String,
    #[schema(example = "Unsupported Media Type")]
    title: String,
    #[schema(example = 415)]
    status: u16,
    detail: String,
    instance: String,
    code: String,
    trace_id: String,
}

#[derive(ToSchema)]
#[allow(dead_code)]
struct HealthSchema {
    status: String,
    version: String,
}

struct SecurityAddon;

impl Modify for SecurityAddon {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        let components = openapi.components.get_or_insert_with(Default::default);
        components.add_security_scheme(
            "bearer_auth",
            SecurityScheme::Http(
                HttpBuilder::new()
                    .scheme(HttpAuthScheme::Bearer)
                    .description(Some("API token via Authorization: Bearer <token>"))
                    .build(),
            ),
        );
        components.add_security_scheme(
            "api_key",
            SecurityScheme::ApiKey(ApiKey::Header(ApiKeyValue::new("X-API-Key"))),
        );
        components.add_security_scheme(
            "session_cookie",
            SecurityScheme::ApiKey(ApiKey::Cookie(ApiKeyValue::new("xlmage_session"))),
        );
    }
}

#[utoipa::path(get, path = "/healthz", tag = "health", responses((status = 200, description = "Liveness OK", body = HealthSchema)))]
#[allow(dead_code)]
fn doc_healthz() {}

#[utoipa::path(get, path = "/readyz", tag = "health", responses((status = 200, description = "Readiness OK", body = HealthSchema), (status = 503, description = "Database unavailable")))]
#[allow(dead_code)]
fn doc_readyz() {}

#[utoipa::path(get, path = "/api/v1/setup/status", tag = "setup", responses((status = 200, description = "Initialization status")))]
#[allow(dead_code)]
fn doc_setup_status() {}

#[utoipa::path(post, path = "/api/v1/setup/init", tag = "setup", responses((status = 201, description = "Initialized"), (status = 403, description = "Invalid setup token", body = ProblemDetailsSchema), (status = 409, description = "Already initialized", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_setup_init() {}

#[utoipa::path(post, path = "/api/v1/auth/login", tag = "auth", responses((status = 200, description = "Logged in"), (status = 401, description = "Invalid credentials", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_login() {}

#[utoipa::path(post, path = "/api/v1/auth/register", tag = "auth", responses((status = 201, description = "Registered and logged in"), (status = 400, description = "Invalid registration input", body = ProblemDetailsSchema), (status = 403, description = "Registration disabled", body = ProblemDetailsSchema), (status = 409, description = "Username or email already exists", body = ProblemDetailsSchema), (status = 429, description = "Rate limited", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_register() {}

#[utoipa::path(get, path = "/api/v1/public/images", tag = "public", responses((status = 200, description = "Paginated public gallery"), (status = 400, description = "Invalid filter or sort query", body = ProblemDetailsSchema), (status = 403, description = "Public gallery disabled", body = ProblemDetailsSchema), (status = 429, description = "Rate limited", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_public_images() {}

#[utoipa::path(get, path = "/api/v1/public/exports/{target}", tag = "public", params(("target" = String, Path, description = "sharex | picgo | upic")), responses((status = 200, description = "Anonymous client config with placeholder token"), (status = 404, description = "Unknown export target", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_public_export() {}

#[utoipa::path(post, path = "/api/v1/auth/logout", tag = "auth", responses((status = 200, description = "Logged out")))]
#[allow(dead_code)]
fn doc_logout() {}

#[utoipa::path(post, path = "/api/v1/auth/password", tag = "auth", responses((status = 200, description = "Password updated and session rotated"), (status = 400, description = "Invalid new password", body = ProblemDetailsSchema), (status = 401, description = "Incorrect current password or unauthenticated", body = ProblemDetailsSchema), (status = 403, description = "Session auth + CSRF required", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_change_password() {}

#[utoipa::path(get, path = "/api/v1/auth/me", tag = "auth", responses((status = 200, description = "Current session user and CSRF token")))]
#[allow(dead_code)]
fn doc_auth_me() {}

#[utoipa::path(get, path = "/api/v1/settings/public", tag = "settings", responses((status = 200, description = "Public capability settings")))]
#[allow(dead_code)]
fn doc_public_settings() {}

#[utoipa::path(get, path = "/api/v1/tokens", tag = "tokens", responses((status = 200, description = "List API tokens")))]
#[allow(dead_code)]
fn doc_list_tokens() {}

#[utoipa::path(post, path = "/api/v1/tokens", tag = "tokens", responses((status = 201, description = "Created API token (plaintext shown once)")))]
#[allow(dead_code)]
fn doc_create_token() {}

#[utoipa::path(delete, path = "/api/v1/tokens/{id}", tag = "tokens", params(("id" = i64, Path, description = "Token ID")), responses((status = 200, description = "Token revoked")))]
#[allow(dead_code)]
fn doc_revoke_token() {}

#[utoipa::path(post, path = "/api/v1/upload", tag = "upload", responses((status = 201, description = "Uploaded"), (status = 403, description = "Guest upload disabled", body = ProblemDetailsSchema), (status = 413, description = "File too large", body = ProblemDetailsSchema), (status = 415, description = "Unsupported MIME", body = ProblemDetailsSchema), (status = 422, description = "Invalid image", body = ProblemDetailsSchema), (status = 429, description = "Rate limited", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_upload() {}

#[utoipa::path(post, path = "/api/v1/upload/precheck", tag = "upload", responses((status = 200, description = "Per-tenant dedup precheck result")))]
#[allow(dead_code)]
fn doc_precheck() {}

#[utoipa::path(post, path = "/api/v1/upload/instant", tag = "upload", responses((status = 201, description = "Instant upload committed from caller's own active object"), (status = 403, description = "Forbidden or upload disabled", body = ProblemDetailsSchema), (status = 404, description = "No matching active object or album", body = ProblemDetailsSchema), (status = 409, description = "Mutating policy, size mismatch, or object no longer active", body = ProblemDetailsSchema), (status = 413, description = "File too large", body = ProblemDetailsSchema), (status = 415, description = "Unsupported MIME", body = ProblemDetailsSchema), (status = 429, description = "Rate limited", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_upload_instant() {}

#[utoipa::path(post, path = "/api/v1/upload/from-url", tag = "upload", responses((status = 201, description = "Fetched and uploaded from remote URL"), (status = 400, description = "Invalid request or remote fetch failed", body = ProblemDetailsSchema), (status = 403, description = "URL fetch disabled, CSRF invalid, or missing scope", body = ProblemDetailsSchema), (status = 413, description = "File too large", body = ProblemDetailsSchema), (status = 415, description = "Unsupported MIME", body = ProblemDetailsSchema), (status = 422, description = "Outbound URL blocked by SSRF policy or invalid image", body = ProblemDetailsSchema), (status = 429, description = "Rate limited", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_upload_from_url() {}

#[utoipa::path(post, path = "/api/v1/upload/presign", tag = "upload", responses((status = 200, description = "Presigned PUT URL and HMAC-signed completion ticket issued"), (status = 400, description = "Invalid request", body = ProblemDetailsSchema), (status = 403, description = "Forbidden, CSRF invalid, or missing scope", body = ProblemDetailsSchema), (status = 404, description = "Album not found", body = ProblemDetailsSchema), (status = 409, description = "Mutating policy or strategy does not support presign_put", body = ProblemDetailsSchema), (status = 413, description = "File too large", body = ProblemDetailsSchema), (status = 415, description = "Unsupported MIME", body = ProblemDetailsSchema), (status = 429, description = "Rate limited", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_upload_presign() {}

#[utoipa::path(post, path = "/api/v1/upload/presign/complete", tag = "upload", responses((status = 201, description = "Verified presigned PUT upload committed"), (status = 400, description = "Invalid request or empty file", body = ProblemDetailsSchema), (status = 403, description = "Invalid ticket, cross-user ticket, CSRF invalid, or missing scope", body = ProblemDetailsSchema), (status = 404, description = "Uploaded object or album not found", body = ProblemDetailsSchema), (status = 409, description = "Ticket already completed or mutating policy enabled", body = ProblemDetailsSchema), (status = 410, description = "Upload ticket expired", body = ProblemDetailsSchema), (status = 413, description = "File too large", body = ProblemDetailsSchema), (status = 415, description = "Magic-byte MIME mismatch or disallowed MIME", body = ProblemDetailsSchema), (status = 422, description = "Invalid image or dimension limit exceeded", body = ProblemDetailsSchema), (status = 429, description = "Rate limited", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_upload_presign_complete() {}

#[utoipa::path(get, path = "/api/v1/images", tag = "images", responses((status = 200, description = "List owned images")))]
#[allow(dead_code)]
fn doc_list_images() {}

#[utoipa::path(get, path = "/api/v1/images/{short_id}", tag = "images", params(("short_id" = String, Path, description = "Image short ID")), responses((status = 200, description = "Image detail"), (status = 404, description = "Not found", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_get_image() {}

#[utoipa::path(patch, path = "/api/v1/images/{short_id}", tag = "images", params(("short_id" = String, Path, description = "Image short ID")), responses((status = 200, description = "Image updated")))]
#[allow(dead_code)]
fn doc_update_image() {}

#[utoipa::path(delete, path = "/api/v1/images/{short_id}", tag = "images", params(("short_id" = String, Path, description = "Image short ID")), responses((status = 200, description = "Image deleted")))]
#[allow(dead_code)]
fn doc_delete_image() {}

#[utoipa::path(post, path = "/api/v1/images/batch-update", tag = "images", responses((status = 200, description = "Batch image update summary")))]
#[allow(dead_code)]
fn doc_batch_update_images() {}

#[utoipa::path(post, path = "/api/v1/images/batch-delete", tag = "images", responses((status = 200, description = "Batch image delete summary")))]
#[allow(dead_code)]
fn doc_batch_delete_images() {}

#[utoipa::path(post, path = "/api/v1/images/batch-restore", tag = "images", responses((status = 200, description = "Batch image restore summary")))]
#[allow(dead_code)]
fn doc_batch_restore_images() {}

#[utoipa::path(post, path = "/api/v1/images/{short_id}/restore", tag = "images", params(("short_id" = String, Path, description = "Image short ID")), responses((status = 200, description = "Deleted image restored"), (status = 404, description = "Deleted image not found", body = ProblemDetailsSchema), (status = 409, description = "Object unavailable or deletion already running", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_restore_image() {}

#[utoipa::path(delete, path = "/api/v1/images/by-token/{token}", tag = "images", params(("token" = String, Path, description = "Opaque deletion token")), responses((status = 200, description = "Image deleted"), (status = 404, description = "Not found", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_delete_by_token() {}

#[utoipa::path(get, path = "/api/v1/albums", tag = "albums", responses((status = 200, description = "List albums")))]
#[allow(dead_code)]
fn doc_list_albums() {}

#[utoipa::path(post, path = "/api/v1/albums", tag = "albums", responses((status = 201, description = "Album created")))]
#[allow(dead_code)]
fn doc_create_album() {}

#[utoipa::path(post, path = "/api/v1/albums/batch-update", tag = "albums", responses((status = 200, description = "Batch album update summary")))]
#[allow(dead_code)]
fn doc_batch_update_albums() {}

#[utoipa::path(post, path = "/api/v1/albums/batch-delete", tag = "albums", responses((status = 200, description = "Batch album delete summary")))]
#[allow(dead_code)]
fn doc_batch_delete_albums() {}

#[utoipa::path(post, path = "/api/v1/albums/{short_id}/images/remove", tag = "albums", params(("short_id" = String, Path, description = "Album short ID")), responses((status = 200, description = "Batch remove images from album summary")))]
#[allow(dead_code)]
fn doc_remove_album_images() {}

#[utoipa::path(get, path = "/api/v1/shares", tag = "shares", responses((status = 200, description = "List share links")))]
#[allow(dead_code)]
fn doc_list_shares() {}

#[utoipa::path(post, path = "/api/v1/shares", tag = "shares", responses((status = 201, description = "Share link created")))]
#[allow(dead_code)]
fn doc_create_share() {}

#[utoipa::path(delete, path = "/api/v1/shares/{code}", tag = "shares", params(("code" = String, Path, description = "Share code")), responses((status = 200, description = "Share revoked")))]
#[allow(dead_code)]
fn doc_revoke_share() {}

#[utoipa::path(get, path = "/api/v1/stats/overview", tag = "stats", params(("scope" = Option<String>, Query, description = "me | global (admin only)")), responses((status = 200, description = "Active-cohort storage and deduplication analytics"), (status = 400, description = "Invalid scope", body = ProblemDetailsSchema), (status = 403, description = "Non-admin requesting global scope", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_stats_overview() {}

#[utoipa::path(get, path = "/api/v1/exports/{target}", tag = "exports", params(("target" = String, Path, description = "sharex | picgo | upic")), responses((status = 200, description = "Client config with placeholder token")))]
#[allow(dead_code)]
fn doc_get_export() {}

#[utoipa::path(post, path = "/api/v1/exports/{target}", tag = "exports", params(("target" = String, Path, description = "sharex | picgo | upic")), responses((status = 200, description = "Client config optionally with freshly minted least-privilege token")))]
#[allow(dead_code)]
fn doc_post_export() {}

#[utoipa::path(get, path = "/oembed", tag = "public", responses((status = 200, description = "oEmbed 1.0 photo response"), (status = 404, description = "Not found or private", body = ProblemDetailsSchema)))]
#[allow(dead_code)]
fn doc_oembed() {}

#[utoipa::path(get, path = "/api/v1/admin/users", tag = "admin", responses((status = 200, description = "List users")))]
#[allow(dead_code)]
fn doc_admin_users() {}

#[utoipa::path(get, path = "/api/v1/admin/groups", tag = "admin", responses((status = 200, description = "List role groups")))]
#[allow(dead_code)]
fn doc_admin_groups() {}

#[utoipa::path(get, path = "/api/v1/admin/strategies", tag = "admin", responses((status = 200, description = "List storage strategies")))]
#[allow(dead_code)]
fn doc_admin_strategies() {}

#[utoipa::path(get, path = "/api/v1/admin/jobs", tag = "admin", responses((status = 200, description = "List background jobs")))]
#[allow(dead_code)]
fn doc_admin_jobs() {}

#[utoipa::path(get, path = "/api/v1/admin/audit-logs", tag = "admin", responses((status = 200, description = "List audit logs")))]
#[allow(dead_code)]
fn doc_admin_audit_logs() {}

#[utoipa::path(get, path = "/api/v1/admin/settings", tag = "admin", responses((status = 200, description = "Get system settings")))]
#[allow(dead_code)]
fn doc_admin_settings() {}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "xlmage API",
        version = "0.1.0",
        description = "Self-hosted multi-cloud image hosting server API (RFC 9457 error responses)."
    ),
    modifiers(&SecurityAddon),
    paths(
        doc_healthz,
        doc_readyz,
        doc_setup_status,
        doc_setup_init,
        doc_login,
        doc_register,
        doc_logout,
        doc_change_password,
        doc_auth_me,
        doc_public_settings,
        doc_public_images,
        doc_public_export,
        doc_list_tokens,
        doc_create_token,
        doc_revoke_token,
        doc_upload,
        doc_precheck,
        doc_upload_instant,
        doc_upload_from_url,
        doc_upload_presign,
        doc_upload_presign_complete,
        doc_list_images,
        doc_get_image,
        doc_update_image,
        doc_delete_image,
        doc_batch_update_images,
        doc_batch_delete_images,
        doc_batch_restore_images,
        doc_restore_image,
        doc_delete_by_token,
        doc_list_albums,
        doc_create_album,
        doc_batch_update_albums,
        doc_batch_delete_albums,
        doc_remove_album_images,
        doc_list_shares,
        doc_create_share,
        doc_revoke_share,
        doc_stats_overview,
        doc_get_export,
        doc_post_export,
        doc_oembed,
        doc_admin_users,
        doc_admin_groups,
        doc_admin_strategies,
        doc_admin_jobs,
        doc_admin_audit_logs,
        doc_admin_settings,
    ),
    components(schemas(ProblemDetailsSchema, HealthSchema))
)]
pub struct ApiDoc;

/// `GET /api/v1/openapi.json` — respects `SystemSettings.openapi_enabled`.
pub async fn openapi_json(State(state): State<AppState>, ext: axum::http::Extensions) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/openapi.json";
    let settings = state.system_settings().await.unwrap_or_default();
    if !settings.openapi_enabled {
        return AppError::from_core(
            CoreError::NotFound("OpenAPI endpoint is disabled".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    Json(ApiDoc::openapi()).into_response()
}
