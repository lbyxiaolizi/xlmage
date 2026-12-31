//! Integration tests for root SPA shell (`/`), public gallery (`GET /api/v1/public/images`),
//! public settings (`GET /api/v1/settings/public`), self-registration (`POST /api/v1/auth/register`),
//! anonymous exports (`GET /api/v1/public/exports/{target}`), anonymous API upload hardening
//! (`POST /api/v1/upload`), and zero-JS guest upload fallback (`POST /upload`).

use std::io::Cursor;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::http::StatusCode;
use image::codecs::gif::{GifEncoder, Repeat};
use image::{Frame, ImageFormat, Rgba, RgbaImage};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, header, redirect};
use serde_json::{Value, json};
use xlmage_core::config::{
    AppConfig, DatabaseConfig, MediaConfig, SecurityConfig, ServerConfig, WorkerConfig,
};
use xlmage_core::now_utc_ms;
use xlmage_core::security::generate_master_key_base64;
use xlmage_server::{AppState, build_router, init_state};
use xlmage_shared::{DEFAULT_USER_GROUP_ID, GUEST_GROUP_ID, ImageVisibility, RoleGroupConfig};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xlmage-home-e2e-{name}-{}-{seq}",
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
        self.root.join("super-secret-storage-root-dir")
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.root);
    }
}

struct TestServer {
    _ws: TempWorkspace,
    base_url: String,
    state: AppState,
    client: Client,
    no_redirect_client: Client,
    task: tokio::task::JoinHandle<()>,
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
        let no_redirect_client = Client::builder()
            .redirect(redirect::Policy::none())
            .build()
            .expect("no-redirect client");

        Self {
            _ws: ws,
            base_url,
            state,
            client,
            no_redirect_client,
            task,
        }
    }

    async fn setup_admin(&self) -> (String, String, String) {
        let token = "test-setup-token-secret-abcdef1234";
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
                "admin_email": "private-admin@example.com",
                "admin_password": "StrongAdminPassword!1",
                "local_storage_root": self._ws.storage_root().to_str().unwrap(),
                "public_base_url": self.base_url,
            }))
            .send()
            .await
            .expect("setup init");
        assert_eq!(resp.status(), StatusCode::CREATED);

        let login_resp = self
            .client
            .post(format!("{}/api/v1/auth/login", self.base_url))
            .json(&json!({
                "username": "admin",
                "password": "StrongAdminPassword!1",
            }))
            .send()
            .await
            .expect("login");
        assert_eq!(login_resp.status(), StatusCode::OK);
        let cookie = login_resp
            .headers()
            .get(header::SET_COOKIE)
            .expect("session cookie")
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let body: Value = login_resp.json().await.expect("login json");
        let csrf = body["data"]["csrf_token"].as_str().unwrap().to_string();
        (cookie, csrf, token.to_string())
    }

    async fn enable_guest_uploads(&self, cookie: &str, csrf: &str) -> i64 {
        let strats_resp = self
            .client
            .get(format!("{}/api/v1/admin/strategies", self.base_url))
            .header(header::COOKIE, cookie)
            .send()
            .await
            .expect("list strategies");
        assert_eq!(strats_resp.status(), StatusCode::OK);
        let strats_json: Value = strats_resp.json().await.expect("strategies json");
        let strategy_id = strats_json["data"][0]["id"].as_i64().unwrap();

        let bind_resp = self
            .client
            .put(format!(
                "{}/api/v1/admin/groups/{GUEST_GROUP_ID}/strategies",
                self.base_url
            ))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .json(&json!([{ "strategy_id": strategy_id, "priority": 1 }]))
            .send()
            .await
            .expect("bind guest strategy");
        assert_eq!(bind_resp.status(), StatusCode::OK);

        let mut guest_cfg = RoleGroupConfig::guest_seed();
        guest_cfg.can_upload = true;
        guest_cfg.rate_per_minute = 10;
        let patch_resp = self
            .client
            .patch(format!(
                "{}/api/v1/admin/groups/{GUEST_GROUP_ID}",
                self.base_url
            ))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .json(&json!({ "config": guest_cfg }))
            .send()
            .await
            .expect("enable guest group");
        assert_eq!(patch_resp.status(), StatusCode::OK);
        strategy_id
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn make_png_bytes(w: u32, h: u32) -> Vec<u8> {
    let mut img = RgbaImage::new(w, h);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = Rgba([
            ((x * 19) % 255) as u8,
            ((y * 23) % 255) as u8,
            128,
            255,
        ]);
    }
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png).expect("encode png");
    out.into_inner()
}

