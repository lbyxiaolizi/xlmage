//! High-concurrency stress and regression tests covering global load shedding,
//! single-flight metadata/variant/index coalescing, SQLite upload/dedup storms,
//! and instant O(1) epoch auth revocation.

use std::io::Cursor;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use image::{ImageFormat, Rgba, RgbaImage};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use tokio::sync::{Barrier, RwLock};
use xlmage_core::config::{
    AppConfig, DatabaseConfig, MediaConfig, SecurityConfig, ServerConfig, WorkerConfig,
};
use xlmage_core::security::generate_master_key_base64;
use xlmage_core::{ImageFilter, Pagination, UpdateRoleGroup, now_utc_ms};
use xlmage_server::state::CachedVariant;
use xlmage_server::{AppState, build_router, init_state, metrics, worker};
use xlmage_shared::{DEFAULT_USER_GROUP_ID, VariantKey};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
// Serialize tests that inspect exact process-wide metrics counters while allowing
// all other concurrency tests to execute in parallel.
static METRICS_LOCK: RwLock<()> = RwLock::const_new(());

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xlmage-concurrency-{name}-{}-{seq}",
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

struct StressServer {
    _ws: TempWorkspace,
    base_url: String,
    state: AppState,
    client: Client,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for StressServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl StressServer {
    async fn start(name: &str, max_in_flight_requests: usize) -> Self {
        let ws = TempWorkspace::new(name);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind random port");
        let addr = listener.local_addr().expect("local addr");
        let base_url = format!("http://{addr}");
        let master_key = generate_master_key_base64().expect("keygen");

        let config = AppConfig {
            server: ServerConfig {
                bind: addr.to_string(),
                public_base_url: base_url.clone(),
                trusted_proxies: vec!["127.0.0.1/32".to_string()],
                global_max_body_bytes: 10 * 1024 * 1024,
                request_timeout_secs: 30,
                max_in_flight_requests,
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
                max_connections: 8,
            },
            media: MediaConfig {
                temp_dir: ws.temp_dir(),
                decode_concurrency: 2,
                max_image_pixels: 25_000_000,
                thumb_max_px: 64,
                medium_max_px: 128,
            },
            worker: WorkerConfig {
                enabled: false,
                concurrency: 1,
                ttl_sweep_interval_secs: 60,
                delete_grace_period_secs: 0,
            },
            ..AppConfig::default()
        };

        let state = init_state(config).await.expect("init_state");
        let router = build_router(state.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                router.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });

        let client = Client::builder().build().expect("reqwest client");
        Self {
            _ws: ws,
            base_url,
            state,
            client,
            task,
        }
    }

    async fn setup_admin(&self) -> (String, String) {
        let token = "stress-setup-token-0123456789abcdef";
        self.state
            .setup
            .set_explicit_token_for_bootstrap(token, now_utc_ms())
            .await;

        let init = self
            .client
            .post(format!("{}/api/v1/setup/init", self.base_url))
            .json(&json!({
                "setup_token": token,
                "admin_username": "admin",
                "admin_email": "admin@example.com",
                "admin_password": "StrongAdminPassword!1",
                "local_storage_root": self._ws.storage_root().to_str().unwrap(),
                "public_base_url": self.base_url,
            }))
            .send()
            .await
            .expect("setup init");
        assert_eq!(init.status(), StatusCode::CREATED);

        self.login("admin", "StrongAdminPassword!1").await
    }

    async fn login(&self, username: &str, password: &str) -> (String, String) {
        let resp = self
            .client
            .post(format!("{}/api/v1/auth/login", self.base_url))
            .json(&json!({ "username": username, "password": password }))
            .send()
            .await
            .expect("login");
        assert_eq!(resp.status(), StatusCode::OK);
        let cookie = resp
            .headers()
            .get(header::SET_COOKIE)
            .expect("session cookie")
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let body: Value = resp.json().await.expect("login json");
        let csrf = body["data"]["csrf_token"].as_str().unwrap().to_string();
        (cookie, csrf)
    }

    async fn create_user(&self, admin_cookie: &str, admin_csrf: &str, username: &str, password: &str) -> i64 {
        let resp = self
            .client
            .post(format!("{}/api/v1/admin/users", self.base_url))
            .header(header::COOKIE, admin_cookie)
            .header("x-csrf-token", admin_csrf)
            .json(&json!({
                "username": username,
                "email": format!("{username}@example.com"),
                "password": password,
                "role": "user",
                "group_id": DEFAULT_USER_GROUP_ID,
            }))
            .send()
            .await
            .expect("create user");
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body: Value = resp.json().await.expect("user json");
        body["data"]["id"].as_i64().unwrap()
    }

