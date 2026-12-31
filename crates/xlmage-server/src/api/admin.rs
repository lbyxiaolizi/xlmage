//! Admin-only governance API (`/api/v1/admin/*`).
//!
//! Every endpoint enforces `UserRole::Admin` (and `Permission::Admin` when called with an API token)
//! plus `X-CSRF-Token` on session-authenticated mutations.

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use xlmage_core::security::{hash_password, normalize_public_base_url};
use xlmage_core::{
    AuditLogFilter, CoreError, NewRoleGroup, NewStorageStrategy, NewUser, Pagination,
    StorageRegistry, UpdateRoleGroup, UpdateStorageStrategy, UpdateUser, now_utc_ms,
};
use xlmage_shared::{
    ApiResponse, CreateRoleGroupRequest, CreateStorageStrategyRequest, DEFAULT_USER_GROUP_ID,
    GUEST_GROUP_ID, GroupStrategyBindingDto, JobState, JobType, PageQuery, PageResponse,
    StorageDriverConfig, StrategyTestResult, SystemSettings, UpdateRoleGroupRequest,
    UpdateStorageStrategyRequest, UpdateUserRequest, UserRole, UserStatus,
};
use xlmage_storage::BackendOptions;

use crate::auth::{require_admin_mut, require_admin_read};
use crate::error::{AppError, trace_id_from_ext};
use crate::middleware::ClientIp;
use crate::state::{AppState, SYSTEM_SETTINGS_KEY};
use crate::urls::{to_audit_log_dto, to_job_dto, to_role_group_dto, to_strategy_dto, to_user_dto};

const MAX_PAGE_SIZE: u32 = 100;

const fn default_page() -> u32 {
    1
}

const fn default_page_size() -> u32 {
    24
}

// ---------------------------------------------------------------------------
// Users
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
pub struct AdminCreateUserRequest {
    pub username: String,
    pub email: String,
    pub password: String,
    #[serde(default)]
    pub role: UserRole,
    pub group_id: Option<i64>,
}

#[derive(Deserialize)]
pub struct AdminResetPasswordRequest {
    pub password: String,
}

