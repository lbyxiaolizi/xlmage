//! End-to-end tests verifying the isolated Prometheus `/metrics` listener and real
//! HTTP, gateway cache, rate-limit, and worker job instrumentation.

use std::collections::BTreeMap;
use std::io::Cursor;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::http::StatusCode;
use image::{ImageFormat, Rgba, RgbaImage};
use reqwest::Client;
use reqwest::multipart::{Form, Part};
use serde_json::{Value, json};
use xlmage_core::config::{
    AppConfig, DatabaseConfig, MediaConfig, SecurityConfig, ServerConfig, TelemetryConfig,
    WorkerConfig,
};
use xlmage_core::model::NewJob;
use xlmage_core::now_utc_ms;
use xlmage_core::security::generate_master_key_base64;
use xlmage_server::metrics::{PROMETHEUS_CONTENT_TYPE, global, spawn_metrics_server};
use xlmage_server::{AppState, build_router, init_state, serve, worker};
use xlmage_shared::{JobType, VariantKey};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xlmage-metrics-e2e-{name}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp workspace");
        Self { root }
    }

    fn db_url(&self) -> String {
        format!(
            "sqlite://{}/xlmage.db?mode=rwc",
            self.root.to_str().expect("utf8 path")
        )
    }

    fn temp_dir(&self) -> PathBuf {
        self.root.join("tmp")
    }

    fn storage_root(&self) -> PathBuf {
        self.root.join("storage")
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

fn make_test_png(width: u32, height: u32) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = Rgba([(x % 256) as u8, (y % 256) as u8, 96, 255]);
    }
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png).expect("encode png");
    buf.into_inner()
}

fn parse_metrics(body: &str) -> BTreeMap<String, f64> {
    let mut samples = BTreeMap::new();
    for line in body.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, value_str) = line
            .rsplit_once(' ')
            .unwrap_or_else(|| panic!("invalid metric line: {line}"));
        let value = value_str
            .parse::<f64>()
            .unwrap_or_else(|_| panic!("invalid metric value on line: {line}"));
        samples.insert(name.to_string(), value);
    }
    samples
}

fn metric_delta(before: &BTreeMap<String, f64>, after: &BTreeMap<String, f64>, key: &str) -> i64 {
    let b = *before.get(key).unwrap_or(&0.0);
    let a = *after.get(key).unwrap_or(&0.0);
    (a - b).round() as i64
}

fn assert_valid_prometheus_exposition(body: &str) {
    assert!(body.ends_with('\n'), "exposition must end with newline");

    let expected_families = [
        ("xlmage_http_requests_total", "counter"),
        ("xlmage_http_request_duration_seconds", "histogram"),
        ("xlmage_rate_limit_rejections_total", "counter"),
        ("xlmage_cache_requests_total", "counter"),
        ("xlmage_worker_jobs_total", "counter"),
        ("xlmage_build_info", "gauge"),
    ];

    for (name, kind) in expected_families {
        assert!(
            body.lines().any(|l| l.starts_with(&format!("# HELP {name} "))),
            "missing # HELP line for {name}:\n{body}"
        );
        assert!(
            body.lines().any(|l| l == format!("# TYPE {name} {kind}")),
            "missing # TYPE line for {name} {kind}:\n{body}"
        );
    }

    let samples = parse_metrics(body);
    let bucket_les = [
        "0.001", "0.005", "0.01", "0.025", "0.05", "0.1", "0.25", "0.5", "1", "2.5", "5", "10",
        "+Inf",
    ];
    let mut prev = 0.0;
    for le in bucket_les {
        let key = format!("xlmage_http_request_duration_seconds_bucket{{le=\"{le}\"}}");
        let val = *samples
            .get(&key)
            .unwrap_or_else(|| panic!("missing bucket {key}"));
        assert!(
            val >= prev,
            "histogram bucket {key} ({val}) decreased below previous ({prev})"
        );
        prev = val;
    }

    let count = *samples
        .get("xlmage_http_request_duration_seconds_count")
        .expect("missing histogram count");
    assert_eq!(prev, count, "le=+Inf bucket must equal _count");
    let sum = *samples
        .get("xlmage_http_request_duration_seconds_sum")
        .expect("missing histogram sum");
    assert!(sum >= 0.0, "histogram sum must be non-negative");
}

