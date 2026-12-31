//! End-to-end tests for Lsky Pro v1 and SM.MS v2 compatibility adapters.

use std::io::Cursor;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use image::{ImageFormat, Rgba, RgbaImage};
use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use xlmage_core::config::{
    AppConfig, CompatConfig, DatabaseConfig, MediaConfig, MountAtRoot, SecurityConfig,
    ServerConfig, WorkerConfig,
};
use xlmage_core::security::{generate_master_key_base64, hash_password};
use xlmage_core::{NewUser, now_utc_ms};
use xlmage_server::{AppState, build_router, init_state};
use xlmage_shared::{DEFAULT_USER_GROUP_ID, Permission, UserRole, UserStatus};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xlmage-compat-{name}-{}-{seq}",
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
    async fn start(name: &str, compat: CompatConfig) -> Self {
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
                global_max_body_bytes: 2 * 1024 * 1024,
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
                delete_grace_period_secs: 3600,
            },
            compat,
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

    async fn setup_admin(&self) {
        let token = "compat-setup-token-0123456789abcdef";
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
                "admin_password": "AdminPassword123!",
                "local_storage_root": self.ws.storage_root().to_str().unwrap(),
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
    }

    async fn create_user(&self, username: &str, email: &str, password: &str, role: UserRole) -> i64 {
        let pw_hash = hash_password(password).expect("hash password");
        self.state
            .repos
            .users
            .create(NewUser {
                username: username.to_string(),
                email: email.to_string(),
                password_hash: pw_hash,
                role,
                group_id: DEFAULT_USER_GROUP_ID,
                status: UserStatus::Active,
                now_ms: now_utc_ms(),
            })
            .await
            .expect("create user")
            .id
    }

    async fn login(&self, username: &str, password: &str) -> (String, String) {
        let resp = self
            .client
            .post(format!("{}/api/v1/auth/login", self.base_url))
            .json(&json!({ "username": username, "password": password }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let cookie = resp
            .headers()
            .get_all(header::SET_COOKIE)
            .iter()
            .filter_map(|v| v.to_str().ok())
            .find(|s| s.starts_with("xlmage_session="))
            .expect("session cookie")
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let body: Value = resp.json().await.unwrap();
        let csrf = body["data"]["csrf_token"].as_str().unwrap().to_string();
        (cookie, csrf)
    }

    async fn mint_token(&self, cookie: &str, csrf: &str, name: &str) -> String {
        let resp = self
            .client
            .post(format!("{}/api/v1/tokens", self.base_url))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .json(&json!({
                "name": name,
                "scopes": ["upload", "read", "delete"],
            }))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body: Value = resp.json().await.unwrap();
        body["data"]["plaintext_token"]
            .as_str()
            .unwrap()
            .to_string()
    }
}

fn make_png(width: u32, height: u32, r: u8, g: u8, b: u8) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = Rgba([
            r.wrapping_add((x % 13) as u8),
            g.wrapping_add((y % 13) as u8),
            b,
            255,
        ]);
    }
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png).unwrap();
    buf.into_inner()
}

