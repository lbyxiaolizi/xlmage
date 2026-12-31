//! Dialect-agnostic repository trait family covering all 15 `[MVP]` tables.
//!
//! Boundary invariant (`docs/design.md` 4.5):
//! - Pure domain semantics only — never expose SQL placeholders (`?`/`$1`), `RETURNING`,
//!   `BEGIN IMMEDIATE`, or pool types so SQLite, PostgreSQL, and future `[V1]` MySQL share
//!   the exact same business layer.

use std::collections::HashMap;
use std::sync::Arc;

use async_trait::async_trait;
use xlmage_shared::{JobState, JobType, ShareTargetType, ShortId, TimestampMs, VariantKey};

use crate::error::CoreError;
use crate::model::{
    Album, AlbumImage, ApiToken, AuditLog, AuditLogFilter, DecrementRefOutcome, DeleteImageOutcome,
    GroupStrategy, ImageFilter, ImageRecord, ImageVariant, ImageWithObject, Job, JobFailureOutcome,
    NewAlbum, NewApiToken, NewAuditLog, NewImageRecord, NewImageVariant, NewJob, NewRoleGroup,
    NewSession, NewShareLink, NewStorageObject, NewStorageStrategy, NewUser, OwnerScope, Page,
    Pagination, RestoreImageOutcome, RoleGroup, Session, Setting, ShareLink, StorageObject,
    StorageStatsOverview, StorageStrategy, UpdateAlbum, UpdateImageRecord, UpdateRoleGroup,
    UpdateStorageStrategy, UpdateUser, User,
};

/// Default base retry delay for failed jobs (`5s * 2^attempts`, capped at `1h`).
pub const JOB_BACKOFF_BASE_MS: i64 = 5_000;
/// Maximum retry backoff delay (`1h`).
pub const JOB_BACKOFF_MAX_MS: i64 = 3_600_000;

/// Computes exponential backoff delay (`5s * 2^attempts + jitter`, capped at `1h`).
pub fn compute_job_backoff_ms(attempts: i32, jitter_ms: u64) -> i64 {
    let shift = attempts.clamp(0, 16) as u32;
    let base = JOB_BACKOFF_BASE_MS.saturating_mul(1_i64 << shift);
    let capped = base.min(JOB_BACKOFF_MAX_MS);
    capped.saturating_add(jitter_ms as i64).min(JOB_BACKOFF_MAX_MS)
}

#[async_trait]
pub trait RoleGroupRepo: Send + Sync {
    async fn find_by_id(&self, id: i64) -> Result<Option<RoleGroup>, CoreError>;
    async fn find_by_slug(&self, slug: &str) -> Result<Option<RoleGroup>, CoreError>;
    async fn find_guest(&self) -> Result<Option<RoleGroup>, CoreError>;
    async fn find_default_user(&self) -> Result<Option<RoleGroup>, CoreError>;
    async fn list_all(&self) -> Result<Vec<RoleGroup>, CoreError>;
    async fn create(&self, input: NewRoleGroup) -> Result<RoleGroup, CoreError>;
    async fn update(
        &self,
        id: i64,
        patch: UpdateRoleGroup,
        now_ms: TimestampMs,
    ) -> Result<Option<RoleGroup>, CoreError>;
    async fn delete(&self, id: i64) -> Result<bool, CoreError>;

    /// Returns enabled/bound strategies ordered by `priority ASC, strategy_id ASC`.
    async fn list_strategies_for_group(
        &self,
        group_id: i64,
    ) -> Result<Vec<(StorageStrategy, i32)>, CoreError>;
    async fn list_bindings_for_group(&self, group_id: i64) -> Result<Vec<GroupStrategy>, CoreError>;
    /// Returns all `group_strategies` bindings ordered by `group_id ASC, priority ASC, strategy_id ASC`.
    async fn list_all_bindings(&self) -> Result<Vec<GroupStrategy>, CoreError>;
    /// Atomically replaces all `group_strategies` rows for `group_id`.
    async fn set_group_strategies(
        &self,
        group_id: i64,
        bindings: &[(i64, i32)],
    ) -> Result<(), CoreError>;
    async fn is_strategy_allowed_for_group(
        &self,
        group_id: i64,
        strategy_id: i64,
    ) -> Result<bool, CoreError>;
}