    async fn create_api_token(&self, cookie: &str, csrf: &str, scopes: &[&str]) -> String {
        let resp = self
            .client
            .post(format!("{}/api/v1/tokens", self.base_url))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .json(&json!({ "name": "stress-token", "scopes": scopes }))
            .send()
            .await
            .expect("create token");
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body: Value = resp.json().await.expect("token json");
        body["data"]["plaintext_token"].as_str().unwrap().to_string()
    }
}

fn make_png(width: u32, height: u32, seed: u8) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            img.put_pixel(
                x,
                y,
                Rgba([
                    seed.wrapping_add(x as u8),
                    seed.wrapping_mul(3).wrapping_add(y as u8),
                    seed.wrapping_add((x ^ y) as u8),
                    255,
                ]),
            );
        }
    }
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png).expect("encode png");
    out.into_inner()
}

fn parse_metric_value(rendered: &str, name: &str) -> u64 {
    rendered
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(' ')?;
            if k == name {
                v.parse::<u64>().ok()
            } else {
                None
            }
        })
        .unwrap_or_else(|| panic!("metric {name} not found in:\n{rendered}"))
}

fn count_files_excluding_variants(dir: &std::path::Path) -> usize {
    let mut total = 0;
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) == Some("variants") {
                continue;
            }
            total += count_files_excluding_variants(&path);
        } else {
            total += 1;
        }
    }
    total
}

#[tokio::test]
async fn load_shedding_returns_503_and_exempts_health_probes() {
    let _guard = METRICS_LOCK.write().await;
    let srv = StressServer::start("load_shed", 2).await;
    let sem = srv
        .state
        .in_flight_semaphore
        .as_ref()
        .expect("semaphore enabled")
        .clone();

    let before_text = metrics::global().render_prometheus();
    let before_shed = parse_metric_value(&before_text, "xlmage_load_shed_rejections_total");

    let permits = sem.try_acquire_many_owned(2).expect("acquire all permits");

    // Probes stay 200 OK even when the request concurrency cap is saturated.
    let health = srv
        .client
        .get(format!("{}/healthz", srv.base_url))
        .send()
        .await
        .expect("healthz");
    assert_eq!(health.status(), StatusCode::OK);
    let ready = srv
        .client
        .get(format!("{}/readyz", srv.base_url))
        .send()
        .await
        .expect("readyz");
    assert_eq!(ready.status(), StatusCode::OK);

    // Normal endpoints are shed immediately with 503 + Retry-After + RFC 9457 body.
    let shed = srv
        .client
        .get(format!("{}/api/v1/settings/public", srv.base_url))
        .send()
        .await
        .expect("shed request");
    assert_eq!(shed.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        shed.headers()
            .get(header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok()),
        Some("1")
    );
    assert_eq!(
        shed.headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/problem+json")
    );

    let during_text = metrics::global().render_prometheus();
    assert_eq!(
        parse_metric_value(&during_text, "xlmage_load_shed_rejections_total"),
        before_shed + 1
    );

    drop(permits);

    let recovered = srv
        .client
        .get(format!("{}/api/v1/settings/public", srv.base_url))
        .send()
        .await
        .expect("recovered request");
    assert_eq!(recovered.status(), StatusCode::OK);

    let after_text = metrics::global().render_prometheus();
    assert_eq!(
        parse_metric_value(&after_text, "xlmage_http_in_flight_requests"),
        0
    );
}

