//! Typed REST API client backed strictly by `xlmage-shared` DTOs and exact server routes.

use serde::{Serialize, de::DeserializeOwned};
use xlmage_shared::{
    AlbumDto, AlbumImageModifyRequest, ApiErrorCode, ApiResponse, ApiTokenDto, AuditLogDto,
    AuthMeResponse, BatchAlbumIdsRequest, BatchImageIdsRequest, BatchOperationResponse,
    BatchUpdateAlbumsRequest, BatchUpdateImagesRequest, ChangePasswordRequest,
    CreateAlbumRequest, CreateApiTokenRequest, CreateRoleGroupRequest,
    CreateShareLinkRequest, CreateStorageStrategyRequest, CreatedApiTokenResponse, ExportRequest,
    ExportResponse, GroupStrategyBindingDto, ImageDetailDto, ImageSort, ImageState,
    ImageSummaryDto, ImageVisibility, JobDto, JobState, JobType, LoginRequest, PageResponse,
    ProblemDetails, PublicImageDto, PublicSettingsDto, RegisterRequest, RoleGroupDto,
    SetupInitializeRequest, SetupInitializeResponse, SetupStatusResponse, ShareLinkDto,
    StorageDriverConfig, StorageStatsOverviewDto, StorageStrategyDto, StrategyTestResult,
    SystemSettings,
    UpdateAlbumRequest, UpdateImageRequest, UpdateRoleGroupRequest, UpdateStorageStrategyRequest,
    UpdateUserRequest, UploadDataDto, UploadFromUrlRequest, UserDto, UserRole,
};

use crate::js::{self, RawHttpResponse};

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: u16,
    pub code: Option<ApiErrorCode>,
    pub title: String,
    pub detail: String,
    pub trace_id: Option<String>,
}

impl ApiError {
    pub fn is_unauthorized(&self) -> bool {
        self.status == 401 || matches!(self.code, Some(ApiErrorCode::Unauthorized))
    }

    pub fn display_message(&self) -> String {
        let base = if self.detail.trim().is_empty() {
            &self.title
        } else {
            &self.detail
        };
        match (self.code, self.trace_id.as_deref()) {
            (Some(code), Some(tid)) => format!("{base} ({}, trace: {tid})", code.as_str()),
            (Some(code), None) => format!("{base} ({})", code.as_str()),
            (None, Some(tid)) => format!("{base} (trace: {tid})"),
            (None, None) => base.clone(),
        }
    }

    pub fn network(msg: String) -> Self {
        Self {
            status: 0,
            code: None,
            title: "Network Error".to_string(),
            detail: msg,
            trace_id: None,
        }
    }
}

pub fn parse_api_response<T: DeserializeOwned>(raw: RawHttpResponse) -> Result<T, ApiError> {
    if raw.ok {
        let env: ApiResponse<T> = serde_json::from_str(&raw.text).map_err(|e| ApiError {
            status: raw.status,
            code: None,
            title: "Decode Error".to_string(),
            detail: format!("Invalid JSON response: {e}"),
            trace_id: None,
        })?;
        return Ok(env.data);
    }

    if let Ok(pd) = serde_json::from_str::<ProblemDetails>(&raw.text) {
        return Err(ApiError {
            status: pd.status,
            code: Some(pd.code),
            title: pd.title,
            detail: pd.detail,
            trace_id: if pd.trace_id.is_empty() { None } else { Some(pd.trace_id) },
        });
    }

    Err(ApiError {
        status: raw.status,
        code: None,
        title: format!("HTTP {}", raw.status),
        detail: if raw.text.trim().is_empty() {
            format!("Request failed with status {}", raw.status)
        } else {
            raw.text.chars().take(240).collect()
        },
        trace_id: None,
    })
}

async fn request<T: DeserializeOwned>(
    method: &str,
    url: &str,
    body_json: Option<String>,
    csrf: Option<&str>,
) -> Result<T, ApiError> {
    let raw = js::fetch_raw(method, url, body_json.as_deref(), csrf)
        .await
        .map_err(ApiError::network)?;
    parse_api_response(raw)
}

