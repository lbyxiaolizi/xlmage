//! Shared server state (`AppState`), `moka` caches with exact invalidation, setup wizard token
//! lifecycle, and DB-backed `StrategyConfigLoader` for `OpenDalStorageRegistry`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use async_trait::async_trait;
use axum::http::HeaderValue;
use bytes::Bytes;
use moka::future::Cache;
use tokio::sync::{Notify, RwLock, Semaphore, watch};
use xlmage_core::config::AppConfig;
use xlmage_core::repo::{Database, Repositories};
use xlmage_core::security::{KeyContext, SecretBox, TrustedProxies, constant_time_eq, generate_opaque_token, sha256_hex};
use xlmage_core::{
    ApiToken, CoreError, ImageVariant, ImageWithObject, MediaLimits, MediaProcessor, RateLimiter,
    RoleGroup, Session, StorageRegistry, StorageStatsOverview, StorageStrategy, TimestampMs, User,
    now_utc_ms,
};
use xlmage_db::DatabaseHandle;
use xlmage_media::DefaultMediaProcessor;
use xlmage_shared::{StorageDriverConfig, SystemSettings, VariantKey};
use xlmage_storage::{BackendOptions, OpenDalStorageRegistry, StrategyConfigLoader, StrategyEntry};

use crate::storage_http::ReqwestHttpTransport;

/// Default TTL for the one-time first-run setup wizard token (20 minutes, `docs/design.md` 10.2).
pub const SETUP_TOKEN_TTL_MS: i64 = 20 * 60 * 1_000;

/// Default cap on concurrent Argon2id hash/verify operations to protect CPU/RAM under flood.
pub const DEFAULT_ARGON2_CONCURRENCY: usize = 4;

/// Default session cookie lifetime (7 days).
pub const SESSION_TTL_MS: i64 = 7 * 24 * 3_600 * 1_000;

/// Default password-unlocked share cookie lifetime (24 hours).
pub const SHARE_COOKIE_TTL_MS: i64 = 24 * 3_600 * 1_000;

/// Settings key for persisted [`SystemSettings`] JSON inside the `settings` table.
pub const SYSTEM_SETTINGS_KEY: &str = "system";

/// Maximum object size (512 KiB) eligible for the hot in-memory media byte cache.
pub const MEDIA_RAM_CACHE_MAX_BYTES: u64 = 512 * 1024;

/// Lightweight cooperative shutdown token (avoids adding `tokio-util` outside workspace deps).
#[derive(Clone, Debug)]
pub struct CancellationToken {
    tx: Arc<watch::Sender<bool>>,
    rx: watch::Receiver<bool>,
}

impl Default for CancellationToken {
    fn default() -> Self {
        Self::new()
    }
}

impl CancellationToken {
    pub fn new() -> Self {
        let (tx, rx) = watch::channel(false);
        Self {
            tx: Arc::new(tx),
            rx,
        }
    }

    pub fn cancel(&self) {
        let _ = self.tx.send(true);
    }

    pub fn is_cancelled(&self) -> bool {
        *self.rx.borrow()
    }

    pub async fn cancelled(&self) {
        let mut rx = self.rx.clone();
        if *rx.borrow() {
            return;
        }
        while rx.changed().await.is_ok() {
            if *rx.borrow() {
                return;
            }
        }
    }
}

/// Cached session entry validated against `user_epoch` for immediate revocation.
#[derive(Clone, Debug)]
pub struct CachedSession {
    pub session: Session,
    pub user: User,
    pub group: RoleGroup,
    pub user_epoch: u64,
}

/// Cached API token entry validated against `user_epoch` for immediate revocation.
#[derive(Clone, Debug)]
pub struct CachedApiToken {
    pub token: ApiToken,
    pub user: User,
    pub group: RoleGroup,
    pub user_epoch: u64,
}

/// Cached image variant metadata: either a ready derivative or a short-lived pending marker.
#[derive(Clone, Debug)]
pub enum CachedVariant {
    Ready(ImageVariant),
    Pending(Instant),
}

