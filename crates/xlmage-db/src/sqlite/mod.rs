//! SQLite database backend (`sqlx 0.9.1`) with per-connection WAL mode and `BEGIN IMMEDIATE` write transactions.

mod repos_auth;
mod repos_media;
mod repos_ops;
mod repos_storage;

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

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

/// SQLite-backed implementation of [`Database`] with separated write (`max_connections=1`)
/// and concurrent read-only (`mode=ro`, `query_only=ON`) connection pools for file DBs.
#[derive(Clone)]
pub struct SqliteDatabase {
    read_pool: SqlitePool,
    write_pool: SqlitePool,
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
    /// Connects to a SQLite database URL, configuring separate writer (`max_connections=1`,
    /// WAL, synchronous=NORMAL, foreign_keys=ON, busy_timeout=5000, memory temp/cache/mmap)
    /// and reader (`read_only`, `query_only=ON`) pools for file-backed databases.
    pub async fn connect(url: &str, max_connections: u32) -> Result<Self, CoreError> {
        let options = SqliteConnectOptions::from_str(url).map_err(|e| {
            CoreError::Config(format!("invalid sqlite database URL: {e}"))
        })?;
        let is_memory = url.contains(":memory:") || url.contains("mode=memory");
        let write_conns = if is_memory { max_connections.max(1) } else { 1 };

        let write_pool = SqlitePoolOptions::new()
            .max_connections(write_conns)
            .acquire_timeout(Duration::from_secs(15))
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
                    sqlx::query("PRAGMA temp_store = MEMORY;")
                        .execute(&mut *conn)
                        .await?;
                    sqlx::query("PRAGMA cache_size = -32000;")
                        .execute(&mut *conn)
                        .await?;
                    sqlx::query("PRAGMA mmap_size = 268435456;")
                        .execute(&mut *conn)
                        .await?;
                    sqlx::query("PRAGMA journal_size_limit = 67108864;")
                        .execute(&mut *conn)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(options.clone())
            .await
            .map_err(map_sqlx_error)?;

        let read_pool = if is_memory {
            write_pool.clone()
        } else {
            let read_opts = options.read_only(true).create_if_missing(false);
            SqlitePoolOptions::new()
                .max_connections(max_connections.max(4))
                .acquire_timeout(Duration::from_secs(10))
                .after_connect(|conn, _meta| {
                    Box::pin(async move {
                        sqlx::query("PRAGMA busy_timeout = 5000;")
                            .execute(&mut *conn)
                            .await?;
                        sqlx::query("PRAGMA query_only = ON;")
                            .execute(&mut *conn)
                            .await?;
                        sqlx::query("PRAGMA temp_store = MEMORY;")
                            .execute(&mut *conn)
                            .await?;
                        sqlx::query("PRAGMA cache_size = -16000;")
                            .execute(&mut *conn)
                            .await?;
                        sqlx::query("PRAGMA mmap_size = 268435456;")
                            .execute(&mut *conn)
                            .await?;
                        Ok(())
                    })
                })
                .connect_with(read_opts)
                .await
                .map_err(map_sqlx_error)?
        };

        Ok(Self::from_pools(read_pool, write_pool))
    }

    /// Wraps already-configured read and write [`SqlitePool`]s.
    pub fn from_pools(read_pool: SqlitePool, write_pool: SqlitePool) -> Self {
        Self {
            role_groups: Arc::new(repos_auth::SqliteRoleGroupRepo::new(read_pool.clone(), write_pool.clone())),
            users: Arc::new(repos_auth::SqliteUserRepo::new(read_pool.clone(), write_pool.clone())),
            sessions: Arc::new(repos_auth::SqliteSessionRepo::new(read_pool.clone(), write_pool.clone())),
            api_tokens: Arc::new(repos_auth::SqliteApiTokenRepo::new(read_pool.clone(), write_pool.clone())),
            storage_strategies: Arc::new(repos_storage::SqliteStorageStrategyRepo::new(read_pool.clone(), write_pool.clone())),
            storage_objects: Arc::new(repos_storage::SqliteStorageObjectRepo::new(read_pool.clone(), write_pool.clone())),
            image_variants: Arc::new(repos_storage::SqliteImageVariantRepo::new(read_pool.clone(), write_pool.clone())),
            albums: Arc::new(repos_media::SqliteAlbumRepo::new(read_pool.clone(), write_pool.clone())),
            images: Arc::new(repos_media::SqliteImageRepo::new(read_pool.clone(), write_pool.clone())),
            share_links: Arc::new(repos_media::SqliteShareLinkRepo::new(read_pool.clone(), write_pool.clone())),
            jobs: Arc::new(repos_ops::SqliteJobRepo::new(read_pool.clone(), write_pool.clone())),
            audit_logs: Arc::new(repos_ops::SqliteAuditLogRepo::new(read_pool.clone(), write_pool.clone())),
            settings: Arc::new(repos_ops::SqliteSettingsRepo::new(read_pool.clone(), write_pool.clone())),
            read_pool,
            write_pool,
        }
    }

    /// Wraps an already-configured [`SqlitePool`] for both reads and writes.
    pub fn from_pool(pool: SqlitePool) -> Self {
        Self::from_pools(pool.clone(), pool)
    }

    /// Returns a reference to the underlying writer [`SqlitePool`].
    pub fn pool(&self) -> &SqlitePool {
        &self.write_pool
    }

    /// Returns a reference to the underlying reader [`SqlitePool`].
    pub fn read_pool(&self) -> &SqlitePool {
        &self.read_pool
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

    /// Gracefully closes both read and write connection pools.
    pub async fn close(&self) {
        self.read_pool.close().await;
        self.write_pool.close().await;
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
            .fetch_one(&self.read_pool)
            .await
            .map_err(map_sqlx_error)?;
        Ok(())
    }

    async fn migrate(&self) -> Result<(), CoreError> {
        MIGRATOR.run(&self.write_pool).await.map_err(map_migrate_error)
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