fn make_animated_gif_bytes() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut out);
        encoder.set_repeat(Repeat::Infinite).expect("gif repeat");
        let f1 = RgbaImage::from_pixel(8, 8, Rgba([255, 0, 0, 255]));
        let f2 = RgbaImage::from_pixel(8, 8, Rgba([0, 0, 255, 255]));
        encoder
            .encode_frames([Frame::new(f1), Frame::new(f2)])
            .expect("encode animated gif");
    }
    out
}

fn assert_no_inline_script(html: &str) {
    let lower = html.to_ascii_lowercase();
    let mut offset = 0;
    while let Some(rel) = lower[offset..].find("<script") {
        let start = offset + rel;
        let gt_rel = lower[start..].find('>').expect("script closing '>'");
        let open_tag = &lower[start..=start + gt_rel];
        assert!(
            open_tag.contains("src="),
            "found inline <script> tag without external src=: {open_tag}"
        );
        let after_open = start + gt_rel + 1;
        let close_rel = lower[after_open..]
            .find("</script>")
            .expect("closing </script>");
        let body = html[after_open..after_open + close_rel].trim();
        assert!(body.is_empty(), "expected empty external script body, got: {body}");
        offset = after_open + close_rel + "</script>".len();
    }
}

#[tokio::test]
async fn home_page_default_privacy_headers_and_zero_script() {
    let srv = TestServer::start("default").await;
    let (cookie, csrf, setup_token) = srv.setup_admin().await;

    // Upload a private image so we can verify private filenames never leak onto `/`.
    let form = Form::new()
        .part(
            "file",
            Part::bytes(make_png_bytes(16, 16))
                .file_name("top-secret-private-asset.png")
                .mime_str("image/png")
                .unwrap(),
        )
        .text("visibility", "private");
    let up = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .multipart(form)
        .send()
        .await
        .expect("admin private upload");
    assert_eq!(up.status(), StatusCode::CREATED);

    let resp = srv
        .client
        .get(format!("{}/", srv.base_url))
        .send()
        .await
        .expect("GET /");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/html; charset=utf-8"
    );
    assert_eq!(resp.headers().get(header::CACHE_CONTROL).unwrap(), "no-cache");
    assert!(resp.headers().get("cross-origin-opener-policy").is_none());
    assert!(resp.headers().get("cross-origin-embedder-policy").is_none());
    let csp = resp
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .expect("ADMIN_CSP header")
        .to_str()
        .unwrap();
    assert!(csp.contains("default-src 'self'"));
    assert!(csp.contains("'wasm-unsafe-eval'"));
    let etag = resp
        .headers()
        .get(header::ETAG)
        .expect("ETag header")
        .to_str()
        .unwrap()
        .to_string();

    let html = resp.text().await.expect("home html");
    assert!(html.contains("<title>xlmage</title>"));
    assert!(html.contains("<meta name=\"description\""));
    assert_no_inline_script(&html);
    assert!(!html.contains("onerror="));
    assert!(!html.contains("onclick="));
    assert!(!html.contains("onload="));

    // Privacy redline: never expose emails, private filenames, storage paths, or setup tokens.
    assert!(!html.contains("private-admin@example.com"));
    assert!(!html.contains("top-secret-private-asset.png"));
    assert!(!html.contains("super-secret-storage-root-dir"));
    assert!(!html.contains(&setup_token));

    // Conditional request with matching ETag returns 304 Not Modified.
    let not_mod = srv
        .client
        .get(format!("{}/", srv.base_url))
        .header(header::IF_NONE_MATCH, &etag)
        .send()
        .await
        .expect("GET / If-None-Match");
    assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);

    // All public SPA shell routes return 200 with no-cache and ADMIN_CSP.
    for path in ["/explore", "/history", "/login", "/register", "/api-docs", "/admin", "/admin/"] {
        let r = srv
            .client
            .get(format!("{}{path}", srv.base_url))
            .send()
            .await
            .expect("GET spa route");
        assert_eq!(r.status(), StatusCode::OK, "expected 200 for {path}");
        assert_eq!(r.headers().get(header::CACHE_CONTROL).unwrap(), "no-cache");
        assert!(r.headers().get("cross-origin-opener-policy").is_none());
        assert!(r.headers().get("cross-origin-embedder-policy").is_none());
        assert!(r.headers().get(header::ETAG).is_some());
    }

    // Missing extensioned paths, traversal, and unknown reserved prefixes MUST return 404.
    for missing in [
        "/missing.wasm",
        "/app.js",
        "/admin/missing.wasm",
        "/api/v1/does-not-exist",
        "/i/a/b",
        "/s/a/b/c",
        "/r/a/b/c",
        "/..%2fetc%2fpasswd",
    ] {
        let r = srv
            .client
            .get(format!("{}{missing}", srv.base_url))
            .send()
            .await
            .expect("GET missing path");
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "expected 404 for {missing}");
        assert!(r.headers().get("cross-origin-opener-policy").is_none());
        assert!(r.headers().get("cross-origin-embedder-policy").is_none());
    }

    // Public settings reflect default disabled guest upload and enabled gallery/openapi.
    let pub_settings: Value = srv
        .client
        .get(format!("{}/api/v1/settings/public", srv.base_url))
        .send()
        .await
        .expect("GET /api/v1/settings/public")
        .json()
        .await
        .expect("settings json");
    let data = &pub_settings["data"];
    assert_eq!(data["allow_public_gallery"], true);
    assert_eq!(data["guest_upload_enabled"], false);
    assert_eq!(data["guest_max_file_bytes"], 0);
    assert_eq!(data["guest_allowed_mimes"], json!([]));
    assert_eq!(data["openapi_enabled"], true);
    assert_eq!(data["version"], env!("CARGO_PKG_VERSION"));
}

