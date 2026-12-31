//! Edge-case integration & security tests for the upload pipeline, instant-upload commit,
//! atomic album association, and temp-file staging cleanup.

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
use xlmage_shared::DEFAULT_USER_GROUP_ID;

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xlmage-upload-edge-{name}-{}-{seq}",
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

    async fn setup_admin(&self) -> (String, String, i64) {
        let token = "upload-edge-setup-token-0123456789";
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
        let body: Value = resp.json().await.expect("setup json");
        let admin_id = body["data"]["admin_user"]["id"].as_i64().unwrap();
        let (cookie, csrf) = self.login("admin", "StrongAdminPassword!1").await;
        (cookie, csrf, admin_id)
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

    async fn create_user(
        &self,
        admin_cookie: &str,
        admin_csrf: &str,
        username: &str,
        password: &str,
    ) -> i64 {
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
        resp.json::<Value>().await.unwrap()["data"]["id"]
            .as_i64()
            .unwrap()
    }

    async fn set_group_config(
        &self,
        admin_cookie: &str,
        admin_csrf: &str,
        group_id: i64,
        config: Value,
    ) {
        let resp = self
            .client
            .patch(format!("{}/api/v1/admin/groups/{group_id}", self.base_url))
            .header(header::COOKIE, admin_cookie)
            .header("x-csrf-token", admin_csrf)
            .json(&json!({ "config": config }))
            .send()
            .await
            .expect("update group");
        assert_eq!(resp.status(), StatusCode::OK);
    }

    async fn create_token(
        &self,
        cookie: &str,
        csrf: &str,
        scopes: &[&str],
    ) -> String {
        let resp = self
            .client
            .post(format!("{}/api/v1/tokens", self.base_url))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .json(&json!({ "name": "edge-tok", "scopes": scopes }))
            .send()
            .await
            .expect("create token");
        assert_eq!(resp.status(), StatusCode::CREATED);
        resp.json::<Value>().await.unwrap()["data"]["plaintext_token"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn create_album(&self, cookie: &str, csrf: &str, name: &str) -> String {
        let resp = self
            .client
            .post(format!("{}/api/v1/albums", self.base_url))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .json(&json!({ "name": name, "visibility": "private" }))
            .send()
            .await
            .expect("create album");
        assert_eq!(resp.status(), StatusCode::CREATED);
        resp.json::<Value>().await.unwrap()["data"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    fn non_mutating_config(max_file_bytes: u64, allowed_mimes: &[&str]) -> Value {
        json!({
            "can_upload": true,
            "max_file_bytes": max_file_bytes,
            "allowed_mimes": allowed_mimes,
            "max_concurrency": 3,
            "rate_per_minute": 60,
            "rate_per_hour": 300,
            "rate_per_day": 1000,
            "strip_exif": false,
            "save_format": "original",
            "save_quality": 85
        })
    }
}

fn make_png(width: u32, height: u32, seed: u8) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = Rgba([
            (x as u8).wrapping_add(seed),
            (y as u8).wrapping_mul(3),
            seed.wrapping_mul(7),
            255,
        ]);
    }
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png).expect("encode png");
    buf.into_inner()
}

fn count_temp_upload_files(ws: &TempWorkspace) -> usize {
    let Ok(entries) = std::fs::read_dir(ws.temp_dir()) else {
        return 0;
    };
    entries
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().ends_with(".upload"))
        .count()
}