/// Cached rendered SPA `index.html` shell after escaping & injecting site metadata.
#[derive(Clone, Debug)]
pub struct CachedIndexHtml {
    pub raw: Bytes,
    pub gzip: Option<Bytes>,
    pub etag_raw: HeaderValue,
    pub etag_raw_str: String,
    pub etag_gz: Option<(HeaderValue, String)>,
    pub cached_at: Instant,
}

/// In-memory `moka` cache bundle with exact per-user / per-key invalidation.
pub struct CacheBundle {
    pub sessions: Cache<String, CachedSession>,
    pub api_tokens: Cache<String, CachedApiToken>,
    pub settings: Cache<String, SystemSettings>,
    pub role_groups: Cache<i64, RoleGroup>,
    pub group_strategies: Cache<i64, Vec<StorageStrategy>>,
    /// Only stores metadata for `active` + `public` images; never caches authorized bodies.
    pub public_meta: Cache<String, ImageWithObject>,
    /// Ready or short-lived pending variant metadata keyed by `(object_id, variant_key)`.
    pub variant_meta: Cache<(i64, VariantKey), CachedVariant>,
    /// Weight-bounded RAM byte cache exclusively for hot `public`, non-fallback objects `<= 512 KiB`.
    pub media_bytes: Cache<String, Bytes>,
    /// Short-lived storage/dedup overview cache keyed by owner scope (`None` = global).
    pub stats_overview: Cache<Option<i64>, StorageStatsOverview>,
    /// Debounces asynchronous `api_tokens.touch_last_used` DB writes per token ID.
    pub token_touch_debounce: Cache<i64, ()>,
    pub rendered_index: Cache<(), CachedIndexHtml>,
    user_epochs: Mutex<HashMap<i64, u64>>,
}

impl CacheBundle {
    pub fn new(memory_max_bytes: u64) -> Self {
        // Partition memory budget conservatively across entry-bounded moka caches.
        let budget = memory_max_bytes.max(1024 * 1024);
        let session_cap = (budget / 8 / 512).clamp(256, 20_000);
        let token_cap = (budget / 8 / 512).clamp(256, 20_000);
        let meta_cap = (budget / 4 / 1024).clamp(512, 50_000);
        let bytes_budget = (budget / 2).max(512 * 1024);

        Self {
            sessions: Cache::builder()
                .max_capacity(session_cap)
                .time_to_live(Duration::from_secs(300))
                .build(),
            api_tokens: Cache::builder()
                .max_capacity(token_cap)
                .time_to_live(Duration::from_secs(300))
                .build(),
            settings: Cache::builder()
                .max_capacity(16)
                .time_to_live(Duration::from_secs(300))
                .build(),
            role_groups: Cache::builder()
                .max_capacity(256)
                .time_to_live(Duration::from_secs(300))
                .build(),
            group_strategies: Cache::builder()
                .max_capacity(256)
                .time_to_live(Duration::from_secs(300))
                .build(),
            public_meta: Cache::builder()
                .max_capacity(meta_cap)
                .time_to_live(Duration::from_secs(120))
                .build(),
            variant_meta: Cache::builder()
                .max_capacity(meta_cap)
                .time_to_live(Duration::from_secs(120))
                .build(),
            media_bytes: Cache::builder()
                .max_capacity(bytes_budget)
                .weigher(|_key: &String, val: &Bytes| {
                    val.len().clamp(1, u32::MAX as usize) as u32
                })
                .time_to_live(Duration::from_secs(120))
                .build(),
            stats_overview: Cache::builder()
                .max_capacity(512)
                .time_to_live(Duration::from_secs(10))
                .build(),
            token_touch_debounce: Cache::builder()
                .max_capacity(20_000)
                .time_to_live(Duration::from_secs(60))
                .build(),
            rendered_index: Cache::builder()
                .max_capacity(1)
                .time_to_live(Duration::from_secs(300))
                .build(),
            user_epochs: Mutex::new(HashMap::new()),
        }
    }

    pub fn media_bytes_key(strategy_id: i64, object_key: &str) -> String {
        format!("{strategy_id}:{object_key}")
    }

