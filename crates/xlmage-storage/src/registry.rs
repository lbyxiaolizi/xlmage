//! Lock-free, non-singleton multi-instance storage registry backed by `ArcSwap`.

use std::collections::HashMap;
use std::sync::Arc;

use arc_swap::ArcSwap;
use async_trait::async_trait;
use xlmage_core::CoreError;
use xlmage_core::storage::{StorageBackend, StorageCapability, StorageRegistry};
use xlmage_shared::{StorageDriver, StorageDriverConfig};

use crate::backend::OpenDalBackend;
use crate::builder::BackendOptions;

/// Decrypted strategy entry loaded from persistence during startup or hot-reload.
#[derive(Debug, Clone)]
pub struct StrategyEntry {
    pub strategy_id: i64,
    pub driver: StorageDriver,
    pub config: StorageDriverConfig,
    pub is_enabled: bool,
}

/// Persistence adapter injected by the server layer so `xlmage-storage` stays
/// decoupled from `xlmage-db` and `SecretBox`.
#[async_trait]
pub trait StrategyConfigLoader: Send + Sync {
    /// Returns the decrypted configuration for `strategy_id`, or `Ok(None)` if deleted.
    async fn load_strategy(&self, strategy_id: i64) -> Result<Option<StrategyEntry>, CoreError>;
    /// Returns all currently enabled storage strategies.
    async fn load_all_enabled(&self) -> Result<Vec<StrategyEntry>, CoreError>;
}

/// Non-singleton runtime registry holding active [`OpenDalBackend`] instances keyed by
/// `storage_strategies.id`.
///
/// Reads are lock-free via `ArcSwap::load`; mutations use `ArcSwap::rcu` so concurrent
/// hot reloads and removals never lose updates. Multiple instances of the same driver
/// (e.g. several S3/R2/OSS/COS buckets or local roots) coexist cleanly with zero global state.
pub struct OpenDalStorageRegistry {
    backends: ArcSwap<HashMap<i64, Arc<dyn StorageBackend>>>,
    options: BackendOptions,
    loader: Option<Arc<dyn StrategyConfigLoader>>,
}

impl Default for OpenDalStorageRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for OpenDalStorageRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenDalStorageRegistry")
            .field("strategy_ids", &self.list_ids())
            .field("options", &self.options)
            .field("has_loader", &self.loader.is_some())
            .finish()
    }
}

impl OpenDalStorageRegistry {
    /// Creates an empty registry using [`BackendOptions::default`].
    pub fn new() -> Self {
        Self::with_options(BackendOptions::default())
    }

    /// Creates an empty registry with custom [`BackendOptions`].
    pub fn with_options(options: BackendOptions) -> Self {
        Self {
            backends: ArcSwap::from_pointee(HashMap::new()),
            options,
            loader: None,
        }
    }

    /// Creates a registry connected to a [`StrategyConfigLoader`] for DB-backed reloads.
    pub fn with_loader(loader: Arc<dyn StrategyConfigLoader>, options: BackendOptions) -> Self {
        Self {
            backends: ArcSwap::from_pointee(HashMap::new()),
            options,
            loader: Some(loader),
        }
    }

    /// Builds a backend on a blocking worker (so `Local` directory creation and canonicalization
    /// never stall the Tokio async executor).
    async fn build_backend(
        &self,
        strategy_id: i64,
        driver: StorageDriver,
        config: &StorageDriverConfig,
    ) -> Result<Arc<dyn StorageBackend>, CoreError> {
        let config_owned = config.clone();
        let options = self.options.clone();
        let backend = tokio::task::spawn_blocking(move || {
            OpenDalBackend::from_config(strategy_id, driver, &config_owned, options)
        })
        .await
        .map_err(|e| CoreError::Internal(format!("storage backend builder task failed: {e}")))??;
        Ok(Arc::new(backend))
    }

