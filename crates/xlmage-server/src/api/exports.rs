//! Client configuration export endpoints (`GET`/`POST /api/v1/exports/{target}`).
//!
//! Security contract (`docs/design.md` 7.1 & 7.4):
//! - `GET` always emits the `<YOUR_API_TOKEN>` placeholder only.
//! - `POST` with `mint_token: true` mints one fresh least-privilege token
//!   (`upload`, `read`, `delete`) using session auth + CSRF and embeds it once.

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use xlmage_core::security::{generate_opaque_token, sha256_hex, token_display_prefix};
use xlmage_core::{CoreError, NewApiToken, now_utc_ms};
use xlmage_shared::{
    ApiResponse, ExportRequest, ExportResponse, ExportTarget, Permission, PermissionSet,
};

use crate::auth::{AuthMethod, require_auth};
use crate::error::{AppError, trace_id_from_ext};
use crate::middleware::ClientIp;
use crate::state::AppState;
use crate::upload::resolve_group_strategy;

const TOKEN_PLACEHOLDER: &str = "<YOUR_API_TOKEN>";

fn parse_target(raw: &str) -> Result<ExportTarget, CoreError> {
    match raw.to_ascii_lowercase().as_str() {
        "sharex" => Ok(ExportTarget::Sharex),
        "picgo" => Ok(ExportTarget::Picgo),
        "upic" => Ok(ExportTarget::Upic),
        _ => Err(CoreError::NotFound(format!("unknown export target '{raw}'"))),
    }
}

/// `GET /api/v1/public/exports/{target}` — anonymous placeholder-only client config download.
/// Always emits `<YOUR_API_TOKEN>` and never mints credentials or requires auth.
pub async fn get_public_export(
    State(state): State<AppState>,
    Path(raw_target): Path<String>,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/public/exports/{raw_target}");
    let target = match parse_target(&raw_target) {
        Ok(t) => t,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let (filename, content_type, content) =
        render_export_config(target, &state.config.server.public_base_url, TOKEN_PLACEHOLDER, None);
    let payload = ExportResponse {
        target,
        filename,
        content_type,
        content,
        minted_token_prefix: None,
        warning: Some(
            "Sign in to create an API token, then replace <YOUR_API_TOKEN> before importing."
                .to_string(),
        ),
    };
    let mut resp = Json(ApiResponse::ok("ok", payload)).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-cache"),
    );
    resp
}