    pub fn current_user_epoch(&self, user_id: i64) -> u64 {
        self.user_epochs
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&user_id)
            .copied()
            .unwrap_or(0)
    }

    pub async fn insert_session(&self, token_hash: String, entry: CachedSession) {
        self.sessions.insert(token_hash, entry).await;
    }

    pub async fn invalidate_session(&self, token_hash: &str) {
        self.sessions.invalidate(token_hash).await;
    }

    pub async fn insert_api_token(&self, token_hash: String, entry: CachedApiToken) {
        self.api_tokens.insert(token_hash, entry).await;
    }

    pub async fn invalidate_api_token(&self, token_hash: &str) {
        self.api_tokens.invalidate(token_hash).await;
    }

    /// Immediately bumps the user's revocation epoch in O(1) so all cached sessions
    /// and API tokens belonging to `user_id` fail epoch verification and evict lazily.
    pub async fn invalidate_user_auth(&self, user_id: i64) {
        let mut epochs = self.user_epochs.lock().unwrap_or_else(|p| p.into_inner());
        let next = epochs.entry(user_id).or_insert(0);
        *next = next.wrapping_add(1);
    }

    pub async fn invalidate_settings(&self) {
        self.settings.invalidate(SYSTEM_SETTINGS_KEY).await;
        self.rendered_index.invalidate(&()).await;
    }

    pub async fn invalidate_role_group(&self, group_id: i64) {
        self.role_groups.invalidate(&group_id).await;
        self.group_strategies.invalidate(&group_id).await;
        // Group policy changes (e.g., max_file_bytes / can_upload) must reflect in cached auth contexts.
        self.sessions.invalidate_all();
        self.api_tokens.invalidate_all();
    }

    pub fn invalidate_stats(&self) {
        self.stats_overview.invalidate_all();
    }

    pub async fn invalidate_public_meta(&self, short_id: &str) {
        self.public_meta.invalidate(short_id).await;
    }

    pub async fn invalidate_variant_meta(&self, object_id: i64, variant_key: VariantKey) {
        self.variant_meta.invalidate(&(object_id, variant_key)).await;
    }

    pub async fn invalidate_object_variants(&self, object_id: i64) {
        self.variant_meta
            .invalidate(&(object_id, VariantKey::Thumb))
            .await;
        self.variant_meta
            .invalidate(&(object_id, VariantKey::Medium))
            .await;
    }

    pub async fn invalidate_media_bytes(&self, strategy_id: i64, object_key: &str) {
        self.media_bytes
            .invalidate(&Self::media_bytes_key(strategy_id, object_key))
            .await;
    }
}

struct SetupTokenState {
    token_hash: String,
    expires_at: TimestampMs,
}

/// Coordinates the one-time CSPRNG setup token (`docs/design.md` 10.2).
pub struct SetupWizardState {
    pub lock: tokio::sync::Mutex<()>,
    token: RwLock<Option<SetupTokenState>>,
}

impl Default for SetupWizardState {
    fn default() -> Self {
        Self::new()
    }
}

impl SetupWizardState {
    pub fn new() -> Self {
        Self {
            lock: tokio::sync::Mutex::new(()),
            token: RwLock::new(None),
        }
    }

    /// Generates and arms a one-time setup token (valid 20 minutes). Returns plaintext once for logging.
    pub async fn arm(&self, now_ms: TimestampMs) -> Result<String, CoreError> {
        let token = generate_opaque_token("stp_", 32)?;
        let hash = sha256_hex(token.as_bytes());
        let mut guard = self.token.write().await;
        *guard = Some(SetupTokenState {
            token_hash: hash,
            expires_at: now_ms.saturating_add(SETUP_TOKEN_TTL_MS),
        });
        Ok(token)
    }

    /// Verifies `candidate` in constant time and checks expiry without clearing.
    pub async fn verify(&self, candidate: &str, now_ms: TimestampMs) -> bool {
        let guard = self.token.read().await;
        let Some(state) = guard.as_ref() else {
            return false;
        };
        if state.expires_at <= now_ms {
            return false;
        }
        let candidate_hash = sha256_hex(candidate.trim().as_bytes());
        constant_time_eq(candidate_hash.as_bytes(), state.token_hash.as_bytes())
    }