#[async_trait]
pub trait UserRepo: Send + Sync {
    async fn find_by_id(&self, id: i64) -> Result<Option<User>, CoreError>;
    async fn find_by_username(&self, username: &str) -> Result<Option<User>, CoreError>;
    async fn find_by_email(&self, email: &str) -> Result<Option<User>, CoreError>;
    async fn count_admins(&self) -> Result<i64, CoreError>;
    async fn list(&self, pagination: Pagination) -> Result<Page<User>, CoreError>;
    async fn create(&self, input: NewUser) -> Result<User, CoreError>;
    async fn update(
        &self,
        id: i64,
        patch: UpdateUser,
        now_ms: TimestampMs,
    ) -> Result<Option<User>, CoreError>;
    /// Atomically updates the user's password hash and deletes all active sessions.
    async fn update_password_and_revoke_sessions(
        &self,
        user_id: i64,
        password_hash: &str,
        now_ms: TimestampMs,
    ) -> Result<u64, CoreError>;
    /// Atomically disables the user and deletes all active sessions.
    async fn disable_and_revoke_sessions(
        &self,
        user_id: i64,
        now_ms: TimestampMs,
    ) -> Result<u64, CoreError>;
}

#[async_trait]
pub trait SessionRepo: Send + Sync {
    async fn create(&self, input: NewSession) -> Result<Session, CoreError>;
    async fn find_by_token_hash(&self, token_hash: &str) -> Result<Option<Session>, CoreError>;
    async fn touch(&self, id: i64, last_seen_at: TimestampMs) -> Result<bool, CoreError>;
    async fn delete_by_id(&self, id: i64) -> Result<bool, CoreError>;
    async fn delete_by_token_hash(&self, token_hash: &str) -> Result<bool, CoreError>;
    async fn delete_all_for_user(&self, user_id: i64) -> Result<u64, CoreError>;
    async fn purge_expired(&self, now_ms: TimestampMs) -> Result<u64, CoreError>;
}

#[async_trait]
pub trait ApiTokenRepo: Send + Sync {
    async fn create(&self, input: NewApiToken) -> Result<ApiToken, CoreError>;
    async fn find_by_id(&self, id: i64) -> Result<Option<ApiToken>, CoreError>;
    async fn find_by_token_hash(&self, token_hash: &str) -> Result<Option<ApiToken>, CoreError>;
    async fn list_for_user(&self, user_id: i64) -> Result<Vec<ApiToken>, CoreError>;
    async fn touch_last_used(&self, id: i64, now_ms: TimestampMs) -> Result<bool, CoreError>;
    async fn revoke(
        &self,
        id: i64,
        owner_scope: OwnerScope,
        now_ms: TimestampMs,
    ) -> Result<bool, CoreError>;
}

#[async_trait]
pub trait StorageStrategyRepo: Send + Sync {
    async fn find_by_id(&self, id: i64) -> Result<Option<StorageStrategy>, CoreError>;
    async fn find_by_name(&self, name: &str) -> Result<Option<StorageStrategy>, CoreError>;
    async fn find_default(&self) -> Result<Option<StorageStrategy>, CoreError>;
    async fn list_all(&self) -> Result<Vec<StorageStrategy>, CoreError>;
    async fn list_enabled(&self) -> Result<Vec<StorageStrategy>, CoreError>;
    async fn create(&self, input: NewStorageStrategy) -> Result<StorageStrategy, CoreError>;
    async fn update(
        &self,
        id: i64,
        patch: UpdateStorageStrategy,
        now_ms: TimestampMs,
    ) -> Result<Option<StorageStrategy>, CoreError>;
    async fn delete(&self, id: i64) -> Result<bool, CoreError>;
}

