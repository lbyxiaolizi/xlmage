//! Database repository implementations (`sqlx 0.9.1`).
//!
//! MVP enables `sqlite` and `postgres` independently or together.
//! `[V1]` `mysql` feature is intentionally not enabled in MVP.

pub use xlmage_core;
pub use xlmage_shared;

#[cfg(any(feature = "sqlite", feature = "postgres"))]
mod error;
#[cfg(any(feature = "sqlite", feature = "postgres"))]
mod row;

#[cfg(feature = "sqlite")]
pub mod sqlite;

#[cfg(feature = "postgres")]
pub mod postgres;

use async_trait::async_trait;
use xlmage_core::config::DatabaseConfig;
use xlmage_core::error::CoreError;
use xlmage_core::repo::{
    AlbumRepo, ApiTokenRepo, AuditLogRepo, Database, ImageRepo, ImageVariantRepo, JobRepo,
    Repositories, RoleGroupRepo, SessionRepo, SettingsRepo, ShareLinkRepo, StorageObjectRepo,
    StorageStrategyRepo, UserRepo,
};

/// Unified handle wrapping the compiled-in database backend.
#[derive(Clone)]
pub enum DatabaseHandle {
    #[cfg(feature = "sqlite")]
    Sqlite(sqlite::SqliteDatabase),
    #[cfg(feature = "postgres")]
    Postgres(postgres::PostgresDatabase),
}

impl DatabaseHandle {
    /// Executes `SELECT 1` against the active database pool.
    pub async fn health_check(&self) -> Result<(), CoreError> {
        self.ping().await
    }

    /// Constructs an `Arc`-injected [`Repositories`] bundle backed by this database handle.
    pub fn repositories(&self) -> Repositories {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.repositories(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.repositories(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    /// Gracefully closes the underlying connection pool.
    pub async fn close(&self) {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.close().await,
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.close().await,
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }
}

#[async_trait]
impl Database for DatabaseHandle {
    fn backend_name(&self) -> &'static str {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.backend_name(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.backend_name(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    async fn ping(&self) -> Result<(), CoreError> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.ping().await,
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.ping().await,
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    async fn migrate(&self) -> Result<(), CoreError> {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.migrate().await,
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.migrate().await,
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    fn role_groups(&self) -> &dyn RoleGroupRepo {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.role_groups(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.role_groups(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    fn users(&self) -> &dyn UserRepo {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.users(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.users(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    fn sessions(&self) -> &dyn SessionRepo {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.sessions(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.sessions(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    fn api_tokens(&self) -> &dyn ApiTokenRepo {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.api_tokens(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.api_tokens(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    fn storage_strategies(&self) -> &dyn StorageStrategyRepo {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.storage_strategies(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.storage_strategies(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    fn storage_objects(&self) -> &dyn StorageObjectRepo {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.storage_objects(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.storage_objects(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    fn image_variants(&self) -> &dyn ImageVariantRepo {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.image_variants(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.image_variants(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    fn albums(&self) -> &dyn AlbumRepo {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.albums(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.albums(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    fn images(&self) -> &dyn ImageRepo {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.images(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.images(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    fn share_links(&self) -> &dyn ShareLinkRepo {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.share_links(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.share_links(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    fn jobs(&self) -> &dyn JobRepo {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.jobs(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.jobs(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    fn audit_logs(&self) -> &dyn AuditLogRepo {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.audit_logs(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.audit_logs(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }

    fn settings(&self) -> &dyn SettingsRepo {
        match self {
            #[cfg(feature = "sqlite")]
            Self::Sqlite(db) => db.settings(),
            #[cfg(feature = "postgres")]
            Self::Postgres(db) => db.settings(),
            #[cfg(not(any(feature = "sqlite", feature = "postgres")))]
            _ => unreachable!("no database backend feature enabled"),
        }
    }
}

/// Connects to SQLite with per-connection WAL/foreign_keys/busy_timeout PRAGMAs.
#[cfg(feature = "sqlite")]
pub async fn connect_sqlite(url: &str, max_connections: u32) -> Result<DatabaseHandle, CoreError> {
    let db = sqlite::SqliteDatabase::connect(url, max_connections).await?;
    Ok(DatabaseHandle::Sqlite(db))
}

/// Connects to PostgreSQL.
#[cfg(feature = "postgres")]
pub async fn connect_postgres(url: &str, max_connections: u32) -> Result<DatabaseHandle, CoreError> {
    let db = postgres::PostgresDatabase::connect(url, max_connections).await?;
    Ok(DatabaseHandle::Postgres(db))
}

/// Dispatches to the appropriate compiled-in backend based on `config.url` scheme.
pub async fn connect_from_config(config: &DatabaseConfig) -> Result<DatabaseHandle, CoreError> {
    let url = config.url.trim();
    if url.starts_with("sqlite:") {
        #[cfg(feature = "sqlite")]
        {
            return connect_sqlite(url, config.max_connections).await;
        }
        #[cfg(not(feature = "sqlite"))]
        {
            return Err(CoreError::Config(
                "sqlite database URL configured, but 'sqlite' feature is not enabled".to_string(),
            ));
        }
    }

    if url.starts_with("postgres://") || url.starts_with("postgresql://") {
        #[cfg(feature = "postgres")]
        {
            return connect_postgres(url, config.max_connections).await;
        }
        #[cfg(not(feature = "postgres"))]
        {
            return Err(CoreError::Config(
                "postgres database URL configured, but 'postgres' feature is not enabled"
                    .to_string(),
            ));
        }
    }

    Err(CoreError::Config(
        "unsupported database URL scheme; expected sqlite:, postgres://, or postgresql://"
            .to_string(),
    ))
}

/// Returns enabled database backend names compiled into this build.
pub fn enabled_backends() -> Vec<&'static str> {
    vec![
        #[cfg(feature = "sqlite")]
        sqlite::BACKEND_NAME,
        #[cfg(feature = "postgres")]
        postgres::BACKEND_NAME,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compiled_backends_accessible() {
        let backends = enabled_backends();
        #[cfg(feature = "sqlite")]
        assert!(backends.contains(&"sqlite"));
        #[cfg(feature = "postgres")]
        assert!(backends.contains(&"postgres"));
    }

    #[cfg(any(feature = "sqlite", feature = "postgres"))]
    #[test]
    fn escape_like_handles_wildcards_and_escape_char() {
        assert_eq!(row::escape_like_pattern("a_b%c\\d"), "%a\\_b\\%c\\\\d%");
    }
}