#[tokio::test]
async fn gateway_metadata_and_pending_variant_single_flight() {
    let _guard = METRICS_LOCK.read().await;
    let srv = StressServer::start("gw_single_flight", 128).await;
    let (admin_cookie, admin_csrf) = srv.setup_admin().await;
    let tok = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload", "read"])
        .await;

    let png = make_png(48, 48, 42);
    let form = Form::new().part(
        "file",
        Part::bytes(png.clone())
            .file_name("sf.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let up = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {tok}"))
        .multipart(form)
        .send()
        .await
        .expect("upload");
    assert_eq!(up.status(), StatusCode::CREATED);
    let up_json: Value = up.json().await.expect("upload json");
    let short_id = up_json["data"]["id"].as_str().unwrap().to_string();
    let item = srv
        .state
        .repos
        .images
        .find_with_object_by_short_id(&short_id)
        .await
        .unwrap()
        .unwrap();
    let obj_id = item.object.id;

    srv.state.caches.invalidate_public_meta(&short_id).await;
    srv.state.caches.invalidate_object_variants(obj_id).await;

    let barrier = Arc::new(Barrier::new(32));
    let mut orig_handles = Vec::with_capacity(32);
    for _ in 0..32 {
        let client = srv.client.clone();
        let url = format!("{}/r/{short_id}", srv.base_url);
        let barrier = barrier.clone();
        orig_handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let resp = client.get(url).send().await.expect("GET original");
            let status = resp.status();
            let body = resp.bytes().await.expect("body");
            (status, body)
        }));
    }
    for h in orig_handles {
        let (status, body) = h.await.expect("join orig");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(body.len(), png.len());
    }

    let thumb_barrier = Arc::new(Barrier::new(32));
    let mut thumb_handles = Vec::with_capacity(32);
    for _ in 0..32 {
        let client = srv.client.clone();
        let url = format!("{}/r/{short_id}/thumb", srv.base_url);
        let barrier = thumb_barrier.clone();
        thumb_handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let resp = client.get(url).send().await.expect("GET thumb");
            let status = resp.status();
            let cc = resp
                .headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            (status, cc)
        }));
    }
    for h in thumb_handles {
        let (status, cc) = h.await.expect("join thumb");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(cc, "private, no-store");
    }

    assert!(matches!(
        srv.state
            .caches
            .variant_meta
            .get(&(obj_id, VariantKey::Thumb))
            .await,
        Some(CachedVariant::Pending(_))
    ));

    worker::handle_generate_variants(&srv.state, obj_id)
        .await
        .expect("generate variants");

    assert!(matches!(
        srv.state
            .caches
            .variant_meta
            .get(&(obj_id, VariantKey::Thumb))
            .await,
        Some(CachedVariant::Ready(_))
    ));

    let ready_thumb = srv
        .client
        .get(format!("{}/r/{short_id}/thumb", srv.base_url))
        .send()
        .await
        .expect("GET ready thumb");
    assert_eq!(ready_thumb.status(), StatusCode::OK);
    assert_eq!(
        ready_thumb
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("image/webp")
    );
}

#[tokio::test]
async fn concurrent_upload_and_dedup_storm_sqlite() {
    let _guard = METRICS_LOCK.read().await;
    let srv = StressServer::start("upload_storm", 128).await;
    let (admin_cookie, admin_csrf) = srv.setup_admin().await;

    let group = srv
        .state
        .repos
        .role_groups
        .find_by_id(DEFAULT_USER_GROUP_ID)
        .await
        .unwrap()
        .unwrap();
    let mut cfg = group.config();
    cfg.max_concurrency = 32;
    cfg.rate_per_minute = 500;
    cfg.rate_per_hour = 5_000;
    cfg.rate_per_day = 50_000;
    srv.state
        .repos
        .role_groups
        .update(
            DEFAULT_USER_GROUP_ID,
            UpdateRoleGroup {
                slug: None,
                name: None,
                is_default_user: None,
                config: Some(cfg),
            },
            now_utc_ms(),
        )
        .await
        .unwrap();
    srv.state
        .caches
        .invalidate_role_group(DEFAULT_USER_GROUP_ID)
        .await;

    let tok = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload", "read"])
        .await;

    // 1. 16 concurrent identical uploads -> 16 active images pointing to 1 object (ref_count = 16).
    let same_png = make_png(32, 32, 9);
    let dedup_barrier = Arc::new(Barrier::new(16));
    let mut dedup_handles = Vec::with_capacity(16);
    for i in 0..16 {
        let client = srv.client.clone();
        let url = format!("{}/api/v1/upload", srv.base_url);
        let auth = format!("Bearer {tok}");
        let bytes = same_png.clone();
        let barrier = dedup_barrier.clone();
        dedup_handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let form = Form::new().part(
                "file",
                Part::bytes(bytes)
                    .file_name(format!("dup-{i}.png"))
                    .mime_str("image/png")
                    .unwrap(),
            );
            client
                .post(url)
                .header(header::AUTHORIZATION, auth)
                .multipart(form)
                .send()
                .await
                .expect("dedup upload")
                .status()
        }));
    }
    for h in dedup_handles {
        assert_eq!(h.await.expect("join dedup"), StatusCode::CREATED);
    }

    let page = srv
        .state
        .repos
        .images
        .list(&ImageFilter::default(), Pagination::new(50, 0))
        .await
        .unwrap();
    assert_eq!(page.total, 16);
    let object_id = page.items[0].object.id;
    assert!(page.items.iter().all(|it| it.object.id == object_id));
    let obj = srv
        .state
        .repos
        .storage_objects
        .find_by_id(object_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(obj.ref_count, 16);
    assert_eq!(count_files_excluding_variants(&srv._ws.storage_root()), 1);

    // 2. 16 concurrent distinct uploads -> zero 500 or SQLITE_BUSY errors.
    let uniq_barrier = Arc::new(Barrier::new(16));
    let mut uniq_handles = Vec::with_capacity(16);
    for i in 0..16u8 {
        let client = srv.client.clone();
        let url = format!("{}/api/v1/upload", srv.base_url);
        let auth = format!("Bearer {tok}");
        let bytes = make_png(32, 32, 100 + i);
        let barrier = uniq_barrier.clone();
        uniq_handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let form = Form::new().part(
                "file",
                Part::bytes(bytes)
                    .file_name(format!("uniq-{i}.png"))
                    .mime_str("image/png")
                    .unwrap(),
            );
            client
                .post(url)
                .header(header::AUTHORIZATION, auth)
                .multipart(form)
                .send()
                .await
                .expect("uniq upload")
                .status()
        }));
    }
    for h in uniq_handles {
        assert_eq!(h.await.expect("join uniq"), StatusCode::CREATED);
    }

    let total_page = srv
        .state
        .repos
        .images
        .list(&ImageFilter::default(), Pagination::new(50, 0))
        .await
        .unwrap();
    assert_eq!(total_page.total, 32);
    assert_eq!(count_files_excluding_variants(&srv._ws.storage_root()), 17);
}

