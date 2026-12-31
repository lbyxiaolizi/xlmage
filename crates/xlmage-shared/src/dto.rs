//! Public and admin HTTP API DTOs aligned with `docs/design.md` chapter 7.
//!
//! All API timestamps are serialized as ISO 8601 UTC strings (see `crate::time::format_timestamp_rfc3339`).

use serde::{Deserialize, Serialize};

use crate::config::{RoleGroupConfig, StorageDriverConfig, StrategyConfigSummary};
use crate::enums::{
    AlbumVisibility, ImageState, ImageVisibility, JobState, JobType, PermissionSet,
    ShareTargetType, StorageDriver, UserRole, UserStatus, VariantKey,
};
use crate::validation::{KeyTemplate, ShareCode, ShortId};

/// Minimal API health response payload (`/healthz` and `/readyz`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthResponse {
    pub status: String,
    pub version: String,
}

/// Standard JSON envelope for successful API responses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiResponse<T> {
    pub success: bool,
    pub code: String,
    pub message: String,
    pub data: T,
}

impl<T> ApiResponse<T> {
    pub fn ok(message: impl Into<String>, data: T) -> Self {
        Self {
            success: true,
            code: "ok".to_string(),
            message: message.into(),
            data,
        }
    }
}

/// Standard pagination query parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageQuery {
    #[serde(default = "default_page")]
    pub page: u32,
    #[serde(default = "default_page_size")]
    pub page_size: u32,
}

const fn default_page() -> u32 {
    1
}

const fn default_page_size() -> u32 {
    24
}

impl Default for PageQuery {
    fn default() -> Self {
        Self {
            page: default_page(),
            page_size: default_page_size(),
        }
    }
}

impl PageQuery {
    pub fn normalized(self, max_page_size: u32) -> (u32, u32) {
        let page = self.page.max(1);
        let size = self.page_size.clamp(1, max_page_size.max(1));
        (page, size)
    }

    pub fn limit_offset(self, max_page_size: u32) -> (i64, i64) {
        let (page, size) = self.normalized(max_page_size);
        let offset = (u64::from(page - 1) * u64::from(size)) as i64;
        (i64::from(size), offset)
    }
}

/// Standard paginated response wrapper.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageResponse<T> {
    pub items: Vec<T>,
    pub total: u64,
    pub page: u32,
    pub page_size: u32,
    pub total_pages: u32,
}

impl<T> PageResponse<T> {
    pub fn new(items: Vec<T>, total: u64, page: u32, page_size: u32) -> Self {
        let safe_size = page_size.max(1);
        let total_pages = if total == 0 {
            0
        } else {
            total.div_ceil(u64::from(safe_size)) as u32
        };
        Self {
            items,
            total,
            page: page.max(1),
            page_size: safe_size,
            total_pages,
        }
    }
}

// ---------------------------------------------------------------------------
// Upload & precheck DTOs (docs/design.md 7.2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageLinksDto {
    pub url: String,
    pub markdown: String,
    pub html: String,
    pub bbcode: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadDataDto {
    pub id: ShortId,
    pub url: String,
    pub viewer_url: String,
    pub thumbnail_url: String,
    pub medium_url: String,
    pub deletion_url: Option<String>,
    pub delete_hash: Option<String>,
    pub filename: String,
    pub mime: String,
    pub size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub is_animated: bool,
    pub blake3: String,
    pub sha256: String,
    pub deduplicated: bool,
    pub visibility: ImageVisibility,
    pub expires_at: Option<String>,
    pub links: ImageLinksDto,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadPrecheckRequest {
    pub blake3: String,
    pub strategy_id: Option<i64>,
    pub size: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadPrecheckResponse {
    pub hit: bool,
    /// True when the active policy transforms bytes (EXIF strip / WebP transcode), so client should upload directly.
    pub policy_mutates_bytes: bool,
}

/// Instant-upload commit request (`POST /api/v1/upload/instant`) following a precheck hit.
///
/// Strictly scoped to the authenticated caller's own active `storage_objects` record on the
/// resolved storage strategy when the active role group policy does not mutate bytes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadInstantRequest {
    pub blake3: String,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub strategy_id: Option<i64>,
    #[serde(default)]
    pub album_id: Option<ShortId>,
    #[serde(default)]
    pub visibility: Option<ImageVisibility>,
    #[serde(default)]
    pub expires_in_seconds: Option<u64>,
    #[serde(default)]
    pub size: Option<u64>,
}

/// Remote URL fetch upload request (`POST /api/v1/upload/from-url`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadFromUrlRequest {
    pub url: String,
    #[serde(default)]
    pub filename: Option<String>,
    #[serde(default)]
    pub strategy_id: Option<i64>,
    #[serde(default)]
    pub album_id: Option<ShortId>,
    #[serde(default)]
    pub visibility: Option<ImageVisibility>,
    #[serde(default)]
    pub expires_in_seconds: Option<u64>,
}