#[async_trait]
pub trait StorageObjectRepo: Send + Sync {
    async fn find_by_id(&self, id: i64) -> Result<Option<StorageObject>, CoreError>;
    /// Strictly per-tenant dedup lookup (`owner_id` must be non-null and `state = 'active'`).
    async fn find_active_by_dedup(
        &self,
        owner_id: i64,
        strategy_id: i64,
        blake3: &str,
    ) -> Result<Option<StorageObject>, CoreError>;
    async fn create(&self, input: NewStorageObject) -> Result<StorageObject, CoreError>;
    /// Atomically increments `ref_count` only if the object is currently `active`.
    /// Returns `true` if the active object was hit and incremented, `false` otherwise.
    async fn increment_active_object_ref(
        &self,
        object_id: i64,
        now_ms: TimestampMs,
    ) -> Result<bool, CoreError>;
    /// Atomically decrements `ref_count` on an active object; transitions to `deleting` when reaching 0.
    async fn decrement_object_ref_if_active(
        &self,
        object_id: i64,
        now_ms: TimestampMs,
    ) -> Result<DecrementRefOutcome, CoreError>;
    /// Marks the object `deleted` and removes its `image_variants` metadata rows.
    async fn mark_deleted(&self, object_id: i64, now_ms: TimestampMs) -> Result<bool, CoreError>;
    async fn list_pending_cleanup(&self, limit: i64) -> Result<Vec<StorageObject>, CoreError>;
}

#[async_trait]
pub trait ImageVariantRepo: Send + Sync {
    async fn upsert(&self, input: NewImageVariant) -> Result<ImageVariant, CoreError>;
    /// Atomically upserts all generated variants in a single database transaction.
    ///
    /// Returns `(persisted_variants, replaced_object_keys)`, where `replaced_object_keys`
    /// contains any previously persisted `object_key`s overwritten by a different key
    /// (deduplicated, excluding keys still active in the resulting batch).
    async fn upsert_batch_returning_replaced(
        &self,
        inputs: Vec<NewImageVariant>,
    ) -> Result<(Vec<ImageVariant>, Vec<String>), CoreError>;
    async fn find_by_object_and_key(
        &self,
        object_id: i64,
        variant_key: VariantKey,
    ) -> Result<Option<ImageVariant>, CoreError>;
    async fn list_by_object(&self, object_id: i64) -> Result<Vec<ImageVariant>, CoreError>;
    async fn delete_by_object(&self, object_id: i64) -> Result<u64, CoreError>;
}

#[async_trait]
pub trait AlbumRepo: Send + Sync {
    async fn find_by_id(&self, id: i64) -> Result<Option<Album>, CoreError>;
    async fn find_by_short_id(&self, short_id: &str) -> Result<Option<Album>, CoreError>;
    async fn list_for_owner(
        &self,
        owner_id: i64,
        pagination: Pagination,
    ) -> Result<Page<Album>, CoreError>;
    async fn count_images(&self, album_id: i64) -> Result<i64, CoreError>;
    /// Counts non-deleted images per album ID in one grouped query.
    /// Empty input returns an empty map; albums with 0 matching images are omitted.
    async fn count_images_batch(&self, album_ids: &[i64]) -> Result<HashMap<i64, i64>, CoreError>;
    /// Maps existing album DB IDs to their `short_id`s. Empty input returns an empty map; missing IDs are omitted.
    async fn find_short_ids_by_ids(&self, ids: &[i64]) -> Result<HashMap<i64, ShortId>, CoreError>;
    async fn create(&self, input: NewAlbum) -> Result<Album, CoreError>;
    async fn update(
        &self,
        id: i64,
        owner_scope: OwnerScope,
        patch: UpdateAlbum,
        now_ms: TimestampMs,
    ) -> Result<Option<Album>, CoreError>;
    /// Atomically deletes the album and revokes active share links targeting it.
    async fn delete_and_revoke_shares(
        &self,
        album_id: i64,
        owner_scope: OwnerScope,
        now_ms: TimestampMs,
    ) -> Result<bool, CoreError>;
    async fn add_images(
        &self,
        album_id: i64,
        image_ids: &[i64],
        now_ms: TimestampMs,
    ) -> Result<u64, CoreError>;
    async fn remove_image(&self, album_id: i64, image_id: i64) -> Result<bool, CoreError>;
    /// Atomically removes multiple images from an album inside one transaction/statement.
    async fn remove_images(&self, album_id: i64, image_ids: &[i64]) -> Result<u64, CoreError>;
    async fn list_album_links(&self, album_id: i64) -> Result<Vec<AlbumImage>, CoreError>;
    async fn list_album_ids_for_image(&self, image_id: i64) -> Result<Vec<i64>, CoreError>;
    /// Returns `short_id`s of albums containing `image_id` ordered by `albums.id ASC`.
    async fn list_short_ids_for_image(&self, image_id: i64) -> Result<Vec<ShortId>, CoreError>;
    async fn list_images(
        &self,
        album_id: i64,
        pagination: Pagination,
    ) -> Result<Page<ImageWithObject>, CoreError>;
}

