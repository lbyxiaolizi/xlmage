//! Admin jobs, audit logs, and system settings handlers (`/api/v1/admin/{jobs,audit-logs,settings}`).

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use xlmage_core::{AuditLogFilter, CoreError, Pagination, now_utc_ms};
use xlmage_shared::{ApiResponse, JobState, JobType, PageQuery, PageResponse, SystemSettings};

use super::{MAX_PAGE_SIZE, default_page, default_page_size};
use crate::auth::{require_admin_mut, require_admin_read};
use crate::error::{AppError, trace_id_from_ext};
use crate::state::{AppState, SYSTEM_SETTINGS_KEY};
use crate::urls::{to_audit_log_dto, to_job_dto};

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
