#![cfg(feature = "sqlite")]

mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use xlmage_core::config::DatabaseConfig;
use xlmage_core::repo::Database;
use xlmage_db::{DatabaseHandle, connect_from_config};

struct TempSqliteFile {
    path: PathBuf,
}

impl TempSqliteFile {
    fn new(prefix: &str) -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "xlmage_db_test_{prefix}_{}_{nanos}.db",
            std::process::id()
        ));
        Self { path }
    }

    fn url(&self) -> String {
        format!("sqlite://{}?mode=rwc", self.path.display())
    }
}

impl Drop for TempSqliteFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
        let _ = fs::remove_file(format!("{}-wal", self.path.display()));
        let _ = fs::remove_file(format!("{}-shm", self.path.display()));
    }
}

#[tokio::test]
async fn sqlite_wal_pragmas_and_full_contract_suite() {
    let temp = TempSqliteFile::new("wal_contract");
    let cfg = DatabaseConfig {
        url: temp.url(),
        max_connections: 4,
    };

    let handle = connect_from_config(&cfg).await.expect("connect sqlite");
    assert_eq!(handle.backend_name(), "sqlite");
    handle.health_check().await.expect("health_check");

    // Verify per-connection PRAGMAs really took effect (including WAL mode on disk file).
    let (write_pool, read_pool) = match &handle {
        DatabaseHandle::Sqlite(db) => (db.pool().clone(), db.read_pool().clone()),
        #[allow(unreachable_patterns)]
        _ => panic!("expected sqlite handle"),
    };
    let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode;")
        .fetch_one(&write_pool)
        .await
        .expect("query journal_mode");
    assert_eq!(journal_mode.to_ascii_lowercase(), "wal");

    let fk: i64 = sqlx::query_scalar("PRAGMA foreign_keys;")
        .fetch_one(&write_pool)
        .await
        .expect("query foreign_keys");
    assert_eq!(fk, 1);

    let sync_mode: i64 = sqlx::query_scalar("PRAGMA synchronous;")
        .fetch_one(&write_pool)
        .await
        .expect("query synchronous");
    assert_eq!(sync_mode, 1, "expected PRAGMA synchronous = NORMAL (1)");

    let busy_timeout: i64 = sqlx::query_scalar("PRAGMA busy_timeout;")
        .fetch_one(&write_pool)
        .await
        .expect("query busy_timeout");
    assert_eq!(busy_timeout, 5000);

    let query_only: i64 = sqlx::query_scalar("PRAGMA query_only;")
        .fetch_one(&read_pool)
        .await
        .expect("query read_pool query_only");
    assert_eq!(query_only, 1, "read_pool must enforce query_only = ON");

    // Run full dialect-agnostic repository contract suite.
    let db: Arc<dyn Database> = Arc::new(handle.clone());
    common::run_full_contract_suite(db).await;

    // Repositories bundle works cleanly.
    let repos = handle.repositories();
    assert!(repos.role_groups.find_guest().await.unwrap().is_some());

    // WAL remains active after migrations, and read_pool reads succeed while a write tx holds BEGIN IMMEDIATE.
    let journal_mode_after: String = sqlx::query_scalar("PRAGMA journal_mode;")
        .fetch_one(&write_pool)
        .await
        .expect("query journal_mode after migrate");
    assert_eq!(journal_mode_after.to_ascii_lowercase(), "wal");

    let write_tx = write_pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .expect("hold immediate write lock");
    let concurrent_guest = repos
        .role_groups
        .find_guest()
        .await
        .expect("read_pool must not block behind write_tx");
    assert!(concurrent_guest.is_some());
    write_tx.rollback().await.expect("rollback write tx");

    handle.close().await;
}

#[tokio::test]
async fn connect_from_config_rejects_unknown_scheme() {
    let cfg = DatabaseConfig {
        url: "mysql://user:pass@localhost/xlmage".to_string(),
        max_connections: 2,
    };
    let err = match connect_from_config(&cfg).await {
        Ok(_) => panic!("mysql scheme must be rejected in MVP"),
        Err(e) => e,
    };
    assert!(matches!(err, xlmage_core::CoreError::Config(_)));
}