async fn get<T: DeserializeOwned>(url: &str) -> Result<T, ApiError> {
    request("GET", url, None, None).await
}

async fn post<B: Serialize, T: DeserializeOwned>(
    url: &str,
    body: &B,
    csrf: Option<&str>,
) -> Result<T, ApiError> {
    let json = serde_json::to_string(body).map_err(|e| ApiError::network(e.to_string()))?;
    request("POST", url, Some(json), csrf).await
}

async fn post_empty<T: DeserializeOwned>(url: &str, csrf: Option<&str>) -> Result<T, ApiError> {
    request("POST", url, None, csrf).await
}

async fn patch<B: Serialize, T: DeserializeOwned>(
    url: &str,
    body: &B,
    csrf: Option<&str>,
) -> Result<T, ApiError> {
    let json = serde_json::to_string(body).map_err(|e| ApiError::network(e.to_string()))?;
    request("PATCH", url, Some(json), csrf).await
}

async fn put<B: Serialize, T: DeserializeOwned>(
    url: &str,
    body: &B,
    csrf: Option<&str>,
) -> Result<T, ApiError> {
    let json = serde_json::to_string(body).map_err(|e| ApiError::network(e.to_string()))?;
    request("PUT", url, Some(json), csrf).await
}

async fn delete_req<T: DeserializeOwned>(url: &str, csrf: Option<&str>) -> Result<T, ApiError> {
    request("DELETE", url, None, csrf).await
}

pub fn encode_uri_component(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Setup & Auth
// ---------------------------------------------------------------------------

pub async fn setup_status() -> Result<SetupStatusResponse, ApiError> {
    get("/api/v1/setup/status").await
}

pub async fn setup_init(req: &SetupInitializeRequest) -> Result<SetupInitializeResponse, ApiError> {
    post("/api/v1/setup/init", req, None).await
}

pub async fn login(req: &LoginRequest) -> Result<AuthMeResponse, ApiError> {
    post("/api/v1/auth/login", req, None).await
}

pub async fn register(req: &RegisterRequest) -> Result<AuthMeResponse, ApiError> {
    post("/api/v1/auth/register", req, None).await
}

pub async fn logout(csrf: &str) -> Result<serde_json::Value, ApiError> {
    post_empty("/api/v1/auth/logout", Some(csrf)).await
}

pub async fn auth_me() -> Result<AuthMeResponse, ApiError> {
    get("/api/v1/auth/me").await
}

pub async fn change_password(
    req: &ChangePasswordRequest,
    csrf: &str,
) -> Result<AuthMeResponse, ApiError> {
    post("/api/v1/auth/password", req, Some(csrf)).await
}

pub async fn public_settings() -> Result<PublicSettingsDto, ApiError> {
    get("/api/v1/settings/public").await
}

pub async fn stats_overview(scope: Option<&str>) -> Result<StorageStatsOverviewDto, ApiError> {
    let url = match scope.map(str::trim).filter(|s| !s.is_empty()) {
        Some(s) => format!("/api/v1/stats/overview?scope={}", encode_uri_component(s)),
        None => "/api/v1/stats/overview".to_string(),
    };
    get(&url).await
}

// ---------------------------------------------------------------------------
// Upload precheck
// ---------------------------------------------------------------------------

pub async fn upload_precheck(
    blake3: &str,
    strategy_id: Option<i64>,
    size: Option<u64>,
    csrf: &str,
) -> Result<xlmage_shared::UploadPrecheckResponse, ApiError> {
    let req = xlmage_shared::UploadPrecheckRequest {
        blake3: blake3.to_string(),
        strategy_id,
        size,
    };
    post("/api/v1/upload/precheck", &req, Some(csrf)).await
}

pub async fn upload_instant(
    req: &xlmage_shared::UploadInstantRequest,
    csrf: &str,
) -> Result<xlmage_shared::UploadDataDto, ApiError> {
    post("/api/v1/upload/instant", req, Some(csrf)).await
}

pub async fn upload_from_url(
    req: &UploadFromUrlRequest,
    csrf: Option<&str>,
) -> Result<UploadDataDto, ApiError> {
    post("/api/v1/upload/from-url", req, csrf).await
}

// ---------------------------------------------------------------------------
// Images
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct ImageListParams {
    pub page: u32,
    pub page_size: u32,
    pub visibility: Option<ImageVisibility>,
    pub state: Option<ImageState>,
    pub album_id: Option<String>,
    pub query: Option<String>,
}

pub async fn list_images(params: &ImageListParams) -> Result<PageResponse<ImageSummaryDto>, ApiError> {
    let mut qs = vec![
        format!("page={}", params.page.max(1)),
        format!("page_size={}", params.page_size.clamp(1, 100)),
    ];
    if let Some(vis) = params.visibility {
        qs.push(format!("visibility={}", vis.as_str()));
    }
    if let Some(st) = params.state {
        qs.push(format!("state={}", st.as_str()));
    }
    if let Some(aid) = params.album_id.as_deref().filter(|s| !s.is_empty()) {
        qs.push(format!("album_id={}", encode_uri_component(aid)));
    }
    if let Some(q) = params.query.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        qs.push(format!("query={}", encode_uri_component(q)));
    }
    get(&format!("/api/v1/images?{}", qs.join("&"))).await
}