fn test_config(ws: &TempWorkspace, bind: &str, telemetry: TelemetryConfig) -> AppConfig {
    let master_key = generate_master_key_base64().expect("keygen");
    AppConfig {
        server: ServerConfig {
            bind: bind.to_string(),
            public_base_url: format!("http://{bind}"),
            trusted_proxies: vec!["127.0.0.1/32".to_string()],
            global_max_body_bytes: 10 * 1024 * 1024,
            request_timeout_secs: 30,
            ..ServerConfig::default()
        },
        security: SecurityConfig {
            master_key: Some((*master_key).clone()),
            master_key_file: None,
            allow_registration: false,
            allow_url_fetch: false,
            allow_svg_upload: false,
            secure_cookies: false,
        },
        database: DatabaseConfig {
            url: ws.db_url(),
            max_connections: 4,
        },
        media: MediaConfig {
            temp_dir: ws.temp_dir(),
            decode_concurrency: 2,
            max_image_pixels: 25_000_000,
            thumb_max_px: 120,
            medium_max_px: 300,
        },
        worker: WorkerConfig {
            enabled: false,
            concurrency: 1,
            ttl_sweep_interval_secs: 60,
            delete_grace_period_secs: 0,
        },
        telemetry,
        ..AppConfig::default()
    }
}

