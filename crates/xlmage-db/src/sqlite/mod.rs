//! SQLite database backend (`sqlx 0.9.1`) with per-connection WAL mode and `BEGIN IMMEDIATE` write transactions.

mod repos_auth;
mod repos_media;
mod repos_ops;
mod repos_storage;

use std::str::FromStr;
use std::sync::Arc;

use async_trait::async_trait;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Sqlite, SqlitePool, Transaction};
use xlmage_core::CoreError;
use xlmage_core::repo::{
    AlbumRepo, ApiTokenRepo, AuditLogRepo, Database, ImageRepo, ImageVariantRepo, JobRepo,
    Repositories, RoleGroupRepo, SessionRepo, SettingsRepo, ShareLinkRepo, StorageObjectRepo,
    StorageStrategyRepo, UserRepo,
};

use crate::error::{map_migrate_error, map_sqlx_error};

/// Backend identifier reported by [`Database::backend_name`].
pub const BACKEND_NAME: &str = "sqlite";

static MIGRATOR: sqlx::migrate::Migrator = sqlx::migrate!("../../migrations/sqlite");

/// SQLite-backed implementation of [`Database`].
#[derive(Clone)]
pub struct SqliteDatabase {
    pool: SqlitePool,
    role_groups: Arc<repos_auth::SqliteRoleGroupRepo>,
    users: Arc<repos_auth::SqliteUserRepo>,
    sessions: Arc<repos_auth::SqliteSessionRepo>,
    api_tokens: Arc<repos_auth::SqliteApiTokenRepo>,
    storage_strategies: Arc<repos_storage::SqliteStorageStrategyRepo>,
    storage_objects: Arc<repos_storage::SqliteStorageObjectRepo>,
    image_variants: Arc<repos_storage::SqliteImageVariantRepo>,
    albums: Arc<repos_media::SqliteAlbumRepo>,
    images: Arc<repos_media::SqliteImageRepo>,
    share_links: Arc<repos_media::SqliteShareLinkRepo>,
    jobs: Arc<repos_ops::SqliteJobRepo>,
    audit_logs: Arc<repos_ops::SqliteAuditLogRepo>,
    settings: Arc<repos_ops::SqliteSettingsRepo>,
}

impl SqliteDatabase {
    /// Connects to a SQLite database URL and enforces WAL, synchronous=NORMAL, foreign_keys=ON,
    /// and busy_timeout=5000 on every connection via `after_connect`.
    pub async fn connect(url: &str, max_connections: u32) -> Result<Self, CoreError> {
        let options = SqliteConnectOptions::from_str(url).map_err(|e| {
            CoreError::Config(format!("invalid sqlite database URL: {e}"))
        })?;

        let pool = SqlitePoolOptions::new()
            .max_connections(max_connections.max(1))
            .after_connect(|conn, _meta| {
                Box::pin(async move {
                    // busy_timeout MUST run first so concurrent connects wait instead of
                    // hitting SQLITE_BUSY when switching journal_mode to WAL.
                    sqlx::query("PRAGMA busy_timeout = 5000;")
                        .execute(&mut *conn)
                        .await?;
                    sqlx::query("PRAGMA foreign_keys = ON;")
                        .execute(&mut *conn)
                        .await?;
                    sqlx::query("PRAGMA journal_mode = WAL;")
                        .execute(&mut *conn)
                        .await?;
                    sqlx::query("PRAGMA synchronous = NORMAL;")
                        .execute(&mut *conn)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(options)
            .await
            .map_err(map_sqlx_error)?;

        Ok(Self::from_pool(pool))
    }

    /// Wraps an already-configured [`SqlitePool`].
    pub fn from_pool(pool: SqlitePool) -> Self {
        Self {
            role_groups: Arc::new(repos_auth::SqliteRoleGroupRepo::new(pool.clone())),
            users: Arc::new(repos_auth::SqliteUserRepo::new(pool.clone())),
            sessions: Arc::new(repos_auth::SqliteSessionRepo::new(pool.clone())),
            api_tokens: Arc::new(repos_auth::SqliteApiTokenRepo::new(pool.clone())),
            storage_strategies: Arc::new(repos_storage::SqliteStorageStrategyRepo::new(pool.clone())),
            storage_objects: Arc::new(repos_storage::SqliteStorageObjectRepo::new(pool.clone())),
            image_variants: Arc::new(repos_storage::SqliteImageVariantRepo::new(pool.clone())),
            albums: Arc::new(repos_media::SqliteAlbumRepo::new(pool.clone())),
            images: Arc::new(repos_media::SqliteImageRepo::new(pool.clone())),
            share_links: Arc::new(repos_media::SqliteShareLinkRepo::new(pool.clone())),
            jobs: Arc::new(repos_ops::SqliteJobRepo::new(pool.clone())),
            audit_logs: Arc::new(repos_ops::SqliteAuditLogRepo::new(pool.clone())),
            settings: Arc::new(repos_ops::SqliteSettingsRepo::new(pool.clone())),
            pool,
        }
    }

    /// Returns a reference to the underlying [`SqlitePool`].
    pub fn pool(&self) -> &SqlitePool {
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

pub(crate) async fn begin_immediate(pool: &SqlitePool) -> Result<Transaction<'_, Sqlite>, CoreError> {
    pool.begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(map_sqlx_error)
}

#[async_trait]
impl Database for SqliteDatabase {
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