pub async fn get_image(short_id: &str) -> Result<ImageDetailDto, ApiError> {
    get(&format!("/api/v1/images/{}", encode_uri_component(short_id))).await
}

pub async fn update_image(
    short_id: &str,
    req: &UpdateImageRequest,
    csrf: &str,
) -> Result<ImageDetailDto, ApiError> {
    patch(
        &format!("/api/v1/images/{}", encode_uri_component(short_id)),
        req,
        Some(csrf),
    )
    .await
}

pub async fn delete_image(short_id: &str, csrf: &str) -> Result<serde_json::Value, ApiError> {
    delete_req(
        &format!("/api/v1/images/{}", encode_uri_component(short_id)),
        Some(csrf),
    )
    .await
}

pub async fn batch_update_images(
    req: &BatchUpdateImagesRequest,
    csrf: &str,
) -> Result<BatchOperationResponse, ApiError> {
    post("/api/v1/images/batch-update", req, Some(csrf)).await
}

pub async fn batch_delete_images(
    req: &BatchImageIdsRequest,
    csrf: &str,
) -> Result<BatchOperationResponse, ApiError> {
    post("/api/v1/images/batch-delete", req, Some(csrf)).await
}

pub async fn restore_image(short_id: &str, csrf: &str) -> Result<serde_json::Value, ApiError> {
    post_empty(
        &format!("/api/v1/images/{}/restore", encode_uri_component(short_id)),
        Some(csrf),
    )
    .await
}

pub async fn batch_restore_images(
    req: &BatchImageIdsRequest,
    csrf: &str,
) -> Result<BatchOperationResponse, ApiError> {
    post("/api/v1/images/batch-restore", req, Some(csrf)).await
}

pub async fn delete_image_by_token(token: &str) -> Result<serde_json::Value, ApiError> {
    delete_req(
        &format!("/api/v1/images/by-token/{}", encode_uri_component(token)),
        None,
    )
    .await
}

// ---------------------------------------------------------------------------
// Public Gallery & Zero-Login Exports
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct PublicImageListParams {
    pub page: u32,
    pub page_size: u32,
    pub q: Option<String>,
    pub mime: Option<String>,
    pub sort: ImageSort,
}

pub async fn list_public_images(
    params: &PublicImageListParams,
) -> Result<PageResponse<PublicImageDto>, ApiError> {
    let mut qs = vec![
        format!("page={}", params.page.max(1)),
        format!("page_size={}", params.page_size.clamp(1, 60)),
        format!("sort={}", params.sort.as_str()),
    ];
    if let Some(q) = params.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        qs.push(format!("q={}", encode_uri_component(q)));
    }
    if let Some(m) = params.mime.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        qs.push(format!("mime={}", encode_uri_component(m)));
    }
    get(&format!("/api/v1/public/images?{}", qs.join("&"))).await
}

