//! Admin storage strategy management, hot reload, and connectivity checks (`/api/v1/admin/strategies/*`).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use xlmage_core::security::normalize_public_base_url;
use xlmage_core::{
    CoreError, NewStorageStrategy, StorageRegistry, UpdateStorageStrategy, now_utc_ms,
};
use xlmage_shared::{
    ApiResponse, CreateStorageStrategyRequest, StorageDriverConfig, StrategyTestResult,
    UpdateStorageStrategyRequest,
};
use xlmage_storage::BackendOptions;

use crate::auth::{require_admin_mut, require_admin_read};
use crate::error::{AppError, trace_id_from_ext};
use crate::state::AppState;
use crate::urls::to_strategy_dto;

#[derive(Deserialize)]
pub struct TestStrategyConfigRequest {
    pub config: StorageDriverConfig,
}

fn validate_strategy_urls(
    public_url_base: Option<&str>,
    url_query_suffix: Option<&str>,
) -> Result<Option<String>, CoreError> {
    if let Some(suffix) = url_query_suffix
        && suffix.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(CoreError::InvalidRequest(
            "url_query_suffix must not contain control or whitespace characters".to_string(),
        ));
    }
    match public_url_base.map(str::trim).filter(|s| !s.is_empty()) {
        Some(url) => Ok(Some(normalize_public_base_url(url)?)),
        None => Ok(None),
    }
}