#[async_trait]
pub trait ImageRepo: Send + Sync {
    async fn find_by_id(&self, id: i64) -> Result<Option<ImageRecord>, CoreError>;
    /// Maps existing image DB IDs to their `short_id`s. Empty input returns an empty map; missing IDs are omitted.
    async fn find_short_ids_by_ids(&self, ids: &[i64]) -> Result<HashMap<i64, ShortId>, CoreError>;
    async fn find_by_short_id(&self, short_id: &str) -> Result<Option<ImageRecord>, CoreError>;
    async fn find_with_object_by_short_id(
        &self,
        short_id: &str,
    ) -> Result<Option<ImageWithObject>, CoreError>;
    async fn find_by_delete_token_hash(
        &self,
        delete_token_hash: &str,
    ) -> Result<Option<ImageRecord>, CoreError>;
    async fn list(
        &self,
        filter: &ImageFilter,
        pagination: Pagination,
    ) -> Result<Page<ImageWithObject>, CoreError>;
    async fn create(&self, input: NewImageRecord) -> Result<ImageRecord, CoreError>;
    /// Atomically inserts a new physical object, logical image, optional variant-generation job,
    /// and optional `album_images` association.
    /// Returns `CoreError::Conflict` if the per-tenant dedup unique constraint triggers, or
    /// `CoreError::NotFound` (rolling back the entire transaction) if `album_id` does not exist.
    async fn create_with_new_object(
        &self,
        object: NewStorageObject,
        image: NewImageRecord,
        variant_job: Option<NewJob>,
        album_id: Option<i64>,
    ) -> Result<(StorageObject, ImageRecord, Option<Job>), CoreError>;
    /// Atomically increments `ref_count` on an active object, creates a new logical image, and
    /// optionally inserts an `album_images` association.
    /// Returns `Ok(None)` if the object was concurrently transitioned out of `active`, or
    /// `CoreError::NotFound` (rolling back the ref_count bump and image row) if `album_id` does not exist.
    async fn create_deduplicated_image(
        &self,
        object_id: i64,
        image: NewImageRecord,
        album_id: Option<i64>,
        now_ms: TimestampMs,
    ) -> Result<Option<ImageRecord>, CoreError>;
    async fn update(
        &self,
        id: i64,
        owner_scope: OwnerScope,
        patch: UpdateImageRecord,
        now_ms: TimestampMs,
    ) -> Result<Option<ImageRecord>, CoreError>;
    /// Atomically transitions `active`/`quarantined`/`expired` -> `deleted`, revokes active image
    /// share links, decrements `storage_objects.ref_count`, and when reaching zero marks the object
    /// `deleting` and enqueues a `delete_object` job immediately (`delete_grace_ms = 0`).
    async fn soft_delete_and_release_object(
        &self,
        image_id: i64,
        owner_scope: OwnerScope,
        now_ms: TimestampMs,
    ) -> Result<DeleteImageOutcome, CoreError> {
        self.soft_delete_with_grace(image_id, owner_scope, now_ms, 0)
            .await
    }
    /// Same as [`Self::soft_delete_and_release_object`], scheduling any `delete_object` job at
    /// `now_ms + delete_grace_ms.max(0)` so callers can restore images during the grace period.
    async fn soft_delete_with_grace(
        &self,
        image_id: i64,
        owner_scope: OwnerScope,
        now_ms: TimestampMs,
        delete_grace_ms: i64,
    ) -> Result<DeleteImageOutcome, CoreError>;
    /// Atomically restores a `deleted` image to `active`, handling `delete_object` cancellation,
    /// `running` deletion conflict checks, and per-tenant dedup collisions. Share links remain revoked.
    async fn restore_image(
        &self,
        image_id: i64,
        owner_scope: OwnerScope,
        now_ms: TimestampMs,
    ) -> Result<RestoreImageOutcome, CoreError>;
    /// Transitions active images whose `expires_at <= now_ms` into `expired` and returns their IDs.
    async fn sweep_expired_images(
        &self,
        now_ms: TimestampMs,
        limit: i64,
    ) -> Result<Vec<i64>, CoreError>;
    /// Lists expired image IDs awaiting object reference release.
    async fn list_expired_for_cleanup(&self, limit: i64) -> Result<Vec<i64>, CoreError>;
    /// Computes image state counts and active-cohort deduplication storage analytics.
    async fn get_storage_stats(
        &self,
        owner_scope: OwnerScope,
    ) -> Result<StorageStatsOverview, CoreError>;
}

