#![cfg(feature = "postgres")]

mod common;

use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use xlmage_core::config::DatabaseConfig;
use xlmage_core::model::{
    JobPayload, NewImageVariant, NewJob, NewStorageObject, NewStorageStrategy,
};
use xlmage_core::repo::Database;
use xlmage_db::{connect_from_config, connect_postgres};
use xlmage_shared::{JobState, KeyTemplate, StorageDriver, VariantKey};

struct EphemeralPgContainer {
    name: String,
    url: String,
}

impl EphemeralPgContainer {
    fn start() -> Self {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let name = format!("xlmage-db-pg-test-{}-{nanos}", std::process::id());
        let password = "xlmage_test_password";

        let run_out = Command::new("docker")
            .args([
                "run",
                "--rm",
                "-d",
                "--name",
                &name,
                "-e",
                &format!("POSTGRES_PASSWORD={password}"),
                "-e",
                "POSTGRES_DB=xlmage_test",
                "-p",
                "127.0.0.1::5432",
                "postgres:17-alpine",
            ])
            .output()
            .expect("spawn docker run postgres:17-alpine");

        assert!(
            run_out.status.success(),
            "docker run failed: {}",
            String::from_utf8_lossy(&run_out.stderr)
        );

        let port_out = Command::new("docker")
            .args(["port", &name, "5432/tcp"])
            .output()
            .expect("query docker port");
        assert!(
            port_out.status.success(),
            "docker port failed: {}",
            String::from_utf8_lossy(&port_out.stderr)
        );
        let binding = String::from_utf8_lossy(&port_out.stdout);
        let addr = binding
            .lines()
            .next()
            .expect("docker port line")
            .trim();
        let url = format!("postgres://postgres:{password}@{addr}/xlmage_test");
        Self { name, url }
    }
}

impl Drop for EphemeralPgContainer {
    fn drop(&mut self) {
        let _ = Command::new("docker")
            .args(["rm", "-f", &self.name])
            .output();
    }
}