async fn scrape_metrics(client: &Client, metrics_url: &str) -> String {
    let resp = client.get(metrics_url).send().await.expect("scrape /metrics");
    assert_eq!(resp.status(), StatusCode::OK);
    let content_type = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .expect("content-type header");
    assert_eq!(content_type, PROMETHEUS_CONTENT_TYPE);
    assert_eq!(
        resp.headers()
            .get(reqwest::header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    resp.text().await.expect("metrics body")
}

async fn setup_admin(client: &Client, state: &AppState, base_url: &str, storage_root: &str) -> String {
    let token = "metrics-e2e-setup-token-0123456789";
    state
        .setup
        .set_explicit_token_for_bootstrap(token, now_utc_ms())
        .await;

    let init = client
        .post(format!("{base_url}/api/v1/setup/init"))
        .json(&json!({
            "setup_token": token,
            "admin_username": "admin",
            "admin_email": "admin@example.com",
            "admin_password": "StrongAdminPassword!1",
            "local_storage_root": storage_root,
            "public_base_url": base_url,
        }))
        .send()
        .await
        .expect("setup init");
    assert_eq!(init.status(), StatusCode::CREATED);

    let login = client
        .post(format!("{base_url}/api/v1/auth/login"))
        .json(&json!({
            "username": "admin",
            "password": "StrongAdminPassword!1",
        }))
        .send()
        .await
        .expect("login");
    assert_eq!(login.status(), StatusCode::OK);
    let cookie = login
        .headers()
        .get(reqwest::header::SET_COOKIE)
        .expect("session cookie")
        .to_str()
        .expect("cookie header utf8")
        .split(';')
        .next()
        .expect("cookie pair")
        .to_string();
    let login_body: Value = login.json().await.expect("login json");
    let csrf = login_body["data"]["csrf_token"]
        .as_str()
        .expect("csrf_token")
        .to_string();

    let tok_resp = client
        .post(format!("{base_url}/api/v1/tokens"))
        .header(reqwest::header::COOKIE, cookie)
        .header("x-csrf-token", csrf)
        .json(&json!({
            "name": "metrics-e2e",
            "scopes": ["upload", "read", "delete", "manage_shares"]
        }))
        .send()
        .await
        .expect("create api token");
    assert_eq!(tok_resp.status(), StatusCode::CREATED);
    let tok_body: Value = tok_resp.json().await.expect("token json");
    tok_body["data"]["plaintext_token"]
        .as_str()
        .expect("plaintext api token")
        .to_string()
}

#[tokio::test]
async fn serve_rejects_invalid_metrics_bind_when_enabled() {
    let ws = TempWorkspace::new("invalid-bind");
    let telemetry = TelemetryConfig {
        metrics_enabled: true,
        metrics_bind: "not-a-valid-bind-address".to_string(),
        ..TelemetryConfig::default()
    };
    let err = serve(test_config(&ws, "127.0.0.1:0", telemetry))
        .await
        .expect_err("invalid metrics_bind must fail");
    assert!(
        err.to_string().contains("failed to bind metrics listener"),
        "unexpected error: {err}"
    );
}

#[tokio::test]
async fn isolated_metrics_listener_and_end_to_end_instrumentation() {
    let ws = TempWorkspace::new("full");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind app listener");
    let app_addr = listener.local_addr().expect("app local addr");
    let base_url = format!("http://{app_addr}");

    let config = test_config(
        &ws,
        &app_addr.to_string(),
        TelemetryConfig {
            metrics_enabled: true,
            metrics_bind: "127.0.0.1:0".to_string(),
            ..TelemetryConfig::default()
        },
    );
    let state = init_state(config).await.expect("init_state");
    let router = build_router(state.clone());
    let app_task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let (metrics_addr, metrics_handle) =
        spawn_metrics_server("127.0.0.1:0", Arc::clone(global()), state.shutdown.clone())
            .await
            .expect("spawn_metrics_server");
    let metrics_url = format!("http://{metrics_addr}/metrics");
    let client = Client::builder().build().expect("reqwest client");

    // Unknown route on isolated metrics listener returns 404.
    let unknown_metrics_path = client
        .get(format!("http://{metrics_addr}/healthz"))
        .send()
        .await
        .expect("GET /healthz on metrics listener");
    assert_eq!(unknown_metrics_path.status(), StatusCode::NOT_FOUND);

    let before_body = scrape_metrics(&client, &metrics_url).await;
    assert_valid_prometheus_exposition(&before_body);
    let before = parse_metrics(&before_body);

    // 1. /metrics must NOT be exposed on the public server router.
    let pub_metrics = client
        .get(format!("{base_url}/metrics"))
        .send()
        .await
        .expect("GET /metrics on public router");
    assert_eq!(pub_metrics.status(), StatusCode::NOT_FOUND);
    let pub_metrics_sub = client
        .get(format!("{base_url}/metrics/raw"))
        .send()
        .await
        .expect("GET /metrics/raw on public router");
    assert_eq!(pub_metrics_sub.status(), StatusCode::NOT_FOUND);

    // 2. Basic 2xx health probe.
    let health = client
        .get(format!("{base_url}/healthz"))
        .send()
        .await
        .expect("GET /healthz");
    assert_eq!(health.status(), StatusCode::OK);

    // 3. Bootstrap admin and upload a public PNG image.
    let api_token = setup_admin(
        &client,
        &state,
        &base_url,
        ws.storage_root().to_str().expect("storage path"),
    )
    .await;

    let png = make_test_png(640, 480);
    let form = Form::new()
        .text("visibility", "public")
        .part(
            "file",
            Part::bytes(png)
                .file_name("sample.png")
                .mime_str("image/png")
                .expect("mime"),
        );
    let upload = client
        .post(format!("{base_url}/api/v1/upload"))
        .bearer_auth(&api_token)
        .multipart(form)
        .send()
        .await
        .expect("upload png");
    assert_eq!(upload.status(), StatusCode::CREATED);
    let upload_json: Value = upload.json().await.expect("upload json");
    let short_id = upload_json["data"]["id"]
        .as_str()
        .expect("short_id")
        .to_string();

    let item = state
        .repos
        .images
        .find_with_object_by_short_id(&short_id)
        .await
        .expect("load image")
        .expect("image exists");

    // 4. Exercise public_meta + media_bytes miss then hit.
    state.caches.invalidate_public_meta(&short_id).await;
    state
        .caches
        .invalidate_media_bytes(item.object.strategy_id, &item.object.object_key)
        .await;

    let orig_miss = client
        .get(format!("{base_url}/r/{short_id}"))
        .send()
        .await
        .expect("GET orig miss");
    assert_eq!(orig_miss.status(), StatusCode::OK);
    let _ = orig_miss.bytes().await.expect("orig miss body");

    let orig_hit = client
        .get(format!("{base_url}/r/{short_id}"))
        .send()
        .await
        .expect("GET orig hit");
    assert_eq!(orig_hit.status(), StatusCode::OK);
    let _ = orig_hit.bytes().await.expect("orig hit body");

    // 5. Run queued generate_variants job (succeeded).
    let jobs = state
        .repos
        .jobs
        .claim_next_jobs("metrics-worker", 4, 30_000, now_utc_ms())
        .await
        .expect("claim generate_variants");
    assert_eq!(jobs.len(), 1);
    assert_eq!(jobs[0].job_type, JobType::GenerateVariants);
    worker::process_single_job_with_lease(&state, "metrics-worker", &jobs[0], 30_000).await;

    // 6. Exercise variant_meta miss then hit on /r/{short_id}/thumb.
    state
        .caches
        .variant_meta
        .invalidate(&(item.object.id, VariantKey::Thumb))
        .await;
    let thumb_miss = client
        .get(format!("{base_url}/r/{short_id}/thumb"))
        .send()
        .await
        .expect("GET thumb miss");
    assert_eq!(thumb_miss.status(), StatusCode::OK);
    let _ = thumb_miss.bytes().await.expect("thumb miss body");

    let thumb_hit = client
        .get(format!("{base_url}/r/{short_id}/thumb"))
        .send()
        .await
        .expect("GET thumb hit");
    assert_eq!(thumb_hit.status(), StatusCode::OK);
    let _ = thumb_hit.bytes().await.expect("thumb hit body");

    // 7. Force one failed generate_variants job via invalid payload.
    let bad_job = state
        .repos
        .jobs
        .enqueue(NewJob {
            job_type: JobType::GenerateVariants,
            payload_json: json!({ "invalid": true }),
            max_attempts: 1,
            run_after: now_utc_ms(),
            now_ms: now_utc_ms(),
        })
        .await
        .expect("enqueue invalid job");
    let claimed_bad = state
        .repos
        .jobs
        .claim_next_jobs("metrics-worker", 4, 30_000, now_utc_ms())
        .await
        .expect("claim invalid job");
    let bad = claimed_bad
        .iter()
        .find(|j| j.id == bad_job.id)
        .expect("bad job claimed");
    worker::process_single_job_with_lease(&state, "metrics-worker", bad, 30_000).await;

    // 8. Trigger HTTP 429 rate-limit rejection via password-protected share unlock.
    let share_resp = client
        .post(format!("{base_url}/api/v1/shares"))
        .bearer_auth(&api_token)
        .json(&json!({
            "target_type": "image",
            "target_id": short_id,
            "password": "CorrectHorseBatteryStaple!",
        }))
        .send()
        .await
        .expect("create share");
    assert_eq!(share_resp.status(), StatusCode::CREATED);
    let share_json: Value = share_resp.json().await.expect("share json");
    let share_code = share_json["data"]["code"].as_str().expect("share code");

    let mut saw_429 = false;
    for _ in 0..7 {
        let resp = client
            .post(format!("{base_url}/s/{share_code}/unlock"))
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body("password=wrong-password")
            .send()
            .await
            .expect("unlock share");
        if resp.status() == StatusCode::TOO_MANY_REQUESTS {
            saw_429 = true;
            break;
        }
    }
    assert!(saw_429, "expected share unlock to return 429");

    // 9. Delete image and execute queued delete_object job (succeeded).
    let del = client
        .delete(format!("{base_url}/api/v1/images/{short_id}"))
        .bearer_auth(&api_token)
        .send()
        .await
        .expect("delete image");
    assert_eq!(del.status(), StatusCode::OK);

    let del_jobs = state
        .repos
        .jobs
        .claim_next_jobs("metrics-worker", 4, 30_000, now_utc_ms())
        .await
        .expect("claim delete_object");
    let del_job = del_jobs
        .iter()
        .find(|j| j.job_type == JobType::DeleteObject)
        .expect("delete_object job claimed");
    worker::process_single_job_with_lease(&state, "metrics-worker", del_job, 30_000).await;

    // 10. Verify exact counter deltas and exposition hygiene.
    let after_body = scrape_metrics(&client, &metrics_url).await;
    assert_valid_prometheus_exposition(&after_body);
    let after = parse_metrics(&after_body);

    assert_eq!(
        metric_delta(
            &before,
            &after,
            "xlmage_http_requests_total{method=\"GET\",status_class=\"4xx\"}"
        ),
        2,
        "public /metrics and /metrics/raw must both record 4xx"
    );
    assert!(
        metric_delta(
            &before,
            &after,
            "xlmage_http_requests_total{method=\"GET\",status_class=\"2xx\"}"
        ) >= 5,
        "expected /healthz + 2 orig + 2 thumb GET 2xx requests"
    );
    assert!(
        metric_delta(
            &before,
            &after,
            "xlmage_http_requests_total{method=\"POST\",status_class=\"2xx\"}"
        ) >= 4,
        "expected setup/init + tokens + upload + shares POST 2xx requests"
    );
    assert_eq!(
        metric_delta(
            &before,
            &after,
            "xlmage_http_requests_total{method=\"DELETE\",status_class=\"2xx\"}"
        ),
        1
    );
    assert_eq!(
        metric_delta(&before, &after, "xlmage_rate_limit_rejections_total"),
        1
    );
    assert!(
        metric_delta(
            &before,
            &after,
            "xlmage_http_request_duration_seconds_count"
        ) >= 18
    );

    assert_eq!(
        metric_delta(
            &before,
            &after,
            "xlmage_cache_requests_total{cache=\"public_meta\",result=\"miss\"}"
        ),
        1
    );
    assert!(
        metric_delta(
            &before,
            &after,
            "xlmage_cache_requests_total{cache=\"public_meta\",result=\"hit\"}"
        ) >= 3
    );
    assert_eq!(
        metric_delta(
            &before,
            &after,
            "xlmage_cache_requests_total{cache=\"variant_meta\",result=\"miss\"}"
        ),
        1
    );
    assert_eq!(
        metric_delta(
            &before,
            &after,
            "xlmage_cache_requests_total{cache=\"variant_meta\",result=\"hit\"}"
        ),
        1
    );
    assert!(
        metric_delta(
            &before,
            &after,
            "xlmage_cache_requests_total{cache=\"media_bytes\",result=\"miss\"}"
        ) >= 2,
        "expected orig + thumb media_bytes misses"
    );
    assert!(
        metric_delta(
            &before,
            &after,
            "xlmage_cache_requests_total{cache=\"media_bytes\",result=\"hit\"}"
        ) >= 2,
        "expected orig + thumb media_bytes hits"
    );

    assert_eq!(
        metric_delta(
            &before,
            &after,
            "xlmage_worker_jobs_total{job_type=\"generate_variants\",result=\"succeeded\"}"
        ),
        1
    );
    assert_eq!(
        metric_delta(
            &before,
            &after,
            "xlmage_worker_jobs_total{job_type=\"generate_variants\",result=\"failed\"}"
        ),
        1
    );
    assert_eq!(
        metric_delta(
            &before,
            &after,
            "xlmage_worker_jobs_total{job_type=\"delete_object\",result=\"succeeded\"}"
        ),
        1
    );
    assert_eq!(
        after
            .get(&format!(
                "xlmage_build_info{{version=\"{}\"}}",
                env!("CARGO_PKG_VERSION")
            ))
            .copied(),
        Some(1.0)
    );

    // High-cardinality safety: IDs and client IPs must never appear in label values.
    assert!(!after_body.contains(&short_id));
    assert!(!after_body.contains("127.0.0.1"));

    // Verify graceful shutdown stops the isolated metrics listener cleanly.
    state.shutdown.cancel();
    tokio::time::timeout(Duration::from_secs(5), metrics_handle)
        .await
        .expect("metrics shutdown timeout")
        .expect("metrics task join");
    assert!(
        client.get(&metrics_url).send().await.is_err(),
        "metrics listener must stop accepting connections after shutdown"
    );

    app_task.abort();
    let _ = app_task.await;
}