pub async fn get_public_export(target: &str) -> Result<ExportResponse, ApiError> {
    get(&format!(
        "/api/v1/public/exports/{}",
        encode_uri_component(target)
    ))
    .await
}

// ---------------------------------------------------------------------------
// Albums
// ---------------------------------------------------------------------------

pub async fn list_albums(page: u32, page_size: u32) -> Result<PageResponse<AlbumDto>, ApiError> {
    get(&format!(
        "/api/v1/albums?page={}&page_size={}",
        page.max(1),
        page_size.clamp(1, 100)
    ))
    .await
}

pub async fn create_album(req: &CreateAlbumRequest, csrf: &str) -> Result<AlbumDto, ApiError> {
    post("/api/v1/albums", req, Some(csrf)).await
}

pub async fn update_album(
    short_id: &str,
    req: &UpdateAlbumRequest,
    csrf: &str,
) -> Result<AlbumDto, ApiError> {
    patch(
        &format!("/api/v1/albums/{}", encode_uri_component(short_id)),
        req,
        Some(csrf),
    )
    .await
}

pub async fn delete_album(short_id: &str, csrf: &str) -> Result<serde_json::Value, ApiError> {
    delete_req(
        &format!("/api/v1/albums/{}", encode_uri_component(short_id)),
        Some(csrf),
    )
    .await
}

pub async fn list_album_images(
    short_id: &str,
    page: u32,
    page_size: u32,
) -> Result<PageResponse<ImageSummaryDto>, ApiError> {
    get(&format!(
        "/api/v1/albums/{}/images?page={}&page_size={}",
        encode_uri_component(short_id),
        page.max(1),
        page_size.clamp(1, 100)
    ))
    .await
}

pub async fn add_album_images(
    album_short_id: &str,
    req: &AlbumImageModifyRequest,
    csrf: &str,
) -> Result<serde_json::Value, ApiError> {
    post(
        &format!("/api/v1/albums/{}/images", encode_uri_component(album_short_id)),
        req,
        Some(csrf),
    )
    .await
}

pub async fn remove_album_image(
    album_short_id: &str,
    image_short_id: &str,
    csrf: &str,
) -> Result<serde_json::Value, ApiError> {
    delete_req(
        &format!(
            "/api/v1/albums/{}/images/{}",
            encode_uri_component(album_short_id),
            encode_uri_component(image_short_id)
        ),
        Some(csrf),
    )
    .await
}

pub async fn batch_update_albums(
    req: &BatchUpdateAlbumsRequest,
    csrf: &str,
) -> Result<BatchOperationResponse, ApiError> {
    post("/api/v1/albums/batch-update", req, Some(csrf)).await
}

pub async fn batch_delete_albums(
    req: &BatchAlbumIdsRequest,
    csrf: &str,
) -> Result<BatchOperationResponse, ApiError> {
    post("/api/v1/albums/batch-delete", req, Some(csrf)).await
}

pub async fn remove_album_images(
    album_short_id: &str,
    req: &AlbumImageModifyRequest,
    csrf: &str,
) -> Result<BatchOperationResponse, ApiError> {
    post(
        &format!(
            "/api/v1/albums/{}/images/remove",
            encode_uri_component(album_short_id)
        ),
        req,
        Some(csrf),
    )
    .await
}

// ---------------------------------------------------------------------------
// Shares
// ---------------------------------------------------------------------------

pub async fn list_shares(page: u32, page_size: u32) -> Result<PageResponse<ShareLinkDto>, ApiError> {
    get(&format!(
        "/api/v1/shares?page={}&page_size={}",
        page.max(1),
        page_size.clamp(1, 100)
    ))
    .await
}

