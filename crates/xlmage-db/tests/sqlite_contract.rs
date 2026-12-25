#![cfg(feature = "sqlite")]

mod common;

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use xlmage_core::config::DatabaseConfig;
use xlmage_core::model::{
    JobPayload, NewImageVariant, NewJob, NewStorageObject, NewStorageStrategy,
};
use xlmage_core::repo::Database;
use xlmage_db::{DatabaseHandle, connect_from_config};
use xlmage_shared::{JobState, KeyTemplate, StorageDriver, VariantKey};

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

#[tokio::test]
async fn sqlite_variant_upsert_batch_returning_replaced_is_atomic() {
    let temp = TempSqliteFile::new("variant_batch");
    let cfg = DatabaseConfig {
        url: temp.url(),
        max_connections: 4,
    };
    let handle = connect_from_config(&cfg).await.expect("connect sqlite");
    handle.migrate().await.expect("migrate");
    let db: Arc<dyn Database> = Arc::new(handle.clone());
    let now = 1_797_600_000_000_i64;

    let strat = db
        .storage_strategies()
        .create(NewStorageStrategy {
            name: "batch-local".to_string(),
            driver: StorageDriver::Local,
            config_enc: vec![1; 16],
            key_version: 1,
            public_url_base: None,
            url_query_suffix: None,
            key_template: KeyTemplate::default(),
            is_enabled: true,
            is_default: true,
            now_ms: now,
        })
        .await
        .expect("strategy");
    let obj = db
        .storage_objects()
        .create(NewStorageObject {
            owner_id: None,
            strategy_id: strat.id,
            object_key: "orig/a.png".to_string(),
            blake3: "b".repeat(64),
            sha256: "s".repeat(64),
            size_bytes: 100,
            mime: "image/png".to_string(),
            width: Some(100),
            height: Some(100),
            is_animated: false,
            now_ms: now,
        })
        .await
        .expect("object");

    // Empty batch is a no-op.
    let (empty_p, empty_r) = db
        .image_variants()
        .upsert_batch_returning_replaced(Vec::new())
        .await
        .expect("empty batch");
    assert!(empty_p.is_empty());
    assert!(empty_r.is_empty());

    // Initial insert returns no replaced keys.
    let (p1, r1) = db
        .image_variants()
        .upsert_batch_returning_replaced(vec![
            NewImageVariant {
                object_id: obj.id,
                variant_key: VariantKey::Thumb,
                object_key: "v/thumb-1.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 40,
                height: 40,
                size_bytes: 10,
                now_ms: now,
            },
            NewImageVariant {
                object_id: obj.id,
                variant_key: VariantKey::Medium,
                object_key: "v/medium-1.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 80,
                height: 80,
                size_bytes: 20,
                now_ms: now,
            },
        ])
        .await
        .expect("initial batch");
    assert_eq!(p1.len(), 2);
    assert!(r1.is_empty());

    // Overwrite thumb with new key and medium with same key -> only old thumb returned.
    let (p2, r2) = db
        .image_variants()
        .upsert_batch_returning_replaced(vec![
            NewImageVariant {
                object_id: obj.id,
                variant_key: VariantKey::Thumb,
                object_key: "v/thumb-2.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 40,
                height: 40,
                size_bytes: 11,
                now_ms: now + 1,
            },
            NewImageVariant {
                object_id: obj.id,
                variant_key: VariantKey::Medium,
                object_key: "v/medium-1.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 80,
                height: 80,
                size_bytes: 21,
                now_ms: now + 1,
            },
        ])
        .await
        .expect("overwrite batch");
    assert_eq!(p2.len(), 2);
    assert_eq!(r2, vec!["v/thumb-1.webp".to_string()]);

    // Atomicity: FK failure on second entry rolls back first update.
    let err = db
        .image_variants()
        .upsert_batch_returning_replaced(vec![
            NewImageVariant {
                object_id: obj.id,
                variant_key: VariantKey::Thumb,
                object_key: "v/thumb-rolled-back.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 40,
                height: 40,
                size_bytes: 12,
                now_ms: now + 2,
            },
            NewImageVariant {
                object_id: 999_999,
                variant_key: VariantKey::Medium,
                object_key: "v/bad.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 80,
                height: 80,
                size_bytes: 22,
                now_ms: now + 2,
            },
        ])
        .await;
    assert!(err.is_err(), "expected FK error on invalid object_id");
    let thumb = db
        .image_variants()
        .find_by_object_and_key(obj.id, VariantKey::Thumb)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(thumb.object_key, "v/thumb-2.webp");

    // Swapping keys across rows excludes both keys because both remain active.
    let (_, r3) = db
        .image_variants()
        .upsert_batch_returning_replaced(vec![
            NewImageVariant {
                object_id: obj.id,
                variant_key: VariantKey::Thumb,
                object_key: "v/medium-1.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 40,
                height: 40,
                size_bytes: 13,
                now_ms: now + 3,
            },
            NewImageVariant {
                object_id: obj.id,
                variant_key: VariantKey::Medium,
                object_key: "v/thumb-2.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 80,
                height: 80,
                size_bytes: 23,
                now_ms: now + 3,
            },
        ])
        .await
        .expect("swap batch");
    assert!(r3.is_empty());

    handle.close().await;
}

#[tokio::test]
async fn sqlite_job_renew_lease_checks_owner_and_running_state() {
    let temp = TempSqliteFile::new("job_renew_lease");
    let cfg = DatabaseConfig {
        url: temp.url(),
        max_connections: 4,
    };
    let handle = connect_from_config(&cfg).await.expect("connect sqlite");
    handle.migrate().await.expect("migrate");
    let db: Arc<dyn Database> = Arc::new(handle.clone());
    let now = 1_797_600_000_000_i64;

    let queued = db
        .jobs()
        .enqueue(NewJob::from_payload(
            &JobPayload::GenerateVariants { object_id: 1 },
            3,
            now,
            now,
        ))
        .await
        .expect("enqueue");

    // Queued job cannot be renewed.
    assert!(!db.jobs().renew_lease(queued.id, "w-a", now + 100, 5_000).await.unwrap());
    // Nonexistent job returns false.
    assert!(!db.jobs().renew_lease(999_999, "w-a", now + 100, 5_000).await.unwrap());

    let claimed = db
        .jobs()
        .claim_next_jobs("w-a", 1, 5_000, now)
        .await
        .expect("claim");
    let job = &claimed[0];
    assert_eq!(job.locked_until, Some(now + 5_000));

    // Wrong worker cannot renew and does not modify locked_until.
    assert!(!db.jobs().renew_lease(job.id, "w-b", now + 2_000, 10_000).await.unwrap());
    assert_eq!(
        db.jobs().find_by_id(job.id).await.unwrap().unwrap().locked_until,
        Some(now + 5_000)
    );

    // Owning worker renews and extends locked_until + updated_at.
    assert!(db.jobs().renew_lease(job.id, "w-a", now + 2_000, 10_000).await.unwrap());
    let renewed = db.jobs().find_by_id(job.id).await.unwrap().unwrap();
    assert_eq!(renewed.state, JobState::Running);
    assert_eq!(renewed.locked_until, Some(now + 12_000));
    assert_eq!(renewed.updated_at, now + 2_000);

    // After completion, renew_lease returns false.
    assert!(db.jobs().complete(job.id, "w-a", now + 3_000).await.unwrap());
    assert!(!db.jobs().renew_lease(job.id, "w-a", now + 4_000, 10_000).await.unwrap());

    handle.close().await;
}