pub async fn list_users(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Query(page_q): Query<PageQuery>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/admin/users";
    if let Err(err) = require_admin_read(&state, &headers, instance, &trace_id).await {
        return err.into_response();
    }
    let (page_num, page_size) = page_q.normalized(MAX_PAGE_SIZE);
    let (limit, offset) = page_q.limit_offset(MAX_PAGE_SIZE);
    let page = match state.repos.users.list(Pagination::new(limit, offset)).await {
        Ok(p) => p,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let items: Vec<_> = page.items.iter().map(to_user_dto).collect();
    Json(ApiResponse::ok(
        "ok",
        PageResponse::new(items, page.total.max(0) as u64, page_num, page_size),
    ))
    .into_response()
}

pub async fn create_user(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<AdminCreateUserRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/admin/users";
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let admin = match require_admin_mut(&state, &headers, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let username = req.username.trim().to_string();
    let email = req.email.trim().to_string();
    if username.len() < 2 || username.len() > 64 || !email.contains('@') || req.password.len() < 8 {
        return AppError::from_core(
            CoreError::InvalidRequest("invalid username, email, or password (min 8 chars)".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    let group_id = req.group_id.unwrap_or(DEFAULT_USER_GROUP_ID);
    if group_id == GUEST_GROUP_ID {
        return AppError::from_core(
            CoreError::InvalidRequest("cannot assign user to reserved guest group id=0".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let pw = req.password;
    let password_hash = match state.run_argon2(move || hash_password(&pw)).await {
        Ok(h) => h,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let created = match state
        .repos
        .users
        .create(NewUser {
            username,
            email,
            password_hash,
            role: req.role,
            group_id,
            status: UserStatus::Active,
            now_ms: now_utc_ms(),
        })
        .await
    {
        Ok(u) => u,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    state
        .record_audit(
            Some(admin.user.id),
            "user.create",
            Some("user"),
            Some(&created.id.to_string()),
            Some(&client_ip),
            serde_json::json!({ "role": created.role.as_str(), "group_id": created.group_id }),
        )
        .await;

    (StatusCode::CREATED, Json(ApiResponse::ok("created", to_user_dto(&created)))).into_response()
}

pub async fn update_user(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<UpdateUserRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/admin/users/{id}");
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let admin = match require_admin_mut(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if req.group_id == Some(GUEST_GROUP_ID) {
        return AppError::from_core(
            CoreError::InvalidRequest("cannot assign user to reserved guest group id=0".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }

    let now_ms = now_utc_ms();
    if req.status == Some(UserStatus::Disabled) {
        if let Err(err) = state.repos.users.disable_and_revoke_sessions(id, now_ms).await {
            return AppError::from_core(err, instance, trace_id).into_response();
        }
        state.caches.invalidate_user_auth(id).await;
    }

    let patch = UpdateUser {
        username: None,
        email: None,
        role: req.role,
        group_id: req.group_id,
        status: req.status,
    };
    let updated = match state.repos.users.update(id, patch, now_ms).await {
        Ok(Some(u)) => u,
        Ok(None) => {
            return AppError::from_core(
                CoreError::NotFound("user not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    // Always evict cached sessions/API tokens immediately on any role/group/status mutation.
    state.caches.invalidate_user_auth(id).await;
    state
        .record_audit(
            Some(admin.user.id),
            "user.update",
            Some("user"),
            Some(&id.to_string()),
            Some(&client_ip),
            serde_json::json!({
                "role": updated.role.as_str(),
                "group_id": updated.group_id,
                "status": updated.status.as_str(),
            }),
        )
        .await;

    Json(ApiResponse::ok("updated", to_user_dto(&updated))).into_response()
}

pub async fn reset_user_password(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<AdminResetPasswordRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/admin/users/{id}/password");
    let client_ip = ext
        .get::<ClientIp>()
        .map(|c| c.0.to_string())
        .unwrap_or_else(|| "unknown".to_string());

    let admin = match require_admin_mut(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if req.password.len() < 8 {
        return AppError::from_core(
            CoreError::InvalidRequest("password must be at least 8 characters".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    let pw = req.password;
    let password_hash = match state.run_argon2(move || hash_password(&pw)).await {
        Ok(h) => h,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    if let Err(err) = state
        .repos
        .users
        .update_password_and_revoke_sessions(id, &password_hash, now_utc_ms())
        .await
    {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    state.caches.invalidate_user_auth(id).await;
    state
        .record_audit(
            Some(admin.user.id),
            "user.password_reset",
            Some("user"),
            Some(&id.to_string()),
            Some(&client_ip),
            serde_json::json!({}),
        )
        .await;

    Json(ApiResponse::ok("password updated and sessions revoked", serde_json::json!({ "id": id })))
        .into_response()
}

// ---------------------------------------------------------------------------
// Role groups & group_strategies bindings
// ---------------------------------------------------------------------------

pub async fn list_groups(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/admin/groups";
    if let Err(err) = require_admin_read(&state, &headers, instance, &trace_id).await {
        return err.into_response();
    }
    let groups = match state.repos.role_groups.list_all().await {
        Ok(list) => list,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let all_bindings = state
        .repos
        .role_groups
        .list_all_bindings()
        .await
        .unwrap_or_default();
    let mut bindings_by_group: HashMap<i64, Vec<GroupStrategyBindingDto>> = HashMap::new();
    for b in all_bindings {
        bindings_by_group
            .entry(b.group_id)
            .or_default()
            .push(GroupStrategyBindingDto {
                strategy_id: b.strategy_id,
                priority: b.priority,
            });
    }
    let out: Vec<_> = groups
        .iter()
        .map(|g| to_role_group_dto(g, bindings_by_group.remove(&g.id).unwrap_or_default()))
        .collect();
    Json(ApiResponse::ok("ok", out)).into_response()
}

pub async fn create_group(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<CreateRoleGroupRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/admin/groups";
    let admin = match require_admin_mut(&state, &headers, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let settings = state.system_settings().await.unwrap_or_default();
    if let Err(err) = req
        .config
        .validate(state.config.server.global_max_body_bytes, settings.allow_svg_upload)
    {
        return AppError::from_core(CoreError::from(err), instance, trace_id).into_response();
    }
    let created = match state
        .repos
        .role_groups
        .create(NewRoleGroup {
            slug: req.slug.trim().to_string(),
            name: req.name.trim().to_string(),
            is_default_user: req.is_default_user,
            config: req.config,
            now_ms: now_utc_ms(),
        })
        .await
    {
        Ok(g) => g,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    if !req.strategies.is_empty() {
        let pairs: Vec<(i64, i32)> = req
            .strategies
            .iter()
            .map(|b| (b.strategy_id, b.priority))
            .collect();
        if let Err(err) = state
            .repos
            .role_groups
            .set_group_strategies(created.id, &pairs)
            .await
        {
            return AppError::from_core(err, instance, trace_id).into_response();
        }
    }
    state.caches.invalidate_role_group(created.id).await;
    state
        .record_audit(
            Some(admin.user.id),
            "group.create",
            Some("role_group"),
            Some(&created.id.to_string()),
            None,
            serde_json::json!({ "slug": created.slug }),
        )
        .await;
    (
        StatusCode::CREATED,
        Json(ApiResponse::ok("created", to_role_group_dto(&created, req.strategies))),
    )
        .into_response()
}

pub async fn update_group(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(req): Json<UpdateRoleGroupRequest>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/admin/groups/{id}");
    let admin = match require_admin_mut(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if let Some(ref cfg) = req.config {
        let settings = state.system_settings().await.unwrap_or_default();
        if let Err(err) = cfg.validate(state.config.server.global_max_body_bytes, settings.allow_svg_upload) {
            return AppError::from_core(CoreError::from(err), instance, trace_id).into_response();
        }
    }
    let patch = UpdateRoleGroup {
        slug: req.slug.map(|s| s.trim().to_string()),
        name: req.name.map(|n| n.trim().to_string()),
        is_default_user: req.is_default_user,
        config: req.config,
    };
    let updated = match state.repos.role_groups.update(id, patch, now_utc_ms()).await {
        Ok(Some(g)) => g,
        Ok(None) => {
            return AppError::from_core(
                CoreError::NotFound("role group not found".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    if let Some(bindings) = req.strategies {
        let pairs: Vec<(i64, i32)> = bindings.iter().map(|b| (b.strategy_id, b.priority)).collect();
        if let Err(err) = state.repos.role_groups.set_group_strategies(id, &pairs).await {
            return AppError::from_core(err, instance, trace_id).into_response();
        }
    }
    state.caches.invalidate_role_group(id).await;
    let bindings = state
        .repos
        .role_groups
        .list_bindings_for_group(id)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|b| GroupStrategyBindingDto {
            strategy_id: b.strategy_id,
            priority: b.priority,
        })
        .collect();
    state
        .record_audit(
            Some(admin.user.id),
            "group.update",
            Some("role_group"),
            Some(&id.to_string()),
            None,
            serde_json::json!({}),
        )
        .await;
    Json(ApiResponse::ok("updated", to_role_group_dto(&updated, bindings))).into_response()
}

pub async fn set_group_strategies(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(bindings): Json<Vec<GroupStrategyBindingDto>>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/admin/groups/{id}/strategies");
    let _admin = match require_admin_mut(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    let pairs: Vec<(i64, i32)> = bindings.iter().map(|b| (b.strategy_id, b.priority)).collect();
    if let Err(err) = state.repos.role_groups.set_group_strategies(id, &pairs).await {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    state.caches.invalidate_role_group(id).await;
    Json(ApiResponse::ok("updated", bindings)).into_response()
}

pub async fn delete_group(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/admin/groups/{id}");
    let admin = match require_admin_mut(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if id == GUEST_GROUP_ID {
        return AppError::from_core(
            CoreError::Forbidden("reserved guest group id=0 cannot be deleted".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    match state.repos.role_groups.delete(id).await {
        Ok(true) => {
            state.caches.invalidate_role_group(id).await;
            state
                .record_audit(
                    Some(admin.user.id),
                    "group.delete",
                    Some("role_group"),
                    Some(&id.to_string()),
                    None,
                    serde_json::json!({}),
                )
                .await;
            Json(ApiResponse::ok("deleted", serde_json::json!({ "id": id }))).into_response()
        }
        Ok(false) => AppError::from_core(
            CoreError::NotFound("role group not found".to_string()),
            instance,
            trace_id,
        )
        .into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}

// ---------------------------------------------------------------------------
// Storage strategies (encrypted config + hot reload + connectivity test)
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// Jobs, audit logs, and system settings
// ---------------------------------------------------------------------------

/// Flat query parameters avoiding `#[serde(flatten)]`, which breaks typed numeric
/// deserialization (`u32`) under `serde_urlencoded`.
#[derive(Deserialize)]
pub struct ListJobsQuery {
    #[serde(default = "default_page")]
    pub page: u32,
    #[serde(default = "default_page_size")]
    pub page_size: u32,
    pub state: Option<JobState>,
    pub job_type: Option<JobType>,
}

impl ListJobsQuery {
    fn to_page_query(&self) -> PageQuery {
        PageQuery {
            page: self.page,
            page_size: self.page_size,
        }
    }
}

pub async fn list_jobs(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Query(query): Query<ListJobsQuery>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/admin/jobs";
    if let Err(err) = require_admin_read(&state, &headers, instance, &trace_id).await {
        return err.into_response();
    }
    let page_q = query.to_page_query();
    let (page_num, page_size) = page_q.normalized(MAX_PAGE_SIZE);
    let (limit, offset) = page_q.limit_offset(MAX_PAGE_SIZE);
    let page = match state
        .repos
        .jobs
        .list(query.state, query.job_type, Pagination::new(limit, offset))
        .await
    {
        Ok(p) => p,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let items: Vec<_> = page.items.iter().map(to_job_dto).collect();
    Json(ApiResponse::ok(
        "ok",
        PageResponse::new(items, page.total.max(0) as u64, page_num, page_size),
    ))
    .into_response()
}

pub async fn retry_job(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = format!("/api/v1/admin/jobs/{id}/retry");
    let _admin = match require_admin_mut(&state, &headers, &instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    match state.repos.jobs.retry_failed(id, now_utc_ms()).await {
        Ok(Some(job)) => {
            state.job_notify.notify_one();
            Json(ApiResponse::ok("queued", to_job_dto(&job))).into_response()
        }
        Ok(None) => AppError::from_core(
            CoreError::NotFound("failed job not found".to_string()),
            instance,
            trace_id,
        )
        .into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}

/// Flat query parameters avoiding `#[serde(flatten)]`, which breaks typed numeric
/// deserialization (`u32`/`i64`) under `serde_urlencoded`.
#[derive(Deserialize)]
pub struct ListAuditLogsQuery {
    #[serde(default = "default_page")]
    pub page: u32,
    #[serde(default = "default_page_size")]
    pub page_size: u32,
    pub actor_id: Option<i64>,
    pub action: Option<String>,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
}

impl ListAuditLogsQuery {
    fn to_page_query(&self) -> PageQuery {
        PageQuery {
            page: self.page,
            page_size: self.page_size,
        }
    }
}

pub async fn list_audit_logs(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Query(query): Query<ListAuditLogsQuery>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/admin/audit-logs";
    if let Err(err) = require_admin_read(&state, &headers, instance, &trace_id).await {
        return err.into_response();
    }
    let page_q = query.to_page_query();
    let (page_num, page_size) = page_q.normalized(MAX_PAGE_SIZE);
    let (limit, offset) = page_q.limit_offset(MAX_PAGE_SIZE);
    let filter = AuditLogFilter {
        actor_id: query.actor_id,
        action: query.action,
        target_type: query.target_type,
        target_id: query.target_id,
    };
    let page = match state
        .repos
        .audit_logs
        .list(&filter, Pagination::new(limit, offset))
        .await
    {
        Ok(p) => p,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };
    let items: Vec<_> = page.items.iter().map(to_audit_log_dto).collect();
    Json(ApiResponse::ok(
        "ok",
        PageResponse::new(items, page.total.max(0) as u64, page_num, page_size),
    ))
    .into_response()
}

pub async fn get_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/admin/settings";
    if let Err(err) = require_admin_read(&state, &headers, instance, &trace_id).await {
        return err.into_response();
    }
    match state.system_settings().await {
        Ok(s) => Json(ApiResponse::ok("ok", s)).into_response(),
        Err(err) => AppError::from_core(err, instance, trace_id).into_response(),
    }
}

pub async fn update_settings(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Json(mut req): Json<SystemSettings>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/admin/settings";
    let admin = match require_admin_mut(&state, &headers, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    req.site_name = req.site_name.trim().to_string();
    if req.site_name.is_empty()
        || req.site_name.chars().count() > 100
        || req.site_name.chars().any(char::is_control)
    {
        return AppError::from_core(
            CoreError::InvalidRequest("site_name must be 1..=100 non-control characters".to_string()),
            instance,
            trace_id,
        )
        .into_response();
    }
    if let Some(desc) = req.site_description.take() {
        let trimmed = desc.trim();
        if trimmed.chars().count() > 500 || trimmed.chars().any(char::is_control) {
            return AppError::from_core(
                CoreError::InvalidRequest(
                    "site_description must be <= 500 non-control characters".to_string(),
                ),
                instance,
                trace_id,
            )
            .into_response();
        }
        if !trimmed.is_empty() {
            req.site_description = Some(trimmed.to_string());
        }
    }
    let val = match serde_json::to_value(&req) {
        Ok(v) => v,
        Err(err) => {
            return AppError::from_core(
                CoreError::InvalidRequest(format!("invalid settings payload: {err}")),
                instance,
                trace_id,
            )
            .into_response();
        }
    };
    if let Err(err) = state
        .repos
        .settings
        .set(SYSTEM_SETTINGS_KEY, val, Some(admin.user.id), now_utc_ms())
        .await
    {
        return AppError::from_core(err, instance, trace_id).into_response();
    }
    state.caches.invalidate_settings().await;
    state
        .record_audit(
            Some(admin.user.id),
            "settings.update",
            Some("settings"),
            Some(SYSTEM_SETTINGS_KEY),
            None,
            serde_json::json!({
                "allow_registration": req.allow_registration,
                "allow_svg_upload": req.allow_svg_upload,
                "allow_public_gallery": req.allow_public_gallery,
                "openapi_enabled": req.openapi_enabled,
            }),
        )
        .await;
    Json(ApiResponse::ok("updated", req)).into_response()
}