#[tokio::test]
async fn postgres_full_contract_suite() {
    let (_guard, url) = match std::env::var("XLMAGE_TEST_PG_URL") {
        Ok(env_url) if !env_url.trim().is_empty() => (None, env_url),
        _ => {
            let container = EphemeralPgContainer::start();
            let url = container.url.clone();
            (Some(container), url)
        }
    };

    // Wait for Postgres to accept connections (cold start takes ~1-5s on alpine).
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match connect_postgres(&url, 2).await {
            Ok(db) => {
                if db.health_check().await.is_ok() {
                    db.close().await;
                    break;
                }
                db.close().await;
            }
            Err(err) if Instant::now() < deadline => {
                let _ = err;
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            Err(err) => panic!("postgres failed to become ready within 30s: {err}"),
        }
    }

    let cfg = DatabaseConfig {
        url,
        max_connections: 8,
    };
    let handle = connect_from_config(&cfg).await.expect("connect postgres");
    assert_eq!(handle.backend_name(), "postgres");
    handle.health_check().await.expect("health_check");

    let db: Arc<dyn Database> = Arc::new(handle.clone());
    common::run_full_contract_suite(db.clone()).await;

    let repos = handle.repositories();
    assert!(repos.role_groups.find_guest().await.unwrap().is_some());

    // Verify atomic batch variant upsert returning replaced keys and FK rollback.
    let now = 1_797_600_000_000_i64;
    let strat = db
        .storage_strategies()
        .create(NewStorageStrategy {
            name: "pg-batch-local".to_string(),
            driver: StorageDriver::Local,
            config_enc: vec![1; 16],
            key_version: 1,
            public_url_base: None,
            url_query_suffix: None,
            key_template: KeyTemplate::default(),
            is_enabled: true,
            is_default: false,
            now_ms: now,
        })
        .await
        .expect("strategy");
    let obj = db
        .storage_objects()
        .create(NewStorageObject {
            owner_id: None,
            strategy_id: strat.id,
            object_key: "orig/pg-batch.png".to_string(),
            blake3: "c".repeat(64),
            sha256: "d".repeat(64),
            size_bytes: 100,
            mime: "image/png".to_string(),
            width: Some(100),
            height: Some(100),
            is_animated: false,
            now_ms: now,
        })
        .await
        .expect("object");
    let (_, r1) = db
        .image_variants()
        .upsert_batch_returning_replaced(vec![
            NewImageVariant {
                object_id: obj.id,
                variant_key: VariantKey::Thumb,
                object_key: "v/pg-thumb-1.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 40,
                height: 40,
                size_bytes: 10,
                now_ms: now,
            },
            NewImageVariant {
                object_id: obj.id,
                variant_key: VariantKey::Medium,
                object_key: "v/pg-medium-1.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 80,
                height: 80,
                size_bytes: 20,
                now_ms: now,
            },
        ])
        .await
        .expect("pg initial batch");
    assert!(r1.is_empty());
    let (_, r2) = db
        .image_variants()
        .upsert_batch_returning_replaced(vec![
            NewImageVariant {
                object_id: obj.id,
                variant_key: VariantKey::Thumb,
                object_key: "v/pg-thumb-2.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 40,
                height: 40,
                size_bytes: 11,
                now_ms: now + 1,
            },
            NewImageVariant {
                object_id: obj.id,
                variant_key: VariantKey::Medium,
                object_key: "v/pg-medium-1.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 80,
                height: 80,
                size_bytes: 21,
                now_ms: now + 1,
            },
        ])
        .await
        .expect("pg overwrite batch");
    assert_eq!(r2, vec!["v/pg-thumb-1.webp".to_string()]);
    assert!(
        db.image_variants()
            .upsert_batch_returning_replaced(vec![
                NewImageVariant {
                    object_id: obj.id,
                    variant_key: VariantKey::Thumb,
                    object_key: "v/pg-thumb-rollback.webp".to_string(),
                    mime: "image/webp".to_string(),
                    width: 40,
                    height: 40,
                    size_bytes: 12,
                    now_ms: now + 2,
                },
                NewImageVariant {
                    object_id: 999_999,
                    variant_key: VariantKey::Medium,
                    object_key: "v/pg-bad.webp".to_string(),
                    mime: "image/webp".to_string(),
                    width: 80,
                    height: 80,
                    size_bytes: 22,
                    now_ms: now + 2,
                },
            ])
            .await
            .is_err()
    );
    assert_eq!(
        db.image_variants()
            .find_by_object_and_key(obj.id, VariantKey::Thumb)
            .await
            .unwrap()
            .unwrap()
            .object_key,
        "v/pg-thumb-2.webp"
    );
    let (_, r3) = db
        .image_variants()
        .upsert_batch_returning_replaced(vec![
            NewImageVariant {
                object_id: obj.id,
                variant_key: VariantKey::Thumb,
                object_key: "v/pg-medium-1.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 40,
                height: 40,
                size_bytes: 13,
                now_ms: now + 3,
            },
            NewImageVariant {
                object_id: obj.id,
                variant_key: VariantKey::Medium,
                object_key: "v/pg-thumb-2.webp".to_string(),
                mime: "image/webp".to_string(),
                width: 80,
                height: 80,
                size_bytes: 23,
                now_ms: now + 3,
            },
        ])
        .await
        .expect("pg swap batch");
    assert!(r3.is_empty());

    // Verify job lease renewal extends locked_until for owner and rejects other workers / non-running jobs.
    let queued = db
        .jobs()
        .enqueue(NewJob::from_payload(
            &JobPayload::GenerateVariants { object_id: 42 },
            3,
            now,
            now,
        ))
        .await
        .expect("pg enqueue");
    assert!(!db.jobs().renew_lease(queued.id, "pg-a", now + 100, 5_000).await.unwrap());
    assert!(!db.jobs().renew_lease(999_999, "pg-a", now + 100, 5_000).await.unwrap());

    let claimed = db
        .jobs()
        .claim_next_jobs("pg-a", 1, 5_000, now)
        .await
        .expect("pg claim");
    let job = &claimed[0];
    assert_eq!(job.locked_until, Some(now + 5_000));
    assert!(!db.jobs().renew_lease(job.id, "pg-b", now + 2_000, 10_000).await.unwrap());
    assert_eq!(
        db.jobs().find_by_id(job.id).await.unwrap().unwrap().locked_until,
        Some(now + 5_000)
    );
    assert!(db.jobs().renew_lease(job.id, "pg-a", now + 2_000, 10_000).await.unwrap());
    let renewed = db.jobs().find_by_id(job.id).await.unwrap().unwrap();
    assert_eq!(renewed.state, JobState::Running);
    assert_eq!(renewed.locked_until, Some(now + 12_000));
    assert_eq!(renewed.updated_at, now + 2_000);
    assert!(db.jobs().complete(job.id, "pg-a", now + 3_000).await.unwrap());
    assert!(!db.jobs().renew_lease(job.id, "pg-a", now + 4_000, 10_000).await.unwrap());

    handle.close().await;
}