#[tokio::test]
async fn concurrent_api_token_auth_and_instant_epoch_revocation() {
    let _guard = METRICS_LOCK.read().await;
    let srv = StressServer::start("auth_epoch", 128).await;
    let (admin_cookie, admin_csrf) = srv.setup_admin().await;
    let alice_id = srv
        .create_user(&admin_cookie, &admin_csrf, "alice", "AlicePass!123")
        .await;
    let (alice_cookie, alice_csrf) = srv.login("alice", "AlicePass!123").await;
    let alice_tok = srv
        .create_api_token(&alice_cookie, &alice_csrf, &["read"])
        .await;

    let barrier = Arc::new(Barrier::new(24));
    let mut handles = Vec::with_capacity(24);
    for _ in 0..24 {
        let client = srv.client.clone();
        let url = format!("{}/api/v1/images", srv.base_url);
        let auth = format!("Bearer {alice_tok}");
        let barrier = barrier.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            client
                .get(url)
                .header(header::AUTHORIZATION, auth)
                .send()
                .await
                .expect("authed GET")
                .status()
        }));
    }
    for h in handles {
        assert_eq!(h.await.expect("join auth"), StatusCode::OK);
    }

    let disable = srv
        .client
        .patch(format!("{}/api/v1/admin/users/{alice_id}", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({ "status": "disabled" }))
        .send()
        .await
        .expect("disable user");
    assert_eq!(disable.status(), StatusCode::OK);

    let revoked = srv
        .client
        .get(format!("{}/api/v1/images", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {alice_tok}"))
        .send()
        .await
        .expect("revoked GET");
    assert_eq!(revoked.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn cold_rendered_index_single_flight() {
    let _guard = METRICS_LOCK.read().await;
    let srv = StressServer::start("index_sf", 128).await;
    srv.state.caches.rendered_index.invalidate(&()).await;

    let barrier = Arc::new(Barrier::new(24));
    let mut handles = Vec::with_capacity(24);
    for _ in 0..24 {
        let client = srv.client.clone();
        let url = format!("{}/", srv.base_url);
        let barrier = barrier.clone();
        handles.push(tokio::spawn(async move {
            barrier.wait().await;
            let resp = client
                .get(url)
                .header(header::ACCEPT_ENCODING, "gzip")
                .send()
                .await
                .expect("GET /");
            let status = resp.status();
            let enc = resp
                .headers()
                .get(header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let etag = resp
                .headers()
                .get(header::ETAG)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("")
                .to_string();
            let body = resp.bytes().await.expect("index body");
            (status, enc, etag, body)
        }));
    }

    let mut expected_etag = None;
    for h in handles {
        let (status, enc, etag, body) = h.await.expect("join index");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(enc, "gzip");
        assert!(!etag.is_empty());
        assert!(body.len() >= 2 && body[0] == 0x1f && body[1] == 0x8b);
        match expected_etag {
            None => expected_etag = Some(etag),
            Some(ref first) => assert_eq!(&etag, first),
        }
    }
}
