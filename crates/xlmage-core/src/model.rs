//! Domain entities covering all 15 `[MVP]` database tables.
//!
//! All timestamps are UTC Unix milliseconds (`TimestampMs = i64`).

use serde::{Deserialize, Serialize};
use xlmage_shared::{
    AlbumVisibility, ImageSort, ImageState, ImageVisibility, JobState, JobType, KeyTemplate,
    PermissionSet, RoleGroupConfig, SaveFormat, ShareCode, ShareTargetType, ShortId, StorageDriver,
    StorageObjectState, TimestampMs, UserRole, UserStatus, VariantKey,
};

/// Pagination parameters for repository queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pagination {
    pub limit: i64,
    pub offset: i64,
}

impl Pagination {
    pub fn new(limit: i64, offset: i64) -> Self {
        Self {
            limit: limit.clamp(1, 500),
            offset: offset.max(0),
        }
    }
}

/// Generic page result returned by repository list queries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page<T> {
    pub items: Vec<T>,
    pub total: i64,
}

impl<T> Page<T> {
    pub fn new(items: Vec<T>, total: i64) -> Self {
        Self { items, total }
    }
}

/// Optional ownership scope enforced inside repository mutations to prevent IDOR bugs.
///
/// Pass `Some(user_id)` for non-admin callers and `None` only for explicit admin operations.
pub type OwnerScope = Option<i64>;

// ---------------------------------------------------------------------------
// 1. role_groups
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleGroup {
    pub id: i64,
    pub slug: String,
    pub name: String,
    pub is_guest: bool,
    pub is_default_user: bool,
    pub can_upload: bool,
    pub max_file_bytes: i64,
    pub allowed_mimes: Vec<String>,
    pub max_concurrency: i32,
    pub rate_per_minute: i32,
    pub rate_per_hour: i32,
    pub rate_per_day: i32,
    pub strip_exif: bool,
    pub save_format: SaveFormat,
    pub save_quality: u8,
    pub created_at: TimestampMs,
    pub updated_at: TimestampMs,
}

impl RoleGroup {
    pub fn config(&self) -> RoleGroupConfig {
        RoleGroupConfig {
            can_upload: self.can_upload,
            max_file_bytes: self.max_file_bytes,
            allowed_mimes: self.allowed_mimes.clone(),
            max_concurrency: self.max_concurrency,
            rate_per_minute: self.rate_per_minute,
            rate_per_hour: self.rate_per_hour,
            rate_per_day: self.rate_per_day,
            strip_exif: self.strip_exif,
            save_format: self.save_format,
            save_quality: self.save_quality,
        }
    }