#[async_trait]
pub trait ShareLinkRepo: Send + Sync {
    async fn find_by_id(&self, id: i64) -> Result<Option<ShareLink>, CoreError>;
    async fn find_by_code(&self, code: &str) -> Result<Option<ShareLink>, CoreError>;
    async fn list_for_owner(
        &self,
        owner_id: i64,
        pagination: Pagination,
    ) -> Result<Page<ShareLink>, CoreError>;
    async fn list_for_target(
        &self,
        target_type: ShareTargetType,
        target_id: i64,
    ) -> Result<Vec<ShareLink>, CoreError>;
    async fn create(&self, input: NewShareLink) -> Result<ShareLink, CoreError>;
    async fn revoke(
        &self,
        id: i64,
        owner_scope: OwnerScope,
        now_ms: TimestampMs,
    ) -> Result<bool, CoreError>;
    async fn revoke_all_for_target(
        &self,
        target_type: ShareTargetType,
        target_id: i64,
        now_ms: TimestampMs,
    ) -> Result<u64, CoreError>;
}

#[async_trait]
pub trait JobRepo: Send + Sync {
    async fn enqueue(&self, input: NewJob) -> Result<Job, CoreError>;
    /// Atomically claims up to `limit` runnable jobs under a lease owned by `worker_id`.
    async fn claim_next_jobs(
        &self,
        worker_id: &str,
        limit: usize,
        lease_ms: i64,
        now_ms: TimestampMs,
    ) -> Result<Vec<Job>, CoreError>;
    /// Extends a running job's lease if still owned by `worker_id`.
    /// Returns `true` if the lease was renewed, `false` if lost or no longer `running`.
    async fn renew_lease(
        &self,
        job_id: i64,
        worker_id: &str,
        now_ms: TimestampMs,
        lease_ms: i64,
    ) -> Result<bool, CoreError>;
    async fn complete(
        &self,
        job_id: i64,
        worker_id: &str,
        now_ms: TimestampMs,
    ) -> Result<bool, CoreError>;
    /// Records a failure; requeues with `next_run_after` if `attempts < max_attempts`, else marks `failed`.
    async fn fail_with_backoff(
        &self,
        job_id: i64,
        worker_id: &str,
        error_msg: &str,
        next_run_after: TimestampMs,
        now_ms: TimestampMs,
    ) -> Result<JobFailureOutcome, CoreError>;
    /// Resets `running` jobs whose `locked_until <= now_ms` back to `queued`.
    async fn requeue_expired_leases(&self, now_ms: TimestampMs) -> Result<u64, CoreError>;
    async fn retry_failed(
        &self,
        job_id: i64,
        now_ms: TimestampMs,
    ) -> Result<Option<Job>, CoreError>;
    async fn find_by_id(&self, job_id: i64) -> Result<Option<Job>, CoreError>;
    async fn list(
        &self,
        state: Option<JobState>,
        job_type: Option<JobType>,
        pagination: Pagination,
    ) -> Result<Page<Job>, CoreError>;
}