    /// Permanently clears the setup token after successful initialization.
    pub async fn clear(&self) {
        let mut guard = self.token.write().await;
        *guard = None;
    }

    /// Installs a caller-provided setup token (used by tests or CLI bootstrap).
    pub async fn set_explicit_token_for_bootstrap(&self, token: &str, now_ms: TimestampMs) {
        let mut guard = self.token.write().await;
        *guard = Some(SetupTokenState {
            token_hash: sha256_hex(token.trim().as_bytes()),
            expires_at: now_ms.saturating_add(SETUP_TOKEN_TTL_MS),
        });
    }
}

/// Loads and decrypts storage strategy configurations from DB for [`OpenDalStorageRegistry`].
pub struct StrategyDbLoader {
    repos: Repositories,
    secret_box: Arc<SecretBox>,
}

impl StrategyDbLoader {
    pub fn new(repos: Repositories, secret_box: Arc<SecretBox>) -> Self {
        Self { repos, secret_box }
    }

    fn decrypt_entry(&self, row: xlmage_core::StorageStrategy) -> Result<StrategyEntry, CoreError> {
        let plaintext = self
            .secret_box
            .decrypt(KeyContext::StorageCreds, &row.config_enc)?;
        let config: StorageDriverConfig = serde_json::from_slice(&plaintext).map_err(|e| {
            CoreError::Config(format!(
                "failed to deserialize storage strategy {} config: {e}",
                row.id
            ))
        })?;
        Ok(StrategyEntry {
            strategy_id: row.id,
            driver: row.driver,
            config,
            is_enabled: row.is_enabled,
        })
    }
}

#[async_trait]
impl StrategyConfigLoader for StrategyDbLoader {
    async fn load_strategy(&self, strategy_id: i64) -> Result<Option<StrategyEntry>, CoreError> {
        let Some(row) = self.repos.storage_strategies.find_by_id(strategy_id).await? else {
            return Ok(None);
        };
        Ok(Some(self.decrypt_entry(row)?))
    }

    async fn load_all_enabled(&self) -> Result<Vec<StrategyEntry>, CoreError> {
        let rows = self.repos.storage_strategies.list_enabled().await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in rows {
            out.push(self.decrypt_entry(row)?);
        }
        Ok(out)
    }
}

type GroupSemaphoreMap = HashMap<i64, (usize, Arc<Semaphore>)>;
type StrategyCacheMap = HashMap<i64, StorageStrategy>;

/// Shared application state cloned cheaply across Axum handlers and background workers.
#[derive(Clone)]
pub struct AppState {
    pub config: Arc<AppConfig>,
    pub db: DatabaseHandle,
    pub repos: Repositories,
    pub secret_box: Arc<SecretBox>,
    pub storage: Arc<OpenDalStorageRegistry>,
    strategy_cache: Arc<ArcSwap<StrategyCacheMap>>,
    pub media: Arc<dyn MediaProcessor>,
    pub media_limits: MediaLimits,
    pub rate_limiter: Arc<RateLimiter>,
    pub caches: Arc<CacheBundle>,
    pub trusted_proxies: Arc<TrustedProxies>,
    pub in_flight_semaphore: Option<Arc<Semaphore>>,
    pub argon2_semaphore: Arc<Semaphore>,
    pub setup: Arc<SetupWizardState>,
    pub job_notify: Arc<Notify>,
    pub shutdown: CancellationToken,
    group_semaphores: Arc<Mutex<GroupSemaphoreMap>>,
}