#[tokio::test]
async fn disabled_compat_prefixes_return_404_not_spa_index() {
    let srv = TestServer::start(
        "disabled",
        CompatConfig {
            smms_enabled: false,
            lsky_enabled: false,
            mount_at_root: MountAtRoot::None,
        },
    )
    .await;

    for path in [
        "/compat/lsky/api/v1/profile",
        "/compat/lsky/api/v1/images",
        "/compat/smms/api/v2/upload_history",
        "/compat/smms/api/v2/profile",
        "/api/v2/profile",
        "/compat/unknown",
    ] {
        let resp = srv
            .client
            .get(format!("{}{path}", srv.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "expected 404 for {path}");
        let body = resp.text().await.unwrap();
        assert!(!body.contains("<html"), "must not fall back to SPA index for {path}");
    }
}

#[tokio::test]
async fn lsky_v1_compat_token_profile_upload_list_delete_and_security() {
    let srv = TestServer::start(
        "lsky",
        CompatConfig {
            smms_enabled: false,
            lsky_enabled: true,
            mount_at_root: MountAtRoot::None,
        },
    )
    .await;
    srv.setup_admin().await;
    let alice_id = srv
        .create_user("alice", "alice@example.com", "AlicePass123!", UserRole::Admin)
        .await;
    let _bob_id = srv
        .create_user("bob", "bob@example.com", "BobPass123!", UserRole::User)
        .await;

    // Bad credentials -> 401 Lsky envelope
    let r = srv
        .client
        .post(format!("{}/compat/lsky/api/v1/tokens", srv.base_url))
        .json(&json!({ "email": "alice@example.com", "password": "wrong" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["status"], false);
    assert!(body["data"].is_null());

    // Mint least-privilege token via JSON (even for admin user, must NOT carry admin scope!)
    let r = srv
        .client
        .post(format!("{}/compat/lsky/api/v1/tokens", srv.base_url))
        .json(&json!({ "email": "alice@example.com", "password": "AlicePass123!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let body: Value = r.json().await.unwrap();
    assert_eq!(body["status"], true);
    let alice_token = body["data"]["token"].as_str().unwrap().to_string();
    assert!(alice_token.starts_with("xlm_"));

    // Verify DB scopes equal export_default() without admin.
    let alice_tokens = srv
        .state
        .repos
        .api_tokens
        .list_for_user(alice_id)
        .await
        .unwrap();
    assert_eq!(alice_tokens.len(), 1);
    assert!(!alice_tokens[0].scopes.contains(Permission::Admin));
    assert!(alice_tokens[0].scopes.contains(Permission::Upload));
    assert!(alice_tokens[0].scopes.contains(Permission::Read));
    assert!(alice_tokens[0].scopes.contains(Permission::Delete));

    let admin_check = srv
        .client
        .get(format!("{}/api/v1/admin/users", srv.base_url))
        .bearer_auth(&alice_token)
        .send()
        .await
        .unwrap();
    assert_eq!(admin_check.status(), StatusCode::FORBIDDEN);

    // Form-urlencoded login works for Bob.
    let r = srv
        .client
        .post(format!("{}/compat/lsky/api/v1/tokens", srv.base_url))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body("email=bob%40example.com&password=BobPass123%21")
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let bob_token = r.json::<Value>().await.unwrap()["data"]["token"]
        .as_str()
        .unwrap()
        .to_string();

    // Forged non-image file rejected by magic-byte sniffing.
    let bad_form = reqwest::multipart::Form::new().part(
        "file",
        reqwest::multipart::Part::bytes(b"<html><script>alert(1)</script></html>".to_vec())
            .file_name("evil.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let bad_up = srv
        .client
        .post(format!("{}/compat/lsky/api/v1/upload", srv.base_url))
        .bearer_auth(&alice_token)
        .multipart(bad_form)
        .send()
        .await
        .unwrap();
    assert!(bad_up.status() == StatusCode::UNSUPPORTED_MEDIA_TYPE || bad_up.status() == StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad_up.json::<Value>().await.unwrap()["status"], false);

    // Upload private image via permission=0 and `image` field.
    let png = make_png(24, 16, 10, 40, 200);
    let form = reqwest::multipart::Form::new()
        .text("permission", "0")
        .part(
            "image",
            reqwest::multipart::Part::bytes(png.clone())
                .file_name("secret.png")
                .mime_str("image/png")
                .unwrap(),
        );
    let up = srv
        .client
        .post(format!("{}/compat/lsky/api/v1/upload", srv.base_url))
        .bearer_auth(&alice_token)
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(up.status(), StatusCode::OK);
    let up_body: Value = up.json().await.unwrap();
    assert_eq!(up_body["status"], true);
    let key = up_body["data"]["key"].as_str().unwrap().to_string();
    let size_kb = up_body["data"]["size"].as_f64().unwrap();
    assert!(size_kb > 0.0 && size_kb < 50.0, "size should be KB float, got {size_kb}");
    assert!(up_body["data"]["links"]["url"].as_str().unwrap().contains(&key));
    assert!(up_body["data"]["links"]["markdown_with_link"].as_str().unwrap().starts_with("[!["));
    assert!(up_body["data"]["links"]["thumbnail_url"].as_str().unwrap().contains("/thumb"));

    // Verify private permission was honored (anonymous gets 404).
    let anon_get = srv
        .client
        .get(format!("{}/r/{key}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(anon_get.status(), StatusCode::NOT_FOUND);

    // Profile reflects KB size and active image_num.
    let prof = srv
        .client
        .get(format!("{}/compat/lsky/api/v1/profile", srv.base_url))
        .bearer_auth(&alice_token)
        .send()
        .await
        .unwrap();
    assert_eq!(prof.status(), StatusCode::OK);
    let pdata = &prof.json::<Value>().await.unwrap()["data"];
    assert_eq!(pdata["email"], "alice@example.com");
    assert_eq!(pdata["image_num"], 1);
    assert!(pdata["size"].as_f64().unwrap() > 0.0);

    // List returns Laravel paginator shape; Bob sees empty list.
    let list_a = srv
        .client
        .get(format!("{}/compat/lsky/api/v1/images?per_page=10", srv.base_url))
        .bearer_auth(&alice_token)
        .send()
        .await
        .unwrap();
    assert_eq!(list_a.status(), StatusCode::OK);
    let la_data = &list_a.json::<Value>().await.unwrap()["data"];
    assert_eq!(la_data["current_page"], 1);
    assert_eq!(la_data["per_page"], 10);
    assert_eq!(la_data["total"], 1);
    assert_eq!(la_data["from"], 1);
    assert_eq!(la_data["to"], 1);
    assert_eq!(la_data["data"][0]["key"], key);
    assert_eq!(la_data["data"][0]["links"]["delete_url"], "");

    let list_b = srv
        .client
        .get(format!("{}/compat/lsky/api/v1/images", srv.base_url))
        .bearer_auth(&bob_token)
        .send()
        .await
        .unwrap();
    assert_eq!(list_b.status(), StatusCode::OK);
    let lb_data = &list_b.json::<Value>().await.unwrap()["data"];
    assert_eq!(lb_data["total"], 0);
    assert!(lb_data["from"].is_null());
    assert!(lb_data["to"].is_null());

    // Foreign delete -> 404; owner delete -> 200.
    let del_bob = srv
        .client
        .delete(format!("{}/compat/lsky/api/v1/images/{key}", srv.base_url))
        .bearer_auth(&bob_token)
        .send()
        .await
        .unwrap();
    assert_eq!(del_bob.status(), StatusCode::NOT_FOUND);

    let del_alice = srv
        .client
        .delete(format!("{}/compat/lsky/api/v1/images/{key}", srv.base_url))
        .bearer_auth(&alice_token)
        .send()
        .await
        .unwrap();
    assert_eq!(del_alice.status(), StatusCode::OK);
    let del_body: Value = del_alice.json().await.unwrap();
    assert_eq!(del_body["status"], true);
    assert!(del_body["data"].is_null());
}

#[tokio::test]
async fn smms_v2_compat_and_root_mount_handle_raw_token_dedup_history_and_delete() {
    let srv = TestServer::start(
        "smms",
        CompatConfig {
            smms_enabled: true,
            lsky_enabled: false,
            mount_at_root: MountAtRoot::SmmsV2,
        },
    )
    .await;
    srv.setup_admin().await;
    srv.create_user("alice", "alice@example.com", "AlicePass123!", UserRole::User)
        .await;
    srv.create_user("bob", "bob@example.com", "BobPass123!", UserRole::User)
        .await;
    let (ac, acsrf) = srv.login("alice", "AlicePass123!").await;
    let (bc, bcsrf) = srv.login("bob", "BobPass123!").await;
    let alice_token = srv.mint_token(&ac, &acsrf, "smms-alice").await;
    let bob_token = srv.mint_token(&bc, &bcsrf, "smms-bob").await;

    // Empty/invalid raw Authorization rejected with 401 + SM.MS envelope.
    let unauth = srv
        .client
        .get(format!("{}/api/v2/upload_history", srv.base_url))
        .header(header::AUTHORIZATION, "invalid_token")
        .send()
        .await
        .unwrap();
    assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);
    let ub: Value = unauth.json().await.unwrap();
    assert_eq!(ub["success"], false);
    assert_eq!(ub["code"], "unauthorized");
    assert!(ub["RequestId"].as_str().is_some_and(|s| !s.is_empty()));

    // Upload via /compat/smms/api/v2/upload with RAW token (no `Bearer ` prefix!) and `smfile`.
    let png1 = make_png(20, 20, 90, 120, 150);
    let form1 = reqwest::multipart::Form::new().part(
        "smfile",
        reqwest::multipart::Part::bytes(png1.clone())
            .file_name("one.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let up1 = srv
        .client
        .post(format!("{}/compat/smms/api/v2/upload", srv.base_url))
        .header(header::AUTHORIZATION, &alice_token)
        .multipart(form1)
        .send()
        .await
        .unwrap();
    assert_eq!(up1.status(), StatusCode::OK);
    let b1: Value = up1.json().await.unwrap();
    assert_eq!(b1["success"], true);
    assert_eq!(b1["code"], "success");
    let del_token = b1["data"]["hash"].as_str().unwrap().to_string();
    assert!(del_token.starts_with("del_"));
    assert!(b1["data"]["size"].is_u64());
    assert!(
        b1["data"]["delete"]
            .as_str()
            .unwrap()
            .contains(&format!("/compat/smms/api/v2/delete/{del_token}"))
    );

    // Repeat upload -> HTTP 200 with success=false, code="image_repeated", top-level images URL.
    let form_dup = reqwest::multipart::Form::new().part(
        "smfile",
        reqwest::multipart::Part::bytes(png1)
            .file_name("one-dup.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let up_dup = srv
        .client
        .post(format!("{}/api/v2/upload", srv.base_url))
        .header(header::AUTHORIZATION, &alice_token)
        .multipart(form_dup)
        .send()
        .await
        .unwrap();
    assert_eq!(up_dup.status(), StatusCode::OK);
    let bdup: Value = up_dup.json().await.unwrap();
    assert_eq!(bdup["success"], false);
    assert_eq!(bdup["code"], "image_repeated");
    let dup_url = bdup["images"].as_str().expect("image_repeated url");
    assert!(dup_url.starts_with(&format!("{}/r/", srv.base_url)));
    assert!(bdup["message"].as_str().unwrap().contains(dup_url));
    assert_eq!(
        srv.client.get(dup_url).send().await.unwrap().status(),
        StatusCode::OK
    );

    // Upload a second unique image via root /api/v2/upload (checks root mount prefix).
    let png2 = make_png(22, 18, 200, 10, 40);
    let form2 = reqwest::multipart::Form::new().part(
        "smfile",
        reqwest::multipart::Part::bytes(png2)
            .file_name("two.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let up2 = srv
        .client
        .post(format!("{}/api/v2/upload", srv.base_url))
        .header(header::AUTHORIZATION, &alice_token)
        .multipart(form2)
        .send()
        .await
        .unwrap();
    assert_eq!(up2.status(), StatusCode::OK);
    let b2: Value = up2.json().await.unwrap();
    assert_eq!(b2["success"], true);
    let del_token_2 = b2["data"]["hash"].as_str().unwrap().to_string();
    assert!(
        b2["data"]["delete"]
            .as_str()
            .unwrap()
            .contains(&format!("/api/v2/delete/{del_token_2}"))
    );

    // upload_history returns array, emitting short_id as `hash` (NEVER DB delete_token_hash).
    let hist = srv
        .client
        .get(format!("{}/api/v2/upload_history", srv.base_url))
        .header(header::AUTHORIZATION, &alice_token)
        .send()
        .await
        .unwrap();
    assert_eq!(hist.status(), StatusCode::OK);
    let hb: Value = hist.json().await.unwrap();
    assert_eq!(hb["success"], true);
    let arr = hb["data"].as_array().expect("data must be JSON array");
    assert_eq!(arr.len(), 3);
    assert_eq!(hb["Current Page"], 1);
    assert_eq!(hb["Count"], 3);
    for item in arr {
        let h = item["hash"].as_str().unwrap();
        let path_id = item["path"].as_str().unwrap().trim_start_matches("/r/");
        assert_eq!(h, path_id, "history hash must be short_id, never DB hash");
        assert!(h.len() <= 32);
    }
    let short_id_2 = b2["data"]["path"]
        .as_str()
        .unwrap()
        .trim_start_matches("/r/")
        .to_string();

    // Unauthenticated delete by plaintext delete token succeeds once, then 404.
    let del1 = srv
        .client
        .get(format!("{}/api/v2/delete/{del_token}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(del1.status(), StatusCode::OK);
    assert_eq!(del1.json::<Value>().await.unwrap()["success"], true);

    let del1_again = srv
        .client
        .get(format!("{}/api/v2/delete/{del_token}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(del1_again.status(), StatusCode::NOT_FOUND);
    assert_eq!(
        del1_again.json::<Value>().await.unwrap()["code"],
        "image_not_found"
    );

    // Delete by short_id fallback: unauth & foreign fail (404), owner raw-token succeeds (200).
    let del2_unauth = srv
        .client
        .get(format!("{}/api/v2/delete/{short_id_2}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(del2_unauth.status(), StatusCode::NOT_FOUND);

    let del2_bob = srv
        .client
        .get(format!("{}/api/v2/delete/{short_id_2}", srv.base_url))
        .header(header::AUTHORIZATION, &bob_token)
        .send()
        .await
        .unwrap();
    assert_eq!(del2_bob.status(), StatusCode::NOT_FOUND);

    let del2_alice = srv
        .client
        .get(format!("{}/api/v2/delete/{short_id_2}", srv.base_url))
        .header(header::AUTHORIZATION, &alice_token)
        .send()
        .await
        .unwrap();
    assert_eq!(del2_alice.status(), StatusCode::OK);
    assert_eq!(del2_alice.json::<Value>().await.unwrap()["success"], true);

    // Profile works via both POST and GET with raw token.
    for resp in [
        srv.client
            .post(format!("{}/api/v2/profile", srv.base_url))
            .header(header::AUTHORIZATION, &alice_token)
            .send()
            .await
            .unwrap(),
        srv.client
            .get(format!("{}/compat/smms/api/v2/profile", srv.base_url))
            .header(header::AUTHORIZATION, &alice_token)
            .send()
            .await
            .unwrap(),
    ] {
        assert_eq!(resp.status(), StatusCode::OK);
        let pb: Value = resp.json().await.unwrap();
        assert_eq!(pb["success"], true);
        assert_eq!(pb["data"]["username"], "alice");
        assert_eq!(pb["data"]["disk_limit"], "Unlimited");
        assert_eq!(pb["data"]["disk_limit_raw"], 0);
        assert!(pb["data"]["disk_usage_raw"].as_u64().unwrap() > 0);
    }

    // Native /api/v1/stats/overview continues working alongside /api/v2/*.
    let native = srv
        .client
        .get(format!("{}/api/v1/stats/overview", srv.base_url))
        .header(header::COOKIE, &ac)
        .send()
        .await
        .unwrap();
    assert_eq!(native.status(), StatusCode::OK);
}

#[tokio::test]
async fn lsky_v1_mount_at_root_starts_without_duplicate_route_panic() {
    let srv = TestServer::start(
        "lsky-root",
        CompatConfig {
            smms_enabled: false,
            lsky_enabled: true,
            mount_at_root: MountAtRoot::LskyV1,
        },
    )
    .await;
    srv.setup_admin().await;
    srv.create_user("alice", "alice@example.com", "AlicePass123!", UserRole::User)
        .await;

    // POST /api/v1/tokens now serves Lsky v1 envelope.
    let tok_resp = srv
        .client
        .post(format!("{}/api/v1/tokens", srv.base_url))
        .json(&json!({ "email": "alice@example.com", "password": "AlicePass123!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(tok_resp.status(), StatusCode::OK);
    let tok_body: Value = tok_resp.json().await.unwrap();
    assert_eq!(tok_body["status"], true);
    let token = tok_body["data"]["token"].as_str().unwrap().to_string();

    // GET /api/v1/profile serves Lsky v1 profile.
    let prof = srv
        .client
        .get(format!("{}/api/v1/profile", srv.base_url))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(prof.status(), StatusCode::OK);
    assert_eq!(prof.json::<Value>().await.unwrap()["status"], true);

    // Non-colliding native route /api/v1/stats/overview still works!
    let native = srv
        .client
        .get(format!("{}/api/v1/stats/overview", srv.base_url))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(native.status(), StatusCode::OK);
    assert_eq!(native.json::<Value>().await.unwrap()["code"], "ok");

    // Upload, list, and delete through /api/v1/* in Lsky format.
    let png = make_png(16, 16, 40, 80, 120);
    let form = reqwest::multipart::Form::new().part(
        "file",
        reqwest::multipart::Part::bytes(png)
            .file_name("root.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let up = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .bearer_auth(&token)
        .multipart(form)
        .send()
        .await
        .unwrap();
    assert_eq!(up.status(), StatusCode::OK);
    let key = up.json::<Value>().await.unwrap()["data"]["key"]
        .as_str()
        .unwrap()
        .to_string();

    let list = srv
        .client
        .get(format!("{}/api/v1/images", srv.base_url))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    assert_eq!(list.json::<Value>().await.unwrap()["data"]["total"], 1);

    let del = srv
        .client
        .delete(format!("{}/api/v1/images/{key}", srv.base_url))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(del.status(), StatusCode::OK);
    assert_eq!(del.json::<Value>().await.unwrap()["status"], true);
}