#[tokio::test]
async fn home_page_showcase_only_exposes_active_unexpired_public_images() {
    let srv = TestServer::start("showcase-privacy").await;
    let (cookie, csrf, _) = srv.setup_admin().await;

    // 1) Active small public PNG — MUST appear.
    let pub_small = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .multipart(
            Form::new()
                .part(
                    "file",
                    Part::bytes(make_png_bytes(16, 16))
                        .file_name("alpha-small.png")
                        .mime_str("image/png")
                        .unwrap(),
                )
                .text("visibility", "public"),
        )
        .send()
        .await
        .expect("small public upload");
    assert_eq!(pub_small.status(), StatusCode::CREATED);
    let small_id = pub_small.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    tokio::time::sleep(std::time::Duration::from_millis(15)).await;

    // 2) Active larger public PNG — MUST appear.
    let pub_large = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .multipart(
            Form::new()
                .part(
                    "file",
                    Part::bytes(make_png_bytes(96, 96))
                        .file_name("beta-large.png")
                        .mime_str("image/png")
                        .unwrap(),
                )
                .text("visibility", "public"),
        )
        .send()
        .await
        .expect("large public upload");
    assert_eq!(pub_large.status(), StatusCode::CREATED);
    let large_id = pub_large.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 3) Active animated public GIF — MUST appear under mime=animated & mime=gif.
    let pub_gif = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .multipart(
            Form::new()
                .part(
                    "file",
                    Part::bytes(make_animated_gif_bytes())
                        .file_name("gamma-loop.gif")
                        .mime_str("image/gif")
                        .unwrap(),
                )
                .text("visibility", "public"),
        )
        .send()
        .await
        .expect("gif upload");
    assert_eq!(pub_gif.status(), StatusCode::CREATED);
    let gif_id = pub_gif.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 4) Active private image — MUST NEVER appear.
    let priv_resp = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .multipart(
            Form::new()
                .part(
                    "file",
                    Part::bytes(make_png_bytes(20, 20))
                        .file_name("secret-private-sample.png")
                        .mime_str("image/png")
                        .unwrap(),
                )
                .text("visibility", "private"),
        )
        .send()
        .await
        .expect("private upload");
    assert_eq!(priv_resp.status(), StatusCode::CREATED);
    let private_id = priv_resp.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // 5) Expired public image — MUST NEVER appear.
    let exp_resp = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .multipart(
            Form::new()
                .part(
                    "file",
                    Part::bytes(make_png_bytes(18, 18))
                        .file_name("expired-public-sample.png")
                        .mime_str("image/png")
                        .unwrap(),
                )
                .text("visibility", "public")
                .text("expires_in_seconds", "60"),
        )
        .send()
        .await
        .expect("expiring public upload");
    assert_eq!(exp_resp.status(), StatusCode::CREATED);
    let expired_id = exp_resp.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let exp_rec = srv
        .state
        .repos
        .images
        .find_by_short_id(&expired_id)
        .await
        .unwrap()
        .unwrap();
    srv.state
        .repos
        .images
        .update(
            exp_rec.id,
            None,
            xlmage_core::UpdateImageRecord {
                expires_at: Some(Some(now_utc_ms() - 60_000)),
                ..Default::default()
            },
            now_utc_ms(),
        )
        .await
        .unwrap();

    // Root HTML never leaks private or expired IDs.
    let html_resp = srv
        .client
        .get(format!("{}/", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(html_resp.status(), StatusCode::OK);
    let html = html_resp.text().await.unwrap();
    assert!(!html.contains(&private_id));
    assert!(!html.contains(&expired_id));
    assert_no_inline_script(&html);

    // Public gallery API: exact filtering, pagination, sorting, and sanitized schema.
    let all_resp = srv
        .client
        .get(format!("{}/api/v1/public/images?page_size=200", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(all_resp.status(), StatusCode::OK);
    assert_eq!(
        all_resp.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-cache"
    );
    let all_json: Value = all_resp.json().await.unwrap();
    assert_eq!(all_json["data"]["total"], 3);
    assert_eq!(all_json["data"]["page_size"], 60); // clamped to max 60
    let items = all_json["data"]["items"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0]["id"], gif_id);
    assert_eq!(items[1]["id"], large_id);
    assert_eq!(items[2]["id"], small_id);

    // Ensure zero PII / internal fields in PublicImageDto.
    let raw_item = items[0].as_object().unwrap();
    for forbidden in [
        "owner_id",
        "blake3",
        "sha256",
        "object_key",
        "delete_token_hash",
        "visibility",
        "state",
        "expires_at",
    ] {
        assert!(
            !raw_item.contains_key(forbidden),
            "PublicImageDto leaked forbidden field '{forbidden}'"
        );
    }

    // Oldest sort & search query.
    let oldest: Value = srv
        .client
        .get(format!("{}/api/v1/public/images?sort=oldest", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(oldest["data"]["items"][0]["id"], small_id);

    let size_desc: Value = srv
        .client
        .get(format!("{}/api/v1/public/images?sort=size_desc", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(size_desc["data"]["items"][0]["id"], large_id);

    let search: Value = srv
        .client
        .get(format!("{}/api/v1/public/images?q=beta-large", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(search["data"]["total"], 1);
    assert_eq!(search["data"]["items"][0]["id"], large_id);

    let animated: Value = srv
        .client
        .get(format!("{}/api/v1/public/images?mime=animated", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(animated["data"]["total"], 1);
    assert_eq!(animated["data"]["items"][0]["id"], gif_id);
    assert_eq!(animated["data"]["items"][0]["is_animated"], true);

    let bad_mime = srv
        .client
        .get(format!("{}/api/v1/public/images?mime=application/pdf", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_mime.status(), StatusCode::BAD_REQUEST);

    let bad_sort = srv
        .client
        .get(format!("{}/api/v1/public/images?sort=random", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_sort.status(), StatusCode::BAD_REQUEST);

    // Disabling allow_public_gallery immediately returns 403 Forbidden.
    let disable = srv
        .client
        .put(format!("{}/api/v1/admin/settings", srv.base_url))
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .json(&json!({
            "site_name": "xlmage",
            "site_description": null,
            "allow_registration": false,
            "allow_url_fetch": false,
            "allow_svg_upload": false,
            "openapi_enabled": true,
            "allow_public_gallery": false,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(disable.status(), StatusCode::OK);
    let gated = srv
        .client
        .get(format!("{}/api/v1/public/images", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(gated.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn home_page_reflects_settings_and_escapes_xss() {
    let srv = TestServer::start("settings-xss").await;
    let (cookie, csrf, _) = srv.setup_admin().await;

    let initial_etag = srv
        .client
        .get(format!("{}/", srv.base_url))
        .send()
        .await
        .unwrap()
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();

    let malicious_name = "Studio <script>alert(1)</script>";
    let malicious_desc = "Host <img src=x onerror=alert(2)>";

    let update = srv
        .client
        .put(format!("{}/api/v1/admin/settings", srv.base_url))
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .json(&json!({
            "site_name": malicious_name,
            "site_description": malicious_desc,
            "allow_registration": false,
            "allow_url_fetch": false,
            "allow_svg_upload": false,
            "openapi_enabled": false,
        }))
        .send()
        .await
        .expect("update settings");
    assert_eq!(update.status(), StatusCode::OK);

    let resp = srv
        .client
        .get(format!("{}/", srv.base_url))
        .send()
        .await
        .expect("GET /");
    assert_eq!(resp.status(), StatusCode::OK);
    assert_eq!(resp.headers().get(header::CACHE_CONTROL).unwrap(), "no-cache");
    let updated_etag = resp
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_ne!(initial_etag, updated_etag, "ETag must change when injected title/meta changes");

    let html = resp.text().await.expect("home html");
    assert_no_inline_script(&html);
    assert!(!html.contains("<img src=x"));
    assert!(html.contains("<title>Studio &lt;script&gt;alert(1)&lt;/script&gt;</title>"));
    assert!(html.contains("content=\"Host &lt;img src=x onerror=alert(2)&gt;\""));

    let pub_settings: Value = srv
        .client
        .get(format!("{}/api/v1/settings/public", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(pub_settings["data"]["openapi_enabled"], false);
    assert_eq!(pub_settings["data"]["allow_public_gallery"], true);

    let openapi = srv
        .client
        .get(format!("{}/api/v1/openapi.json", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(openapi.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn guest_form_upload_disabled_rejects_even_with_admin_cookie() {
    let srv = TestServer::start("guest-disabled").await;
    let (cookie, csrf, _) = srv.setup_admin().await;

    // Anonymous POST /upload must return 403 rendered as error.html.
    let form = Form::new().part(
        "file",
        Part::bytes(make_png_bytes(16, 16))
            .file_name("guest.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let resp = srv
        .no_redirect_client
        .post(format!("{}/upload", srv.base_url))
        .multipart(form)
        .send()
        .await
        .expect("POST /upload anonymous");
    assert_eq!(resp.status(), StatusCode::FORBIDDEN);
    assert_eq!(
        resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/html; charset=utf-8"
    );
    let body = resp.text().await.expect("error html");
    assert!(body.contains("403"));
    assert!(body.contains("Guest Upload Disabled"));
    assert!(!body.to_ascii_lowercase().contains("<script"));

    // Logged-in admin cookie (even with CSRF header) MUST NOT escalate POST /upload.
    let form_with_cookie = Form::new().part(
        "file",
        Part::bytes(make_png_bytes(16, 16))
            .file_name("should-fail.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let resp_cookie = srv
        .no_redirect_client
        .post(format!("{}/upload", srv.base_url))
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .multipart(form_with_cookie)
        .send()
        .await
        .expect("POST /upload with admin cookie");
    assert_eq!(resp_cookie.status(), StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn guest_form_upload_enabled_works_enforces_mime_and_ignores_privilege_overrides() {
    let srv = TestServer::start("guest-enabled").await;
    let (cookie, csrf, _) = srv.setup_admin().await;
    let _strategy_id = srv.enable_guest_uploads(&cookie, &csrf).await;

    // GET /api/v1/settings/public must expose guest upload capability and limits.
    let pub_settings: Value = srv
        .client
        .get(format!("{}/api/v1/settings/public", srv.base_url))
        .send()
        .await
        .expect("GET /api/v1/settings/public enabled")
        .json()
        .await
        .expect("settings json");
    let sdata = &pub_settings["data"];
    assert_eq!(sdata["guest_upload_enabled"], true);
    assert_eq!(sdata["guest_max_file_bytes"], 5_242_880);
    let allowed = sdata["guest_allowed_mimes"].as_array().unwrap();
    assert!(allowed.iter().any(|v| v == "image/png"));
    assert!(!allowed.iter().any(|v| v == "image/svg+xml"));

    // Valid anonymous PNG upload returns 303 See Other -> /i/{short_id}.
    let form = Form::new().part(
        "file",
        Part::bytes(make_png_bytes(24, 24))
            .file_name("hello.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let up_resp = srv
        .no_redirect_client
        .post(format!("{}/upload", srv.base_url))
        .multipart(form)
        .send()
        .await
        .expect("POST /upload png");
    assert_eq!(up_resp.status(), StatusCode::SEE_OTHER);
    let location = up_resp
        .headers()
        .get(header::LOCATION)
        .expect("Location header")
        .to_str()
        .unwrap()
        .to_string();
    assert!(location.starts_with("/i/"), "unexpected Location: {location}");

    let viewer_resp = srv
        .client
        .get(format!("{}{location}", srv.base_url))
        .send()
        .await
        .expect("GET viewer");
    assert_eq!(viewer_resp.status(), StatusCode::OK);

    // Override fields (visibility=private) and admin cookie MUST be ignored -> stays guest/public.
    let short_id = location.strip_prefix("/i/").unwrap();
    let meta = srv
        .state
        .repos
        .images
        .find_with_object_by_short_id(short_id)
        .await
        .expect("db lookup")
        .expect("uploaded image exists");
    assert_eq!(meta.image.owner_id, None);
    assert_eq!(meta.image.visibility, ImageVisibility::Public);

    let escalated_form = Form::new()
        .part(
            "file",
            Part::bytes(make_png_bytes(20, 20))
                .file_name("guest-check.png")
                .mime_str("image/png")
                .unwrap(),
        )
        .text("visibility", "private");
    let esc_resp = srv
        .no_redirect_client
        .post(format!("{}/upload", srv.base_url))
        .header(header::COOKIE, &cookie)
        .multipart(escalated_form)
        .send()
        .await
        .expect("POST /upload with cookie and visibility override");
    assert_eq!(esc_resp.status(), StatusCode::SEE_OTHER);
    let esc_loc = esc_resp
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();
    let esc_id = esc_loc.strip_prefix("/i/").unwrap();
    let esc_meta = srv
        .state
        .repos
        .images
        .find_with_object_by_short_id(esc_id)
        .await
        .expect("db lookup")
        .expect("uploaded image exists");
    assert_eq!(esc_meta.image.owner_id, None);
    assert_eq!(esc_meta.image.visibility, ImageVisibility::Public);

    // Anonymous POST /api/v1/upload MUST force visibility=public, ignore strategy_id/album_id,
    // and still support expires_in_seconds (TTL).
    let api_anon = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .multipart(
            Form::new()
                .part(
                    "file",
                    Part::bytes(make_png_bytes(22, 22))
                        .file_name("anon-api.png")
                        .mime_str("image/png")
                        .unwrap(),
                )
                .text("visibility", "private")
                .text("strategy_id", "999999")
                .text("album_id", "abcde1234567")
                .text("expires_in_seconds", "3600"),
        )
        .send()
        .await
        .expect("anonymous POST /api/v1/upload");
    assert_eq!(api_anon.status(), StatusCode::CREATED);
    let api_json: Value = api_anon.json().await.unwrap();
    assert_eq!(api_json["data"]["visibility"], "public");
    assert!(api_json["data"]["expires_at"].is_string());
    let anon_id = api_json["data"]["id"].as_str().unwrap();
    let anon_meta = srv
        .state
        .repos
        .images
        .find_with_object_by_short_id(anon_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(anon_meta.image.owner_id, None);
    assert_eq!(anon_meta.image.visibility, ImageVisibility::Public);
    assert!(anon_meta.image.expires_at.is_some());

    // Spoofed MIME (plain text disguised as image/png) must fail with 415 HTML error page.
    let fake_form = Form::new().part(
        "file",
        Part::bytes(b"definitely not a real png file".to_vec())
            .file_name("fake.png")
            .mime_str("image/png")
            .unwrap(),
    );
    let fake_resp = srv
        .no_redirect_client
        .post(format!("{}/upload", srv.base_url))
        .multipart(fake_form)
        .send()
        .await
        .expect("POST /upload spoofed mime");
    assert_eq!(fake_resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(
        fake_resp.headers().get(header::CONTENT_TYPE).unwrap(),
        "text/html; charset=utf-8"
    );
    let fake_body = fake_resp.text().await.expect("415 error html");
    assert!(fake_body.contains("415"));
    assert!(fake_body.contains("Unsupported Media Type"));
    assert!(!fake_body.to_ascii_lowercase().contains("<script"));
}

#[tokio::test]
async fn register_endpoint_enforces_switch_validation_conflicts_no_escalation_and_rate_limit() {
    let srv = TestServer::start("register").await;
    let (cookie, csrf, _) = srv.setup_admin().await;

    // 1. Disabled by default -> 403.
    let disabled = srv
        .client
        .post(format!("{}/api/v1/auth/register", srv.base_url))
        .json(&json!({
            "username": "newuser",
            "email": "newuser@example.com",
            "password": "StrongPassword!1"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(disabled.status(), StatusCode::FORBIDDEN);

    // 2. Toggle allow_registration on live via admin settings API.
    let enable = srv
        .client
        .put(format!("{}/api/v1/admin/settings", srv.base_url))
        .header(header::COOKIE, &cookie)
        .header("x-csrf-token", &csrf)
        .json(&json!({
            "site_name": "xlmage",
            "site_description": null,
            "allow_registration": true,
            "allow_url_fetch": false,
            "allow_svg_upload": false,
            "openapi_enabled": true,
            "allow_public_gallery": true,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(enable.status(), StatusCode::OK);

    // 3. Invalid username containing '@' -> 400.
    let bad_user = srv
        .client
        .post(format!("{}/api/v1/auth/register", srv.base_url))
        .json(&json!({
            "username": "bad@name",
            "email": "bad@example.com",
            "password": "StrongPassword!1"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_user.status(), StatusCode::BAD_REQUEST);

    // 4. Extra role/group_id fields are ignored (no privilege escalation), returns 201 + cookie.
    let reg = srv
        .client
        .post(format!("{}/api/v1/auth/register", srv.base_url))
        .json(&json!({
            "username": "alice",
            "email": "alice@example.com",
            "password": "StrongPassword!1",
            "role": "admin",
            "group_id": 999
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(reg.status(), StatusCode::CREATED);
    assert_eq!(
        reg.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, no-store"
    );
    let user_cookie = reg
        .headers()
        .get(header::SET_COOKIE)
        .expect("session cookie")
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let reg_json: Value = reg.json().await.unwrap();
    assert_eq!(reg_json["data"]["user"]["role"], "user");
    assert_eq!(reg_json["data"]["user"]["group_id"], DEFAULT_USER_GROUP_ID);
    assert_eq!(reg_json["data"]["user"]["status"], "active");

    let me = srv
        .client
        .get(format!("{}/api/v1/auth/me", srv.base_url))
        .header(header::COOKIE, &user_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(me.status(), StatusCode::OK);

    // 5. Duplicate username and email -> 409 Conflict.
    let dup_user = srv
        .client
        .post(format!("{}/api/v1/auth/register", srv.base_url))
        .json(&json!({
            "username": "alice",
            "email": "other@example.com",
            "password": "StrongPassword!1"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup_user.status(), StatusCode::CONFLICT);

    let dup_email = srv
        .client
        .post(format!("{}/api/v1/auth/register", srv.base_url))
        .json(&json!({
            "username": "alice2",
            "email": "alice@example.com",
            "password": "StrongPassword!1"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(dup_email.status(), StatusCode::CONFLICT);

    // Audit log recorded auth.register.
    let audit = srv
        .state
        .repos
        .audit_logs
        .list(
            &xlmage_core::AuditLogFilter::default(),
            xlmage_core::Pagination::new(20, 0),
        )
        .await
        .unwrap();
    assert!(audit.items.iter().any(|a| a.action == "auth.register"));

    // 6. Rate limit hits 429 on 6th attempt in same minute (5/m quota).
    let mut saw_429 = false;
    for i in 0..4 {
        let r = srv
            .client
            .post(format!("{}/api/v1/auth/register", srv.base_url))
            .json(&json!({
                "username": format!("rluser{i}"),
                "email": format!("rl{i}@example.com"),
                "password": "StrongPassword!1"
            }))
            .send()
            .await
            .unwrap();
        if r.status() == StatusCode::TOO_MANY_REQUESTS {
            saw_429 = true;
            break;
        }
    }
    assert!(saw_429, "expected register rate limiter to return 429");
}

#[tokio::test]
async fn public_exports_return_placeholder_without_auth() {
    let srv = TestServer::start("public-exports").await;
    for target in ["sharex", "picgo", "upic"] {
        let resp = srv
            .client
            .get(format!("{}/api/v1/public/exports/{target}", srv.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "expected 200 for {target}");
        assert_eq!(resp.headers().get(header::CACHE_CONTROL).unwrap(), "no-cache");
        let body: Value = resp.json().await.unwrap();
        assert!(body["data"]["minted_token_prefix"].is_null());
        let content = body["data"]["content"].as_str().unwrap();
        assert!(content.contains("<YOUR_API_TOKEN>"));
        assert!(content.contains(&format!("{}/api/v1/upload", srv.base_url)));
    }
    let unknown = srv
        .client
        .get(format!("{}/api/v1/public/exports/invalid", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(unknown.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn static_assets_serve_precompressed_gzip_and_reject_direct_gz_paths() {
    let srv = TestServer::start("static-gzip").await;
    let html = srv
        .client
        .get(format!("{}/", srv.base_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();

    let wasm_end = html
        .find("_bg.wasm")
        .map(|i| i + "_bg.wasm".len())
        .expect("wasm asset suffix in index.html");
    let wasm_rel_start = html[..wasm_end]
        .rfind("/xlmage-web-")
        .expect("wasm asset prefix in index.html");
    let wasm_start = &html[wasm_rel_start..wasm_end];

    // Precompressed gzip response with separate -gz ETag and 304 support
    let gz_resp = srv
        .client
        .get(format!("{}{wasm_start}", srv.base_url))
        .header(header::ACCEPT_ENCODING, "gzip")
        .send()
        .await
        .unwrap();
    assert_eq!(gz_resp.status(), StatusCode::OK);
    assert_eq!(gz_resp.headers().get(header::CONTENT_ENCODING).unwrap(), "gzip");
    assert_eq!(gz_resp.headers().get(header::VARY).unwrap(), "Accept-Encoding");
    let gz_etag = gz_resp
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(gz_etag.ends_with("-gz\""));
    let gz_bytes = gz_resp.bytes().await.unwrap();
    assert!(gz_bytes.starts_with(&[0x1f, 0x8b]));

    let gz_304 = srv
        .client
        .get(format!("{}{wasm_start}", srv.base_url))
        .header(header::ACCEPT_ENCODING, "gzip")
        .header(header::IF_NONE_MATCH, &gz_etag)
        .send()
        .await
        .unwrap();
    assert_eq!(gz_304.status(), StatusCode::NOT_MODIFIED);

    // Direct request to .gz sidecar file MUST return 404 Not Found.
    let direct_gz = srv
        .client
        .get(format!("{}{wasm_start}.gz", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(direct_gz.status(), StatusCode::NOT_FOUND);
}