impl AppState {
    /// Initializes DB pool, runs migrations, builds `SecretBox`, loads enabled storage strategies
    /// with the `reqwest` OpenDAL HTTP transporter, and arms a one-time setup token when no admin exists.
    pub async fn init(config: AppConfig) -> Result<Self, CoreError> {
        config.validate(true)?;
        let trusted_proxies = TrustedProxies::parse(&config.server.trusted_proxies)?;
        let master_key = config.resolve_master_key()?.ok_or_else(|| {
            CoreError::Config("security.master_key or security.master_key_file is required".to_string())
        })?;
        let secret_box = Arc::new(SecretBox::new(master_key.to_vec(), 1)?);

        tokio::fs::create_dir_all(&config.media.temp_dir)
            .await
            .map_err(|e| {
                CoreError::Config(format!(
                    "failed to create media.temp_dir '{}': {e}",
                    config.media.temp_dir.display()
                ))
            })?;

        let db = xlmage_db::connect_from_config(&config.database).await?;
        db.migrate().await?;
        let repos = db.repositories();

        let http_transport = ReqwestHttpTransport::new()?.into_transporter();
        let backend_options = BackendOptions {
            http_transport: Some(http_transport),
            ..BackendOptions::default()
        };
        let loader = Arc::new(StrategyDbLoader::new(repos.clone(), secret_box.clone()));
        let storage = Arc::new(OpenDalStorageRegistry::with_loader(loader, backend_options));
        let loaded = storage.reload_all().await?;
        let initial_strategies: StrategyCacheMap = repos
            .storage_strategies
            .list_all()
            .await?
            .into_iter()
            .map(|s| (s.id, s))
            .collect();
        let strategy_cache = Arc::new(ArcSwap::from_pointee(initial_strategies));
        tracing::info!(loaded_strategies = loaded, "storage registry initialized");

        let media_limits = MediaLimits {
            max_pixels: config.media.max_image_pixels,
            ..MediaLimits::default()
        };
        let media: Arc<dyn MediaProcessor> = Arc::new(DefaultMediaProcessor::with_limits(
            config.media.decode_concurrency,
            media_limits,
        ));

        let setup = Arc::new(SetupWizardState::new());
        if repos.users.count_admins().await? == 0 {
            let token = setup.arm(now_utc_ms()).await?;
            tracing::warn!(
                setup_token = %token,
                ttl_minutes = 20,
                "no admin user exists; visit /admin/setup?token=<setup_token> to initialize"
            );
        }

        let caches = Arc::new(CacheBundle::new(config.cache.memory_max_bytes));
        let rate_limiter = Arc::new(RateLimiter::default());
        let in_flight_semaphore = if config.server.max_in_flight_requests > 0 {
            Some(Arc::new(Semaphore::new(
                config.server.max_in_flight_requests,
            )))
        } else {
            None
        };

        Ok(Self {
            config: Arc::new(config),
            db,
            repos,
            secret_box,
            storage,
            strategy_cache,
            media,
            media_limits,
            rate_limiter,
            caches,
            trusted_proxies: Arc::new(trusted_proxies),
            in_flight_semaphore,
            argon2_semaphore: Arc::new(Semaphore::new(DEFAULT_ARGON2_CONCURRENCY)),
            setup,
            job_notify: Arc::new(Notify::new()),
            shutdown: CancellationToken::new(),
            group_semaphores: Arc::new(Mutex::new(HashMap::new())),
        })
    }

    /// Returns the `StorageRegistry` trait object handle.
    pub fn storage_registry(&self) -> Arc<dyn StorageRegistry> {
        self.storage.clone()
    }

    /// Reloads all storage strategies from DB into the lock-free in-memory cache.
    pub async fn refresh_strategy_cache(&self) -> Result<usize, CoreError> {
        let map: StrategyCacheMap = self
            .repos
            .storage_strategies
            .list_all()
            .await?
            .into_iter()
            .map(|s| (s.id, s))
            .collect();
        let count = map.len();
        self.strategy_cache.store(Arc::new(map));
        self.caches.group_strategies.invalidate_all();
        Ok(count)
    }

    /// Reloads a strategy in [`OpenDalStorageRegistry`] and refreshes the in-memory strategy cache.
    pub async fn reload_strategy_and_cache(&self, strategy_id: i64) -> Result<(), CoreError> {
        self.storage.reload_strategy(strategy_id).await?;
        self.refresh_strategy_cache().await?;
        Ok(())
    }

    /// Removes a single strategy from the in-memory cache snapshot (fallback after DB delete).
    pub fn evict_cached_strategy(&self, strategy_id: i64) {
        self.strategy_cache.rcu(|current| {
            let mut next = (**current).clone();
            next.remove(&strategy_id);
            next
        });
        self.caches.group_strategies.invalidate_all();
    }