#[async_trait]
pub trait AuditLogRepo: Send + Sync {
    async fn record(&self, entry: NewAuditLog) -> Result<AuditLog, CoreError>;
    async fn list(
        &self,
        filter: &AuditLogFilter,
        pagination: Pagination,
    ) -> Result<Page<AuditLog>, CoreError>;
}

#[async_trait]
pub trait SettingsRepo: Send + Sync {
    async fn get(&self, key: &str) -> Result<Option<Setting>, CoreError>;
    async fn list_all(&self) -> Result<Vec<Setting>, CoreError>;
    async fn set(
        &self,
        key: &str,
        value_json: serde_json::Value,
        updated_by: Option<i64>,
        now_ms: TimestampMs,
    ) -> Result<Setting, CoreError>;
    async fn delete(&self, key: &str) -> Result<bool, CoreError>;
}

/// Unified database handle implemented by `xlmage-db` (`sqlite` / `postgres` / future `mysql`).
#[async_trait]
pub trait Database: Send + Sync {
    fn backend_name(&self) -> &'static str;
    async fn ping(&self) -> Result<(), CoreError>;
    async fn migrate(&self) -> Result<(), CoreError>;

    fn role_groups(&self) -> &dyn RoleGroupRepo;
    fn users(&self) -> &dyn UserRepo;
    fn sessions(&self) -> &dyn SessionRepo;
    fn api_tokens(&self) -> &dyn ApiTokenRepo;
    fn storage_strategies(&self) -> &dyn StorageStrategyRepo;
    fn storage_objects(&self) -> &dyn StorageObjectRepo;
    fn image_variants(&self) -> &dyn ImageVariantRepo;
    fn albums(&self) -> &dyn AlbumRepo;
    fn images(&self) -> &dyn ImageRepo;
    fn share_links(&self) -> &dyn ShareLinkRepo;
    fn jobs(&self) -> &dyn JobRepo;
    fn audit_logs(&self) -> &dyn AuditLogRepo;
    fn settings(&self) -> &dyn SettingsRepo;
}

/// Arc-injected bundle of repository trait objects for services and unit tests using mocks.
#[derive(Clone)]
pub struct Repositories {
    pub role_groups: Arc<dyn RoleGroupRepo>,
    pub users: Arc<dyn UserRepo>,
    pub sessions: Arc<dyn SessionRepo>,
    pub api_tokens: Arc<dyn ApiTokenRepo>,
    pub storage_strategies: Arc<dyn StorageStrategyRepo>,
    pub storage_objects: Arc<dyn StorageObjectRepo>,
    pub image_variants: Arc<dyn ImageVariantRepo>,
    pub albums: Arc<dyn AlbumRepo>,
    pub images: Arc<dyn ImageRepo>,
    pub share_links: Arc<dyn ShareLinkRepo>,
    pub jobs: Arc<dyn JobRepo>,
    pub audit_logs: Arc<dyn AuditLogRepo>,
    pub settings: Arc<dyn SettingsRepo>,
}