/// `GET /api/v1/exports/{target}` — returns client config containing `<YOUR_API_TOKEN>` placeholder only.
pub async fn get_export(
    State(state): State<AppState>,
    Path(raw_target): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/exports/{raw_target}");

    let auth = match require_auth(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = auth.require_permission(Permission::Read) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    let target = match parse_target(&raw_target) {
        Ok(t) => t,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let (filename, content_type, content) =
        render_export_config(target, &state.config.server.public_base_url, TOKEN_PLACEHOLDER, None);
    let payload = ExportResponse {
        target,
        filename,
        content_type,
        content,
        minted_token_prefix: None,
        warning: Some(
            "Replace <YOUR_API_TOKEN> with an API token, or POST this endpoint with mint_token=true."
                .to_string(),
        ),
    };
    Json(ApiResponse::ok("ok", payload)).into_response()
}

/// `POST /api/v1/exports/{target}` — optionally mints a fresh least-privilege token once.
pub async fn post_export(
    State(state): State<AppState>,
    Path(raw_target): Path<String>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<ExportRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/exports/{raw_target}");
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let auth = match require_auth(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = auth.verify_csrf_if_session(&headers) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    if let Err(err) = auth.require_permission(Permission::Read) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    let target = match parse_target(&raw_target) {
        Ok(t) => t,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    if let Some(strat_id) = req.strategy_id
        && let Err(err) = resolve_group_strategy(&state, auth.group.id, Some(strat_id)).await
    {
        return AppError::from_core(err, instance, trace_id).into_response();
    }

    let (token_value, minted_prefix, warning) = if req.mint_token {
        if matches!(auth.method, AuthMethod::ApiToken { .. }) {
            return AppError::from_core(
                CoreError::Forbidden(
                    "session authentication required when mint_token=true".to_string(),
                ),
                instance,
                trace_id,
            )
            .into_response();
        }
        let raw_token = match generate_opaque_token("xlm_", 32) {
            Ok(t) => t,
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        };
        let prefix = token_display_prefix(&raw_token, 10);
        let token_hash = sha256_hex(raw_token.as_bytes());
        let name = req
            .token_name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("export-{raw_target}"));

        let created = match state
            .repos
            .api_tokens
            .create(NewApiToken {
                user_id: auth.user.id,
                name,
                token_prefix: prefix.clone(),
                token_hash,
                // Strictly least-privilege: upload, read, delete only.
                scopes: PermissionSet::export_default(),
                expires_at: None,
                now_ms: now_utc_ms(),
            })
            .await
        {
            Ok(t) => t,
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        };

        state
            .record_audit(
                Some(auth.user.id),
                "export.mint_token",
                Some("api_token"),
                Some(&created.id.to_string()),
                Some(&client_ip),
                json!({ "target": raw_target, "prefix": prefix }),
            )
            .await;

        (
            raw_token,
            Some(prefix),
            Some(
                "A new least-privilege API token (upload, read, delete) is embedded once. Store this file securely."
                    .to_string(),
            ),
        )
    } else {
        (
            TOKEN_PLACEHOLDER.to_string(),
            None,
            Some("Placeholder token emitted; replace <YOUR_API_TOKEN> before use.".to_string()),
        )
    };

    let (filename, content_type, content) = render_export_config(
        target,
        &state.config.server.public_base_url,
        &token_value,
        req.strategy_id,
    );
    let payload = ExportResponse {
        target,
        filename,
        content_type,
        content,
        minted_token_prefix: minted_prefix,
        warning,
    };

    let mut resp = Json(ApiResponse::ok("ok", payload)).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    resp
}

fn render_export_config(
    target: ExportTarget,
    public_base_url: &str,
    token: &str,
    strategy_id: Option<i64>,
) -> (String, String, String) {
    let upload_url = format!("{public_base_url}/api/v1/upload");
    let bearer = format!("Bearer {token}");

    match target {
        ExportTarget::Sharex => {
            let mut arguments = serde_json::Map::new();
            if let Some(sid) = strategy_id {
                arguments.insert("strategy_id".to_string(), json!(sid.to_string()));
            }
            let doc = json!({
                "Version": "16.1.0",
                "Name": "xlmage",
                "DestinationType": "ImageUploader",
                "RequestMethod": "POST",
                "RequestURL": upload_url,
                "Headers": {
                    "Authorization": bearer
                },
                "Body": "MultipartFormData",
                "Arguments": arguments,
                "FileFormName": "file",
                "URL": "{json:data.url}",
                "ThumbnailURL": "{json:data.thumbnail_url}",
                "DeletionURL": "{json:data.deletion_url}",
                "ErrorMessage": "{json:detail}"
            });
            let pretty = serde_json::to_string_pretty(&doc).unwrap_or_default();
            ("xlmage.sxcu".to_string(), "application/json".to_string(), pretty)
        }
        ExportTarget::Picgo => {
            let custom_header = serde_json::to_string(&json!({ "Authorization": bearer }))
                .unwrap_or_default();
            let custom_body = strategy_id
                .map(|sid| serde_json::to_string(&json!({ "strategy_id": sid })).unwrap_or_default())
                .unwrap_or_default();
            let doc = json!({
                "picBed": {
                    "current": "uploader",
                    "uploader": {
                        "url": upload_url,
                        "paramName": "file",
                        "jsonPath": "data.url",
                        "customHeader": custom_header,
                        "customBody": custom_body
                    }
                }
            });
            let pretty = serde_json::to_string_pretty(&doc).unwrap_or_default();
            (
                "xlmage-picgo.json".to_string(),
                "application/json".to_string(),
                pretty,
            )
        }
        ExportTarget::Upic => {
            let mut body = serde_json::Map::new();
            if let Some(sid) = strategy_id {
                body.insert("strategy_id".to_string(), json!(sid.to_string()));
            }
            let doc = json!({
                "name": "xlmage",
                "url": upload_url,
                "method": "POST",
                "field": "file",
                "headers": {
                    "Authorization": bearer
                },
                "body": body,
                "resultPath": "data.url"
            });
            let pretty = serde_json::to_string_pretty(&doc).unwrap_or_default();
            (
                "xlmage-upic.json".to_string(),
                "application/json".to_string(),
                pretty,
            )
        }
    }
}