    /// Returns a cloned [`StorageStrategy`] from the in-memory cache in O(1) lock-free time.
    pub fn cached_strategy(&self, strategy_id: i64) -> Option<StorageStrategy> {
        self.strategy_cache.load().get(&strategy_id).cloned()
    }

    /// Returns an `Arc` snapshot of all cached storage strategies keyed by ID for O(1) batch lookups.
    pub fn cached_strategies(&self) -> Arc<StrategyCacheMap> {
        self.strategy_cache.load_full()
    }

    /// Loads effective [`SystemSettings`] from cache or DB with single-flight coalescing,
    /// falling back to config defaults.
    pub async fn system_settings(&self) -> Result<SystemSettings, CoreError> {
        let default = SystemSettings {
            site_name: "xlmage".to_string(),
            site_description: None,
            allow_registration: self.config.security.allow_registration,
            allow_url_fetch: self.config.security.allow_url_fetch,
            allow_svg_upload: self.config.security.allow_svg_upload,
            openapi_enabled: true,
            allow_public_gallery: true,
        };
        let repos = &self.repos;
        self.caches
            .settings
            .try_get_with(SYSTEM_SETTINGS_KEY.to_string(), async {
                let resolved = match repos.settings.get(SYSTEM_SETTINGS_KEY).await? {
                    Some(row) => {
                        serde_json::from_value::<SystemSettings>(row.value_json).unwrap_or(default)
                    }
                    None => default,
                };
                Ok::<_, CoreError>(resolved)
            })
            .await
            .map_err(unwrap_arc_core_error)
    }

    /// Loads a [`RoleGroup`] by ID via cache or DB with single-flight coalescing.
    /// Missing groups are never cached.
    pub async fn role_group(&self, group_id: i64) -> Result<Option<RoleGroup>, CoreError> {
        enum GroupLoadErr {
            NotFound,
            Db(CoreError),
        }

        let repos = &self.repos;
        let res = self
            .caches
            .role_groups
            .try_get_with(group_id, async {
                repos
                    .role_groups
                    .find_by_id(group_id)
                    .await
                    .map_err(GroupLoadErr::Db)?
                    .ok_or(GroupLoadErr::NotFound)
            })
            .await;

        match res {
            Ok(group) => Ok(Some(group)),
            Err(arc_err) => match Arc::try_unwrap(arc_err) {
                Ok(GroupLoadErr::NotFound) => Ok(None),
                Ok(GroupLoadErr::Db(err)) => Err(err),
                Err(shared) => match shared.as_ref() {
                    GroupLoadErr::NotFound => Ok(None),
                    GroupLoadErr::Db(err) => Err(clone_core_error(err)),
                },
            },
        }
    }

    /// Loads enabled [`StorageStrategy`] bindings for `group_id` via cache with single-flight coalescing.
    pub async fn group_strategies(&self, group_id: i64) -> Result<Vec<StorageStrategy>, CoreError> {
        let repos = &self.repos;
        self.caches
            .group_strategies
            .try_get_with(group_id, async {
                let bound = repos.role_groups.list_strategies_for_group(group_id).await?;
                Ok::<_, CoreError>(
                    bound
                        .into_iter()
                        .map(|(s, _prio)| s)
                        .filter(|s| s.is_enabled)
                        .collect(),
                )
            })
            .await
            .map_err(unwrap_arc_core_error)
    }

    /// Loads storage/dedup analytics overview with a short-lived single-flight cache.
    pub async fn storage_stats(
        &self,
        owner_scope: Option<i64>,
    ) -> Result<StorageStatsOverview, CoreError> {
        let repos = &self.repos;
        self.caches
            .stats_overview
            .try_get_with(owner_scope, async {
                repos.images.get_storage_stats(owner_scope).await
            })
            .await
            .map_err(unwrap_arc_core_error)
    }

