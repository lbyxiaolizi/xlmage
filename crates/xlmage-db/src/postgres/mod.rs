//! PostgreSQL database backend (`sqlx 0.9.1`) with `FOR UPDATE SKIP LOCKED` job claiming.

mod repos_auth;
mod repos_media;
mod repos_ops;
mod repos_storage;

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use sqlx::PgPool;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use xlmage_core::CoreError;
use xlmage_core::repo::{
    AlbumRepo, ApiTokenRepo, AuditLogRepo, Database, ImageRepo, ImageVariantRepo, JobRepo,
    Repositories, RoleGroupRepo, SessionRepo, SettingsRepo, ShareLinkRepo, StorageObjectRepo,
    StorageStrategyRepo, UserRepo,
};

use crate::error::{map_migrate_error, map_sqlx_error};

/// Backend identifier reported by [`Database::backend_name`].
pub const BACKEND_NAME: &str = "postgres";

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations/postgres");

/// PostgreSQL-backed implementation of [`Database`].
#[derive(Clone)]
pub struct PostgresDatabase {
    pool: PgPool,
    role_groups: Arc<repos_auth::PgRoleGroupRepo>,
    users: Arc<repos_auth::PgUserRepo>,
    sessions: Arc<repos_auth::PgSessionRepo>,
    api_tokens: Arc<repos_auth::PgApiTokenRepo>,
    storage_strategies: Arc<repos_storage::PgStorageStrategyRepo>,
    storage_objects: Arc<repos_storage::PgStorageObjectRepo>,
    image_variants: Arc<repos_storage::PgImageVariantRepo>,
    albums: Arc<repos_media::PgAlbumRepo>,
    images: Arc<repos_media::PgImageRepo>,
    share_links: Arc<repos_media::PgShareLinkRepo>,
    jobs: Arc<repos_ops::PgJobRepo>,
    audit_logs: Arc<repos_ops::PgAuditLogRepo>,
    settings: Arc<repos_ops::PgSettingsRepo>,
}

impl PostgresDatabase {
    /// Connects to a PostgreSQL database URL.
    pub async fn connect(url: &str, max_connections: u32) -> Result<Self, CoreError> {
        let options = PgConnectOptions::from_str(url).map_err(|e| {
            CoreError::Config(format!("invalid postgres database URL: {e}"))
        })?;

        let pool = PgPoolOptions::new()
            .max_connections(max_connections.max(1))
            .acquire_timeout(Duration::from_secs(10))
            .idle_timeout(Duration::from_secs(300))
            .max_lifetime(Duration::from_secs(1800))
            .connect_with(options)
            .await
            .map_err(map_sqlx_error)?;

        Ok(Self::from_pool(pool))
    }

    /// Wraps an already-configured [`PgPool`].
    pub fn from_pool(pool: PgPool) -> Self {
        Self {
            role_groups: Arc::new(repos_auth::PgRoleGroupRepo::new(pool.clone())),
            users: Arc::new(repos_auth::PgUserRepo::new(pool.clone())),
            sessions: Arc::new(repos_auth::PgSessionRepo::new(pool.clone())),
            api_tokens: Arc::new(repos_auth::PgApiTokenRepo::new(pool.clone())),
            storage_strategies: Arc::new(repos_storage::PgStorageStrategyRepo::new(pool.clone())),
            storage_objects: Arc::new(repos_storage::PgStorageObjectRepo::new(pool.clone())),
            image_variants: Arc::new(repos_storage::PgImageVariantRepo::new(pool.clone())),
            albums: Arc::new(repos_media::PgAlbumRepo::new(pool.clone())),
            images: Arc::new(repos_media::PgImageRepo::new(pool.clone())),
            share_links: Arc::new(repos_media::PgShareLinkRepo::new(pool.clone())),
            jobs: Arc::new(repos_ops::PgJobRepo::new(pool.clone())),
            audit_logs: Arc::new(repos_ops::PgAuditLogRepo::new(pool.clone())),
            settings: Arc::new(repos_ops::PgSettingsRepo::new(pool.clone())),
            pool,
        }
    }

    /// Returns a reference to the underlying [`PgPool`].
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }

    /// Returns an `Arc`-injected [`Repositories`] bundle.
    pub fn repositories(&self) -> Repositories {
        Repositories {
            role_groups: self.role_groups.clone(),
            users: self.users.clone(),
            sessions: self.sessions.clone(),
            api_tokens: self.api_tokens.clone(),
            storage_strategies: self.storage_strategies.clone(),
            storage_objects: self.storage_objects.clone(),
            image_variants: self.image_variants.clone(),
            albums: self.albums.clone(),
            images: self.images.clone(),
            share_links: self.share_links.clone(),
            jobs: self.jobs.clone(),
            audit_logs: self.audit_logs.clone(),
            settings: self.settings.clone(),
        }
    }

    /// Gracefully closes the connection pool.
    pub async fn close(&self) {
        self.pool.close().await;
    }
}

#[async_trait]
impl Database for PostgresDatabase {
    fn backend_name(&self) -> &'static str {
        BACKEND_NAME
    }

    async fn ping(&self) -> Result<(), CoreError> {
        let _: i32 = sqlx::query_scalar("SELECT 1")
            .fetch_one(&self.pool)
            .await
            .map_err(map_sqlx_error)?;
        Ok(())
    }

    async fn migrate(&self) -> Result<(), CoreError> {
        MIGRATOR.run(&self.pool).await.map_err(map_migrate_error)
    }

    fn role_groups(&self) -> &dyn RoleGroupRepo {
        self.role_groups.as_ref()
    }

    fn users(&self) -> &dyn UserRepo {
        self.users.as_ref()
    }

    fn sessions(&self) -> &dyn SessionRepo {
        self.sessions.as_ref()
    }

    fn api_tokens(&self) -> &dyn ApiTokenRepo {
        self.api_tokens.as_ref()
    }

    fn storage_strategies(&self) -> &dyn StorageStrategyRepo {
        self.storage_strategies.as_ref()
    }

    fn storage_objects(&self) -> &dyn StorageObjectRepo {
        self.storage_objects.as_ref()
    }

    fn image_variants(&self) -> &dyn ImageVariantRepo {
        self.image_variants.as_ref()
    }

    fn albums(&self) -> &dyn AlbumRepo {
        self.albums.as_ref()
    }

    fn images(&self) -> &dyn ImageRepo {
        self.images.as_ref()
    }

    fn share_links(&self) -> &dyn ShareLinkRepo {
        self.share_links.as_ref()
    }

    fn jobs(&self) -> &dyn JobRepo {
        self.jobs.as_ref()
    }

    fn audit_logs(&self) -> &dyn AuditLogRepo {
        self.audit_logs.as_ref()
    }

    fn settings(&self) -> &dyn SettingsRepo {
        self.settings.as_ref()
    }
}
