//! End-to-end tests for Phase 2 flagship backend operations:
//! - Self-service password change (`POST /api/v1/auth/password`)

use std::io::Cursor;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use image::{ImageFormat, Rgba, RgbaImage};
use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use xlmage_core::config::{
    AppConfig, DatabaseConfig, MediaConfig, SecurityConfig, ServerConfig, WorkerConfig,
};
use xlmage_core::security::{generate_master_key_base64, hash_password};
use xlmage_core::{AuditLogFilter, NewUser, Pagination, now_utc_ms};
use xlmage_server::{AppState, build_router, init_state};
use xlmage_shared::{DEFAULT_USER_GROUP_ID, UserRole, UserStatus};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xlmage-flagship-{name}-{}-{seq}",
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
    async fn start(name: &str, delete_grace_period_secs: u64) -> Self {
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
            },
            ..AppConfig::default()
        };
        let _ = delete_grace_period_secs;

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
        let token = "flagship-ops-setup-token-0123456789";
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

    async fn create_user(&self, username: &str, email: &str, password: &str) -> i64 {
        let pw_hash = hash_password(password).expect("hash password");
        self.state
            .repos
            .users
            .create(NewUser {
                username: username.to_string(),
                email: email.to_string(),
                password_hash: pw_hash,
                role: UserRole::User,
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
        extract_session_and_csrf(resp).await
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

async fn extract_session_and_csrf(resp: reqwest::Response) -> (String, String) {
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

#[allow(dead_code)]
fn make_png(width: u32, height: u32, r: u8, g: u8, b: u8) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = Rgba([
            r.wrapping_add((x % 17) as u8),
            g.wrapping_add((y % 17) as u8),
            b,
            255,
        ]);
    }
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png).unwrap();
    buf.into_inner()
}

#[tokio::test]
async fn change_password_rotates_session_revokes_others_and_preserves_tokens() {
    let srv = TestServer::start("change-pw", 0).await;
    srv.setup_admin().await;
    let alice_id = srv
        .create_user("alice", "alice@example.com", "OldPassword123!")
        .await;

    // Two concurrent sessions + one API token for Alice.
    let (cookie_1, csrf_1) = srv.login("alice", "OldPassword123!").await;
    let (cookie_2, _csrf_2) = srv.login("alice", "OldPassword123!").await;
    let api_token = srv.mint_token(&cookie_1, &csrf_1, "cli-key").await;

    // Unauthenticated -> 401
    let r = srv
        .client
        .post(format!("{}/api/v1/auth/password", srv.base_url))
        .json(&json!({
            "current_password": "OldPassword123!",
            "new_password": "NewPassword456!"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // API token -> 403
    let r = srv
        .client
        .post(format!("{}/api/v1/auth/password", srv.base_url))
        .bearer_auth(&api_token)
        .json(&json!({
            "current_password": "OldPassword123!",
            "new_password": "NewPassword456!"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // Missing CSRF -> 403
    let r = srv
        .client
        .post(format!("{}/api/v1/auth/password", srv.base_url))
        .header(header::COOKIE, &cookie_1)
        .json(&json!({
            "current_password": "OldPassword123!",
            "new_password": "NewPassword456!"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::FORBIDDEN);

    // Short new password -> 400
    let r = srv
        .client
        .post(format!("{}/api/v1/auth/password", srv.base_url))
        .header(header::COOKIE, &cookie_1)
        .header("x-csrf-token", &csrf_1)
        .json(&json!({
            "current_password": "OldPassword123!",
            "new_password": "short"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // Same password -> 400
    let r = srv
        .client
        .post(format!("{}/api/v1/auth/password", srv.base_url))
        .header(header::COOKIE, &cookie_1)
        .header("x-csrf-token", &csrf_1)
        .json(&json!({
            "current_password": "OldPassword123!",
            "new_password": "OldPassword123!"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::BAD_REQUEST);

    // Wrong current password -> 401
    let r = srv
        .client
        .post(format!("{}/api/v1/auth/password", srv.base_url))
        .header(header::COOKIE, &cookie_1)
        .header("x-csrf-token", &csrf_1)
        .json(&json!({
            "current_password": "WrongPassword999!",
            "new_password": "NewPassword456!"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);

    // Valid password change -> 200 OK with rotated session & CSRF
    let r = srv
        .client
        .post(format!("{}/api/v1/auth/password", srv.base_url))
        .header(header::COOKIE, &cookie_1)
        .header("x-csrf-token", &csrf_1)
        .json(&json!({
            "current_password": "OldPassword123!",
            "new_password": "NewPassword456!"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);
    let (new_cookie, new_csrf) = extract_session_and_csrf(r).await;
    assert_ne!(new_cookie, cookie_1);
    assert_ne!(new_csrf, csrf_1);

    // Both old sessions are immediately rejected.
    for old in [&cookie_1, &cookie_2] {
        let r = srv
            .client
            .get(format!("{}/api/v1/auth/me", srv.base_url))
            .header(header::COOKIE, old)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }

    // New rotated session works.
    let r = srv
        .client
        .get(format!("{}/api/v1/auth/me", srv.base_url))
        .header(header::COOKIE, &new_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // Existing API token stays valid.
    let r = srv
        .client
        .get(format!("{}/api/v1/auth/me", srv.base_url))
        .bearer_auth(&api_token)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::OK);

    // Old password login fails; new password login succeeds.
    let r = srv
        .client
        .post(format!("{}/api/v1/auth/login", srv.base_url))
        .json(&json!({ "username": "alice", "password": "OldPassword123!" }))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    let (_cookie_3, _csrf_3) = srv.login("alice", "NewPassword456!").await;

    // Audit log recorded auth.password_change.
    let audits = srv
        .state
        .repos
        .audit_logs
        .list(
            &AuditLogFilter {
                actor_id: Some(alice_id),
                action: Some("auth.password_change".to_string()),
                ..Default::default()
            },
            Pagination::new(10, 0),
        )
        .await
        .unwrap();
    assert_eq!(audits.total, 1);
    assert_eq!(audits.items[0].target_type.as_deref(), Some("user"));
    assert_eq!(
        audits.items[0].target_id.as_deref(),
        Some(alice_id.to_string().as_str())
    );
}
