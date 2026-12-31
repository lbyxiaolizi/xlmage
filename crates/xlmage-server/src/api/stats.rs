//! Storage and deduplication analytics overview endpoint (`GET /api/v1/stats/overview`).

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use xlmage_core::CoreError;
use xlmage_shared::{ApiResponse, Permission};

use crate::auth::require_auth;
use crate::error::{AppError, trace_id_from_ext};
use crate::state::AppState;
use crate::urls::to_storage_stats_dto;

#[derive(Debug, Deserialize)]
pub struct StatsOverviewQuery {
    pub scope: Option<String>,
}

/// `GET /api/v1/stats/overview?scope=me|global`
///
/// Defaults to `global` for admins and `me` for regular users. Non-admins requesting `global`
/// receive `403 Forbidden`. All byte and dedup totals are calculated over the active image cohort.
pub async fn stats_overview(
    State(state): State<AppState>,
    headers: HeaderMap,
    ext: axum::http::Extensions,
    Query(query): Query<StatsOverviewQuery>,
) -> Response {
    let trace_id = trace_id_from_ext(&ext);
    let instance = "/api/v1/stats/overview";

    let auth = match require_auth(&state, &headers, instance, &trace_id).await {
        Ok(a) => a,
        Err(err) => return err.into_response(),
    };
    if let Err(err) = auth.require_permission(Permission::Read) {
        return AppError::from_core(err, instance, trace_id).into_response();
    }

    let raw_scope = query
        .scope
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let (scope_label, owner_scope) = match raw_scope {
        None => {
            if auth.is_admin() {
                ("global", None)
            } else {
                ("me", Some(auth.user.id))
            }
        }
        Some("me") => ("me", Some(auth.user.id)),
        Some("global") => {
            if !auth.is_admin() {
                return AppError::from_core(
                    CoreError::Forbidden("admin role required for global stats scope".to_string()),
                    instance,
                    trace_id,
                )
                .into_response();
            }
            ("global", None)
        }
        Some(_) => {
            return AppError::from_core(
                CoreError::InvalidRequest("scope must be 'me' or 'global'".to_string()),
                instance,
                trace_id,
            )
            .into_response();
        }
    };

    let stats = match state.repos.images.get_storage_stats(owner_scope).await {
        Ok(s) => s,
        Err(err) => return AppError::from_core(err, instance, trace_id).into_response(),
    };

    let dto = to_storage_stats_dto(scope_label, &stats);
    let mut resp = Json(ApiResponse::ok("ok", dto)).into_response();
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    resp
}