#[tokio::test]
async fn instant_upload_commits_dedup_atomically_and_enforces_tenant_and_policy_invariants() {
    let srv = TestServer::start("instant-upload-sec").await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;

    // Non-mutating policy for default user group, plus allow SVG temporarily to test downgrade.
    let set_svg = srv
        .client
        .put(format!("{}/api/v1/admin/settings", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({
            "site_name": "xlmage-edge",
            "site_description": null,
            "allow_registration": false,
            "allow_url_fetch": false,
            "allow_svg_upload": true,
            "openapi_enabled": true,
            "allow_public_gallery": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(set_svg.status(), StatusCode::OK);

    srv.set_group_config(
        &admin_cookie,
        &admin_csrf,
        DEFAULT_USER_GROUP_ID,
        TestServer::non_mutating_config(5 * 1024 * 1024, &["image/png", "image/svg+xml"]),
    )
    .await;
    srv.set_group_config(
        &admin_cookie,
        &admin_csrf,
        0,
        TestServer::non_mutating_config(5 * 1024 * 1024, &["image/png"]),
    )
    .await;
    let bind_guest = srv
        .client
        .put(format!("{}/api/v1/admin/groups/0/strategies", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!([{ "strategy_id": 1, "priority": 1 }]))
        .send()
        .await
        .unwrap();
    assert_eq!(bind_guest.status(), StatusCode::OK);

    srv.create_user(&admin_cookie, &admin_csrf, "alice", "AlicePass!12345")
        .await;
    srv.create_user(&admin_cookie, &admin_csrf, "bob", "BobPass!1234567")
        .await;
    let (alice_cookie, alice_csrf) = srv.login("alice", "AlicePass!12345").await;
    let (bob_cookie, bob_csrf) = srv.login("bob", "BobPass!1234567").await;
    let alice_album = srv.create_album(&alice_cookie, &alice_csrf, "Alice Album").await;
    let bob_read_tok = srv.create_token(&bob_cookie, &bob_csrf, &["read"]).await;

    // Upload initial PNG as Alice.
    let png = make_png(24, 24, 9);
    let expected_b3 = blake3::hash(&png).to_hex().to_string();
    let up_resp = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .multipart(
            Form::new()
                .text("visibility", "public")
                .part(
                    "file",
                    Part::bytes(png.clone())
                        .file_name("orig.png")
                        .mime_str("image/png")
                        .unwrap(),
                ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(up_resp.status(), StatusCode::CREATED);
    let up_json: Value = up_resp.json().await.unwrap();
    assert_eq!(up_json["data"]["deduplicated"], false);
    let img1_id = up_json["data"]["id"].as_str().unwrap().to_string();
    let stored_size = up_json["data"]["size"].as_u64().unwrap();
    let stored_b3 = up_json["data"]["blake3"].as_str().unwrap().to_string();
    let img1_rec = srv
        .state
        .repos
        .images
        .find_by_short_id(&img1_id)
        .await
        .unwrap()
        .unwrap();

    // Anonymous caller rejected (401).
    let anon = srv
        .client
        .post(format!("{}/api/v1/upload/instant", srv.base_url))
        .json(&json!({ "blake3": stored_b3 }))
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);

    // Session cookie without CSRF token rejected (403).
    let no_csrf = srv
        .client
        .post(format!("{}/api/v1/upload/instant", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .json(&json!({ "blake3": stored_b3 }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);

    // Read-only API token rejected (403).
    let no_scope = srv
        .client
        .post(format!("{}/api/v1/upload/instant", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {bob_read_tok}"))
        .json(&json!({ "blake3": stored_b3 }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_scope.status(), StatusCode::FORBIDDEN);

    // Cross-tenant isolation: Bob CANNOT claim Alice's object by hash (404 identical to unknown hash).
    let bob_steal = srv
        .client
        .post(format!("{}/api/v1/upload/instant", srv.base_url))
        .header(header::COOKIE, &bob_cookie)
        .header("x-csrf-token", &bob_csrf)
        .json(&json!({ "blake3": stored_b3, "filename": "stolen.png" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_steal.status(), StatusCode::NOT_FOUND);
    let bob_steal_body: Value = bob_steal.json().await.unwrap();

    let bob_missing = srv
        .client
        .post(format!("{}/api/v1/upload/instant", srv.base_url))
        .header(header::COOKIE, &bob_cookie)
        .header("x-csrf-token", &bob_csrf)
        .json(&json!({ "blake3": "f".repeat(64) }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_missing.status(), StatusCode::NOT_FOUND);
    let bob_missing_body: Value = bob_missing.json().await.unwrap();
    assert_eq!(bob_steal_body["detail"], bob_missing_body["detail"]);
    assert_eq!(
        srv.state
            .repos
            .storage_objects
            .find_by_id(img1_rec.object_id)
            .await
            .unwrap()
            .unwrap()
            .ref_count,
        1
    );

    // Guest object isolation: Alice cannot claim a guest-uploaded object via instant upload.
    let guest_png = make_png(16, 16, 77);
    let guest_b3 = blake3::hash(&guest_png).to_hex().to_string();
    let guest_up = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .multipart(Form::new().part(
            "file",
            Part::bytes(guest_png)
                .file_name("guest.png")
                .mime_str("image/png")
                .unwrap(),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_up.status(), StatusCode::CREATED);
    let guest_claim = srv
        .client
        .post(format!("{}/api/v1/upload/instant", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "blake3": guest_b3 }))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_claim.status(), StatusCode::NOT_FOUND);

    // Size mismatch returns 409 Conflict without bumping ref_count.
    let bad_size = srv
        .client
        .post(format!("{}/api/v1/upload/instant", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "blake3": stored_b3, "size": stored_size + 1 }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_size.status(), StatusCode::CONFLICT);

    // Alice instant-upload hit with private visibility, TTL, sanitized filename, and atomic album_id!
    let pre = srv
        .client
        .post(format!("{}/api/v1/upload/precheck", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "blake3": stored_b3, "size": stored_size }))
        .send()
        .await
        .unwrap();
    assert_eq!(pre.status(), StatusCode::OK);
    let pre_json: Value = pre.json().await.unwrap();
    assert_eq!(pre_json["data"]["hit"], true);
    assert_eq!(pre_json["data"]["policy_mutates_bytes"], false);

    let inst = srv
        .client
        .post(format!("{}/api/v1/upload/instant", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({
            "blake3": stored_b3,
            "filename": "../../instant_copy.png",
            "album_id": alice_album,
            "visibility": "private",
            "expires_in_seconds": 3600,
            "size": stored_size
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(inst.status(), StatusCode::CREATED);
    let inst_json: Value = inst.json().await.unwrap();
    assert_eq!(inst_json["data"]["deduplicated"], true);
    assert_eq!(inst_json["data"]["filename"], "instant_copy.png");
    assert_eq!(inst_json["data"]["visibility"], "private");
    assert!(inst_json["data"]["expires_at"].is_string());
    let img2_id = inst_json["data"]["id"].as_str().unwrap().to_string();
    assert_ne!(img1_id, img2_id);
    assert_ne!(
        up_json["data"]["delete_hash"].as_str(),
        inst_json["data"]["delete_hash"].as_str()
    );
    assert_eq!(
        srv.state
            .repos
            .storage_objects
            .find_by_id(img1_rec.object_id)
            .await
            .unwrap()
            .unwrap()
            .ref_count,
        2
    );

    // Confirm atomic album membership.
    let alb_imgs = srv
        .client
        .get(format!(
            "{}/api/v1/albums/{alice_album}/images",
            srv.base_url
        ))
        .header(header::COOKIE, &alice_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(alb_imgs.status(), StatusCode::OK);
    let alb_json: Value = alb_imgs.json().await.unwrap();
    assert_eq!(alb_json["data"]["total"], 1);
    assert_eq!(alb_json["data"]["items"][0]["id"], img2_id);

    // Confirm audit log recorded instant upload flag.
    let audit = srv
        .state
        .repos
        .audit_logs
        .list(
            &xlmage_core::AuditLogFilter {
                action: Some("image.upload".to_string()),
                target_id: Some(img2_id.clone()),
                ..Default::default()
            },
            xlmage_core::Pagination::new(10, 0),
        )
        .await
        .unwrap();
    assert_eq!(audit.total, 1);
    assert_eq!(audit.items[0].details_json["instant"], true);
    assert_eq!(audit.items[0].details_json["deduplicated"], true);

    // Confirm Bob cannot instant-upload his own object into Alice's album.
    let bob_png = make_png(18, 18, 33);
    let bob_up = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &bob_cookie)
        .header("x-csrf-token", &bob_csrf)
        .multipart(Form::new().part(
            "file",
            Part::bytes(bob_png)
                .file_name("bob.png")
                .mime_str("image/png")
                .unwrap(),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_up.status(), StatusCode::CREATED);
    let bob_up_json: Value = bob_up.json().await.unwrap();
    let bob_b3 = bob_up_json["data"]["blake3"].as_str().unwrap().to_string();
    let bob_img_id = bob_up_json["data"]["id"].as_str().unwrap().to_string();
    let bob_img_rec = srv
        .state
        .repos
        .images
        .find_by_short_id(&bob_img_id)
        .await
        .unwrap()
        .unwrap();

    let bob_bad_album = srv
        .client
        .post(format!("{}/api/v1/upload/instant", srv.base_url))
        .header(header::COOKIE, &bob_cookie)
        .header("x-csrf-token", &bob_csrf)
        .json(&json!({ "blake3": bob_b3, "album_id": alice_album }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_bad_album.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        srv.state
            .repos
            .storage_objects
            .find_by_id(bob_img_rec.object_id)
            .await
            .unwrap()
            .unwrap()
            .ref_count,
        1
    );

    // Mutating policy (strip_exif = true) rejects instant upload with 409 Conflict.
    srv.set_group_config(
        &admin_cookie,
        &admin_csrf,
        DEFAULT_USER_GROUP_ID,
        json!({
            "can_upload": true,
            "max_file_bytes": 5 * 1024 * 1024,
            "allowed_mimes": ["image/png", "image/svg+xml"],
            "max_concurrency": 3,
            "rate_per_minute": 60,
            "rate_per_hour": 300,
            "rate_per_day": 1000,
            "strip_exif": true,
            "save_format": "original",
            "save_quality": 85
        }),
    )
    .await;
    let mutating_reject = srv
        .client
        .post(format!("{}/api/v1/upload/instant", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "blake3": stored_b3 }))
        .send()
        .await
        .unwrap();
    assert_eq!(mutating_reject.status(), StatusCode::CONFLICT);

    // Switch back to non-mutating and test SVG downgrade + max_file_bytes downgrade enforcement.
    srv.set_group_config(
        &admin_cookie,
        &admin_csrf,
        DEFAULT_USER_GROUP_ID,
        TestServer::non_mutating_config(5 * 1024 * 1024, &["image/png", "image/svg+xml"]),
    )
    .await;
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"></svg>"#;
    let svg_b3 = blake3::hash(svg).to_hex().to_string();
    let svg_up = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .multipart(Form::new().part(
            "file",
            Part::bytes(svg.to_vec())
                .file_name("icon.svg")
                .mime_str("image/svg+xml")
                .unwrap(),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(svg_up.status(), StatusCode::CREATED);

    // Disable SVG uploads -> instant upload MUST return 415.
    let disable_svg = srv
        .client
        .put(format!("{}/api/v1/admin/settings", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({
            "site_name": "xlmage-edge",
            "site_description": null,
            "allow_registration": false,
            "allow_url_fetch": false,
            "allow_svg_upload": false,
            "openapi_enabled": true,
            "allow_public_gallery": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(disable_svg.status(), StatusCode::OK);
    let svg_inst = srv
        .client
        .post(format!("{}/api/v1/upload/instant", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "blake3": svg_b3 }))
        .send()
        .await
        .unwrap();
    assert_eq!(svg_inst.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // Lower max_file_bytes below stored_size -> instant upload MUST return 413.
    srv.set_group_config(
        &admin_cookie,
        &admin_csrf,
        DEFAULT_USER_GROUP_ID,
        TestServer::non_mutating_config(stored_size.saturating_sub(1).max(1), &["image/png"]),
    )
    .await;
    let too_large = srv
        .client
        .post(format!("{}/api/v1/upload/instant", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "blake3": stored_b3 }))
        .send()
        .await
        .unwrap();
    assert_eq!(too_large.status(), StatusCode::PAYLOAD_TOO_LARGE);

    // Restore limit, delete img1 (img2 stays readable), delete img2 (ref_count -> 0 / deleting).
    srv.set_group_config(
        &admin_cookie,
        &admin_csrf,
        DEFAULT_USER_GROUP_ID,
        TestServer::non_mutating_config(5 * 1024 * 1024, &["image/png"]),
    )
    .await;
    let del1 = srv
        .client
        .delete(format!("{}/api/v1/images/{img1_id}", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(del1.status(), StatusCode::OK);
    let read2 = srv
        .client
        .get(format!("{}/r/{img2_id}", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(read2.status(), StatusCode::OK);
    let del2 = srv
        .client
        .delete(format!("{}/api/v1/images/{img2_id}", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(del2.status(), StatusCode::OK);

    // Deleted object can no longer be instant-uploaded (404).
    let after_del = srv
        .client
        .post(format!("{}/api/v1/upload/instant", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "blake3": stored_b3 }))
        .send()
        .await
        .unwrap();
    assert_eq!(after_del.status(), StatusCode::NOT_FOUND);
    assert_eq!(expected_b3, stored_b3);
    assert_eq!(count_temp_upload_files(&srv.ws), 0);
}

#[tokio::test]
async fn upload_with_missing_album_leaves_no_orphan_storage_object_or_temp_file() {
    let srv = TestServer::start("missing-album").await;
    let (admin_cookie, admin_csrf, admin_id) = srv.setup_admin().await;
    srv.set_group_config(
        &admin_cookie,
        &admin_csrf,
        DEFAULT_USER_GROUP_ID,
        TestServer::non_mutating_config(5 * 1024 * 1024, &["image/png"]),
    )
    .await;

    let png = make_png(16, 16, 5);
    let png_b3 = blake3::hash(&png).to_hex().to_string();
    let resp = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .multipart(
            Form::new()
                .text("album_id", "missingAlb12")
                .part(
                    "file",
                    Part::bytes(png)
                        .file_name("orphan.png")
                        .mime_str("image/png")
                        .unwrap(),
                ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::NOT_FOUND);
    assert!(
        srv.state
            .repos
            .storage_objects
            .find_active_by_dedup(admin_id, 1, &png_b3)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(count_temp_upload_files(&srv.ws), 0);
}

fn crc32_ieee(bytes: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
        }
    }
    !crc
}

/// Builds a valid PNG of an exact byte size by inserting an ancillary `tEXt` chunk before `IEND`.
fn make_exact_size_png(target_len: usize) -> Vec<u8> {
    let base = make_png(1, 1, 42);
    // PNG ends with 12-byte IEND chunk (4 len + 4 type + 4 crc).
    let iend_start = base.len() - 12;
    let chunk_overhead = 12 + 2; // length(4) + "tEXt"(4) + "k\0"(2) + crc(4)
    assert!(
        target_len >= base.len() + chunk_overhead,
        "target_len too small for PNG padding"
    );
    let pad_len = target_len - base.len() - chunk_overhead;

    let mut out = Vec::with_capacity(target_len);
    out.extend_from_slice(&base[..iend_start]);

    let data_len = 2 + pad_len;
    out.extend_from_slice(&(data_len as u32).to_be_bytes());
    let crc_start = out.len();
    out.extend_from_slice(b"tEXt");
    out.extend_from_slice(b"k\0");
    out.resize(out.len() + pad_len, b'A');
    let crc = crc32_ieee(&out[crc_start..]);
    out.extend_from_slice(&crc.to_be_bytes());

    out.extend_from_slice(&base[iend_start..]);
    assert_eq!(out.len(), target_len);
    out
}

#[tokio::test]
async fn upload_4mib_boundary_and_spill_cleanup_on_success_and_error() {
    const FOUR_MIB: usize = 4 * 1024 * 1024;
    let srv = TestServer::start("4mib-boundary").await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;
    srv.set_group_config(
        &admin_cookie,
        &admin_csrf,
        DEFAULT_USER_GROUP_ID,
        TestServer::non_mutating_config(8 * 1024 * 1024, &["image/png"]),
    )
    .await;

    // 1. Exact 4 MiB valid PNG (stays in memory).
    let exact_png = make_exact_size_png(FOUR_MIB);
    let exact_b3 = blake3::hash(&exact_png).to_hex().to_string();
    let r1 = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .multipart(Form::new().part(
            "file",
            Part::bytes(exact_png)
                .file_name("exact_4mib.png")
                .mime_str("image/png")
                .unwrap(),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r1.status(), StatusCode::CREATED);
    let j1: Value = r1.json().await.unwrap();
    assert_eq!(j1["data"]["size"], FOUR_MIB as u64);
    assert_eq!(j1["data"]["blake3"], exact_b3);
    assert_eq!(count_temp_upload_files(&srv.ws), 0);

    // 2. Exact 4 MiB + 1 valid PNG (spills to temp file, reads once, cleans up on success).
    let spill_png = make_exact_size_png(FOUR_MIB + 1);
    let spill_b3 = blake3::hash(&spill_png).to_hex().to_string();
    let r2 = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .multipart(Form::new().part(
            "file",
            Part::bytes(spill_png)
                .file_name("spill_4mib_plus_1.png")
                .mime_str("image/png")
                .unwrap(),
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(r2.status(), StatusCode::CREATED);
    let j2: Value = r2.json().await.unwrap();
    assert_eq!(j2["data"]["size"], (FOUR_MIB + 1) as u64);
    assert_eq!(j2["data"]["blake3"], spill_b3);
    assert_eq!(count_temp_upload_files(&srv.ws), 0);

    // 3. Exact 4 MiB + 1 invalid payload (spills to temp file, rejected by magic sniff -> cleaned up).
    let bad = vec![b'X'; FOUR_MIB + 1];
    let r3 = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .multipart(Form::new().part(
            "file",
            Part::bytes(bad)
                .file_name("fake.png")
                .mime_str("image/png")
                .unwrap(),
        ))
        .send()
        .await
        .unwrap();
    assert!(
        matches!(
            r3.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE | StatusCode::UNPROCESSABLE_ENTITY
        ),
        "unexpected status for invalid spilled upload: {}",
        r3.status()
    );
    assert_eq!(count_temp_upload_files(&srv.ws), 0);
}