pub async fn list_strategies(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/admin/strategies";
    if let Err(err) = require_admin_read(&state, &headers, instance, &trace_id).await {
        return err.into_response();
    }
    let rows = match state.repos.storage_strategies.list_all().await {
        Ok(r) => r,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let mut out = Vec::with_capacity(rows.len());
    for row in &rows {
        match to_strategy_dto(&state, row) {
            Ok(dto) => out.push(dto),
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        }
    }
    Json(ApiResponse::ok("ok", out)).into_response()
}

pub async fn create_strategy(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<CreateStorageStrategyRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/admin/strategies";
    let admin = match require_admin_mut(&state, &headers, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let driver = req.config.driver();
    let public_url_base = match validate_strategy_urls(
        req.public_url_base.as_deref(),
        req.url_query_suffix.as_deref(),
    ) {
        Ok(u) => u,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    // Validate driver configuration locally without issuing network I/O.
    if let Err(err) = xlmage_storage::build_operator(driver, &req.config, &BackendOptions::default()) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    let config_enc = match state.encrypt_strategy_config(&req.config) {
        Ok(ct) => ct,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let created = match state
        .repos
        .storage_strategies
        .create(NewStorageStrategy {
            name: req.name.trim().to_string(),
            driver,
            config_enc,
            key_version: state.secret_box.key_version() as i32,
            public_url_base,
            url_query_suffix: req.url_query_suffix.filter(|s| !s.trim().is_empty()),
            key_template: req.key_template,
            is_enabled: req.is_enabled,
            is_default: req.is_default,
            now_ms: now_utc_ms(),
        })
        .await
    {
        Ok(s) => s,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    if let Err(err) = state.reload_strategy_and_cache(created.id).await {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    state
        .record_audit(
            Some(admin.user.id),
            "strategy.create",
            Some("storage_strategy"),
            Some(&created.id.to_string()),
            None,
            serde_json::json!({ "driver": created.driver.as_str(), "name": created.name }),
        )
        .await;

    match to_strategy_dto(&state, &created) {
        Ok(dto) => (StatusCode::CREATED, Json(ApiResponse::ok("created", dto))).into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}

pub async fn update_strategy(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<UpdateStorageStrategyRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/admin/strategies/{id}");
    let admin = match require_admin_mut(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };

    let (driver, config_enc, key_version) = match req.config {
        Some(ref cfg) => {
            let d = cfg.driver();
            if let Err(err) =
                xlmage_storage::build_operator(d, cfg, &BackendOptions::default())
            {
                return AppError::from_core(err, instance, trace_id).into_response();
            }
            let ct = match state.encrypt_strategy_config(cfg) {
                Ok(c) => c,
                Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
            };
            (Some(d), Some(ct), Some(state.secret_box.key_version() as i32))
        }
        None => (None, None, None),
    };

    let public_url_base = match req.public_url_base {
        Some(opt) => match validate_strategy_urls(opt.as_deref(), None) {
            Ok(v) => Some(v),
            Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
        },
        None => None,
    };
    if let Some(Some(ref suffix)) = req.url_query_suffix
        && let Err(err) = validate_strategy_urls(None, Some(suffix))
    {
        return AppError::from_core(err, instance, trace_id).into_response();
    }

    let patch = UpdateStorageStrategy {
        name: req.name.map(|n| n.trim().to_string()),
        driver,
        config_enc,
        key_version,
        public_url_base,
        url_query_suffix: req.url_query_suffix,
        key_template: req.key_template,
        is_enabled: req.is_enabled,
        is_default: req.is_default,
    };
    let updated = match state
        .repos
        .storage_strategies
        .update(id, patch, now_utc_ms())
        .await
    {
        Ok(Some(s)) => s,
        Ok(None) => {
            return AppError::from_core(
                CoreError::NotFound("storage strategy not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    if let Err(err) = state.reload_strategy_and_cache(updated.id).await {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    state
        .record_audit(
            Some(admin.user.id),
            "strategy.update",
            Some("storage_strategy"),
            Some(&id.to_string()),
            None,
            serde_json::json!({ "is_enabled": updated.is_enabled }),
        )
        .await;

    match to_strategy_dto(&state, &updated) {
        Ok(dto) => Json(ApiResponse::ok("updated", dto)).into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}

pub async fn delete_strategy(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/admin/strategies/{id}");
    let admin = match require_admin_mut(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    match state.repos.storage_strategies.delete(id).await {
        Ok(true) => {
            state.storage.remove_strategy(id);
            if let Err(err) = state.refresh_strategy_cache().await {
                tracing::warn!(
                    strategy_id = id,
                    error = %err,
                    "failed to refresh strategy cache after delete; evicting deleted entry"
                );
                state.evict_cached_strategy(id);
            }
            state
                .record_audit(
                    Some(admin.user.id),
                    "strategy.delete",
                    Some("storage_strategy"),
                    Some(&id.to_string()),
                    None,
                    serde_json::json!({}),
                )
                .await;
            Json(ApiResponse::ok("deleted", serde_json::json!({ "id": id }))).into_response()
        }
        Ok(false) => AppError::from_core(
            CoreError::NotFound("storage strategy not found".to_string()),
            instance,
            trace_id,
        )
        .into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}

pub async fn test_strategy_config(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<TestStrategyConfigRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/admin/strategies/test";
    let _admin = match require_admin_mut(&state, &headers, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let driver = req.config.driver();
    match state.storage.test_config(driver, &req.config).await {
        Ok(cap) => Json(ApiResponse::ok(
            "ok",
            StrategyTestResult {
                ok: true,
                driver,
                supports_presign_get: cap.supports_presign_get,
                supports_presign_put: cap.supports_presign_put,
                multipart_min_part_bytes: cap.multipart_min_part_bytes,
                message: "connectivity check succeeded".to_string(),
            },
        ))
        .into_response(),
        Err(err) => Json(ApiResponse::ok(
            "failed",
            StrategyTestResult {
                ok: false,
                driver,
                supports_presign_get: false,
                supports_presign_put: false,
                multipart_min_part_bytes: None,
                message: err.public_detail(),
            },
        ))
        .into_response(),
    }
}

pub async fn test_existing_strategy(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/admin/strategies/{id}/test");
    let _admin = match require_admin_mut(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let strategy = match state.repos.storage_strategies.find_by_id(id).await {
        Ok(Some(s)) => s,
        Ok(None) => {
            return AppError::from_core(
                CoreError::NotFound("storage strategy not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let cfg = match state.decrypt_strategy_config(&strategy) {
        Ok(c) => c,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    match state.storage.test_config(strategy.driver, &cfg).await {
        Ok(cap) => Json(ApiResponse::ok(
            "ok",
            StrategyTestResult {
                ok: true,
                driver: strategy.driver,
                supports_presign_get: cap.supports_presign_get,
                supports_presign_put: cap.supports_presign_put,
                multipart_min_part_bytes: cap.multipart_min_part_bytes,
                message: "connectivity check succeeded".to_string(),
            },
        ))
        .into_response(),
        Err(err) => Json(ApiResponse::ok(
            "failed",
            StrategyTestResult {
                ok: false,
                driver: strategy.driver,
                supports_presign_get: false,
                supports_presign_put: false,
                multipart_min_part_bytes: None,
                message: err.public_detail(),
            },
        ))
        .into_response(),
    }
}