    /// Constructs and atomically inserts or replaces the backend for `strategy_id`.
    pub async fn upsert_strategy(
        &self,
        strategy_id: i64,
        driver: StorageDriver,
        config: &StorageDriverConfig,
    ) -> Result<Arc<dyn StorageBackend>, CoreError> {
        let backend = self.build_backend(strategy_id, driver, config).await?;
        self.backends.rcu(|current| {
            let mut next = (**current).clone();
            next.insert(strategy_id, backend.clone());
            next
        });
        tracing::info!(
            strategy_id,
            driver = driver.as_str(),
            "storage strategy registered"
        );
        Ok(backend)
    }

    /// Atomically replaces the entire registry contents from an explicit slice of entries.
    ///
    /// All enabled entries are validated and built before swapping; if any fails, the previous
    /// registry snapshot remains intact.
    pub async fn reload_all_entries(&self, entries: Vec<StrategyEntry>) -> Result<usize, CoreError> {
        let mut next: HashMap<i64, Arc<dyn StorageBackend>> = HashMap::new();
        for entry in entries {
            if !entry.is_enabled {
                continue;
            }
            let backend = self
                .build_backend(entry.strategy_id, entry.driver, &entry.config)
                .await?;
            next.insert(entry.strategy_id, backend);
        }
        let count = next.len();
        self.backends.store(Arc::new(next));
        tracing::info!(count, "storage registry reloaded");
        Ok(count)
    }

    /// Fetches all enabled strategies from the injected [`StrategyConfigLoader`] and atomically
    /// replaces the active backend map.
    pub async fn reload_all(&self) -> Result<usize, CoreError> {
        let loader = self.loader.as_ref().ok_or_else(|| {
            CoreError::Config("storage registry has no StrategyConfigLoader configured".to_string())
        })?;
        let entries = loader.load_all_enabled().await?;
        self.reload_all_entries(entries).await
    }

    /// Returns the active backend for `strategy_id` (convenience wrapper for [`StorageRegistry::get`]).
    pub fn get(&self, strategy_id: i64) -> Option<Arc<dyn StorageBackend>> {
        self.backends.load().get(&strategy_id).cloned()
    }

    /// Removes `strategy_id` atomically if present (convenience wrapper for [`StorageRegistry::remove_strategy`]).
    pub fn remove_strategy(&self, strategy_id: i64) {
        self.backends.rcu(|current| {
            let mut next = (**current).clone();
            next.remove(&strategy_id);
            next
        });
    }

    /// Returns sorted IDs of all currently registered backends.
    pub fn list_ids(&self) -> Vec<i64> {
        let mut ids: Vec<i64> = self.backends.load().keys().copied().collect();
        ids.sort_unstable();
        ids
    }
}

#[async_trait]
impl StorageRegistry for OpenDalStorageRegistry {
    fn get(&self, strategy_id: i64) -> Option<Arc<dyn StorageBackend>> {
        OpenDalStorageRegistry::get(self, strategy_id)
    }

    fn list_ids(&self) -> Vec<i64> {
        OpenDalStorageRegistry::list_ids(self)
    }

    async fn reload_strategy(&self, strategy_id: i64) -> Result<(), CoreError> {
        let loader = self.loader.as_ref().ok_or_else(|| {
            CoreError::Config("storage registry has no StrategyConfigLoader configured".to_string())
        })?;
        match loader.load_strategy(strategy_id).await? {
            Some(entry) if entry.is_enabled => {
                let _ = self
                    .upsert_strategy(entry.strategy_id, entry.driver, &entry.config)
                    .await?;
            }
            _ => {
                self.remove_strategy(strategy_id);
                tracing::info!(strategy_id, "storage strategy removed on reload");
            }
        }
        Ok(())
    }

    fn remove_strategy(&self, strategy_id: i64) {
        OpenDalStorageRegistry::remove_strategy(self, strategy_id);
    }

    async fn test_config(
        &self,
        driver: StorageDriver,
        config: &StorageDriverConfig,
    ) -> Result<StorageCapability, CoreError> {
        let backend = self.build_backend(-1, driver, config).await?;
        backend.health_check().await?;
        Ok(backend.capability())
    }
}