/// Request for a direct-to-object-storage presigned PUT upload (`POST /api/v1/upload/presign`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresignUploadRequest {
    pub filename: String,
    pub mime: String,
    pub size: u64,
    #[serde(default)]
    pub strategy_id: Option<i64>,
    #[serde(default)]
    pub album_id: Option<ShortId>,
    #[serde(default)]
    pub visibility: Option<ImageVisibility>,
    #[serde(default)]
    pub expires_in_seconds: Option<u64>,
}

/// Response containing a short-lived presigned PUT URL and HMAC-signed completion ticket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PresignUploadResponse {
    pub upload_url: String,
    pub method: String,
    pub headers: std::collections::BTreeMap<String, String>,
    pub upload_ticket: String,
    pub expires_at: String,
}

/// Completion request verifying a previously uploaded presigned object (`POST /api/v1/upload/presign/complete`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletePresignUploadRequest {
    pub upload_ticket: String,
}

// ---------------------------------------------------------------------------
// Image & variant DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageVariantDto {
    pub variant_key: VariantKey,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub size_bytes: u64,
    pub url: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageSummaryDto {
    pub id: ShortId,
    pub filename: String,
    pub mime: String,
    pub size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub is_animated: bool,
    pub visibility: ImageVisibility,
    pub state: ImageState,
    pub url: String,
    pub viewer_url: String,
    pub thumbnail_url: String,
    pub medium_url: String,
    pub expires_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageDetailDto {
    pub id: ShortId,
    pub owner_id: Option<i64>,
    pub strategy_id: i64,
    pub filename: String,
    pub mime: String,
    pub size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub is_animated: bool,
    pub blake3: String,
    pub sha256: String,
    pub visibility: ImageVisibility,
    pub state: ImageState,
    pub url: String,
    pub viewer_url: String,
    pub thumbnail_url: String,
    pub medium_url: String,
    pub links: ImageLinksDto,
    pub variants: Vec<ImageVariantDto>,
    pub album_ids: Vec<ShortId>,
    pub expires_at: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateImageRequest {
    pub visibility: Option<ImageVisibility>,
    pub original_filename: Option<String>,
    /// `Some(Some(secs))` sets expiry relative to now, `Some(None)` clears expiry, `None` leaves unchanged.
    pub expires_in_seconds: Option<Option<u64>>,
}

/// Sort ordering for paginated image listings.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageSort {
    #[default]
    Newest,
    Oldest,
    SizeDesc,
    SizeAsc,
}

impl ImageSort {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Newest => "newest",
            Self::Oldest => "oldest",
            Self::SizeDesc => "size_desc",
            Self::SizeAsc => "size_asc",
        }
    }
}

impl std::str::FromStr for ImageSort {
    type Err = ();

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "newest" => Ok(Self::Newest),
            "oldest" => Ok(Self::Oldest),
            "size_desc" => Ok(Self::SizeDesc),
            "size_asc" => Ok(Self::SizeAsc),
            _ => Err(()),
        }
    }
}

/// Sanitized image representation exposed to anonymous public gallery endpoints.
/// Intentionally omits owner_id, hashes, object_key, delete_token_hash, visibility, state, and expires_at.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicImageDto {
    pub id: ShortId,
    pub filename: String,
    pub mime: String,
    pub size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub is_animated: bool,
    pub url: String,
    pub viewer_url: String,
    pub thumbnail_url: String,
    pub medium_url: String,
    pub links: ImageLinksDto,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ListImagesQuery {
    #[serde(flatten)]
    pub page: PageQuery,
    pub visibility: Option<ImageVisibility>,
    pub state: Option<ImageState>,
    pub album_id: Option<ShortId>,
    pub strategy_id: Option<i64>,
    pub query: Option<String>,
}

