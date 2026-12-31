//! Boundary HTTP integration tests for the media delivery gateway:
//! - `<= 512 KiB` RAM cache slice path
//! - `> 512 KiB` backend `get_range_stream` path
//! - RFC 9110 §13.1.5 `If-Range` validation (strong ETag, mismatch, weak ETag, HTTP-date, multiple)
//! - Last single-byte range requests (`bytes=(total-1)-(total-1)`)

use std::io::Cursor;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::http::StatusCode;
use image::{ImageFormat, Rgba, RgbaImage};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, header};
use serde_json::{Value, json};
use xlmage_core::config::{
    AppConfig, DatabaseConfig, MediaConfig, SecurityConfig, ServerConfig, WorkerConfig,
};
use xlmage_core::now_utc_ms;
use xlmage_core::security::generate_master_key_base64;
use xlmage_server::state::{CacheBundle, MEDIA_RAM_CACHE_MAX_BYTES};
use xlmage_server::{AppState, build_router, init_state};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xlmage-gateway-edge-{name}-{}-{seq}",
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

        Self {
            ws,
            base_url,
            state,
            client: Client::builder().build().expect("reqwest client"),
            task,
        }
    }

    async fn setup_admin_token(&self) -> String {
        let token = "gateway-edge-setup-token-0123456789";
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
                "local_storage_root": self.ws.storage_root().to_str().unwrap(),
                "public_base_url": self.base_url,
            }))
            .send()
            .await
            .expect("setup init");
        assert_eq!(init.status(), StatusCode::CREATED);

        let login = self
            .client
            .post(format!("{}/api/v1/auth/login", self.base_url))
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
            .get(header::SET_COOKIE)
            .expect("session cookie")
            .to_str()
            .unwrap()
            .split(';')
            .next()
            .unwrap()
            .to_string();
        let csrf = login.json::<Value>().await.unwrap()["data"]["csrf_token"]
            .as_str()
            .unwrap()
            .to_string();

        let tok = self
            .client
            .post(format!("{}/api/v1/tokens", self.base_url))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .json(&json!({
                "name": "gw-edge-token",
                "scopes": ["upload", "read", "delete"],
            }))
            .send()
            .await
            .expect("create token");
        assert_eq!(tok.status(), StatusCode::CREATED);
        tok.json::<Value>().await.unwrap()["data"]["plaintext_token"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn upload_public_png(&self, token: &str, filename: &str, bytes: Vec<u8>) -> String {
        let part = Part::bytes(bytes)
            .file_name(filename.to_string())
            .mime_str("image/png")
            .unwrap();
        let form = Form::new().text("visibility", "public").part("file", part);
        let resp = self
            .client
            .post(format!("{}/api/v1/upload", self.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .multipart(form)
            .send()
            .await
            .expect("upload png");
        assert_eq!(resp.status(), StatusCode::CREATED);
        resp.json::<Value>().await.unwrap()["data"]["id"]
            .as_str()
            .unwrap()
            .to_string()
    }

    async fn object_key_and_cache_key(&self, short_id: &str) -> (String, String) {
        let item = self
            .state
            .repos
            .images
            .find_with_object_by_short_id(short_id)
            .await
            .expect("load image")
            .expect("image exists");
        let cache_key =
            CacheBundle::media_bytes_key(item.object.strategy_id, &item.object.object_key);
        (item.object.object_key, cache_key)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn make_noisy_png(width: u32, height: u32, seed: u64) -> Vec<u8> {
    let mut state = seed.max(1);
    let mut img = RgbaImage::new(width, height);
    for pixel in img.pixels_mut() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let bytes = state.to_le_bytes();
        *pixel = Rgba([bytes[0], bytes[1], bytes[2], 255]);
    }
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), ImageFormat::Png)
        .expect("encode png");
    out
}

#[tokio::test]
async fn gateway_ram_cache_slice_path_if_range_and_last_single_byte() {
    let srv = TestServer::start("ram-cache-range").await;
    let token = srv.setup_admin_token().await;

    let png = make_noisy_png(64, 64, 42);
    assert!((png.len() as u64) <= MEDIA_RAM_CACHE_MAX_BYTES);
    let short_id = srv.upload_public_png(&token, "small.png", png).await;
    let (object_key, cache_key) = srv.object_key_and_cache_key(&short_id).await;

    // Warm the RAM cache via full GET and capture the strong ETag.
    let full_resp = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .send()
        .await
        .expect("full get");
    assert_eq!(full_resp.status(), StatusCode::OK);
    let etag = full_resp
        .headers()
        .get(header::ETAG)
        .expect("etag header")
        .to_str()
        .unwrap()
        .to_string();
    assert!(etag.starts_with('"') && etag.ends_with('"'));
    let full_bytes = full_resp.bytes().await.unwrap();
    let total = full_bytes.len();
    assert!(total > 64);

    assert!(
        srv.state.caches.media_bytes.get(&cache_key).await.is_some(),
        "small public object must populate media_bytes RAM cache"
    );

    // Delete the backing file so any disk read would fail; subsequent 200/206 responses prove
    // serving directly from the in-memory byte cache.
    let backing_path = srv.ws.storage_root().join(&object_key);
    assert!(backing_path.exists(), "expected local backing file at {backing_path:?}");
    std::fs::remove_file(&backing_path).expect("remove backing file");

    // Prefix range from RAM cache.
    let prefix = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .header(header::RANGE, "bytes=0-31")
        .send()
        .await
        .unwrap();
    assert_eq!(prefix.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(prefix.headers().get(header::ACCEPT_RANGES).unwrap(), "bytes");
    assert_eq!(
        prefix.headers().get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes 0-31/{total}")
    );
    assert_eq!(prefix.headers().get(header::CONTENT_LENGTH).unwrap(), "32");
    assert_eq!(prefix.bytes().await.unwrap().as_ref(), &full_bytes[..32]);

    // Last single byte request: bytes=(total-1)-(total-1).
    let last_idx = total - 1;
    let last_byte = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .header(header::RANGE, format!("bytes={last_idx}-{last_idx}"))
        .send()
        .await
        .unwrap();
    assert_eq!(last_byte.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        last_byte.headers().get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes {last_idx}-{last_idx}/{total}")
    );
    assert_eq!(last_byte.headers().get(header::CONTENT_LENGTH).unwrap(), "1");
    assert_eq!(
        last_byte.bytes().await.unwrap().as_ref(),
        &full_bytes[last_idx..]
    );

    // Matching strong If-Range allows 206 Partial Content.
    let if_range_match = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .header(header::RANGE, "bytes=4-19")
        .header(header::IF_RANGE, &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(if_range_match.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        if_range_match.headers().get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes 4-19/{total}")
    );
    assert_eq!(
        if_range_match.bytes().await.unwrap().as_ref(),
        &full_bytes[4..20]
    );

    // Mismatching strong ETag, weak ETag, HTTP-date, multiple If-Range headers, and mismatching
    // If-Range with out-of-bounds Range all fall back to full 200 OK ignoring Range.
    let weak_etag = format!("W/{etag}");
    for (label, range_val, if_range_vals) in [
        ("mismatch", "bytes=4-19", vec!["\"deadbeef0000\""]),
        ("weak", "bytes=4-19", vec![weak_etag.as_str()]),
        ("http-date", "bytes=4-19", vec!["Wed, 21 Oct 2015 07:28:00 GMT"]),
        (
            "mismatch-oob",
            "bytes=9999999-10000000",
            vec!["\"deadbeef0000\""],
        ),
        ("multiple", "bytes=4-19", vec![etag.as_str(), "\"other\""]),
    ] {
        let mut req = srv
            .client
            .get(format!("{}/r/{short_id}", srv.base_url))
            .header(header::RANGE, range_val);
        for val in if_range_vals {
            req = req.header(header::IF_RANGE, val);
        }
        let resp = req.send().await.unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "case {label}");
        assert!(
            resp.headers().get(header::CONTENT_RANGE).is_none(),
            "case {label} must omit Content-Range"
        );
        assert_eq!(
            resp.bytes().await.unwrap().as_ref(),
            full_bytes.as_ref(),
            "case {label} must return full body"
        );
    }
}

#[tokio::test]
async fn gateway_large_object_uses_backend_range_stream_and_enforces_if_range() {
    let srv = TestServer::start("large-backend-range").await;
    let token = srv.setup_admin_token().await;

    // 480x480 incompressible noisy PNG (> 512 KiB).
    let png = make_noisy_png(480, 480, 0x9e37_79b9_7f4a_7c15);
    assert!(
        (png.len() as u64) > MEDIA_RAM_CACHE_MAX_BYTES,
        "expected PNG > 512 KiB, got {}",
        png.len()
    );
    let short_id = srv.upload_public_png(&token, "large.png", png).await;
    let (object_key, cache_key) = srv.object_key_and_cache_key(&short_id).await;

    let full_resp = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .send()
        .await
        .expect("full get");
    assert_eq!(full_resp.status(), StatusCode::OK);
    let etag = full_resp
        .headers()
        .get(header::ETAG)
        .expect("etag header")
        .to_str()
        .unwrap()
        .to_string();
    let full_bytes = full_resp.bytes().await.unwrap();
    let total = full_bytes.len();
    assert!((total as u64) > MEDIA_RAM_CACHE_MAX_BYTES);
    assert!(
        srv.state.caches.media_bytes.get(&cache_key).await.is_none(),
        "object > 512 KiB must never enter media_bytes RAM cache"
    );

    // Prefix, middle, and last single-byte ranges served via backend get_range_stream.
    let prefix = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .header(header::RANGE, "bytes=0-63")
        .send()
        .await
        .unwrap();
    assert_eq!(prefix.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        prefix.headers().get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes 0-63/{total}")
    );
    assert_eq!(prefix.headers().get(header::CONTENT_LENGTH).unwrap(), "64");
    assert_eq!(prefix.bytes().await.unwrap().as_ref(), &full_bytes[..64]);

    let middle = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .header(header::RANGE, "bytes=300000-300127")
        .send()
        .await
        .unwrap();
    assert_eq!(middle.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        middle.headers().get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes 300000-300127/{total}")
    );
    assert_eq!(middle.headers().get(header::CONTENT_LENGTH).unwrap(), "128");
    assert_eq!(
        middle.bytes().await.unwrap().as_ref(),
        &full_bytes[300_000..300_128]
    );

    let last_idx = total - 1;
    let last_byte = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .header(header::RANGE, format!("bytes={last_idx}-{last_idx}"))
        .send()
        .await
        .unwrap();
    assert_eq!(last_byte.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        last_byte.headers().get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes {last_idx}-{last_idx}/{total}")
    );
    assert_eq!(last_byte.headers().get(header::CONTENT_LENGTH).unwrap(), "1");
    assert_eq!(
        last_byte.bytes().await.unwrap().as_ref(),
        &full_bytes[last_idx..]
    );

    // If-Range strong match -> 206; weak/mismatch -> 200 full body.
    let if_match = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .header(header::RANGE, "bytes=10-41")
        .header(header::IF_RANGE, &etag)
        .send()
        .await
        .unwrap();
    assert_eq!(if_match.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(if_match.bytes().await.unwrap().as_ref(), &full_bytes[10..42]);

    for bad_if_range in [format!("W/{etag}"), "\"0000000000000000\"".to_string()] {
        let fallback = srv
            .client
            .get(format!("{}/r/{short_id}", srv.base_url))
            .header(header::RANGE, "bytes=10-41")
            .header(header::IF_RANGE, &bad_if_range)
            .send()
            .await
            .unwrap();
        assert_eq!(fallback.status(), StatusCode::OK);
        assert!(fallback.headers().get(header::CONTENT_RANGE).is_none());
        assert_eq!(fallback.bytes().await.unwrap().as_ref(), full_bytes.as_ref());
    }

    assert!(srv.state.caches.media_bytes.get(&cache_key).await.is_none());

    // Confirm requests genuinely hit backend storage rather than an in-memory cache.
    let backing_path = srv.ws.storage_root().join(&object_key);
    assert!(backing_path.exists());
    std::fs::remove_file(&backing_path).expect("remove backing file");
    let after_delete = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .header(header::RANGE, "bytes=0-15")
        .send()
        .await
        .unwrap();
    // OpenDAL fs opens the reader lazily on first poll, so a deleted backing file fails either
    // with a non-2xx status or a body stream error.
    let failed = !after_delete.status().is_success() || after_delete.bytes().await.is_err();
    assert!(
        failed,
        "large object must hit backend get_range_stream rather than RAM cache"
    );
}
