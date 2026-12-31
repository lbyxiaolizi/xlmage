//! Integration & security tests for batch image and album editing endpoints.

use std::io::Cursor;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use image::{ImageFormat, Rgba, RgbaImage};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use xlmage_core::config::{
    AppConfig, DatabaseConfig, MediaConfig, SecurityConfig, ServerConfig, WorkerConfig,
};
use xlmage_core::now_utc_ms;
use xlmage_core::security::generate_master_key_base64;
use xlmage_server::{AppState, build_router, init_state};
use xlmage_shared::{DEFAULT_USER_GROUP_ID, MAX_BATCH_IDS};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xlmage-batch-ops-{name}-{}-{seq}",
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

struct TestServer {
    ws: TempWorkspace,
    base_url: String,
    state: AppState,
    client: Client,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TestServer {
    async fn start(name: &str) -> Self {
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
                global_max_body_bytes: 12 * 1024 * 1024,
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
            ws,
            base_url,
            state,
            client,
            task,
        }
    }

    async fn setup_admin(&self) -> (String, String) {
        let token = "batch-ops-setup-token-0123456789";
        self.state
            .setup
            .set_explicit_token_for_bootstrap(token, now_utc_ms())
            .await;
        let resp = self
            .client
            .post(format!("{}/api/v1/setup/init", self.base_url))
            .json(&json!({
                "setup_token": token,
                "admin_username": "admin",
                "admin_email": "admin@example.com",
                "admin_password": "StrongAdminPassword!1",
                "local_storage_root": self.ws.storage_root().to_str().unwrap(),
                "public_base_url": self.base_url,
            }))
            .send()
            .await
            .expect("setup init");
        assert_eq!(resp.status(), StatusCode::CREATED);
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
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find_map(|s| s.split(';').next().map(ToString::to_string))
            .expect("session cookie");
        let body: Value = resp.json().await.expect("login json");
        let csrf = body["data"]["csrf_token"].as_str().unwrap().to_string();
        (cookie, csrf)
    }

    async fn create_user(&self, admin_cookie: &str, admin_csrf: &str, username: &str) -> (String, String) {
        let password = "StrongUserPassword!1";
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
        self.login(username, password).await
    }

    async fn create_token(&self, cookie: &str, csrf: &str, name: &str, scopes: &[&str]) -> String {
        let resp = self
            .client
            .post(format!("{}/api/v1/tokens", self.base_url))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .json(&json!({
                "name": name,
                "scopes": scopes,
            }))
            .send()
            .await
            .expect("create token");
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body: Value = resp.json().await.expect("token json");
        body["data"]["plaintext_token"].as_str().unwrap().to_string()
    }

    async fn upload_png(&self, cookie: &str, csrf: &str, seed: u8, visibility: &str) -> String {
        let bytes = make_png(32, 32, seed);
        let form = Form::new()
            .text("visibility", visibility.to_string())
            .part(
                "file",
                Part::bytes(bytes)
                    .file_name(format!("img-{seed}.png"))
                    .mime_str("image/png")
                    .unwrap(),
            );
        let resp = self
            .client
            .post(format!("{}/api/v1/upload", self.base_url))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .multipart(form)
            .send()
            .await
            .expect("upload png");
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body: Value = resp.json().await.expect("upload json");
        body["data"]["id"].as_str().unwrap().to_string()
    }

    async fn create_album(&self, cookie: &str, csrf: &str, name: &str, visibility: &str) -> String {
        let resp = self
            .client
            .post(format!("{}/api/v1/albums", self.base_url))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .json(&json!({
                "name": name,
                "visibility": visibility,
            }))
            .send()
            .await
            .expect("create album");
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body: Value = resp.json().await.expect("album json");
        body["data"]["id"].as_str().unwrap().to_string()
    }

