//! Admin role group and `group_strategies` binding handlers (`/api/v1/admin/groups/*`).

use std::collections::HashMap;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use xlmage_core::{CoreError, NewRoleGroup, UpdateRoleGroup, now_utc_ms};
use xlmage_shared::{
    ApiResponse, CreateRoleGroupRequest, GUEST_GROUP_ID, GroupStrategyBindingDto,
    UpdateRoleGroupRequest,
};

use crate::auth::{require_admin_mut, require_admin_read};
use crate::error::{AppError, trace_id_from_ext};
use crate::state::AppState;
use crate::urls::to_role_group_dto;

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
