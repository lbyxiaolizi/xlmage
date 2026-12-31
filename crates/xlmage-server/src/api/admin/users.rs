//! Admin user management handlers (`/api/v1/admin/users/*`).

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use xlmage_core::security::hash_password;
use xlmage_core::{CoreError, NewUser, Pagination, UpdateUser, now_utc_ms};
use xlmage_shared::{
    ApiResponse, DEFAULT_USER_GROUP_ID, GUEST_GROUP_ID, PageQuery, PageResponse,
    UpdateUserRequest, UserRole, UserStatus,
};

use super::MAX_PAGE_SIZE;
use crate::auth::{require_admin_mut, require_admin_read};
use crate::error::{AppError, trace_id_from_ext};
use crate::middleware::ClientIp;
use crate::state::AppState;
use crate::urls::to_user_dto;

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