    pub fn policy_mutates_bytes(&self) -> bool {
        self.strip_exif || self.save_format != SaveFormat::Original
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewRoleGroup {
    pub slug: String,
    pub name: String,
    pub is_default_user: bool,
    pub config: RoleGroupConfig,
    pub now_ms: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateRoleGroup {
    pub slug: Option<String>,
    pub name: Option<String>,
    pub is_default_user: Option<bool>,
    pub config: Option<RoleGroupConfig>,
}

// ---------------------------------------------------------------------------
// 2. users
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub email: String,
    pub password_hash: String,
    pub role: UserRole,
    pub group_id: i64,
    pub status: UserStatus,
    pub created_at: TimestampMs,
    pub updated_at: TimestampMs,
}

impl std::fmt::Debug for User {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("User")
            .field("id", &self.id)
            .field("username", &self.username)
            .field("email", &self.email)
            .field("password_hash", &"[REDACTED]")
            .field("role", &self.role)
            .field("group_id", &self.group_id)
            .field("status", &self.status)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct NewUser {
    pub username: String,
    pub email: String,
    pub password_hash: String,
    pub role: UserRole,
    pub group_id: i64,
    pub status: UserStatus,
    pub now_ms: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateUser {
    pub username: Option<String>,
    pub email: Option<String>,
    pub role: Option<UserRole>,
    pub group_id: Option<i64>,
    pub status: Option<UserStatus>,
}

// ---------------------------------------------------------------------------
// 3. sessions
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
pub struct Session {
    pub id: i64,
    pub user_id: i64,
    pub token_hash: String,
    pub csrf_token: String,
    pub expires_at: TimestampMs,
    pub created_at: TimestampMs,
    pub last_seen_at: TimestampMs,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("token_hash", &"[REDACTED]")
            .field("csrf_token", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .field("created_at", &self.created_at)
            .field("last_seen_at", &self.last_seen_at)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct NewSession {
    pub user_id: i64,
    pub token_hash: String,
    pub csrf_token: String,
    pub expires_at: TimestampMs,
    pub now_ms: TimestampMs,
}

// ---------------------------------------------------------------------------
// 4. api_tokens
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
pub struct ApiToken {
    pub id: i64,
    pub user_id: i64,
    pub name: String,
    pub token_prefix: String,
    pub token_hash: String,
    pub scopes: PermissionSet,
    pub last_used_at: Option<TimestampMs>,
    pub expires_at: Option<TimestampMs>,
    pub revoked_at: Option<TimestampMs>,
    pub created_at: TimestampMs,
}

impl std::fmt::Debug for ApiToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiToken")
            .field("id", &self.id)
            .field("user_id", &self.user_id)
            .field("name", &self.name)
            .field("token_prefix", &self.token_prefix)
            .field("token_hash", &"[REDACTED]")
            .field("scopes", &self.scopes)
            .field("last_used_at", &self.last_used_at)
            .field("expires_at", &self.expires_at)
            .field("revoked_at", &self.revoked_at)
            .field("created_at", &self.created_at)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct NewApiToken {
    pub user_id: i64,
    pub name: String,
    pub token_prefix: String,
    pub token_hash: String,
    pub scopes: PermissionSet,
    pub expires_at: Option<TimestampMs>,
    pub now_ms: TimestampMs,
}

// ---------------------------------------------------------------------------
// 5. storage_strategies
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
pub struct StorageStrategy {
    pub id: i64,
    pub name: String,
    pub driver: StorageDriver,
    /// AEAD-encrypted `StorageDriverConfig` JSON bytes.
    pub config_enc: Vec<u8>,
    pub key_version: i32,
    pub public_url_base: Option<String>,
    pub url_query_suffix: Option<String>,
    pub key_template: KeyTemplate,
    pub is_enabled: bool,
    pub is_default: bool,
    pub created_at: TimestampMs,
    pub updated_at: TimestampMs,
}

impl std::fmt::Debug for StorageStrategy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StorageStrategy")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("driver", &self.driver)
            .field("config_enc", &"[ENCRYPTED]")
            .field("key_version", &self.key_version)
            .field("public_url_base", &self.public_url_base)
            .field("url_query_suffix", &self.url_query_suffix)
            .field("key_template", &self.key_template)
            .field("is_enabled", &self.is_enabled)
            .field("is_default", &self.is_default)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct NewStorageStrategy {
    pub name: String,
    pub driver: StorageDriver,
    pub config_enc: Vec<u8>,
    pub key_version: i32,
    pub public_url_base: Option<String>,
    pub url_query_suffix: Option<String>,
    pub key_template: KeyTemplate,
    pub is_enabled: bool,
    pub is_default: bool,
    pub now_ms: TimestampMs,
}

#[derive(Clone, PartialEq, Eq, Default)]
pub struct UpdateStorageStrategy {
    pub name: Option<String>,
    pub driver: Option<StorageDriver>,
    pub config_enc: Option<Vec<u8>>,
    pub key_version: Option<i32>,
    pub public_url_base: Option<Option<String>>,
    pub url_query_suffix: Option<Option<String>>,
    pub key_template: Option<KeyTemplate>,
    pub is_enabled: Option<bool>,
    pub is_default: Option<bool>,
}

// ---------------------------------------------------------------------------
// 6. group_strategies
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GroupStrategy {
    pub group_id: i64,
    pub strategy_id: i64,
    pub priority: i32,
}

// ---------------------------------------------------------------------------
// 7. storage_objects
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageObject {
    pub id: i64,
    pub owner_id: Option<i64>,
    pub strategy_id: i64,
    pub object_key: String,
    pub blake3: String,
    pub sha256: String,
    pub size_bytes: i64,
    pub mime: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub is_animated: bool,
    pub ref_count: i64,
    pub state: StorageObjectState,
    pub created_at: TimestampMs,
    pub updated_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewStorageObject {
    pub owner_id: Option<i64>,
    pub strategy_id: i64,
    pub object_key: String,
    pub blake3: String,
    pub sha256: String,
    pub size_bytes: i64,
    pub mime: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub is_animated: bool,
    pub now_ms: TimestampMs,
}

/// Result of atomically decrementing `storage_objects.ref_count` on an active object.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DecrementRefOutcome {
    /// Reference count decreased and remains positive.
    Decremented { ref_count: i64 },
    /// Reference count reached zero and the object transitioned to `deleting`.
    MarkedDeleting { object_id: i64 },
    /// Object did not exist or was no longer `active`.
    NotFoundOrInactive,
}

// ---------------------------------------------------------------------------
// 8. image_variants
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageVariant {
    pub id: i64,
    pub object_id: i64,
    pub variant_key: VariantKey,
    pub object_key: String,
    pub mime: String,
    pub width: i32,
    pub height: i32,
    pub size_bytes: i64,
    pub created_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewImageVariant {
    pub object_id: i64,
    pub variant_key: VariantKey,
    pub object_key: String,
    pub mime: String,
    pub width: i32,
    pub height: i32,
    pub size_bytes: i64,
    pub now_ms: TimestampMs,
}

// ---------------------------------------------------------------------------
// 9. albums
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Album {
    pub id: i64,
    pub short_id: ShortId,
    pub owner_id: i64,
    pub name: String,
    pub description: Option<String>,
    pub visibility: AlbumVisibility,
    pub created_at: TimestampMs,
    pub updated_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAlbum {
    pub short_id: ShortId,
    pub owner_id: i64,
    pub name: String,
    pub description: Option<String>,
    pub visibility: AlbumVisibility,
    pub now_ms: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateAlbum {
    pub name: Option<String>,
    pub description: Option<Option<String>>,
    pub visibility: Option<AlbumVisibility>,
}

// ---------------------------------------------------------------------------
// 10. images
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
pub struct ImageRecord {
    pub id: i64,
    pub short_id: ShortId,
    pub object_id: i64,
    pub owner_id: Option<i64>,
    pub original_filename: String,
    pub visibility: ImageVisibility,
    pub state: ImageState,
    pub delete_token_hash: Option<String>,
    pub expires_at: Option<TimestampMs>,
    pub deleted_at: Option<TimestampMs>,
    pub created_at: TimestampMs,
    pub updated_at: TimestampMs,
}

impl std::fmt::Debug for ImageRecord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ImageRecord")
            .field("id", &self.id)
            .field("short_id", &self.short_id)
            .field("object_id", &self.object_id)
            .field("owner_id", &self.owner_id)
            .field("original_filename", &self.original_filename)
            .field("visibility", &self.visibility)
            .field("state", &self.state)
            .field(
                "delete_token_hash",
                &self.delete_token_hash.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_at", &self.expires_at)
            .field("deleted_at", &self.deleted_at)
            .field("created_at", &self.created_at)
            .field("updated_at", &self.updated_at)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct NewImageRecord {
    pub short_id: ShortId,
    pub object_id: i64,
    pub owner_id: Option<i64>,
    pub original_filename: String,
    pub visibility: ImageVisibility,
    pub state: ImageState,
    pub delete_token_hash: Option<String>,
    pub expires_at: Option<TimestampMs>,
    pub now_ms: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct UpdateImageRecord {
    pub original_filename: Option<String>,
    pub visibility: Option<ImageVisibility>,
    pub state: Option<ImageState>,
    pub expires_at: Option<Option<TimestampMs>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ImageWithObject {
    pub image: ImageRecord,
    pub object: StorageObject,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ImageFilter {
    pub owner_id: Option<i64>,
    pub visibility: Option<ImageVisibility>,
    pub state: Option<ImageState>,
    pub album_id: Option<i64>,
    pub strategy_id: Option<i64>,
    pub filename_contains: Option<String>,
    pub exclude_deleted: bool,
    pub unexpired_at_ms: Option<i64>,
    pub mime_eq: Option<String>,
    pub animated_only: bool,
    pub sort: ImageSort,
}

/// Outcome of the atomic soft-delete + share-revoke + object ref-count release transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeleteImageOutcome {
    Deleted {
        image_id: i64,
        object_id: i64,
        object_marked_deleting: bool,
        delete_job_id: Option<i64>,
    },
    NotFoundOrInvalidState,
}

/// Outcome of the atomic trash restore transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RestoreImageOutcome {
    Restored {
        image_id: i64,
        object_id: i64,
        object_reactivated: bool,
        job_cancelled: bool,
    },
    NotFoundOrInvalidState,
    /// Backing storage object is missing or already physically `deleted`.
    ObjectUnavailable,
    /// A `delete_object` job for the backing object is already `running`.
    ObjectDeletionInProgress,
}

/// Active-cohort storage breakdown per storage strategy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StrategyStats {
    pub strategy_id: i64,
    pub strategy_name: String,
    pub driver: StorageDriver,
    pub image_count: i64,
    pub unique_objects: i64,
    pub logical_bytes: i64,
    pub physical_bytes: i64,
}

/// Active-cohort storage breakdown per MIME type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MimeStats {
    pub mime: String,
    pub image_count: i64,
    pub logical_bytes: i64,
    pub physical_bytes: i64,
}

/// Aggregated image counts and active-cohort deduplication storage metrics.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageStatsOverview {
    pub total_images: i64,
    pub active_images: i64,
    pub deleted_images: i64,
    pub expired_images: i64,
    pub unique_objects: i64,
    pub logical_bytes: i64,
    pub physical_bytes: i64,
    pub by_strategy: Vec<StrategyStats>,
    pub by_mime: Vec<MimeStats>,
}

// ---------------------------------------------------------------------------
// 11. album_images
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AlbumImage {
    pub album_id: i64,
    pub image_id: i64,
    pub sort_order: i32,
    pub added_at: TimestampMs,
}

// ---------------------------------------------------------------------------
// 12. share_links
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Eq)]
pub struct ShareLink {
    pub id: i64,
    pub code: ShareCode,
    pub target_type: ShareTargetType,
    pub target_id: i64,
    pub owner_id: i64,
    pub password_hash: Option<String>,
    pub expires_at: Option<TimestampMs>,
    pub revoked_at: Option<TimestampMs>,
    pub created_at: TimestampMs,
}

impl std::fmt::Debug for ShareLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShareLink")
            .field("id", &self.id)
            .field("code", &self.code)
            .field("target_type", &self.target_type)
            .field("target_id", &self.target_id)
            .field("owner_id", &self.owner_id)
            .field(
                "password_hash",
                &self.password_hash.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_at", &self.expires_at)
            .field("revoked_at", &self.revoked_at)
            .field("created_at", &self.created_at)
            .finish()
    }
}

impl ShareLink {
    pub const fn is_active(&self, now_ms: TimestampMs) -> bool {
        if self.revoked_at.is_some() {
            return false;
        }
        match self.expires_at {
            Some(exp) => exp > now_ms,
            None => true,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
pub struct NewShareLink {
    pub code: ShareCode,
    pub target_type: ShareTargetType,
    pub target_id: i64,
    pub owner_id: i64,
    pub password_hash: Option<String>,
    pub expires_at: Option<TimestampMs>,
    pub now_ms: TimestampMs,
}

// ---------------------------------------------------------------------------
// 13. jobs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobPayload {
    GenerateVariants { object_id: i64 },
    DeleteObject { object_id: i64 },
}

impl JobPayload {
    pub const fn job_type(&self) -> JobType {
        match self {
            Self::GenerateVariants { .. } => JobType::GenerateVariants,
            Self::DeleteObject { .. } => JobType::DeleteObject,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub id: i64,
    pub job_type: JobType,
    pub payload_json: serde_json::Value,
    pub state: JobState,
    pub attempts: i32,
    pub max_attempts: i32,
    pub run_after: TimestampMs,
    pub locked_by: Option<String>,
    pub locked_until: Option<TimestampMs>,
    pub last_error: Option<String>,
    pub created_at: TimestampMs,
    pub updated_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewJob {
    pub job_type: JobType,
    pub payload_json: serde_json::Value,
    pub max_attempts: i32,
    pub run_after: TimestampMs,
    pub now_ms: TimestampMs,
}

impl NewJob {
    pub fn from_payload(
        payload: &JobPayload,
        max_attempts: i32,
        run_after: TimestampMs,
        now_ms: TimestampMs,
    ) -> Self {
        Self {
            job_type: payload.job_type(),
            payload_json: serde_json::to_value(payload).unwrap_or(serde_json::Value::Null),
            max_attempts: max_attempts.max(1),
            run_after,
            now_ms,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobFailureOutcome {
    Requeued {
        run_after: TimestampMs,
        attempts: i32,
    },
    Failed {
        attempts: i32,
    },
    NotFound,
}

// ---------------------------------------------------------------------------
// 14. audit_logs
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditLog {
    pub id: i64,
    pub actor_id: Option<i64>,
    pub action: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub client_ip: Option<String>,
    pub details_json: serde_json::Value,
    pub created_at: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewAuditLog {
    pub actor_id: Option<i64>,
    pub action: String,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub client_ip: Option<String>,
    pub details_json: serde_json::Value,
    pub now_ms: TimestampMs,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AuditLogFilter {
    pub actor_id: Option<i64>,
    pub action: Option<String>,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
}

// ---------------------------------------------------------------------------
// 15. settings
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    pub key: String,
    pub value_json: serde_json::Value,
    pub updated_by: Option<i64>,
    pub updated_at: TimestampMs,
}
