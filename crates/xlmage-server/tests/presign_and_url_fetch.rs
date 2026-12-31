//! End-to-end and security tests for `POST /api/v1/upload/from-url` (Commit 1)
//! and `POST /api/v1/upload/presign` + `/complete` (Commit 2).

use std::collections::{HashMap, VecDeque};
use std::io::Cursor;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};

use async_trait::async_trait;
use axum::http::{HeaderMap, HeaderValue, header as http_header};
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bytes::Bytes;
use futures_core::Stream;
use image::{ImageFormat, Rgba, RgbaImage};
use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use url::Url;
use xlmage_core::config::{
    AppConfig, DatabaseConfig, MediaConfig, SecurityConfig, ServerConfig, WorkerConfig,
};
use xlmage_core::security::{KeyContext, generate_master_key_base64};
use xlmage_core::{
    ByteStream, CoreError, ObjectMetadata, PresignedUrl, PutObjectRequest, StorageBackend,
    StorageCapability, now_utc_ms,
};
use xlmage_server::auth::hmac_sha256;
use xlmage_server::upload::presign::{
    execute_presign_complete_with_backend, execute_presign_with_backend,
};
use xlmage_server::upload::url_fetch::{
    HopByteStream, HopResponse, UrlHopFetcher, execute_upload_from_url_with_fetcher,
};
use xlmage_server::{AppState, build_router, init_state};
use xlmage_shared::{
    ApiErrorCode, CompletePresignUploadRequest, DEFAULT_USER_GROUP_ID, ImageVisibility,
    PresignUploadRequest, ShortId, StorageDriver, UploadFromUrlRequest,
};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xlmage-presign-url-{name}-{}-{seq}",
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
    async fn start(name: &str, allow_url_fetch: bool) -> Self {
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
                global_max_body_bytes: 512 * 1024,
                request_timeout_secs: 30,
                ..ServerConfig::default()
            },
            security: SecurityConfig {
                master_key: Some((*master_key).clone()),
                master_key_file: None,
                allow_registration: false,
                allow_url_fetch,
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
        let token = "presign-url-setup-token-0123456789";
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

    async fn create_token(&self, cookie: &str, csrf: &str, scopes: &[&str]) -> String {
        let resp = self
            .client
            .post(format!("{}/api/v1/tokens", self.base_url))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .json(&json!({ "name": "test-tok", "scopes": scopes }))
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

    async fn set_settings(&self, admin_cookie: &str, admin_csrf: &str, allow_url_fetch: bool) {
        let resp = self
            .client
            .put(format!("{}/api/v1/admin/settings", self.base_url))
            .header(header::COOKIE, admin_cookie)
            .header("x-csrf-token", admin_csrf)
            .json(&json!({
                "site_name": "xlmage-test",
                "site_description": null,
                "allow_registration": false,
                "allow_url_fetch": allow_url_fetch,
                "allow_svg_upload": false,
                "openapi_enabled": true,
                "allow_public_gallery": true
            }))
            .send()
            .await
            .expect("update settings");
        assert_eq!(resp.status(), StatusCode::OK);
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
}

fn make_png(width: u32, height: u32, seed: u8) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = Rgba([
            (x as u8).wrapping_add(seed),
            (y as u8).wrapping_mul(5),
            seed.wrapping_mul(11),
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

struct ChunkStream {
    chunks: VecDeque<Bytes>,
}

impl Stream for ChunkStream {
    type Item = Result<Bytes, CoreError>;

    fn poll_next(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        Poll::Ready(self.chunks.pop_front().map(Ok))
    }
}

fn byte_stream(chunks: Vec<Vec<u8>>) -> HopByteStream {
    Box::pin(ChunkStream {
        chunks: chunks.into_iter().map(Bytes::from).collect(),
    })
}

struct ScriptedHop {
    status: u16,
    location: Option<String>,
    content_length: Option<u64>,
    chunks: Vec<Vec<u8>>,
}

struct MockHopFetcher {
    hops: Mutex<VecDeque<ScriptedHop>>,
    visited: Mutex<Vec<String>>,
}

impl MockHopFetcher {
    fn new(hops: Vec<ScriptedHop>) -> Self {
        Self {
            hops: Mutex::new(hops.into()),
            visited: Mutex::new(Vec::new()),
        }
    }

    fn visited_urls(&self) -> Vec<String> {
        self.visited.lock().unwrap().clone()
    }
}

#[async_trait]
impl UrlHopFetcher for MockHopFetcher {
    async fn fetch_hop(&self, validated_url: &Url) -> Result<HopResponse, CoreError> {
        self.visited
            .lock()
            .unwrap()
            .push(validated_url.to_string());
        let hop = self
            .hops
            .lock()
            .unwrap()
            .pop_front()
            .expect("unexpected extra hop");
        Ok(HopResponse {
            status: hop.status,
            location: hop.location,
            content_length: hop.content_length,
            body: byte_stream(hop.chunks),
        })
    }
}

fn bearer_headers(token: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    headers.insert(
        http_header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
    );
    headers
}

#[tokio::test]
async fn url_fetch_enforces_auth_csrf_scope_can_upload_and_dual_flag_gate() {
    // 1. Static config allow_url_fetch = false blocks even when runtime setting is true.
    let srv_cfg_off = TestServer::start("url-cfg-off", false).await;
    let (admin_cookie, admin_csrf) = srv_cfg_off.setup_admin().await;
    srv_cfg_off.set_settings(&admin_cookie, &admin_csrf, true).await;
    let resp = srv_cfg_off
        .client
        .post(format!("{}/api/v1/upload/from-url", srv_cfg_off.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({ "url": "https://93.184.216.34/pic.png" }))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);

    // 2. Static config true + runtime setting false also blocks with 403.
    let srv = TestServer::start("url-auth-gates", true).await;
    let (admin_cookie, admin_csrf) = srv.setup_admin().await;
    srv.create_user(&admin_cookie, &admin_csrf, "alice", "AlicePass!12345")
        .await;
    let (alice_cookie, alice_csrf) = srv.login("alice", "AlicePass!12345").await;
    let read_tok = srv.create_token(&alice_cookie, &alice_csrf, &["read"]).await;
    let upload_tok = srv
        .create_token(&alice_cookie, &alice_csrf, &["upload"])
        .await;

    srv.set_settings(&admin_cookie, &admin_csrf, false).await;
    let runtime_off = srv
        .client
        .post(format!("{}/api/v1/upload/from-url", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {upload_tok}"))
        .json(&json!({ "url": "https://93.184.216.34/pic.png" }))
        .send()
        .await
        .unwrap();
    assert_eq!(runtime_off.status(), StatusCode::FORBIDDEN);

    srv.set_settings(&admin_cookie, &admin_csrf, true).await;

    // Anonymous -> 401
    let anon = srv
        .client
        .post(format!("{}/api/v1/upload/from-url", srv.base_url))
        .json(&json!({ "url": "https://93.184.216.34/pic.png" }))
        .send()
        .await
        .unwrap();
    assert_eq!(anon.status(), StatusCode::UNAUTHORIZED);

    // Missing CSRF -> 403
    let no_csrf = srv
        .client
        .post(format!("{}/api/v1/upload/from-url", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .json(&json!({ "url": "https://93.184.216.34/pic.png" }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);

    // Read-only API token -> 403
    let read_only = srv
        .client
        .post(format!("{}/api/v1/upload/from-url", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {read_tok}"))
        .json(&json!({ "url": "https://93.184.216.34/pic.png" }))
        .send()
        .await
        .unwrap();
    assert_eq!(read_only.status(), StatusCode::FORBIDDEN);

    // Role group with can_upload = false -> 403
    srv.set_group_config(
        &admin_cookie,
        &admin_csrf,
        DEFAULT_USER_GROUP_ID,
        json!({
            "can_upload": false,
            "max_file_bytes": 256 * 1024,
            "allowed_mimes": ["image/png"],
            "max_concurrency": 2,
            "rate_per_minute": 60,
            "rate_per_hour": 300,
            "rate_per_day": 1000,
            "strip_exif": false,
            "save_format": "original",
            "save_quality": 85
        }),
    )
    .await;
    let group_disabled = srv
        .client
        .post(format!("{}/api/v1/upload/from-url", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {upload_tok}"))
        .json(&json!({ "url": "https://93.184.216.34/pic.png" }))
        .send()
        .await
        .unwrap();
    assert_eq!(group_disabled.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn url_fetch_blocks_ssrf_targets_on_http_endpoint() {
    let srv = TestServer::start("url-ssrf-http", true).await;
    let (admin_cookie, admin_csrf) = srv.setup_admin().await;
    srv.set_settings(&admin_cookie, &admin_csrf, true).await;

    let blocked_urls = [
        "http://127.0.0.1/a.png",
        "http://localhost/a.png",
        "http://sub.localhost/a.png",
        "http://[::1]/a.png",
        "http://10.0.0.1/a.png",
        "http://172.16.0.1/a.png",
        "http://192.168.1.1/a.png",
        "http://169.254.169.254/latest/meta-data/",
        "http://metadata.google.internal/computeMetadata/v1/",
        "http://[::ffff:127.0.0.1]/a.png",
        "http://[2001:0000:4136:e378:8000:63bf:3fff:fdd2]/a.png",
        "file:///etc/passwd",
        "ftp://93.184.216.34/a.png",
        "gopher://93.184.216.34/1",
        "http://user:pass@93.184.216.34/a.png",
        "http://93.184.216.34:8080/a.png",
    ];

    for bad_url in blocked_urls {
        let resp = srv
            .client
            .post(format!("{}/api/v1/upload/from-url", srv.base_url))
            .header(header::COOKIE, &admin_cookie)
            .header("x-csrf-token", &admin_csrf)
            .json(&json!({ "url": bad_url }))
            .send()
            .await
            .unwrap();
        assert_eq!(
            resp.status(),
            StatusCode::UNPROCESSABLE_ENTITY,
            "expected 422 for {bad_url}"
        );
        let body: Value = resp.json().await.unwrap();
        assert_eq!(
            body["code"], "ssrf_blocked",
            "expected ssrf_blocked code for {bad_url}"
        );
    }
}

#[tokio::test]
async fn url_fetch_validates_redirects_enforces_streaming_cap_and_persists_with_audit() {
    let srv = TestServer::start("url-redirects-cap", true).await;
    let (admin_cookie, admin_csrf) = srv.setup_admin().await;
    srv.set_settings(&admin_cookie, &admin_csrf, true).await;
    srv.set_group_config(
        &admin_cookie,
        &admin_csrf,
        DEFAULT_USER_GROUP_ID,
        json!({
            "can_upload": true,
            "max_file_bytes": 4096,
            "allowed_mimes": ["image/png"],
            "max_concurrency": 3,
            "rate_per_minute": 60,
            "rate_per_hour": 300,
            "rate_per_day": 1000,
            "strip_exif": false,
            "save_format": "original",
            "save_quality": 85
        }),
    )
    .await;
    srv.create_user(&admin_cookie, &admin_csrf, "alice", "AlicePass!12345")
        .await;
    let (alice_cookie, alice_csrf) = srv.login("alice", "AlicePass!12345").await;
    let album_id = srv.create_album(&alice_cookie, &alice_csrf, "Fetched").await;
    let tok = srv
        .create_token(&alice_cookie, &alice_csrf, &["upload"])
        .await;
    let headers = bearer_headers(&tok);

    // 1. Redirect to loopback / metadata / private IPv4 must be rejected BEFORE connecting.
    for target in [
        "http://127.0.0.1/secret.png",
        "http://169.254.169.254/latest/meta-data/",
        "http://10.2.3.4/internal.png",
    ] {
        let fetcher = MockHopFetcher::new(vec![ScriptedHop {
            status: 302,
            location: Some(target.to_string()),
            content_length: None,
            chunks: vec![],
        }]);
        let err = execute_upload_from_url_with_fetcher(
            &srv.state,
            &headers,
            "203.0.113.10",
            UploadFromUrlRequest {
                url: "https://93.184.216.34/start.png".to_string(),
                filename: None,
                strategy_id: None,
                album_id: None,
                visibility: None,
                expires_in_seconds: None,
            },
            "/api/v1/upload/from-url",
            "trace-redir",
            &fetcher,
        )
        .await
        .expect_err("redirect to private target must fail");
        assert_eq!(err.code, xlmage_shared::ApiErrorCode::SsrfBlocked);
        assert_eq!(
            fetcher.visited_urls(),
            vec!["https://93.184.216.34/start.png".to_string()]
        );
    }

    // 2. Exceeding max 5 redirects fails cleanly.
    let too_many = MockHopFetcher::new(
        (0..6)
            .map(|i| ScriptedHop {
                status: 302,
                location: Some(format!("https://93.184.216.34/hop{}", i + 1)),
                content_length: None,
                chunks: vec![],
            })
            .collect(),
    );
    let err = execute_upload_from_url_with_fetcher(
        &srv.state,
        &headers,
        "203.0.113.10",
        UploadFromUrlRequest {
            url: "https://93.184.216.34/hop0".to_string(),
            filename: None,
            strategy_id: None,
            album_id: None,
            visibility: None,
            expires_in_seconds: None,
        },
        "/api/v1/upload/from-url",
        "trace-hops",
        &too_many,
    )
    .await
    .expect_err("6 redirects must fail");
    assert_eq!(err.code, xlmage_shared::ApiErrorCode::InvalidRequest);
    assert_eq!(too_many.visited_urls().len(), 6);

    // 3. Streaming byte cap enforced when Content-Length is missing or spoofed small.
    for declared in [None, Some(10)] {
        let oversized = MockHopFetcher::new(vec![ScriptedHop {
            status: 200,
            location: None,
            content_length: declared,
            chunks: vec![vec![0x89; 2500], vec![0x50; 2500]],
        }]);
        let err = execute_upload_from_url_with_fetcher(
            &srv.state,
            &headers,
            "203.0.113.10",
            UploadFromUrlRequest {
                url: "https://93.184.216.34/huge.png".to_string(),
                filename: None,
                strategy_id: None,
                album_id: None,
                visibility: None,
                expires_in_seconds: None,
            },
            "/api/v1/upload/from-url",
            "trace-cap",
            &oversized,
        )
        .await
        .expect_err("oversized stream must fail");
        assert_eq!(err.code, xlmage_shared::ApiErrorCode::FileTooLarge);
        assert_eq!(count_temp_upload_files(&srv.ws), 0);
    }

    // 4. Non-image HTML payload rejected by magic-byte sniffing.
    let html_fetcher = MockHopFetcher::new(vec![ScriptedHop {
        status: 200,
        location: None,
        content_length: None,
        chunks: vec![b"<html><body>not an image</body></html>".to_vec()],
    }]);
    let err = execute_upload_from_url_with_fetcher(
        &srv.state,
        &headers,
        "203.0.113.10",
        UploadFromUrlRequest {
            url: "https://93.184.216.34/fake.png".to_string(),
            filename: None,
            strategy_id: None,
            album_id: None,
            visibility: None,
            expires_in_seconds: None,
        },
        "/api/v1/upload/from-url",
        "trace-html",
        &html_fetcher,
    )
    .await
    .expect_err("html payload must fail");
    assert_eq!(err.code, xlmage_shared::ApiErrorCode::MimeNotAllowed);

    // 5. Authorized valid relative redirect chain persists image + album + audit source=url_fetch.
    let png = make_png(24, 24, 17);
    let ok_fetcher = MockHopFetcher::new(vec![
        ScriptedHop {
            status: 301,
            location: Some("/assets/final.png".to_string()),
            content_length: None,
            chunks: vec![],
        },
        ScriptedHop {
            status: 200,
            location: None,
            content_length: Some(png.len() as u64),
            chunks: vec![png[..png.len() / 2].to_vec(), png[png.len() / 2..].to_vec()],
        },
    ]);
    let data = execute_upload_from_url_with_fetcher(
        &srv.state,
        &headers,
        "203.0.113.10",
        UploadFromUrlRequest {
            url: "https://93.184.216.34/start".to_string(),
            filename: None,
            strategy_id: None,
            album_id: Some(ShortId::parse(&album_id).unwrap()),
            visibility: Some(ImageVisibility::Private),
            expires_in_seconds: Some(3600),
        },
        "/api/v1/upload/from-url",
        "trace-ok",
        &ok_fetcher,
    )
    .await
    .expect("valid url fetch");

    assert_eq!(data.filename, "final.png");
    assert_eq!(data.mime, "image/png");
    assert_eq!(data.visibility, ImageVisibility::Private);
    assert!(data.expires_at.is_some());
    assert!(!data.deduplicated);

    let audit = srv
        .state
        .repos
        .audit_logs
        .list(
            &xlmage_core::AuditLogFilter {
                action: Some("image.upload".to_string()),
                target_id: Some(data.id.to_string()),
                ..Default::default()
            },
            xlmage_core::Pagination::new(10, 0),
        )
        .await
        .unwrap();
    assert_eq!(audit.total, 1);
    assert_eq!(audit.items[0].details_json["source"], "url_fetch");

    // 6. Second fetch of identical bytes deduplicates cleanly.
    let dedup_fetcher = MockHopFetcher::new(vec![ScriptedHop {
        status: 200,
        location: None,
        content_length: None,
        chunks: vec![png],
    }]);
    let data2 = execute_upload_from_url_with_fetcher(
        &srv.state,
        &headers,
        "203.0.113.10",
        UploadFromUrlRequest {
            url: "https://93.184.216.34/dup.png".to_string(),
            filename: Some("../../dup_copy.png".to_string()),
            strategy_id: None,
            album_id: None,
            visibility: Some(ImageVisibility::Public),
            expires_in_seconds: None,
        },
        "/api/v1/upload/from-url",
        "trace-dup",
        &dedup_fetcher,
    )
    .await
    .expect("dedup url fetch");
    assert!(data2.deduplicated);
    assert_eq!(data2.filename, "dup_copy.png");
}

// ---------------------------------------------------------------------------
// Presigned PUT upload & completion tests
// ---------------------------------------------------------------------------

struct MockPresignBackend {
    strategy_id: i64,
    objects: Mutex<HashMap<String, Bytes>>,
    deleted: Mutex<Vec<String>>,
    spoof_head_size: Mutex<Option<u64>>,
    last_put_key: Mutex<Option<String>>,
}

impl MockPresignBackend {
    fn new(strategy_id: i64) -> Arc<Self> {
        Arc::new(Self {
            strategy_id,
            objects: Mutex::new(HashMap::new()),
            deleted: Mutex::new(Vec::new()),
            spoof_head_size: Mutex::new(None),
            last_put_key: Mutex::new(None),
        })
    }

    fn put_raw(&self, key: &str, data: Vec<u8>) {
        self.objects
            .lock()
            .unwrap()
            .insert(key.to_string(), Bytes::from(data));
    }

    fn contains(&self, key: &str) -> bool {
        self.objects.lock().unwrap().contains_key(key)
    }

    fn deleted_keys(&self) -> Vec<String> {
        self.deleted.lock().unwrap().clone()
    }

    fn last_key(&self) -> String {
        self.last_put_key.lock().unwrap().clone().expect("last key")
    }

    fn set_spoof_head_size(&self, size: Option<u64>) {
        *self.spoof_head_size.lock().unwrap() = size;
    }
}

#[async_trait]
impl StorageBackend for MockPresignBackend {
    fn strategy_id(&self) -> i64 {
        self.strategy_id
    }

    fn driver(&self) -> StorageDriver {
        StorageDriver::S3
    }

    fn capability(&self) -> StorageCapability {
        StorageCapability {
            supports_presign_get: true,
            supports_presign_put: true,
            multipart_min_part_bytes: Some(5 * 1024 * 1024),
        }
    }

    async fn put_stream(&self, req: PutObjectRequest, mut stream: ByteStream) -> Result<(), CoreError> {
        let mut buf = Vec::new();
        while let Some(item) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
            buf.extend_from_slice(&item?);
        }
        self.put_raw(&req.key, buf);
        Ok(())
    }

    async fn put_bytes(&self, req: PutObjectRequest, data: Bytes) -> Result<(), CoreError> {
        self.objects.lock().unwrap().insert(req.key, data);
        Ok(())
    }

    async fn get_stream(&self, key: &str) -> Result<ByteStream, CoreError> {
        let data = self
            .objects
            .lock()
            .unwrap()
            .get(key)
            .cloned()
            .ok_or_else(|| CoreError::NotFound("mock object not found".to_string()))?;
        let mid = data.len() / 2;
        let chunks = if mid == 0 {
            vec![data]
        } else {
            vec![data.slice(..mid), data.slice(mid..)]
        };
        Ok(Box::pin(ChunkStream {
            chunks: chunks.into_iter().collect(),
        }))
    }

    async fn head(&self, key: &str) -> Result<Option<ObjectMetadata>, CoreError> {
        let guard = self.objects.lock().unwrap();
        let Some(data) = guard.get(key) else {
            return Ok(None);
        };
        let size_bytes = self
            .spoof_head_size
            .lock()
            .unwrap()
            .unwrap_or(data.len() as u64);
        Ok(Some(ObjectMetadata {
            size_bytes,
            content_type: None,
            etag: Some("mock-etag".to_string()),
        }))
    }

    async fn delete(&self, key: &str) -> Result<(), CoreError> {
        self.objects.lock().unwrap().remove(key);
        self.deleted.lock().unwrap().push(key.to_string());
        Ok(())
    }

    async fn presign_get(
        &self,
        key: &str,
        expires_secs: u64,
        _response_content_type: Option<&str>,
    ) -> Result<Option<PresignedUrl>, CoreError> {
        Ok(Some(PresignedUrl {
            url: format!("https://mock-bucket.example.com/{key}?get=1"),
            expires_at: now_utc_ms().saturating_add((expires_secs as i64) * 1000),
        }))
    }

    async fn presign_put(
        &self,
        req: PutObjectRequest,
        expires_secs: u64,
    ) -> Result<Option<PresignedUrl>, CoreError> {
        *self.last_put_key.lock().unwrap() = Some(req.key.clone());
        Ok(Some(PresignedUrl {
            url: format!("https://mock-bucket.example.com/{}?put=1", req.key),
            expires_at: now_utc_ms().saturating_add((expires_secs as i64) * 1000),
        }))
    }

    async fn health_check(&self) -> Result<(), CoreError> {
        Ok(())
    }
}

fn sign_test_ticket(state: &AppState, payload: Value) -> String {
    let payload_b64 = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&payload).unwrap());
    let subkey = state.secret_box.derive_subkey(KeyContext::MediaHmac).unwrap();
    let mut msg = b"presign-ticket-v1:".to_vec();
    msg.extend_from_slice(payload_b64.as_bytes());
    let sig_b64 = URL_SAFE_NO_PAD.encode(hmac_sha256(&*subkey, &msg));
    format!("{payload_b64}.{sig_b64}")
}

fn make_jpeg(width: u32, height: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(width, height, |x, y| {
        image::Rgb([(x * 9) as u8, (y * 7) as u8, 128])
    });
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Jpeg)
        .expect("encode jpeg");
    buf.into_inner()
}

fn non_mutating_group_cfg(max_file_bytes: u64, allowed_mimes: &[&str]) -> Value {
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

#[tokio::test]
async fn presign_http_endpoint_rejects_auth_mutating_policy_and_local_driver() {
    let srv = TestServer::start("presign-http-reject", false).await;
    let (admin_cookie, admin_csrf) = srv.setup_admin().await;
    let alice_id = srv
        .create_user(&admin_cookie, &admin_csrf, "alice", "AlicePass!12345")
        .await;
    let bob_id = srv
        .create_user(&admin_cookie, &admin_csrf, "bob", "BobPass!1234567")
        .await;
    let (alice_cookie, alice_csrf) = srv.login("alice", "AlicePass!12345").await;
    let alice_read = srv
        .create_token(&alice_cookie, &alice_csrf, &["read"])
        .await;

    let sample_req = json!({
        "filename": "photo.png",
        "mime": "image/png",
        "size": 1024
    });

    // Auth / CSRF / scope checks on /presign.
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/upload/presign", srv.base_url))
            .json(&sample_req)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/upload/presign", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .json(&sample_req)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/upload/presign", srv.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {alice_read}"))
            .json(&sample_req)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Mutating policy (default group has strip_exif = true) -> 409 Conflict.
    let mut_resp = srv
        .client
        .post(format!("{}/api/v1/upload/presign", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&sample_req)
        .send()
        .await
        .unwrap();
    assert_eq!(mut_resp.status(), StatusCode::CONFLICT);

    // Switch to non-mutating policy: local storage driver does not support presign_put -> 409 Conflict.
    srv.set_group_config(
        &admin_cookie,
        &admin_csrf,
        DEFAULT_USER_GROUP_ID,
        non_mutating_group_cfg(64 * 1024, &["image/png"]),
    )
    .await;

    let local_resp = srv
        .client
        .post(format!("{}/api/v1/upload/presign", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&sample_req)
        .send()
        .await
        .unwrap();
    assert_eq!(local_resp.status(), StatusCode::CONFLICT);

    // Validation failures before strategy check: unlisted, svg disabled, size 0, oversized.
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/upload/presign", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .header("x-csrf-token", &alice_csrf)
            .json(&json!({ "filename": "a.png", "mime": "image/png", "size": 100, "visibility": "unlisted" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/upload/presign", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .header("x-csrf-token", &alice_csrf)
            .json(&json!({ "filename": "a.svg", "mime": "image/svg+xml", "size": 100 }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNSUPPORTED_MEDIA_TYPE
    );
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/upload/presign", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .header("x-csrf-token", &alice_csrf)
            .json(&json!({ "filename": "a.png", "mime": "image/png", "size": 0 }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/upload/presign", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .header("x-csrf-token", &alice_csrf)
            .json(&json!({ "filename": "a.png", "mime": "image/png", "size": 128 * 1024 }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::PAYLOAD_TOO_LARGE
    );

    // /complete HTTP checks: unauth, missing CSRF, read-only scope, tampered, expired, cross-user.
    let expired_ticket = sign_test_ticket(
        &srv.state,
        json!({
            "v": 1,
            "user_id": alice_id,
            "strategy_id": 1,
            "object_key": "2026/12/31/expired.png",
            "filename": "a.png",
            "expected_mime": "image/png",
            "max_size": 1024,
            "visibility": "public",
            "album_id": null,
            "expires_in_seconds": null,
            "exp": now_utc_ms() - 1_000
        }),
    );
    let bob_ticket = sign_test_ticket(
        &srv.state,
        json!({
            "v": 1,
            "user_id": bob_id,
            "strategy_id": 1,
            "object_key": "2026/12/31/bob.png",
            "filename": "bob.png",
            "expected_mime": "image/png",
            "max_size": 1024,
            "visibility": "public",
            "album_id": null,
            "expires_in_seconds": null,
            "exp": now_utc_ms() + 60_000
        }),
    );
    let mut tampered = bob_ticket.clone();
    tampered.replace_range(..1, if tampered.starts_with('a') { "b" } else { "a" });

    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/upload/presign/complete", srv.base_url))
            .json(&json!({ "upload_ticket": bob_ticket }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/upload/presign/complete", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .json(&json!({ "upload_ticket": bob_ticket }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/upload/presign/complete", srv.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {alice_read}"))
            .json(&json!({ "upload_ticket": bob_ticket }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/upload/presign/complete", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .header("x-csrf-token", &alice_csrf)
            .json(&json!({ "upload_ticket": tampered }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/upload/presign/complete", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .header("x-csrf-token", &alice_csrf)
            .json(&json!({ "upload_ticket": expired_ticket }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::GONE
    );
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/upload/presign/complete", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .header("x-csrf-token", &alice_csrf)
            .json(&json!({ "upload_ticket": bob_ticket }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
}

#[tokio::test]
async fn presign_complete_validates_cleans_up_dedups_and_blocks_replay() {
    let srv = TestServer::start("presign-mock-backend", false).await;
    let (admin_cookie, admin_csrf) = srv.setup_admin().await;
    srv.set_group_config(
        &admin_cookie,
        &admin_csrf,
        DEFAULT_USER_GROUP_ID,
        non_mutating_group_cfg(8192, &["image/png", "image/jpeg"]),
    )
    .await;

    let alice_id = srv
        .create_user(&admin_cookie, &admin_csrf, "alice", "AlicePass!12345")
        .await;
    srv.create_user(&admin_cookie, &admin_csrf, "bob", "BobPass!1234567")
        .await;
    let (alice_cookie, alice_csrf) = srv.login("alice", "AlicePass!12345").await;
    let (bob_cookie, bob_csrf) = srv.login("bob", "BobPass!1234567").await;
    let album_id = srv.create_album(&alice_cookie, &alice_csrf, "Direct").await;
    let alice_tok = srv
        .create_token(&alice_cookie, &alice_csrf, &["upload"])
        .await;
    let bob_tok = srv
        .create_token(&bob_cookie, &bob_csrf, &["upload"])
        .await;
    let alice_headers = bearer_headers(&alice_tok);
    let bob_headers = bearer_headers(&bob_tok);

    let backend = MockPresignBackend::new(1);
    let png = make_png(20, 20, 42);
    let expected_b3 = blake3::hash(&png).to_hex().to_string();

    // 1. Issue valid presign ticket; verify server-controlled key has no raw filename.
    let presigned = execute_presign_with_backend(
        &srv.state,
        &alice_headers,
        PresignUploadRequest {
            filename: "../../secret-name.png".to_string(),
            mime: "image/png".to_string(),
            size: png.len() as u64,
            strategy_id: None,
            album_id: Some(ShortId::parse(&album_id).unwrap()),
            visibility: Some(ImageVisibility::Private),
            expires_in_seconds: Some(3600),
        },
        "/api/v1/upload/presign",
        "trace-p1",
        backend.clone(),
    )
    .await
    .expect("presign ok");
    let key1 = backend.last_key();
    assert_eq!(presigned.method, "PUT");
    assert_eq!(
        presigned.headers.get("Content-Type").map(String::as_str),
        Some("image/png")
    );
    assert!(!key1.contains("secret-name"));
    assert!(key1.ends_with(".png"));

    // 2. Completing before object exists returns 404.
    let missing_err = execute_presign_complete_with_backend(
        &srv.state,
        &alice_headers,
        "203.0.113.20",
        CompletePresignUploadRequest {
            upload_ticket: presigned.upload_ticket.clone(),
        },
        "/api/v1/upload/presign/complete",
        "trace-missing",
        backend.clone(),
    )
    .await
    .expect_err("missing object must fail");
    assert_eq!(missing_err.code, ApiErrorCode::NotFound);

    // 3. Upload real PNG to mock backend; verify cross-user, tampered, expired do NOT delete it.
    backend.put_raw(&key1, png.clone());
    let cross_err = execute_presign_complete_with_backend(
        &srv.state,
        &bob_headers,
        "203.0.113.21",
        CompletePresignUploadRequest {
            upload_ticket: presigned.upload_ticket.clone(),
        },
        "/api/v1/upload/presign/complete",
        "trace-cross",
        backend.clone(),
    )
    .await
    .expect_err("cross user must fail");
    assert_eq!(cross_err.code, ApiErrorCode::Forbidden);
    assert!(backend.contains(&key1));

    // 4. Valid completion commits object + image + album + generate_variants job + audit source.
    let data1 = execute_presign_complete_with_backend(
        &srv.state,
        &alice_headers,
        "203.0.113.20",
        CompletePresignUploadRequest {
            upload_ticket: presigned.upload_ticket.clone(),
        },
        "/api/v1/upload/presign/complete",
        "trace-c1",
        backend.clone(),
    )
    .await
    .expect("complete ok");
    assert!(!data1.deduplicated);
    assert_eq!(data1.filename, "secret-name.png");
    assert_eq!(data1.blake3, expected_b3);
    assert_eq!(data1.width, Some(20));
    assert_eq!(data1.height, Some(20));
    assert_eq!(data1.visibility, ImageVisibility::Private);
    assert!(data1.expires_at.is_some());

    let img1_rec = srv
        .state
        .repos
        .images
        .find_by_short_id(data1.id.as_str())
        .await
        .unwrap()
        .unwrap();
    let jobs = srv
        .state
        .repos
        .jobs
        .list(None, None, xlmage_core::Pagination::new(10, 0))
        .await
        .unwrap();
    assert_eq!(jobs.total, 1);

    let audit = srv
        .state
        .repos
        .audit_logs
        .list(
            &xlmage_core::AuditLogFilter {
                action: Some("image.upload".to_string()),
                target_id: Some(data1.id.to_string()),
                ..Default::default()
            },
            xlmage_core::Pagination::new(10, 0),
        )
        .await
        .unwrap();
    assert_eq!(audit.total, 1);
    assert_eq!(audit.items[0].details_json["source"], "presign_put");

    // 5. Replay of completed ticket returns 409 Conflict and MUST NOT delete live key1.
    let replay_err = execute_presign_complete_with_backend(
        &srv.state,
        &alice_headers,
        "203.0.113.20",
        CompletePresignUploadRequest {
            upload_ticket: presigned.upload_ticket.clone(),
        },
        "/api/v1/upload/presign/complete",
        "trace-replay",
        backend.clone(),
    )
    .await
    .expect_err("replay must fail");
    assert_eq!(replay_err.code, ApiErrorCode::Conflict);
    assert!(backend.contains(&key1));

    // 6. Dedup hit on a second presigned upload deletes redundant key2 and bumps ref_count to 2.
    let presigned2 = execute_presign_with_backend(
        &srv.state,
        &alice_headers,
        PresignUploadRequest {
            filename: "dup.png".to_string(),
            mime: "image/png".to_string(),
            size: png.len() as u64,
            strategy_id: None,
            album_id: Some(ShortId::parse(&album_id).unwrap()),
            visibility: Some(ImageVisibility::Public),
            expires_in_seconds: None,
        },
        "/api/v1/upload/presign",
        "trace-p2",
        backend.clone(),
    )
    .await
    .expect("presign2 ok");
    let key2 = backend.last_key();
    assert_ne!(key1, key2);
    backend.put_raw(&key2, png.clone());
    let data2 = execute_presign_complete_with_backend(
        &srv.state,
        &alice_headers,
        "203.0.113.20",
        CompletePresignUploadRequest {
            upload_ticket: presigned2.upload_ticket,
        },
        "/api/v1/upload/presign/complete",
        "trace-c2",
        backend.clone(),
    )
    .await
    .expect("dedup complete ok");
    assert!(data2.deduplicated);
    assert!(backend.contains(&key1));
    assert!(!backend.contains(&key2));
    assert!(backend.deleted_keys().contains(&key2));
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

    // 7. Oversized object in head() -> 413 and deleted from backend.
    let p_big = execute_presign_with_backend(
        &srv.state,
        &alice_headers,
        PresignUploadRequest {
            filename: "big.png".to_string(),
            mime: "image/png".to_string(),
            size: 100,
            strategy_id: None,
            album_id: None,
            visibility: None,
            expires_in_seconds: None,
        },
        "/api/v1/upload/presign",
        "trace-big",
        backend.clone(),
    )
    .await
    .unwrap();
    let key_big = backend.last_key();
    backend.put_raw(&key_big, vec![0x89; 9000]);
    let big_err = execute_presign_complete_with_backend(
        &srv.state,
        &alice_headers,
        "203.0.113.20",
        CompletePresignUploadRequest {
            upload_ticket: p_big.upload_ticket,
        },
        "/api/v1/upload/presign/complete",
        "trace-big-c",
        backend.clone(),
    )
    .await
    .expect_err("oversized head must fail");
    assert_eq!(big_err.code, ApiErrorCode::FileTooLarge);
    assert!(!backend.contains(&key_big));

    // 8. Spoofed small head() with oversized stream -> 413 and deleted from backend.
    let p_spoof = execute_presign_with_backend(
        &srv.state,
        &alice_headers,
        PresignUploadRequest {
            filename: "spoof.png".to_string(),
            mime: "image/png".to_string(),
            size: 100,
            strategy_id: None,
            album_id: None,
            visibility: None,
            expires_in_seconds: None,
        },
        "/api/v1/upload/presign",
        "trace-spoof",
        backend.clone(),
    )
    .await
    .unwrap();
    let key_spoof = backend.last_key();
    backend.put_raw(&key_spoof, vec![0x89; 9000]);
    backend.set_spoof_head_size(Some(100));
    let spoof_err = execute_presign_complete_with_backend(
        &srv.state,
        &alice_headers,
        "203.0.113.20",
        CompletePresignUploadRequest {
            upload_ticket: p_spoof.upload_ticket,
        },
        "/api/v1/upload/presign/complete",
        "trace-spoof-c",
        backend.clone(),
    )
    .await
    .expect_err("oversized stream must fail");
    backend.set_spoof_head_size(None);
    assert_eq!(spoof_err.code, ApiErrorCode::FileTooLarge);
    assert!(!backend.contains(&key_spoof));

    // 9. Fake MIME (HTML bytes) and MIME confusion (JPEG bytes for PNG ticket) -> 415 & deleted.
    for payload in [b"<html>fake</html>".to_vec(), make_jpeg(16, 16)] {
        let p_fake = execute_presign_with_backend(
            &srv.state,
            &alice_headers,
            PresignUploadRequest {
                filename: "fake.png".to_string(),
                mime: "image/png".to_string(),
                size: payload.len() as u64,
                strategy_id: None,
                album_id: None,
                visibility: None,
                expires_in_seconds: None,
            },
            "/api/v1/upload/presign",
            "trace-fake",
            backend.clone(),
        )
        .await
        .unwrap();
        let key_fake = backend.last_key();
        backend.put_raw(&key_fake, payload);
        let err = execute_presign_complete_with_backend(
            &srv.state,
            &alice_headers,
            "203.0.113.20",
            CompletePresignUploadRequest {
                upload_ticket: p_fake.upload_ticket,
            },
            "/api/v1/upload/presign/complete",
            "trace-fake-c",
            backend.clone(),
        )
        .await
        .expect_err("fake mime must fail");
        assert_eq!(err.code, ApiErrorCode::MimeNotAllowed);
        assert!(!backend.contains(&key_fake));
    }

    // 10. Corrupted image with PNG magic signature -> 422 and deleted from backend.
    let p_corrupt = execute_presign_with_backend(
        &srv.state,
        &alice_headers,
        PresignUploadRequest {
            filename: "bad.png".to_string(),
            mime: "image/png".to_string(),
            size: 32,
            strategy_id: None,
            album_id: None,
            visibility: None,
            expires_in_seconds: None,
        },
        "/api/v1/upload/presign",
        "trace-corrupt",
        backend.clone(),
    )
    .await
    .unwrap();
    let key_corrupt = backend.last_key();
    let mut corrupt = b"\x89PNG\r\n\x1a\n".to_vec();
    corrupt.extend_from_slice(&[0u8; 24]);
    backend.put_raw(&key_corrupt, corrupt);
    let corrupt_err = execute_presign_complete_with_backend(
        &srv.state,
        &alice_headers,
        "203.0.113.20",
        CompletePresignUploadRequest {
            upload_ticket: p_corrupt.upload_ticket,
        },
        "/api/v1/upload/presign/complete",
        "trace-corrupt-c",
        backend.clone(),
    )
    .await
    .expect_err("corrupt png must fail");
    assert_eq!(corrupt_err.code, ApiErrorCode::InvalidImage);
    assert!(!backend.contains(&key_corrupt));

    // 11. Policy switched to mutating between presign and complete -> 409 and deleted.
    let p_mut = execute_presign_with_backend(
        &srv.state,
        &alice_headers,
        PresignUploadRequest {
            filename: "late.png".to_string(),
            mime: "image/png".to_string(),
            size: png.len() as u64,
            strategy_id: None,
            album_id: None,
            visibility: None,
            expires_in_seconds: None,
        },
        "/api/v1/upload/presign",
        "trace-late",
        backend.clone(),
    )
    .await
    .unwrap();
    let key_mut = backend.last_key();
    backend.put_raw(&key_mut, png);
    srv.set_group_config(
        &admin_cookie,
        &admin_csrf,
        DEFAULT_USER_GROUP_ID,
        json!({
            "can_upload": true,
            "max_file_bytes": 8192,
            "allowed_mimes": ["image/png", "image/jpeg"],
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
    let mut_err = execute_presign_complete_with_backend(
        &srv.state,
        &alice_headers,
        "203.0.113.20",
        CompletePresignUploadRequest {
            upload_ticket: p_mut.upload_ticket,
        },
        "/api/v1/upload/presign/complete",
        "trace-late-c",
        backend.clone(),
    )
    .await
    .expect_err("mutating policy after presign must fail");
    assert_eq!(mut_err.code, ApiErrorCode::Conflict);
    assert!(!backend.contains(&key_mut));

    // Sanity: alice_id used cleanly.
    assert!(alice_id > 0);
    assert_eq!(count_temp_upload_files(&srv.ws), 0);
}