    async fn create_share(
        &self,
        cookie: &str,
        csrf: &str,
        target_type: &str,
        target_id: &str,
    ) -> String {
        let resp = self
            .client
            .post(format!("{}/api/v1/shares", self.base_url))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .json(&json!({
                "target_type": target_type,
                "target_id": target_id,
            }))
            .send()
            .await
            .expect("create share");
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body: Value = resp.json().await.expect("share json");
        body["data"]["code"].as_str().unwrap().to_string()
    }
}

fn make_png(w: u32, h: u32, seed: u8) -> Vec<u8> {
    let mut img = RgbaImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = Rgba([
            seed.wrapping_add((x * 7) as u8),
            seed.wrapping_add((y * 11) as u8),
            seed.wrapping_add((x ^ y) as u8),
            255,
        ]);
    }
    let mut buf = Vec::new();
    img.write_to(&mut Cursor::new(&mut buf), ImageFormat::Png)
        .expect("encode png");
    buf
}

#[tokio::test]
async fn batch_update_and_delete_images_enforce_isolation_caches_and_scopes() {
    let srv = TestServer::start("images").await;
    let (admin_cookie, admin_csrf) = srv.setup_admin().await;
    let (alice_cookie, alice_csrf) = srv.create_user(&admin_cookie, &admin_csrf, "alice").await;
    let (bob_cookie, bob_csrf) = srv.create_user(&admin_cookie, &admin_csrf, "bob").await;

    let img1 = srv.upload_png(&alice_cookie, &alice_csrf, 1, "public").await;
    let img2 = srv.upload_png(&alice_cookie, &alice_csrf, 2, "public").await;
    let bob_img = srv.upload_png(&bob_cookie, &bob_csrf, 3, "public").await;
    let share_code = srv
        .create_share(&alice_cookie, &alice_csrf, "image", &img1)
        .await;

    // Warm public metadata & RAM cache for img1.
    let warm = srv
        .client
        .get(format!("{}/r/{img1}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(warm.status(), StatusCode::OK);

    // CSRF required for session mutations.
    let no_csrf = srv
        .client
        .post(format!("{}/api/v1/images/batch-update", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .json(&json!({ "image_ids": [img1], "visibility": "private" }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);

    // Validation: empty, >100, no-op, unlisted, seconds=0.
    for payload in [
        json!({ "image_ids": [], "visibility": "private" }),
        json!({ "image_ids": [img1] }),
        json!({ "image_ids": [img1], "visibility": "unlisted" }),
        json!({ "image_ids": [img1], "expiry": { "mode": "set_seconds", "seconds": 0 } }),
        json!({
            "image_ids": (0..=MAX_BATCH_IDS).map(|i| format!("id{i:010}")).collect::<Vec<_>>(),
            "visibility": "private"
        }),
    ] {
        let resp = srv
            .client
            .post(format!("{}/api/v1/images/batch-update", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .header("x-csrf-token", &alice_csrf)
            .json(&payload)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::BAD_REQUEST, "payload: {payload}");
    }

    // Scope enforcement: read-only token rejected, upload token accepted.
    let read_tok = srv
        .create_token(&alice_cookie, &alice_csrf, "ro", &["read"])
        .await;
    let upload_tok = srv
        .create_token(&alice_cookie, &alice_csrf, "up", &["upload"])
        .await;
    let del_tok = srv
        .create_token(&alice_cookie, &alice_csrf, "del", &["delete"])
        .await;

    let ro_resp = srv
        .client
        .post(format!("{}/api/v1/images/batch-update", srv.base_url))
        .bearer_auth(&read_tok)
        .json(&json!({ "image_ids": [img1], "visibility": "private" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_resp.status(), StatusCode::FORBIDDEN);

    // Cross-tenant isolation: Bob cannot edit Alice's image or distinguish it from nonexistent.
    let missing_id = "missing00001";
    let bob_update: Value = srv
        .client
        .post(format!("{}/api/v1/images/batch-update", srv.base_url))
        .header(header::COOKIE, &bob_cookie)
        .header("x-csrf-token", &bob_csrf)
        .json(&json!({
            "image_ids": [img1, missing_id],
            "visibility": "private"
        }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(bob_update["data"]["requested"], 2);
    assert_eq!(bob_update["data"]["succeeded"], 0);
    assert_eq!(bob_update["data"]["skipped"], 2);

    // Alice updates img1 & img2 (with duplicate img1) to private + TTL 3600.
    let upd_resp = srv
        .client
        .post(format!("{}/api/v1/images/batch-update", srv.base_url))
        .bearer_auth(&upload_tok)
        .json(&json!({
            "image_ids": [img1, img2, img1, bob_img],
            "visibility": "private",
            "expiry": { "mode": "set_seconds", "seconds": 3600 }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(upd_resp.status(), StatusCode::OK);
    let upd_body: Value = upd_resp.json().await.unwrap();
    assert_eq!(upd_body["data"]["requested"], 3);
    assert_eq!(upd_body["data"]["succeeded"], 2);
    assert_eq!(upd_body["data"]["skipped"], 1);
    assert_eq!(upd_body["data"]["succeeded_ids"], json!([img1, img2]));
    assert_eq!(upd_body["data"]["skipped_ids"], json!([bob_img]));

    // RAM cache & public_meta evicted: anonymous GET now returns 404.
    let anon = srv
        .client
        .get(format!("{}/r/{img1}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), StatusCode::NOT_FOUND);

    // Clear expiry via ExpiryUpdate::Clear.
    let clr_resp = srv
        .client
        .post(format!("{}/api/v1/images/batch-update", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({
            "image_ids": [img1],
            "expiry": { "mode": "clear" }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(clr_resp.status(), StatusCode::OK);
    let detail: Value = srv
        .client
        .get(format!("{}/api/v1/images/{img1}", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["data"]["visibility"], "private");
    assert!(detail["data"]["expires_at"].is_null());

    // Read-only token rejected for batch-delete.
    let ro_del = srv
        .client
        .post(format!("{}/api/v1/images/batch-delete", srv.base_url))
        .bearer_auth(&read_tok)
        .json(&json!({ "image_ids": [img1] }))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_del.status(), StatusCode::FORBIDDEN);

    // Batch delete img1 & img2, skipping bob_img.
    let del_resp = srv
        .client
        .post(format!("{}/api/v1/images/batch-delete", srv.base_url))
        .bearer_auth(&del_tok)
        .json(&json!({ "image_ids": [img1, img2, bob_img] }))
        .send()
        .await
        .unwrap();
    assert_eq!(del_resp.status(), StatusCode::OK);
    let del_body: Value = del_resp.json().await.unwrap();
    assert_eq!(del_body["data"]["requested"], 3);
    assert_eq!(del_body["data"]["succeeded"], 2);
    assert_eq!(del_body["data"]["skipped"], 1);
    assert_eq!(del_body["data"]["skipped_ids"], json!([bob_img]));

    // Share link revoked when image is batch-deleted.
    let share_after = srv
        .client
        .get(format!("{}/s/{share_code}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(share_after.status(), StatusCode::NOT_FOUND);

    // Bob's image remains accessible.
    let bob_ok = srv
        .client
        .get(format!("{}/r/{bob_img}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_ok.status(), StatusCode::OK);
}

#[tokio::test]
async fn batch_albums_and_album_image_removal_work_with_tenant_isolation() {
    let srv = TestServer::start("albums").await;
    let (admin_cookie, admin_csrf) = srv.setup_admin().await;
    let (alice_cookie, alice_csrf) = srv.create_user(&admin_cookie, &admin_csrf, "alice").await;
    let (bob_cookie, bob_csrf) = srv.create_user(&admin_cookie, &admin_csrf, "bob").await;

    let img1 = srv.upload_png(&alice_cookie, &alice_csrf, 10, "public").await;
    let img2 = srv.upload_png(&alice_cookie, &alice_csrf, 11, "public").await;
    let img3 = srv.upload_png(&alice_cookie, &alice_csrf, 12, "public").await;
    let alb1 = srv.create_album(&alice_cookie, &alice_csrf, "A1", "private").await;
    let alb2 = srv.create_album(&alice_cookie, &alice_csrf, "A2", "private").await;
    let bob_alb = srv.create_album(&bob_cookie, &bob_csrf, "B1", "private").await;
    let alb_share = srv
        .create_share(&alice_cookie, &alice_csrf, "album", &alb1)
        .await;

    // Add img1 & img2 to alb1; verify > MAX_BATCH_IDS rejected on add and remove.
    let add_ok = srv
        .client
        .post(format!("{}/api/v1/albums/{alb1}/images", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "image_ids": [img1, img2] }))
        .send()
        .await
        .unwrap();
    assert_eq!(add_ok.status(), StatusCode::OK);

    let too_many: Vec<String> = (0..=MAX_BATCH_IDS).map(|i| format!("id{i:010}")).collect();
    let add_too_many = srv
        .client
        .post(format!("{}/api/v1/albums/{alb1}/images", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "image_ids": too_many }))
        .send()
        .await
        .unwrap();
    assert_eq!(add_too_many.status(), StatusCode::BAD_REQUEST);

    // Bob cannot remove from Alice's album (404).
    let bob_rem = srv
        .client
        .post(format!("{}/api/v1/albums/{alb1}/images/remove", srv.base_url))
        .header(header::COOKIE, &bob_cookie)
        .header("x-csrf-token", &bob_csrf)
        .json(&json!({ "image_ids": [img1] }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_rem.status(), StatusCode::NOT_FOUND);

    // Batch remove img1 (linked), img3 (not linked), and nonexistent.
    let rem_body: Value = srv
        .client
        .post(format!("{}/api/v1/albums/{alb1}/images/remove", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "image_ids": [img1, img3, "missing00002", img1] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(rem_body["data"]["requested"], 3);
    assert_eq!(rem_body["data"]["succeeded"], 1);
    assert_eq!(rem_body["data"]["skipped"], 2);
    assert_eq!(rem_body["data"]["succeeded_ids"], json!([img1]));

    // Scope enforcement on album batch endpoints.
    let read_tok = srv
        .create_token(&alice_cookie, &alice_csrf, "ro", &["read"])
        .await;
    let alb_tok = srv
        .create_token(&alice_cookie, &alice_csrf, "alb", &["manage_albums"])
        .await;
    let ro_alb = srv
        .client
        .post(format!("{}/api/v1/albums/batch-update", srv.base_url))
        .bearer_auth(&read_tok)
        .json(&json!({ "album_ids": [alb1], "visibility": "public" }))
        .send()
        .await
        .unwrap();
    assert_eq!(ro_alb.status(), StatusCode::FORBIDDEN);

    // Batch update alb1 & alb2 to public, skipping bob_alb.
    let upd_body: Value = srv
        .client
        .post(format!("{}/api/v1/albums/batch-update", srv.base_url))
        .bearer_auth(&alb_tok)
        .json(&json!({ "album_ids": [alb1, alb2, bob_alb], "visibility": "public" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(upd_body["data"]["requested"], 3);
    assert_eq!(upd_body["data"]["succeeded"], 2);
    assert_eq!(upd_body["data"]["skipped"], 1);
    assert_eq!(upd_body["data"]["skipped_ids"], json!([bob_alb]));

    // Batch delete alb1 & alb2, skipping bob_alb.
    let del_body: Value = srv
        .client
        .post(format!("{}/api/v1/albums/batch-delete", srv.base_url))
        .bearer_auth(&alb_tok)
        .json(&json!({ "album_ids": [alb1, alb2, bob_alb] }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(del_body["data"]["succeeded"], 2);
    assert_eq!(del_body["data"]["skipped"], 1);

    // Share link revoked, images preserved.
    let share_after = srv
        .client
        .get(format!("{}/s/{alb_share}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(share_after.status(), StatusCode::NOT_FOUND);
    let img_still_ok = srv
        .client
        .get(format!("{}/r/{img2}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(img_still_ok.status(), StatusCode::OK);
}