    /// Loads a strategy summary (secret-free) by decrypting `config_enc`.
    pub fn decrypt_strategy_config(
        &self,
        strategy: &xlmage_core::StorageStrategy,
    ) -> Result<StorageDriverConfig, CoreError> {
        let pt = self
            .secret_box
            .decrypt(KeyContext::StorageCreds, &strategy.config_enc)?;
        serde_json::from_slice(&pt).map_err(|e| {
            CoreError::Config(format!(
                "invalid decrypted config JSON for strategy {}: {e}",
                strategy.id
            ))
        })
    }

    /// Encrypts a [`StorageDriverConfig`] for storage inside `storage_strategies.config_enc`.
    pub fn encrypt_strategy_config(
        &self,
        cfg: &StorageDriverConfig,
    ) -> Result<Vec<u8>, CoreError> {
        let pt = zeroize::Zeroizing::new(
            serde_json::to_vec(cfg)
                .map_err(|e| CoreError::InvalidRequest(format!("invalid strategy config: {e}")))?,
        );
        self.secret_box.encrypt(KeyContext::StorageCreds, &pt)
    }

    /// Acquires a non-blocking per-group upload concurrency permit.
    pub fn try_acquire_upload_permit(
        &self,
        group: &RoleGroup,
    ) -> Option<tokio::sync::OwnedSemaphorePermit> {
        let cap = group.max_concurrency.max(1) as usize;
        let sem = {
            let mut map = self
                .group_semaphores
                .lock()
                .unwrap_or_else(|p| p.into_inner());
            match map.get(&group.id) {
                Some((existing_cap, sem)) if *existing_cap == cap => sem.clone(),
                _ => {
                    let sem = Arc::new(Semaphore::new(cap));
                    map.insert(group.id, (cap, sem.clone()));
                    sem
                }
            }
        };
        sem.try_acquire_owned().ok()
    }

    /// Executes an Argon2id operation bounded by `argon2_semaphore` on the blocking pool.
    pub async fn run_argon2<T, F>(&self, f: F) -> Result<T, CoreError>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, CoreError> + Send + 'static,
    {
        let permit = self
            .argon2_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| CoreError::ServiceUnavailable("argon2 semaphore closed".to_string()))?;
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            f()
        })
        .await
        .map_err(|e| CoreError::Internal(format!("argon2 task failed: {e}")))?
    }

    /// Helper to record an audit log entry without failing the primary request if logging errors.
    pub async fn record_audit(
        &self,
        actor_id: Option<i64>,
        action: &str,
        target_type: Option<&str>,
        target_id: Option<&str>,
        client_ip: Option<&str>,
        details: serde_json::Value,
    ) {
        let entry = xlmage_core::NewAuditLog {
            actor_id,
            action: action.to_string(),
            target_type: target_type.map(ToString::to_string),
            target_id: target_id.map(ToString::to_string),
            client_ip: client_ip.map(ToString::to_string),
            details_json: details,
            now_ms: now_utc_ms(),
        };
        if let Err(err) = self.repos.audit_logs.record(entry).await {
            tracing::warn!(action, error = %err, "failed to record audit log");
        }
    }
}

pub(crate) fn clone_core_error(err: &CoreError) -> CoreError {
    match err {
        CoreError::NotFound(m) => CoreError::NotFound(m.clone()),
        CoreError::Expired(m) => CoreError::Expired(m.clone()),
        CoreError::Forbidden(m) => CoreError::Forbidden(m.clone()),
        CoreError::Unauthorized(m) => CoreError::Unauthorized(m.clone()),
        CoreError::Conflict(m) => CoreError::Conflict(m.clone()),
        CoreError::InvalidRequest(m) => CoreError::InvalidRequest(m.clone()),
        CoreError::Storage(m) => CoreError::Storage(m.clone()),
        CoreError::Database(m) => CoreError::Database(m.clone()),
        CoreError::ServiceUnavailable(m) => CoreError::ServiceUnavailable(m.clone()),
        CoreError::Config(m) => CoreError::Config(m.clone()),
        CoreError::Internal(m) => CoreError::Internal(m.clone()),
        other => CoreError::Shared(other.code()),
    }
}

pub(crate) fn unwrap_arc_core_error(arc_err: Arc<CoreError>) -> CoreError {
    Arc::try_unwrap(arc_err).unwrap_or_else(|shared| clone_core_error(shared.as_ref()))
}