pub async fn create_share(
    req: &CreateShareLinkRequest,
    csrf: &str,
) -> Result<ShareLinkDto, ApiError> {
    post("/api/v1/shares", req, Some(csrf)).await
}

pub async fn revoke_share(code: &str, csrf: &str) -> Result<serde_json::Value, ApiError> {
    delete_req(
        &format!("/api/v1/shares/{}", encode_uri_component(code)),
        Some(csrf),
    )
    .await
}

// ---------------------------------------------------------------------------
// API Tokens & Client Exports
// ---------------------------------------------------------------------------

pub async fn list_tokens() -> Result<Vec<ApiTokenDto>, ApiError> {
    get("/api/v1/tokens").await
}

pub async fn create_token(
    req: &CreateApiTokenRequest,
    csrf: &str,
) -> Result<CreatedApiTokenResponse, ApiError> {
    post("/api/v1/tokens", req, Some(csrf)).await
}

pub async fn revoke_token(id: i64, csrf: &str) -> Result<serde_json::Value, ApiError> {
    delete_req(&format!("/api/v1/tokens/{id}"), Some(csrf)).await
}

pub async fn get_export(target: &str) -> Result<ExportResponse, ApiError> {
    get(&format!("/api/v1/exports/{}", encode_uri_component(target))).await
}

pub async fn post_export(
    target: &str,
    req: &ExportRequest,
    csrf: &str,
) -> Result<ExportResponse, ApiError> {
    post(
        &format!("/api/v1/exports/{}", encode_uri_component(target)),
        req,
        Some(csrf),
    )
    .await
}

// ---------------------------------------------------------------------------
// Admin: Strategies
// ---------------------------------------------------------------------------

pub async fn admin_list_strategies() -> Result<Vec<StorageStrategyDto>, ApiError> {
    get("/api/v1/admin/strategies").await
}

pub async fn admin_create_strategy(
    req: &CreateStorageStrategyRequest,
    csrf: &str,
) -> Result<StorageStrategyDto, ApiError> {
    post("/api/v1/admin/strategies", req, Some(csrf)).await
}

pub async fn admin_update_strategy(
    id: i64,
    req: &UpdateStorageStrategyRequest,
    csrf: &str,
) -> Result<StorageStrategyDto, ApiError> {
    patch(&format!("/api/v1/admin/strategies/{id}"), req, Some(csrf)).await
}

pub async fn admin_delete_strategy(id: i64, csrf: &str) -> Result<serde_json::Value, ApiError> {
    delete_req(&format!("/api/v1/admin/strategies/{id}"), Some(csrf)).await
}

#[derive(Serialize)]
struct TestStrategyPayload<'a> {
    config: &'a StorageDriverConfig,
}

pub async fn admin_test_strategy_config(
    config: &StorageDriverConfig,
    csrf: &str,
) -> Result<StrategyTestResult, ApiError> {
    post(
        "/api/v1/admin/strategies/test",
        &TestStrategyPayload { config },
        Some(csrf),
    )
    .await
}

pub async fn admin_test_existing_strategy(
    id: i64,
    csrf: &str,
) -> Result<StrategyTestResult, ApiError> {
    post_empty(&format!("/api/v1/admin/strategies/{id}/test"), Some(csrf)).await
}

// ---------------------------------------------------------------------------
// Admin: Role Groups
// ---------------------------------------------------------------------------

pub async fn admin_list_groups() -> Result<Vec<RoleGroupDto>, ApiError> {
    get("/api/v1/admin/groups").await
}

pub async fn admin_create_group(
    req: &CreateRoleGroupRequest,
    csrf: &str,
) -> Result<RoleGroupDto, ApiError> {
    post("/api/v1/admin/groups", req, Some(csrf)).await
}

pub async fn admin_update_group(
    id: i64,
    req: &UpdateRoleGroupRequest,
    csrf: &str,
) -> Result<RoleGroupDto, ApiError> {
    patch(&format!("/api/v1/admin/groups/{id}"), req, Some(csrf)).await
}