// ---------------------------------------------------------------------------
// Album DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumDto {
    pub id: ShortId,
    pub owner_id: i64,
    pub name: String,
    pub description: Option<String>,
    pub visibility: AlbumVisibility,
    pub image_count: u64,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateAlbumRequest {
    pub name: String,
    pub description: Option<String>,
    #[serde(default)]
    pub visibility: AlbumVisibility,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateAlbumRequest {
    pub name: Option<String>,
    pub description: Option<Option<String>>,
    pub visibility: Option<AlbumVisibility>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AlbumImageModifyRequest {
    pub image_ids: Vec<ShortId>,
}

// ---------------------------------------------------------------------------
// Batch editing DTOs
// ---------------------------------------------------------------------------

/// Maximum number of deduplicated target IDs accepted by any batch endpoint.
pub const MAX_BATCH_IDS: usize = 100;

/// Explicit expiration update mode avoiding `Option<Option<u64>>` JSON null ambiguity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ExpiryUpdate {
    #[default]
    Unchanged,
    Clear,
    SetSeconds {
        seconds: u64,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchUpdateImagesRequest {
    pub image_ids: Vec<ShortId>,
    #[serde(default)]
    pub visibility: Option<ImageVisibility>,
    #[serde(default)]
    pub expiry: ExpiryUpdate,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchImageIdsRequest {
    pub image_ids: Vec<ShortId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchUpdateAlbumsRequest {
    pub album_ids: Vec<ShortId>,
    #[serde(default)]
    pub visibility: Option<AlbumVisibility>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchAlbumIdsRequest {
    pub album_ids: Vec<ShortId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BatchOperationResponse {
    pub requested: usize,
    pub succeeded: usize,
    pub skipped: usize,
    pub succeeded_ids: Vec<ShortId>,
    pub skipped_ids: Vec<ShortId>,
}

// ---------------------------------------------------------------------------
// Share link DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareLinkDto {
    pub code: ShareCode,
    pub target_type: ShareTargetType,
    pub target_short_id: ShortId,
    pub share_url: String,
    pub has_password: bool,
    pub expires_at: Option<String>,
    pub revoked_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateShareLinkRequest {
    pub target_type: ShareTargetType,
    pub target_id: ShortId,
    pub password: Option<String>,
    pub expires_in_seconds: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnlockShareRequest {
    pub password: String,
}

// ---------------------------------------------------------------------------
// Auth, user & API token DTOs
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginRequest {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for LoginRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LoginRequest")
            .field("username", &self.username)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

/// Self-registration request payload (never accepts role or group_id).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub username: String,
    pub email: String,
    pub password: String,
}

impl std::fmt::Debug for RegisterRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RegisterRequest")
            .field("username", &self.username)
            .field("email", &self.email)
            .field("password", &"[REDACTED]")
            .finish()
    }
}

/// Self-service password change request (`POST /api/v1/auth/password`).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangePasswordRequest {
    pub current_password: String,
    pub new_password: String,
}

impl std::fmt::Debug for ChangePasswordRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChangePasswordRequest")
            .field("current_password", &"[REDACTED]")
            .field("new_password", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentUserDto {
    pub id: i64,
    pub username: String,
    pub email: String,
    pub role: UserRole,
    pub group_id: i64,
    pub status: UserStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthMeResponse {
    pub user: CurrentUserDto,
    pub csrf_token: String,
    pub group: RoleGroupConfig,
}

/// API token metadata (never includes plaintext token or hash).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiTokenDto {
    pub id: i64,
    pub name: String,
    pub token_prefix: String,
    pub scopes: PermissionSet,
    pub last_used_at: Option<String>,
    pub expires_at: Option<String>,
    pub revoked_at: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateApiTokenRequest {
    pub name: String,
    pub scopes: PermissionSet,
    pub expires_in_seconds: Option<u64>,
}

/// Returned exactly once upon token creation.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreatedApiTokenResponse {
    pub token: ApiTokenDto,
    pub plaintext_token: String,
}

impl std::fmt::Debug for CreatedApiTokenResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CreatedApiTokenResponse")
            .field("token", &self.token)
            .field("plaintext_token", &"[REDACTED]")
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserDto {
    pub id: i64,
    pub username: String,
    pub email: String,
    pub role: UserRole,
    pub group_id: i64,
    pub status: UserStatus,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateUserRequest {
    pub role: Option<UserRole>,
    pub group_id: Option<i64>,
    pub status: Option<UserStatus>,
}

// ---------------------------------------------------------------------------
// Storage strategy & role group DTOs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StorageStrategyDto {
    pub id: i64,
    pub name: String,
    pub driver: StorageDriver,
    pub config: StrategyConfigSummary,
    pub key_version: i32,
    pub public_url_base: Option<String>,
    pub url_query_suffix: Option<String>,
    pub key_template: KeyTemplate,
    pub is_enabled: bool,
    pub is_default: bool,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateStorageStrategyRequest {
    pub name: String,
    pub config: StorageDriverConfig,
    pub public_url_base: Option<String>,
    pub url_query_suffix: Option<String>,
    #[serde(default)]
    pub key_template: KeyTemplate,
    #[serde(default = "default_true")]
    pub is_enabled: bool,
    #[serde(default)]
    pub is_default: bool,
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateStorageStrategyRequest {
    pub name: Option<String>,
    pub config: Option<StorageDriverConfig>,
    pub public_url_base: Option<Option<String>>,
    pub url_query_suffix: Option<Option<String>>,
    pub key_template: Option<KeyTemplate>,
    pub is_enabled: Option<bool>,
    pub is_default: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyTestResult {
    pub ok: bool,
    pub driver: StorageDriver,
    pub supports_presign_get: bool,
    pub supports_presign_put: bool,
    pub multipart_min_part_bytes: Option<u64>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupStrategyBindingDto {
    pub strategy_id: i64,
    pub priority: i32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleGroupDto {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub is_guest: bool,
    pub is_default_user: bool,
    pub config: RoleGroupConfig,
    pub strategies: Vec<GroupStrategyBindingDto>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CreateRoleGroupRequest {
    pub slug: String,
    pub name: String,
    #[serde(default)]
    pub is_default_user: bool,
    pub config: RoleGroupConfig,
    #[serde(default)]
    pub strategies: Vec<GroupStrategyBindingDto>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UpdateRoleGroupRequest {
    pub slug: Option<String>,
    pub name: Option<String>,
    pub is_default_user: Option<bool>,
    pub config: Option<RoleGroupConfig>,
    pub strategies: Option<Vec<GroupStrategyBindingDto>>,
}

// ---------------------------------------------------------------------------
// Setup wizard DTOs (docs/design.md 10.2)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupStatusResponse {
    pub initialized: bool,
    pub has_admin: bool,
    pub has_default_strategy: bool,
    pub public_base_url: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupInitializeRequest {
    pub setup_token: String,
    pub admin_username: String,
    pub admin_email: String,
    pub admin_password: String,
    pub local_storage_root: String,
    pub public_base_url: Option<String>,
}

impl std::fmt::Debug for SetupInitializeRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SetupInitializeRequest")
            .field("setup_token", &"[REDACTED]")
            .field("admin_username", &self.admin_username)
            .field("admin_email", &self.admin_email)
            .field("admin_password", &"[REDACTED]")
            .field("local_storage_root", &self.local_storage_root)
            .field("public_base_url", &self.public_base_url)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupInitializeResponse {
    pub admin_user: CurrentUserDto,
    pub default_strategy: StorageStrategyDto,
}

// ---------------------------------------------------------------------------
// Client export template DTOs (ShareX / PicGo / uPic)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExportTarget {
    Sharex,
    Picgo,
    Upic,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ExportRequest {
    /// When true, mints a fresh least-privilege token (`upload`, `read`, `delete`) once.
    #[serde(default)]
    pub mint_token: bool,
    pub strategy_id: Option<i64>,
    pub token_name: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExportResponse {
    pub target: ExportTarget,
    pub filename: String,
    pub content_type: String,
    pub content: String,
    pub minted_token_prefix: Option<String>,
    pub warning: Option<String>,
}

impl std::fmt::Debug for ExportResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ExportResponse")
            .field("target", &self.target)
            .field("filename", &self.filename)
            .field("content_type", &self.content_type)
            .field("content", &"[REDACTED_IF_MINTED]")
            .field("minted_token_prefix", &self.minted_token_prefix)
            .field("warning", &self.warning)
            .finish()
    }
}

// ---------------------------------------------------------------------------
// Admin governance DTOs (jobs, audit logs, settings) & oEmbed
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct JobDto {
    pub id: i64,
    pub job_type: JobType,
    pub payload: serde_json::Value,
    pub state: JobState,
    pub attempts: i32,
    pub max_attempts: i32,
    pub run_after: String,
    pub locked_by: Option<String>,
    pub locked_until: Option<String>,
    pub last_error: Option<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditLogDto {
    pub id: i64,
    pub actor_id: Option<i64>,
    pub action: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub client_ip: Option<String>,
    pub details: serde_json::Value,
    pub created_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingDto {
    pub key: String,
    pub value: serde_json::Value,
    pub updated_by: Option<i64>,
    pub updated_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSettingRequest {
    pub value: serde_json::Value,
}

/// Strongly-typed runtime system settings persisted in `settings`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemSettings {
    pub site_name: String,
    pub site_description: Option<String>,
    pub allow_registration: bool,
    pub allow_url_fetch: bool,
    pub allow_svg_upload: bool,
    pub openapi_enabled: bool,
    #[serde(default = "default_true")]
    pub allow_public_gallery: bool,
}

impl Default for SystemSettings {
    fn default() -> Self {
        Self {
            site_name: "xlmage".to_string(),
            site_description: None,
            allow_registration: false,
            allow_url_fetch: false,
            allow_svg_upload: false,
            openapi_enabled: true,
            allow_public_gallery: true,
        }
    }
}

/// Capability subset safe to expose to the public portal and `/admin` UI (zero dead menu enforcement).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublicSettingsDto {
    pub site_name: String,
    pub site_description: Option<String>,
    pub allow_registration: bool,
    pub allow_url_fetch: bool,
    pub allow_svg_upload: bool,
    pub allow_public_gallery: bool,
    pub guest_upload_enabled: bool,
    pub guest_max_file_bytes: u64,
    pub guest_allowed_mimes: Vec<String>,
    pub openapi_enabled: bool,
    pub public_base_url: String,
    pub version: String,
}

/// Per-strategy storage and deduplication breakdown (`GET /api/v1/stats/overview`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StrategyStatsDto {
    pub strategy_id: i64,
    pub strategy_name: String,
    pub driver: StorageDriver,
    pub image_count: u64,
    pub unique_objects: u64,
    pub logical_bytes: u64,
    pub physical_bytes: u64,
}

/// Per-MIME storage and deduplication breakdown (`GET /api/v1/stats/overview`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MimeStatsDto {
    pub mime: String,
    pub image_count: u64,
    pub logical_bytes: u64,
    pub physical_bytes: u64,
}

/// Storage and deduplication analytics overview (`GET /api/v1/stats/overview`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StorageStatsOverviewDto {
    pub scope: String,
    pub total_images: u64,
    pub active_images: u64,
    pub deleted_images: u64,
    pub expired_images: u64,
    pub unique_objects: u64,
    pub logical_bytes: u64,
    pub physical_bytes: u64,
    pub dedup_savings_bytes: u64,
    pub dedup_ratio_pct: f64,
    pub by_strategy: Vec<StrategyStatsDto>,
    pub by_mime: Vec<MimeStatsDto>,
}

/// oEmbed 1.0 photo response payload (`GET /oembed?url=...`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OEmbedResponse {
    #[serde(rename = "type")]
    pub kind: String,
    pub version: String,
    pub title: String,
    pub provider_name: String,
    pub provider_url: String,
    pub url: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub thumbnail_url: Option<String>,
}