pub async fn admin_delete_group(id: i64, csrf: &str) -> Result<serde_json::Value, ApiError> {
    delete_req(&format!("/api/v1/admin/groups/{id}"), Some(csrf)).await
}

pub async fn admin_set_group_strategies(
    id: i64,
    bindings: &[GroupStrategyBindingDto],
    csrf: &str,
) -> Result<Vec<GroupStrategyBindingDto>, ApiError> {
    put(
        &format!("/api/v1/admin/groups/{id}/strategies"),
        &bindings,
        Some(csrf),
    )
    .await
}

// ---------------------------------------------------------------------------
// Admin: Users
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Serialize)]
pub struct AdminCreateUserReq {
    pub username: String,
    pub email: String,
    pub password: String,
    pub role: UserRole,
    pub group_id: i64,
}

#[derive(Debug, Clone, Serialize)]
pub struct AdminResetPasswordReq {
    pub password: String,
}

pub async fn admin_list_users(page: u32, page_size: u32) -> Result<PageResponse<UserDto>, ApiError> {
    get(&format!(
        "/api/v1/admin/users?page={}&page_size={}",
        page.max(1),
        page_size.clamp(1, 100)
    ))
    .await
}

pub async fn admin_create_user(
    req: &AdminCreateUserReq,
    csrf: &str,
) -> Result<UserDto, ApiError> {
    post("/api/v1/admin/users", req, Some(csrf)).await
}

pub async fn admin_update_user(
    id: i64,
    req: &UpdateUserRequest,
    csrf: &str,
) -> Result<UserDto, ApiError> {
    patch(&format!("/api/v1/admin/users/{id}"), req, Some(csrf)).await
}

pub async fn admin_reset_password(
    id: i64,
    password: String,
    csrf: &str,
) -> Result<serde_json::Value, ApiError> {
    post(
        &format!("/api/v1/admin/users/{id}/password"),
        &AdminResetPasswordReq { password },
        Some(csrf),
    )
    .await
}

// ---------------------------------------------------------------------------
// Admin: Jobs, Audit Logs, Settings
// ---------------------------------------------------------------------------

pub async fn admin_list_jobs(
    page: u32,
    page_size: u32,
    state: Option<JobState>,
    job_type: Option<JobType>,
) -> Result<PageResponse<JobDto>, ApiError> {
    let mut qs = vec![
        format!("page={}", page.max(1)),
        format!("page_size={}", page_size.clamp(1, 100)),
    ];
    if let Some(st) = state {
        qs.push(format!("state={}", st.as_str()));
    }
    if let Some(jt) = job_type {
        qs.push(format!("job_type={}", jt.as_str()));
    }
    get(&format!("/api/v1/admin/jobs?{}", qs.join("&"))).await
}

pub async fn admin_retry_job(id: i64, csrf: &str) -> Result<JobDto, ApiError> {
    post_empty(&format!("/api/v1/admin/jobs/{id}/retry"), Some(csrf)).await
}

pub async fn admin_list_audit_logs(
    page: u32,
    page_size: u32,
    action: Option<&str>,
    target_type: Option<&str>,
) -> Result<PageResponse<AuditLogDto>, ApiError> {
    let mut qs = vec![
        format!("page={}", page.max(1)),
        format!("page_size={}", page_size.clamp(1, 100)),
    ];
    if let Some(a) = action.map(str::trim).filter(|s| !s.is_empty()) {
        qs.push(format!("action={}", encode_uri_component(a)));
    }
    if let Some(t) = target_type.map(str::trim).filter(|s| !s.is_empty()) {
        qs.push(format!("target_type={}", encode_uri_component(t)));
    }
    get(&format!("/api/v1/admin/audit-logs?{}", qs.join("&"))).await
}

pub async fn admin_get_settings() -> Result<SystemSettings, ApiError> {
    get("/api/v1/admin/settings").await
}

pub async fn admin_update_settings(
    settings: &SystemSettings,
    csrf: &str,
) -> Result<SystemSettings, ApiError> {
    put("/api/v1/admin/settings", settings, Some(csrf)).await
}
