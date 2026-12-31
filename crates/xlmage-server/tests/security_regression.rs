//! Security regression suite covering all MVP assertions in `docs/design.md` chapter 9.
//!
//! Uses SQLite WAL temporary databases + Local temporary storage directories.

use std::io::Cursor;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::http::StatusCode;
use image::{ImageFormat, Rgba, RgbaImage};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, header, redirect};
use serde_json::{Value, json};
use tokio::sync::Barrier;
use xlmage_core::config::{
    AppConfig, DatabaseConfig, MediaConfig, SecurityConfig, ServerConfig, WorkerConfig,
};
use xlmage_core::security::{generate_master_key_base64, sha256_hex};
use xlmage_core::{UpdateImageRecord, now_utc_ms};
use xlmage_server::{AppState, build_router, init_state, worker};
use xlmage_shared::{DEFAULT_USER_GROUP_ID, ImageState, StorageObjectState};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
const SETUP_TOKEN: &str = "sec-reg-setup-token-0123456789abcdef";

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xlmage-sec-reg-{name}-{}-{seq}",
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
    no_redirect_client: Client,
    task: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn start(name: &str, trusted_proxies: Vec<String>) -> Self {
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
                trusted_proxies,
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
            ws,
            base_url,
            state,
            client,
            no_redirect_client,
            task,
        }
    }

    async fn arm_setup_token(&self) {
        self.state
            .setup
            .set_explicit_token_for_bootstrap(SETUP_TOKEN, now_utc_ms())
            .await;
    }

    async fn setup_admin(&self) -> (String, String, i64) {
        self.arm_setup_token().await;
        let resp = self
            .client
            .post(format!("{}/api/v1/setup/init", self.base_url))
            .json(&json!({
                "setup_token": SETUP_TOKEN,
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
            .json(&json!({
                "username": username,
                "password": password,
            }))
            .send()
            .await
            .expect("login");
        assert_eq!(resp.status(), StatusCode::OK);
        let cookie_kv = first_cookie_kv(resp.headers(), "xlmage_session");
        let body: Value = resp.json().await.expect("login json");
        let csrf = body["data"]["csrf_token"].as_str().unwrap().to_string();
        (cookie_kv, csrf)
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

    async fn create_api_token(&self, cookie: &str, csrf: &str, scopes: &[&str]) -> (i64, String) {
        let resp = self
            .client
            .post(format!("{}/api/v1/tokens", self.base_url))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .json(&json!({
                "name": "sec-token",
                "scopes": scopes,
            }))
            .send()
            .await
            .expect("create token");
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body: Value = resp.json().await.expect("token json");
        let id = body["data"]["token"]["id"].as_i64().unwrap();
        let plaintext = body["data"]["plaintext_token"].as_str().unwrap().to_string();
        (id, plaintext)
    }

    async fn upload_bytes(
        &self,
        token: &str,
        filename: &str,
        declared_mime: &str,
        bytes: Vec<u8>,
        visibility: &str,
    ) -> reqwest::Response {
        let part = Part::bytes(bytes)
            .file_name(filename.to_string())
            .mime_str(declared_mime)
            .unwrap();
        let form = Form::new()
            .text("visibility", visibility.to_string())
            .part("file", part);
        self.client
            .post(format!("{}/api/v1/upload", self.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .multipart(form)
            .send()
            .await
            .expect("upload request")
    }

    async fn upload_raw_multipart_filename(
        &self,
        token: &str,
        raw_filename_bytes: &[u8],
        declared_mime: &str,
        payload: &[u8],
    ) -> reqwest::Response {
        let boundary = "----xlmageSecBoundary7e9a";
        let mut body = Vec::new();
        body.extend_from_slice(format!("--{boundary}\r\n").as_bytes());
        body.extend_from_slice(b"Content-Disposition: form-data; name=\"file\"; filename=\"");
        body.extend_from_slice(raw_filename_bytes);
        body.extend_from_slice(b"\"\r\n");
        body.extend_from_slice(format!("Content-Type: {declared_mime}\r\n\r\n").as_bytes());
        body.extend_from_slice(payload);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());

        self.client
            .post(format!("{}/api/v1/upload", self.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {token}"))
            .header(
                header::CONTENT_TYPE,
                format!("multipart/form-data; boundary={boundary}"),
            )
            .body(body)
            .send()
            .await
            .expect("raw multipart upload")
    }

    fn assert_temp_dir_empty(&self) {
        let entries: Vec<_> = std::fs::read_dir(self.ws.temp_dir())
            .expect("read temp_dir")
            .filter_map(Result::ok)
            .collect();
        assert!(
            entries.is_empty(),
            "temp_dir must not leak files, found: {entries:?}"
        );
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn first_cookie_kv(headers: &reqwest::header::HeaderMap, name: &str) -> String {
    for raw in headers.get_all(header::SET_COOKIE).iter() {
        let s = raw.to_str().expect("utf8 set-cookie");
        let kv = s.split(';').next().unwrap_or("").trim();
        if let Some((k, _)) = kv.split_once('=')
            && k == name
        {
            return kv.to_string();
        }
    }
    panic!("cookie '{name}' not found in headers: {headers:?}");
}

fn assert_no_coop_coep(headers: &reqwest::header::HeaderMap, context: &str) {
    assert!(
        headers.get("cross-origin-opener-policy").is_none(),
        "COOP must never be sent ({context})"
    );
    assert!(
        headers.get("cross-origin-embedder-policy").is_none(),
        "COEP must never be sent ({context})"
    );
    assert_eq!(
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff"),
        "X-Content-Type-Options: nosniff required ({context})"
    );
    assert!(
        headers.get("x-trace-id").is_some(),
        "x-trace-id required ({context})"
    );
}

fn make_png(width: u32, height: u32, seed: u8) -> Vec<u8> {
    let mut img = RgbaImage::new(width, height);
    for (x, y, px) in img.enumerate_pixels_mut() {
        *px = Rgba([
            (x as u8).wrapping_add(seed),
            (y as u8).wrapping_add(seed),
            ((x ^ y) as u8).wrapping_add(seed),
            255,
        ]);
    }
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png).expect("encode png");
    buf.into_inner()
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

fn make_bomb_png(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::from([0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    push_png_chunk(&mut out, b"IHDR", &ihdr);
    // Minimal valid zlib-wrapped dummy IDAT + IEND.
    push_png_chunk(&mut out, b"IDAT", &[0x78, 0x9C, 0x03, 0x00, 0x00, 0x00, 0x00, 0x01]);
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn extract_hidden_input_value(html: &str, name: &str) -> String {
    let needle = format!("name=\"{name}\"");
    let pos = html.find(&needle).expect("hidden input name");
    let rest = &html[pos..];
    let val_start = rest.find("value=\"").expect("value attr") + 7;
    let rest = &rest[val_start..];
    let val_end = rest.find('"').expect("closing quote");
    rest[..val_end].to_string()
}

fn urlencoded(input: &str) -> String {
    url::form_urlencoded::byte_serialize(input.as_bytes()).collect()
}

#[tokio::test]
async fn path_traversal_and_control_char_filenames_are_isolated() {
    let srv = TestServer::start("path-traversal", vec!["127.0.0.1/32".to_string()]).await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;
    let (_, tok) = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload", "read", "delete"])
        .await;

    let canonical_root = std::fs::canonicalize(srv.ws.storage_root()).expect("canonical root");
    let cases: Vec<(&[u8], &str)> = vec![
        (b"../../etc/passwd.png", "passwd"),
        (b"..%2e%2f..%2fetc%2fshadow.png", "shadow"),
        (b"..\\evil.png", "evil"),
        (b"nul\x00\x07attack.png", "attack"),
        (b"../../etc/<script>alert(1)</script>.png", "script"),
    ];

    for (idx, (raw_name, forbidden_stem)) in cases.iter().enumerate() {
        let png = make_png(24, 24, idx as u8 + 1);
        let resp = srv
            .upload_raw_multipart_filename(&tok, raw_name, "image/png", &png)
            .await;
        // Raw NUL/BEL control bytes in multipart headers may be rejected outright (400) by multer,
        // or accepted and sanitized strictly to UUID object keys. Both are safe outcomes.
        if resp.status() == StatusCode::BAD_REQUEST && raw_name.iter().any(|b| b.is_ascii_control()) {
            continue;
        }
        assert_eq!(
            resp.status(),
            StatusCode::CREATED,
            "upload failed for case {idx}"
        );
        let json: Value = resp.json().await.unwrap();
        let short_id = json["data"]["id"].as_str().unwrap();
        let display_name = json["data"]["filename"].as_str().unwrap();

        assert!(!display_name.contains('/'), "display filename leaked '/'");
        assert!(!display_name.contains('\\'), "display filename leaked '\\'");
        assert!(
            !display_name.chars().any(char::is_control),
            "display filename leaked control char"
        );

        let img = srv
            .state
            .repos
            .images
            .find_by_short_id(short_id)
            .await
            .unwrap()
            .unwrap();
        let obj = srv
            .state
            .repos
            .storage_objects
            .find_by_id(img.object_id)
            .await
            .unwrap()
            .unwrap();
        let key = &obj.object_key;
        assert!(!key.contains(".."), "object_key contains '..': {key}");
        assert!(!key.contains('\\'), "object_key contains '\\': {key}");
        assert!(
            !key.chars().any(char::is_control),
            "object_key contains control chars: {key:?}"
        );
        assert!(
            !key.to_ascii_lowercase().contains(forbidden_stem),
            "object_key leaked original filename stem '{forbidden_stem}': {key}"
        );
        assert!(key.ends_with(".png"), "object_key must use magic ext: {key}");

        let disk_path = srv.ws.storage_root().join(key);
        let canonical_file =
            std::fs::canonicalize(&disk_path).expect("uploaded object exists on disk");
        assert!(
            canonical_file.starts_with(&canonical_root),
            "file escaped storage root: {} not in {}",
            canonical_file.display(),
            canonical_root.display()
        );

        // SSR viewer must escape XSS filenames with zero executable <script> tags.
        let viewer = srv
            .client
            .get(format!("{}/i/{short_id}", srv.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(viewer.status(), StatusCode::OK);
        let html = viewer.text().await.unwrap();
        assert!(
            !html.to_ascii_lowercase().contains("<script"),
            "SSR viewer rendered unescaped <script> tag"
        );
    }

    // Raw CRLF header injection in multipart filename MUST be rejected safely (400).
    let crlf_resp = srv
        .upload_raw_multipart_filename(
            &tok,
            b"crlf\r\nX-Injected: yes\r\nattack.png",
            "image/png",
            &make_png(16, 16, 99),
        )
        .await;
    assert_eq!(crlf_resp.status(), StatusCode::BAD_REQUEST);

    srv.assert_temp_dir_empty();
}

#[tokio::test]
async fn forged_mime_and_svg_isolation() {
    let srv = TestServer::start("mime-svg", vec![]).await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;
    let (_, tok) = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload", "read"])
        .await;

    // 1. HTML script disguised as .jpg / image/jpeg
    let html_as_jpg = srv
        .upload_bytes(
            &tok,
            "fake.jpg",
            "image/jpeg",
            b"<html><body><script>alert(1)</script></body></html>".to_vec(),
            "public",
        )
        .await;
    assert_eq!(html_as_jpg.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(
        html_as_jpg.json::<Value>().await.unwrap()["code"],
        "mime_not_allowed"
    );

    // 2. Raw <svg> disguised as .png / image/png
    let svg_as_png = srv
        .upload_bytes(
            &tok,
            "fake.png",
            "image/png",
            br#"<svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#.to_vec(),
            "public",
        )
        .await;
    assert_eq!(svg_as_png.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert_eq!(
        svg_as_png.json::<Value>().await.unwrap()["code"],
        "mime_not_allowed"
    );

    // 3. BOM + XML prolog + DOCTYPE SVG disguised as .png
    let mut bom_svg = vec![0xEF, 0xBB, 0xBF];
    bom_svg.extend_from_slice(
        br#"<?xml version="1.0"?><!-- comment --><!DOCTYPE svg><svg xmlns="http://www.w3.org/2000/svg"><script>alert(2)</script></svg>"#,
    );
    let bom_resp = srv
        .upload_bytes(&tok, "bom.png", "image/png", bom_svg, "public")
        .await;
    assert_eq!(bom_resp.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // 4. Default allow_svg_upload = false rejects honest image/svg+xml upload
    let honest_svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><script>alert(3)</script></svg>"#;
    let svg_default_denied = srv
        .upload_bytes(&tok, "icon.svg", "image/svg+xml", honest_svg.to_vec(), "public")
        .await;
    assert_eq!(svg_default_denied.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    // 5. Polyglot JPEG magic prefix + HTML script body is rejected as invalid image
    let mut polyglot = vec![0xFF, 0xD8, 0xFF, 0xE0];
    polyglot.extend_from_slice(b"<html><script>alert(4)</script></html>");
    let poly_resp = srv
        .upload_bytes(&tok, "poly.jpg", "image/jpeg", polyglot, "public")
        .await;
    assert!(
        matches!(
            poly_resp.status(),
            StatusCode::UNSUPPORTED_MEDIA_TYPE | StatusCode::UNPROCESSABLE_ENTITY
        ),
        "unexpected polyglot status: {}",
        poly_resp.status()
    );

    srv.assert_temp_dir_empty();

    // 6. When allow_svg_upload = true AND group permits image/svg+xml, delivery forces attachment + sandbox CSP
    let set_resp = srv
        .client
        .put(format!("{}/api/v1/admin/settings", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({
            "site_name": "xlmage",
            "site_description": null,
            "allow_registration": false,
            "allow_url_fetch": false,
            "allow_svg_upload": true,
            "openapi_enabled": true
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(set_resp.status(), StatusCode::OK);

    let grp_resp = srv
        .client
        .patch(format!("{}/api/v1/admin/groups/1", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({
            "config": {
                "can_upload": true,
                "max_file_bytes": 5242880,
                "allowed_mimes": ["image/png", "image/jpeg", "image/svg+xml"],
                "max_concurrency": 3,
                "rate_per_minute": 20,
                "rate_per_hour": 120,
                "rate_per_day": 500,
                "strip_exif": false,
                "save_format": "original",
                "save_quality": 85
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(grp_resp.status(), StatusCode::OK);

    let svg_ok = srv
        .upload_bytes(&tok, "xss.svg", "image/svg+xml", honest_svg.to_vec(), "public")
        .await;
    assert_eq!(svg_ok.status(), StatusCode::CREATED);
    let sid = svg_ok.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let fetched = srv
        .client
        .get(format!("{}/r/{sid}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(fetched.status(), StatusCode::OK);
    assert_eq!(
        fetched.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/svg+xml"
    );
    assert_eq!(
        fetched.headers().get(header::CONTENT_DISPOSITION).unwrap(),
        "attachment"
    );
    let csp = fetched
        .headers()
        .get(header::CONTENT_SECURITY_POLICY)
        .unwrap()
        .to_str()
        .unwrap();
    assert!(csp.contains("sandbox"), "SVG CSP must contain sandbox: {csp}");
    assert_no_coop_coep(fetched.headers(), "svg delivery");
}

#[tokio::test]
async fn decompression_bomb_rejected_without_oom() {
    let srv = TestServer::start("bomb", vec![]).await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;
    let (_, tok) = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload"])
        .await;

    // 1. Dimension bomb (50000x50000 > max_dimension 16384)
    let bomb_50k = make_bomb_png(50_000, 50_000);
    assert!(bomb_50k.len() < 128, "crafted bomb PNG header should stay tiny");
    let r1 = srv
        .upload_bytes(&tok, "bomb50k.png", "image/png", bomb_50k, "public")
        .await;
    assert_eq!(r1.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r1.json::<Value>().await.unwrap()["code"], "image_limit_exceeded");

    // 2. Pixel-count bomb within max_dimension (6000x6000 = 36M > max_image_pixels 25M)
    let bomb_pixels = make_bomb_png(6_000, 6_000);
    let r2 = srv
        .upload_bytes(&tok, "bomb36mp.png", "image/png", bomb_pixels, "public")
        .await;
    assert_eq!(r2.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(r2.json::<Value>().await.unwrap()["code"], "image_limit_exceeded");

    srv.assert_temp_dir_empty();
    let hz = srv
        .client
        .get(format!("{}/healthz", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(hz.status(), StatusCode::OK);
}

#[tokio::test]
async fn private_and_quarantined_images_leak_zero_metadata() {
    let srv = TestServer::start("private-leak", vec![]).await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;
    let alice_id = srv
        .create_user(&admin_cookie, &admin_csrf, "alice", "AlicePassword!123")
        .await;
    let _bob_id = srv
        .create_user(&admin_cookie, &admin_csrf, "bob", "BobPassword!123")
        .await;
    let (alice_cookie, alice_csrf) = srv.login("alice", "AlicePassword!123").await;
    let (bob_cookie, _) = srv.login("bob", "BobPassword!123").await;
    let (_, alice_tok) = srv
        .create_api_token(&alice_cookie, &alice_csrf, &["upload", "read"])
        .await;
    assert!(alice_id > 0);

    // Upload private image + generate variants so thumb/medium actually exist on disk.
    let priv_resp = srv
        .upload_bytes(
            &alice_tok,
            "top-secret-blueprint-9981.png",
            "image/png",
            make_png(320, 240, 17),
            "private",
        )
        .await;
    assert_eq!(priv_resp.status(), StatusCode::CREATED);
    let priv_json = priv_resp.json::<Value>().await.unwrap();
    let priv_id = priv_json["data"]["id"].as_str().unwrap().to_string();
    let priv_b3 = priv_json["data"]["blake3"].as_str().unwrap().to_string();
    let priv_s256 = priv_json["data"]["sha256"].as_str().unwrap().to_string();
    let priv_img = srv
        .state
        .repos
        .images
        .find_by_short_id(&priv_id)
        .await
        .unwrap()
        .unwrap();
    let priv_obj = srv
        .state
        .repos
        .storage_objects
        .find_by_id(priv_img.object_id)
        .await
        .unwrap()
        .unwrap();
    worker::handle_generate_variants(&srv.state, priv_obj.id)
        .await
        .expect("generate variants for private image");

    // Verify private image metadata is NEVER put into public_meta moka cache.
    assert!(srv.state.caches.public_meta.get(&priv_id).await.is_none());

    // Upload a second image and mark it quarantined.
    let q_resp = srv
        .upload_bytes(
            &alice_tok,
            "quarantined-evidence-4412.png",
            "image/png",
            make_png(80, 60, 55),
            "public",
        )
        .await;
    assert_eq!(q_resp.status(), StatusCode::CREATED);
    let q_id = q_resp.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let q_img = srv
        .state
        .repos
        .images
        .find_by_short_id(&q_id)
        .await
        .unwrap()
        .unwrap();
    let q_obj = srv
        .state
        .repos
        .storage_objects
        .find_by_id(q_img.object_id)
        .await
        .unwrap()
        .unwrap();
    srv.state
        .repos
        .images
        .update(
            q_img.id,
            None,
            UpdateImageRecord {
                original_filename: None,
                visibility: None,
                state: Some(ImageState::Quarantined),
                expires_at: None,
            },
            now_utc_ms(),
        )
        .await
        .unwrap();
    srv.state.caches.invalidate_public_meta(&q_id).await;

    // Upload a public image, warm public_meta cache, then flip it to private.
    let flip_resp = srv
        .upload_bytes(
            &alice_tok,
            "flipped-private-7733.png",
            "image/png",
            make_png(64, 64, 88),
            "public",
        )
        .await;
    assert_eq!(flip_resp.status(), StatusCode::CREATED);
    let flip_id = flip_resp.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        srv.client
            .get(format!("{}/r/{flip_id}", srv.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert!(srv.state.caches.public_meta.get(&flip_id).await.is_some());
    let patch_priv = srv
        .client
        .patch(format!("{}/api/v1/images/{flip_id}", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "visibility": "private" }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_priv.status(), StatusCode::OK);
    assert!(srv.state.caches.public_meta.get(&flip_id).await.is_none());

    let checks: Vec<(&str, Vec<&str>)> = vec![
        (
            &priv_id,
            vec![
                "top-secret-blueprint",
                &priv_b3,
                &priv_s256,
                &priv_obj.object_key,
                &srv.base_url,
                "image/png",
                "image/webp",
                "thumbnail_url",
                "\"width\":320",
                "\"height\":240",
            ],
        ),
        (
            &q_id,
            vec![
                "quarantined-evidence",
                &q_obj.object_key,
                &srv.base_url,
                "image/png",
                "thumbnail_url",
            ],
        ),
        (
            &flip_id,
            vec!["flipped-private", &srv.base_url, "image/png", "thumbnail_url"],
        ),
    ];

    for (short_id, secrets) in &checks {
        let urls = vec![
            format!("{}/i/{short_id}", srv.base_url),
            format!("{}/r/{short_id}", srv.base_url),
            format!("{}/r/{short_id}/thumb", srv.base_url),
            format!("{}/r/{short_id}/medium", srv.base_url),
            format!(
                "{}/oembed?url={}",
                srv.base_url,
                urlencoded(&format!("{}/i/{short_id}", srv.base_url))
            ),
            format!(
                "{}/oembed?url={}",
                srv.base_url,
                urlencoded(&format!("{}/r/{short_id}", srv.base_url))
            ),
        ];

        for actor in [None, Some(bob_cookie.as_str())] {
            for url in &urls {
                let mut req = srv.client.get(url);
                if let Some(cookie) = actor {
                    req = req.header(header::COOKIE, cookie);
                }
                let resp = req.send().await.unwrap();
                let status = resp.status();
                assert!(
                    status == StatusCode::NOT_FOUND || status == StatusCode::FORBIDDEN,
                    "expected 404/403 for {url} (actor={actor:?}), got {status}"
                );
                let text = resp.text().await.unwrap();
                for secret in secrets {
                    assert!(
                        !text.contains(secret),
                        "response leaked secret '{secret}' for {url}: {text}"
                    );
                }
                // Error JSON must never leak direct media URLs other than the caller's own instance path.
                assert!(
                    !text.contains("\"url\""),
                    "response leaked URL field for {url}: {text}"
                );
            }
        }
    }

    // Owner Alice can read her private image with Cache-Control: private, no-store.
    let owner_ok = srv
        .client
        .get(format!("{}/r/{priv_id}/thumb", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(owner_ok.status(), StatusCode::OK);
    assert_eq!(
        owner_ok.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, no-store"
    );
    // Regular owner Alice cannot view quarantined image; Admin can.
    assert_eq!(
        srv.client
            .get(format!("{}/r/{q_id}", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        srv.client
            .get(format!("{}/r/{q_id}", srv.base_url))
            .header(header::COOKIE, &admin_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
}

#[tokio::test]
async fn authorization_tenant_isolation_and_admin_rbac() {
    let srv = TestServer::start("authz", vec![]).await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;

    // Disable EXIF stripping so precheck is allowed to report hits (tests cross-tenant side channel!).
    let grp_resp = srv
        .client
        .patch(format!("{}/api/v1/admin/groups/1", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({
            "config": {
                "can_upload": true,
                "max_file_bytes": 5242880,
                "allowed_mimes": ["image/png", "image/jpeg"],
                "max_concurrency": 3,
                "rate_per_minute": 30,
                "rate_per_hour": 120,
                "rate_per_day": 500,
                "strip_exif": false,
                "save_format": "original",
                "save_quality": 85
            }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(grp_resp.status(), StatusCode::OK);

    srv.create_user(&admin_cookie, &admin_csrf, "alice", "AlicePassword!123")
        .await;
    srv.create_user(&admin_cookie, &admin_csrf, "bob", "BobPassword!123")
        .await;
    let (alice_cookie, alice_csrf) = srv.login("alice", "AlicePassword!123").await;
    let (bob_cookie, bob_csrf) = srv.login("bob", "BobPassword!123").await;
    let (alice_tok_id, alice_tok) = srv
        .create_api_token(
            &alice_cookie,
            &alice_csrf,
            &["upload", "read", "delete", "manage_albums", "manage_shares"],
        )
        .await;
    let (_, bob_upload_only_tok) = srv
        .create_api_token(&bob_cookie, &bob_csrf, &["upload"])
        .await;

    // Alice creates private image, album, and share link.
    let png = make_png(64, 64, 33);
    let png_b3 = blake3::hash(&png).to_hex().to_string();
    let up = srv
        .upload_bytes(&alice_tok, "alice-priv.png", "image/png", png.clone(), "private")
        .await;
    assert_eq!(up.status(), StatusCode::CREATED);
    let alice_img_id = up.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let alb_resp = srv
        .client
        .post(format!("{}/api/v1/albums", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "name": "Alice Album", "visibility": "private" }))
        .send()
        .await
        .unwrap();
    assert_eq!(alb_resp.status(), StatusCode::CREATED);
    let alice_alb_id = alb_resp.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let add_res = srv
        .client
        .post(format!("{}/api/v1/albums/{alice_alb_id}/images", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "image_ids": [alice_img_id] }))
        .send()
        .await
        .unwrap();
    assert_eq!(add_res.status(), StatusCode::OK);

    let sh_resp = srv
        .client
        .post(format!("{}/api/v1/shares", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "target_type": "image", "target_id": alice_img_id }))
        .send()
        .await
        .unwrap();
    assert_eq!(sh_resp.status(), StatusCode::CREATED);
    let alice_share_code = sh_resp.json::<Value>().await.unwrap()["data"]["code"]
        .as_str()
        .unwrap()
        .to_string();

    // Unauthenticated callers must get 401 on protected endpoints.
    assert_eq!(
        srv.client
            .get(format!("{}/api/v1/images", srv.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        srv.client
            .delete(format!("{}/api/v1/images/{alice_img_id}", srv.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        srv.client
            .get(format!("{}/api/v1/admin/users", srv.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Bob creates his own album.
    let bob_alb_resp = srv
        .client
        .post(format!("{}/api/v1/albums", srv.base_url))
        .header(header::COOKIE, &bob_cookie)
        .header("x-csrf-token", &bob_csrf)
        .json(&json!({ "name": "Bob Album", "visibility": "private" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_alb_resp.status(), StatusCode::CREATED);
    let bob_alb_id = bob_alb_resp.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    // Bob cannot read, modify, delete Alice's image.
    for (method, path, body) in [
        ("GET", format!("/api/v1/images/{alice_img_id}"), None),
        (
            "PATCH",
            format!("/api/v1/images/{alice_img_id}"),
            Some(json!({ "original_filename": "pwn.png" })),
        ),
        ("DELETE", format!("/api/v1/images/{alice_img_id}"), None),
        ("GET", format!("/api/v1/albums/{alice_alb_id}"), None),
        (
            "PATCH",
            format!("/api/v1/albums/{alice_alb_id}"),
            Some(json!({ "name": "Pwned" })),
        ),
        ("DELETE", format!("/api/v1/albums/{alice_alb_id}"), None),
        ("GET", format!("/api/v1/albums/{alice_alb_id}/images"), None),
        (
            "POST",
            format!("/api/v1/albums/{bob_alb_id}/images"),
            Some(json!({ "image_ids": [alice_img_id] })),
        ),
        (
            "POST",
            "/api/v1/shares".to_string(),
            Some(json!({ "target_type": "image", "target_id": alice_img_id })),
        ),
        (
            "POST",
            "/api/v1/shares".to_string(),
            Some(json!({ "target_type": "album", "target_id": alice_alb_id })),
        ),
        ("DELETE", format!("/api/v1/shares/{alice_share_code}"), None),
        ("DELETE", format!("/api/v1/tokens/{alice_tok_id}"), None),
    ] {
        let mut req = match method {
            "GET" => srv.client.get(format!("{}{path}", srv.base_url)),
            "POST" => srv.client.post(format!("{}{path}", srv.base_url)),
            "PATCH" => srv.client.patch(format!("{}{path}", srv.base_url)),
            "DELETE" => srv.client.delete(format!("{}{path}", srv.base_url)),
            _ => unreachable!(),
        };
        req = req
            .header(header::COOKIE, &bob_cookie)
            .header("x-csrf-token", &bob_csrf);
        if let Some(b) = body {
            req = req.json(&b);
        }
        assert_eq!(
            req.send().await.unwrap().status(),
            StatusCode::NOT_FOUND,
            "Bob must be denied {method} {path}"
        );
    }

    // Bob cannot upload into Alice's album.
    let part = Part::bytes(make_png(20, 20, 1))
        .file_name("sneaky.png")
        .mime_str("image/png")
        .unwrap();
    let alb_up = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::COOKIE, &bob_cookie)
        .header("x-csrf-token", &bob_csrf)
        .multipart(Form::new().text("album_id", alice_alb_id.clone()).part("file", part))
        .send()
        .await
        .unwrap();
    assert_eq!(alb_up.status(), StatusCode::NOT_FOUND);

    // Cross-tenant dedup side-channel protection: Bob's precheck of Alice's BLAKE3 MUST return hit: false.
    let alice_pc = srv
        .client
        .post(format!("{}/api/v1/upload/precheck", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .header("x-csrf-token", &alice_csrf)
        .json(&json!({ "blake3": png_b3 }))
        .send()
        .await
        .unwrap();
    assert_eq!(alice_pc.status(), StatusCode::OK);
    assert_eq!(alice_pc.json::<Value>().await.unwrap()["data"]["hit"], true);

    let bob_pc = srv
        .client
        .post(format!("{}/api/v1/upload/precheck", srv.base_url))
        .header(header::COOKIE, &bob_cookie)
        .header("x-csrf-token", &bob_csrf)
        .json(&json!({ "blake3": png_b3 }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_pc.status(), StatusCode::OK);
    assert_eq!(bob_pc.json::<Value>().await.unwrap()["data"]["hit"], false);

    // Non-admin Bob cannot mint an API token carrying 'admin' scope.
    let mint_admin = srv
        .client
        .post(format!("{}/api/v1/tokens", srv.base_url))
        .header(header::COOKIE, &bob_cookie)
        .header("x-csrf-token", &bob_csrf)
        .json(&json!({ "name": "esc", "scopes": ["admin"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(mint_admin.status(), StatusCode::FORBIDDEN);

    // Least-privilege upload-only token cannot list or delete images.
    assert_eq!(
        srv.client
            .get(format!("{}/api/v1/images", srv.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {bob_upload_only_tok}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        srv.client
            .delete(format!("{}/api/v1/images/{alice_img_id}", srv.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {bob_upload_only_tok}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Non-admin Bob MUST receive 403 on ALL /api/v1/admin/* routes.
    let admin_routes: Vec<(&str, &str, Option<Value>)> = vec![
        ("GET", "/api/v1/admin/users", None),
        (
            "POST",
            "/api/v1/admin/users",
            Some(json!({
                "username": "eve",
                "email": "eve@example.com",
                "password": "EvePassword!123",
                "role": "admin"
            })),
        ),
        (
            "PATCH",
            "/api/v1/admin/users/1",
            Some(json!({ "status": "disabled" })),
        ),
        (
            "POST",
            "/api/v1/admin/users/1/password",
            Some(json!({ "password": "HackedPassword!123" })),
        ),
        ("GET", "/api/v1/admin/groups", None),
        ("DELETE", "/api/v1/admin/groups/1", None),
        ("GET", "/api/v1/admin/strategies", None),
        ("DELETE", "/api/v1/admin/strategies/1", None),
        ("GET", "/api/v1/admin/jobs", None),
        ("POST", "/api/v1/admin/jobs/1/retry", None),
        ("GET", "/api/v1/admin/audit-logs", None),
        ("GET", "/api/v1/admin/settings", None),
        (
            "PUT",
            "/api/v1/admin/settings",
            Some(json!({
                "site_name": "pwned",
                "site_description": null,
                "allow_registration": true,
                "allow_url_fetch": true,
                "allow_svg_upload": true,
                "openapi_enabled": true
            })),
        ),
    ];
    for (method, path, body) in admin_routes {
        let mut req = match method {
            "GET" => srv.client.get(format!("{}{path}", srv.base_url)),
            "POST" => srv.client.post(format!("{}{path}", srv.base_url)),
            "PUT" => srv.client.put(format!("{}{path}", srv.base_url)),
            "PATCH" => srv.client.patch(format!("{}{path}", srv.base_url)),
            "DELETE" => srv.client.delete(format!("{}{path}", srv.base_url)),
            _ => unreachable!(),
        };
        req = req
            .header(header::COOKIE, &bob_cookie)
            .header("x-csrf-token", &bob_csrf);
        if let Some(b) = body {
            req = req.json(&b);
        }
        assert_eq!(
            req.send().await.unwrap().status(),
            StatusCode::FORBIDDEN,
            "non-admin must get 403 on {method} {path}"
        );
    }
}

#[tokio::test]
async fn concurrent_setup_init_only_one_succeeds() {
    let srv = TestServer::start("setup-race", vec![]).await;
    srv.arm_setup_token().await;

    // Wrong token before init is rejected and leaves instance uninitialized.
    let bad = srv
        .client
        .post(format!("{}/api/v1/setup/init", srv.base_url))
        .json(&json!({
            "setup_token": "wrong-setup-token",
            "admin_username": "admin",
            "admin_email": "admin@example.com",
            "admin_password": "StrongAdminPassword!1",
            "local_storage_root": srv.ws.storage_root().to_str().unwrap(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad.status(), StatusCode::FORBIDDEN);
    assert_eq!(srv.state.repos.users.count_admins().await.unwrap(), 0);

    // Fire 8 concurrent initialization attempts simultaneously.
    let n = 8usize;
    let barrier = Arc::new(Barrier::new(n));
    let mut handles = Vec::with_capacity(n);
    for i in 0..n {
        let client = srv.client.clone();
        let url = format!("{}/api/v1/setup/init", srv.base_url);
        let root = srv.ws.storage_root().to_str().unwrap().to_string();
        let b = barrier.clone();
        handles.push(tokio::spawn(async move {
            b.wait().await;
            client
                .post(url)
                .json(&json!({
                    "setup_token": SETUP_TOKEN,
                    "admin_username": format!("admin{i}"),
                    "admin_email": format!("admin{i}@example.com"),
                    "admin_password": "StrongAdminPassword!1",
                    "local_storage_root": root,
                }))
                .send()
                .await
                .unwrap()
                .status()
        }));
    }

    let mut created_count = 0usize;
    let mut rejected_count = 0usize;
    for h in handles {
        let status = h.await.unwrap();
        if status == StatusCode::CREATED {
            created_count += 1;
        } else {
            assert!(
                status == StatusCode::CONFLICT || status == StatusCode::FORBIDDEN,
                "losing setup attempt returned unexpected status: {status}"
            );
            rejected_count += 1;
        }
    }
    assert_eq!(created_count, 1, "exactly one setup/init must succeed");
    assert_eq!(rejected_count, n - 1);
    assert_eq!(srv.state.repos.users.count_admins().await.unwrap(), 1);

    let status_json: Value = srv
        .client
        .get(format!("{}/api/v1/setup/status", srv.base_url))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(status_json["data"]["initialized"], true);
}

#[tokio::test]
async fn delete_by_token_and_csrf_safety() {
    let srv = TestServer::start("delete-safety", vec![]).await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;
    let (_, tok) = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload", "read", "delete"])
        .await;

    // Upload two distinct images.
    let up1: Value = srv
        .upload_bytes(&tok, "one.png", "image/png", make_png(32, 32, 10), "public")
        .await
        .json()
        .await
        .unwrap();
    let id1 = up1["data"]["id"].as_str().unwrap().to_string();
    let del_tok1 = up1["data"]["delete_hash"].as_str().unwrap().to_string();

    let up2: Value = srv
        .upload_bytes(&tok, "two.png", "image/png", make_png(32, 32, 20), "public")
        .await
        .json()
        .await
        .unwrap();
    let id2 = up2["data"]["id"].as_str().unwrap().to_string();
    let del_tok2 = up2["data"]["delete_hash"].as_str().unwrap().to_string();

    // 1. GET confirmation page does NOT delete and sets HttpOnly double-submit CSRF cookie.
    let get1 = srv
        .client
        .get(format!("{}/api/v1/images/by-token/{del_tok1}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(get1.status(), StatusCode::OK);
    assert_no_coop_coep(get1.headers(), "delete confirm page");
    assert_eq!(
        get1.headers()
            .get(header::REFERRER_POLICY)
            .and_then(|v| v.to_str().ok()),
        Some("no-referrer")
    );
    let set_cookie_raw = get1
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(set_cookie_raw.contains("HttpOnly"));
    let csrf_cookie1 = first_cookie_kv(get1.headers(), "xlmage_del_csrf");
    let html1 = get1.text().await.unwrap();
    assert!(!html1.to_ascii_lowercase().contains("<script"));
    let csrf_form1 = extract_hidden_input_value(&html1, "csrf_token");

    assert_eq!(
        srv.client
            .get(format!("{}/r/{id1}", srv.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Fetch CSRF pair for image 2 so we can test cross-token CSRF binding.
    let get2 = srv
        .client
        .get(format!("{}/api/v1/images/by-token/{del_tok2}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(get2.status(), StatusCode::OK);
    let csrf_cookie2 = first_cookie_kv(get2.headers(), "xlmage_del_csrf");
    let html2 = get2.text().await.unwrap();
    let csrf_form2 = extract_hidden_input_value(&html2, "csrf_token");

    // 2. Wrong tokens return 404 across GET / POST confirm / DELETE.
    for bad_tok in ["short", "del_nonexistent_000000000000000000"] {
        assert_eq!(
            srv.client
                .get(format!("{}/api/v1/images/by-token/{bad_tok}", srv.base_url))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            srv.client
                .post(format!("{}/api/v1/images/by-token/{bad_tok}/confirm", srv.base_url))
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body("csrf_token=fake")
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
        assert_eq!(
            srv.client
                .delete(format!("{}/api/v1/images/by-token/{bad_tok}", srv.base_url))
                .send()
                .await
                .unwrap()
                .status(),
            StatusCode::NOT_FOUND
        );
    }

    // 3. POST /confirm with missing/wrong/cross-token CSRF MUST be rejected (403).
    let confirm_url1 = format!("{}/api/v1/images/by-token/{del_tok1}/confirm", srv.base_url);
    for (cookie, form_csrf) in [
        (None, csrf_form1.as_str()),
        (Some(csrf_cookie1.as_str()), ""),
        (Some(csrf_cookie1.as_str()), "wrong.csrf"),
        (Some(csrf_cookie2.as_str()), csrf_form2.as_str()),
    ] {
        let mut req = srv
            .client
            .post(&confirm_url1)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(format!("csrf_token={}", urlencoded(form_csrf)));
        if let Some(c) = cookie {
            req = req.header(header::COOKIE, c);
        }
        assert_eq!(
            req.send().await.unwrap().status(),
            StatusCode::FORBIDDEN,
            "invalid CSRF must be rejected"
        );
    }
    // Still alive!
    assert_eq!(
        srv.client
            .get(format!("{}/r/{id1}", srv.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // 4. Valid POST /confirm deletes image 1 immediately.
    let ok_confirm = srv
        .client
        .post(&confirm_url1)
        .header(header::COOKIE, &csrf_cookie1)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(format!("csrf_token={}", urlencoded(&csrf_form1)))
        .send()
        .await
        .unwrap();
    assert_eq!(ok_confirm.status(), StatusCode::OK);
    assert_eq!(
        srv.client
            .get(format!("{}/r/{id1}", srv.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        srv.client
            .get(format!("{}/i/{id1}", srv.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    // 5. Valid DELETE /by-token deletes image 2; replay DELETE returns 404.
    let del2 = srv
        .client
        .delete(format!("{}/api/v1/images/by-token/{del_tok2}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(del2.status(), StatusCode::OK);
    assert_eq!(
        srv.client
            .get(format!("{}/r/{id2}", srv.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        srv.client
            .delete(format!("{}/api/v1/images/by-token/{del_tok2}", srv.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );

    // 6. Session mutation without/with wrong X-CSRF-Token returns 403 csrf_invalid.
    let bad_csrf = srv
        .client
        .post(format!("{}/api/v1/albums", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", "csrf_wrong")
        .json(&json!({ "name": "Bad", "visibility": "private" }))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_csrf.status(), StatusCode::FORBIDDEN);
    assert_eq!(bad_csrf.json::<Value>().await.unwrap()["code"], "csrf_invalid");
}

#[tokio::test]
async fn share_unlock_rate_limit_cookie_binding_and_immediate_revocation() {
    let srv = TestServer::start("share-rl", vec![]).await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;
    let (_, tok) = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload", "read", "manage_shares"])
        .await;

    let up: Value = srv
        .upload_bytes(
            &tok,
            "confidential-roadmap.png",
            "image/png",
            make_png(120, 80, 41),
            "private",
        )
        .await
        .json()
        .await
        .unwrap();
    let img_id = up["data"]["id"].as_str().unwrap().to_string();

    let create_share = |pw: &str| {
        let srv_url = srv.base_url.clone();
        let client = srv.client.clone();
        let tok = tok.clone();
        let img_id = img_id.clone();
        let pw = pw.to_string();
        async move {
            let r = client
                .post(format!("{srv_url}/api/v1/shares"))
                .header(header::AUTHORIZATION, format!("Bearer {tok}"))
                .json(&json!({
                    "target_type": "image",
                    "target_id": img_id,
                    "password": pw,
                }))
                .send()
                .await
                .unwrap();
            assert_eq!(r.status(), StatusCode::CREATED);
            r.json::<Value>().await.unwrap()["data"]["code"]
                .as_str()
                .unwrap()
                .to_string()
        }
    };

    let code_rl = create_share("CorrectHorse#1").await;
    let code_ok = create_share("BatteryStaple#2").await;
    let code_other = create_share("DifferentSecret#3").await;

    // Locked share page leaks ZERO metadata.
    let locked = srv
        .client
        .get(format!("{}/s/{code_rl}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(locked.status(), StatusCode::OK);
    assert_eq!(
        locked.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, no-store"
    );
    let locked_html = locked.text().await.unwrap();
    assert!(!locked_html.contains("confidential-roadmap"));
    assert!(!locked_html.contains(&img_id));
    assert!(!locked_html.to_ascii_lowercase().contains("<script"));

    // Media denied before unlock.
    assert_eq!(
        srv.client
            .get(format!("{}/s/{code_rl}/media/{img_id}", srv.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // 5 wrong password attempts -> 401; 6th attempt -> 429 with Retry-After!
    for attempt in 1..=5 {
        let r = srv
            .no_redirect_client
            .post(format!("{}/s/{code_rl}/unlock", srv.base_url))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(format!("password=wrong-{attempt}"))
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED, "attempt {attempt}");
    }
    let throttled = srv
        .no_redirect_client
        .post(format!("{}/s/{code_rl}/unlock", srv.base_url))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body("password=wrong-6")
        .send()
        .await
        .unwrap();
    assert_eq!(throttled.status(), StatusCode::TOO_MANY_REQUESTS);
    assert!(throttled.headers().get(header::RETRY_AFTER).is_some());

    // Unlock code_ok with valid password.
    let unlocked = srv
        .no_redirect_client
        .post(format!("{}/s/{code_ok}/unlock", srv.base_url))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(format!("password={}", urlencoded("BatteryStaple#2")))
        .send()
        .await
        .unwrap();
    assert_eq!(unlocked.status(), StatusCode::SEE_OTHER);
    let cookie_name = format!("xlmage_share_{code_ok}");
    let cookie_kv = first_cookie_kv(unlocked.headers(), &cookie_name);
    let cookie_val = cookie_kv.split_once('=').unwrap().1;

    let media_ok = srv
        .client
        .get(format!("{}/s/{code_ok}/media/{img_id}", srv.base_url))
        .header(header::COOKIE, &cookie_kv)
        .send()
        .await
        .unwrap();
    assert_eq!(media_ok.status(), StatusCode::OK);
    assert_eq!(
        media_ok.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, no-store"
    );

    // Replaying cookie value against code_other MUST fail.
    let replay = srv
        .client
        .get(format!("{}/s/{code_other}/media/{img_id}", srv.base_url))
        .header(
            header::COOKIE,
            format!("xlmage_share_{code_other}={cookie_val}"),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), StatusCode::FORBIDDEN);

    // Revoking code_ok immediately denies previously unlocked cookie on page, media, and thumb.
    let rev = srv
        .client
        .delete(format!("{}/api/v1/shares/{code_ok}", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {tok}"))
        .send()
        .await
        .unwrap();
    assert_eq!(rev.status(), StatusCode::OK);

    for path in [
        format!("/s/{code_ok}"),
        format!("/s/{code_ok}/media/{img_id}"),
        format!("/s/{code_ok}/media/{img_id}/thumb"),
    ] {
        let r = srv
            .client
            .get(format!("{}{path}", srv.base_url))
            .header(header::COOKIE, &cookie_kv)
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "revoked {path}");
    }
}

#[tokio::test]
async fn untrusted_proxy_ignores_forwarded_headers_and_host_spoof() {
    // Empty trusted_proxies => connecting peer 127.0.0.1 is NOT trusted!
    let srv = TestServer::start("untrusted-proxy", vec![]).await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;

    // Login with spoofed X-Forwarded-For; audit log must record real socket IP 127.0.0.1.
    let spoof_login = srv
        .client
        .post(format!("{}/api/v1/auth/login", srv.base_url))
        .header("x-forwarded-for", "1.2.3.4")
        .header("forwarded", "for=5.6.7.8;proto=https")
        .header("x-forwarded-proto", "http")
        .json(&json!({
            "username": "admin",
            "password": "StrongAdminPassword!1",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(spoof_login.status(), StatusCode::OK);

    let audit: Value = srv
        .client
        .get(format!("{}/api/v1/admin/audit-logs?action=auth.login", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let latest_ip = audit["data"]["items"][0]["client_ip"].as_str().unwrap();
    assert_eq!(
        latest_ip, "127.0.0.1",
        "untrusted X-Forwarded-For must be ignored in audit logs"
    );

    // Rotating X-Forwarded-For across 6 wrong unlock attempts must STILL hit 429 on attempt 6.
    let (_, tok) = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload", "read", "manage_shares"])
        .await;
    let up = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {tok}"))
        .header(header::HOST, "evil.example.com")
        .header("x-forwarded-proto", "http")
        .multipart(
            Form::new().part(
                "file",
                Part::bytes(make_png(24, 24, 5))
                    .file_name("anchor.png")
                    .mime_str("image/png")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(up.status(), StatusCode::CREATED);
    let up_json: Value = up.json().await.unwrap();
    let img_id = up_json["data"]["id"].as_str().unwrap().to_string();
    let primary_url = up_json["data"]["url"].as_str().unwrap();
    assert!(
        primary_url.starts_with(&srv.base_url),
        "URL must anchor to public_base_url, not spoofed Host: {primary_url}"
    );
    assert!(!primary_url.contains("evil.example.com"));

    let share_code = srv
        .client
        .post(format!("{}/api/v1/shares", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {tok}"))
        .json(&json!({
            "target_type": "image",
            "target_id": img_id,
            "password": "LockPassword!1",
        }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["data"]["code"]
        .as_str()
        .unwrap()
        .to_string();

    for i in 1..=5 {
        let r = srv
            .no_redirect_client
            .post(format!("{}/s/{share_code}/unlock", srv.base_url))
            .header("x-forwarded-for", format!("203.0.113.{i}"))
            .header("forwarded", format!("for=198.51.100.{i}"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body("password=nope")
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }
    let sixth = srv
        .no_redirect_client
        .post(format!("{}/s/{share_code}/unlock", srv.base_url))
        .header("x-forwarded-for", "203.0.113.6")
        .header("forwarded", "for=198.51.100.6")
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body("password=nope")
        .send()
        .await
        .unwrap();
    assert_eq!(
        sixth.status(),
        StatusCode::TOO_MANY_REQUESTS,
        "rotating spoofed X-Forwarded-For from untrusted peer must NOT bypass rate limit"
    );
}

#[tokio::test]
async fn no_coop_coep_and_spa_missing_assets_return_404() {
    let srv = TestServer::start("headers-spa", vec![]).await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;
    let (_, tok) = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload", "read", "manage_shares"])
        .await;

    let up: Value = srv
        .upload_bytes(&tok, "hdr.png", "image/png", make_png(32, 32, 6), "public")
        .await
        .json()
        .await
        .unwrap();
    let img_id = up["data"]["id"].as_str().unwrap();
    let del_tok = up["data"]["delete_hash"].as_str().unwrap();

    let share_code = srv
        .client
        .post(format!("{}/api/v1/shares", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {tok}"))
        .json(&json!({ "target_type": "image", "target_id": img_id }))
        .send()
        .await
        .unwrap()
        .json::<Value>()
        .await
        .unwrap()["data"]["code"]
        .as_str()
        .unwrap()
        .to_string();

    // Missing extensioned SPA assets MUST return 404 (never 200 index.html).
    for asset in [
        "/admin/missing.wasm",
        "/admin/app.js",
        "/admin/style.css",
        "/admin/assets/missing.js",
        "/admin/..%2fetc%2fpasswd",
    ] {
        let resp = srv
            .client
            .get(format!("{}{asset}", srv.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_FOUND, "expected 404 for {asset}");
        assert_no_coop_coep(resp.headers(), asset);
    }

    // SPA shell routes return 200 with Cache-Control: no-cache and zero COOP/COEP.
    for spa in ["/admin", "/admin/library"] {
        let resp = srv
            .client
            .get(format!("{}{spa}", srv.base_url))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK, "expected 200 for {spa}");
        assert_eq!(resp.headers().get(header::CACHE_CONTROL).unwrap(), "no-cache");
        assert_no_coop_coep(resp.headers(), spa);
    }

    let endpoints = [
        "/healthz".to_string(),
        "/readyz".to_string(),
        "/api/v1/openapi.json".to_string(),
        "/api/v1/settings/public".to_string(),
        "/api/v1/auth/me".to_string(),
        format!("/i/{img_id}"),
        format!("/r/{img_id}"),
        format!("/r/{img_id}/thumb"),
        format!("/s/{share_code}"),
        format!(
            "/oembed?url={}",
            urlencoded(&format!("{}/i/{img_id}", srv.base_url))
        ),
        format!("/api/v1/images/by-token/{del_tok}"),
        "/i/nonexistent99".to_string(),
        "/r/nonexistent99".to_string(),
    ];
    for ep in endpoints {
        let resp = srv
            .client
            .get(format!("{}{ep}", srv.base_url))
            .send()
            .await
            .unwrap();
        assert_no_coop_coep(resp.headers(), &ep);
    }
}

#[tokio::test]
async fn unlisted_visibility_rejected_on_upload_and_patch() {
    let srv = TestServer::start("unlisted", vec![]).await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;
    let (_, tok) = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload", "read"])
        .await;

    let up_unlisted = srv
        .upload_bytes(&tok, "u.png", "image/png", make_png(20, 20, 2), "unlisted")
        .await;
    assert_eq!(up_unlisted.status(), StatusCode::BAD_REQUEST);
    srv.assert_temp_dir_empty();

    let up_ok: Value = srv
        .upload_bytes(&tok, "pub.png", "image/png", make_png(20, 20, 3), "public")
        .await
        .json()
        .await
        .unwrap();
    let id = up_ok["data"]["id"].as_str().unwrap();

    let patch_unlisted = srv
        .client
        .patch(format!("{}/api/v1/images/{id}", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({ "visibility": "unlisted" }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_unlisted.status(), StatusCode::BAD_REQUEST);

    let img = srv
        .state
        .repos
        .images
        .find_by_short_id(id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(img.visibility, xlmage_shared::ImageVisibility::Public);
}

#[tokio::test]
async fn ttl_expired_image_blocked_and_swept_cleanly() {
    let srv = TestServer::start("ttl-sweep", vec![]).await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;
    let (_, tok) = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload", "read"])
        .await;

    let part = Part::bytes(make_png(160, 120, 77))
        .file_name("ephemeral.png")
        .mime_str("image/png")
        .unwrap();
    let resp = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {tok}"))
        .multipart(Form::new().text("expires_in_seconds", "1").part("file", part))
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), StatusCode::CREATED);
    let img_id = resp.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let img = srv
        .state
        .repos
        .images
        .find_by_short_id(&img_id)
        .await
        .unwrap()
        .unwrap();
    let obj = srv
        .state
        .repos
        .storage_objects
        .find_by_id(img.object_id)
        .await
        .unwrap()
        .unwrap();
    worker::handle_generate_variants(&srv.state, obj.id)
        .await
        .expect("generate variants");
    let variants = srv
        .state
        .repos
        .image_variants
        .list_by_object(obj.id)
        .await
        .unwrap();
    assert!(!variants.is_empty());

    // Warm public_meta cache while image is still live.
    assert_eq!(
        srv.client
            .get(format!("{}/r/{img_id}", srv.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Wait past 1s TTL.
    tokio::time::sleep(Duration::from_millis(1_300)).await;

    // Even before sweep runs (and despite warmed cache!), all public paths return 410 Gone.
    for url in [
        format!("{}/i/{img_id}", srv.base_url),
        format!("{}/r/{img_id}", srv.base_url),
        format!("{}/r/{img_id}/thumb", srv.base_url),
        format!(
            "{}/oembed?url={}",
            srv.base_url,
            urlencoded(&format!("{}/i/{img_id}", srv.base_url))
        ),
    ] {
        assert_eq!(
            srv.client.get(&url).send().await.unwrap().status(),
            StatusCode::GONE,
            "expired image must return 410 on {url}"
        );
    }

    // Run TTL sweep -> expires & soft-deletes & releases ref_count to 0.
    let swept = worker::run_ttl_sweep_once(&srv.state)
        .await
        .expect("ttl sweep");
    assert!(swept >= 1);

    let img_after = srv
        .state
        .repos
        .images
        .find_by_short_id(&img_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(img_after.state, ImageState::Deleted);

    let obj_after_sweep = srv
        .state
        .repos
        .storage_objects
        .find_by_id(obj.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(obj_after_sweep.ref_count, 0);
    assert_eq!(obj_after_sweep.state, StorageObjectState::Deleting);

    // Run physical object deletion job -> removes original + all variants from storage.
    worker::handle_delete_object(&srv.state, obj.id)
        .await
        .expect("handle_delete_object");
    let backend = srv.state.storage.get(obj.strategy_id).unwrap();
    assert_eq!(backend.head(&obj.object_key).await.unwrap(), None);
    for v in variants {
        assert_eq!(backend.head(&v.object_key).await.unwrap(), None);
    }
    let obj_deleted = srv
        .state
        .repos
        .storage_objects
        .find_by_id(obj.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(obj_deleted.state, StorageObjectState::Deleted);

    // After sweep, image is no longer accessible (404).
    assert_eq!(
        srv.client
            .get(format!("{}/r/{img_id}", srv.base_url))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn disable_and_password_reset_immediately_invalidate_cached_sessions() {
    let srv = TestServer::start("session-inval", vec![]).await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;

    let alice_id = srv
        .create_user(&admin_cookie, &admin_csrf, "alice", "AlicePass!123")
        .await;
    let bob_id = srv
        .create_user(&admin_cookie, &admin_csrf, "bob", "BobPass!1234")
        .await;

    // Verify passwords are stored as Argon2id PHC strings, never plaintext.
    let alice_db = srv.state.repos.users.find_by_id(alice_id).await.unwrap().unwrap();
    assert!(alice_db.password_hash.starts_with("$argon2id$"));

    // 1. Alice: warm both session AND API token moka caches.
    let (alice_cookie, alice_csrf) = srv.login("alice", "AlicePass!123").await;
    let (_, alice_tok) = srv
        .create_api_token(&alice_cookie, &alice_csrf, &["read"])
        .await;
    let alice_raw_ses = alice_cookie.split_once('=').unwrap().1;
    let alice_ses_hash = sha256_hex(alice_raw_ses.as_bytes());
    let alice_tok_hash = sha256_hex(alice_tok.as_bytes());

    // Confirm raw tokens are never stored in DB (only SHA-256 hex).
    assert!(
        srv.state
            .repos
            .sessions
            .find_by_token_hash(&alice_ses_hash)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        srv.state
            .repos
            .sessions
            .find_by_token_hash(alice_raw_ses)
            .await
            .unwrap()
            .is_none()
    );

    assert_eq!(
        srv.client
            .get(format!("{}/api/v1/auth/me", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        srv.client
            .get(format!("{}/api/v1/images", srv.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {alice_tok}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert!(srv.state.caches.sessions.get(&alice_ses_hash).await.is_some());
    assert!(srv.state.caches.api_tokens.get(&alice_tok_hash).await.is_some());

    // Disable Alice -> cached session, cached API token, and login MUST fail immediately!
    let dis = srv
        .client
        .patch(format!("{}/api/v1/admin/users/{alice_id}", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({ "status": "disabled" }))
        .send()
        .await
        .unwrap();
    assert_eq!(dis.status(), StatusCode::OK);

    assert_eq!(
        srv.client
            .get(format!("{}/api/v1/auth/me", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        srv.client
            .get(format!("{}/api/v1/images", srv.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {alice_tok}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/auth/login", srv.base_url))
            .json(&json!({ "username": "alice", "password": "AlicePass!123" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // 2. Bob: warm session moka cache, then admin resets password -> old session fails immediately!
    let (bob_cookie, _) = srv.login("bob", "BobPass!1234").await;
    let bob_raw_ses = bob_cookie.split_once('=').unwrap().1;
    let bob_ses_hash = sha256_hex(bob_raw_ses.as_bytes());
    assert_eq!(
        srv.client
            .get(format!("{}/api/v1/auth/me", srv.base_url))
            .header(header::COOKIE, &bob_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert!(srv.state.caches.sessions.get(&bob_ses_hash).await.is_some());

    let reset = srv
        .client
        .post(format!("{}/api/v1/admin/users/{bob_id}/password", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({ "password": "NewBobPassword!99" }))
        .send()
        .await
        .unwrap();
    assert_eq!(reset.status(), StatusCode::OK);

    assert_eq!(
        srv.client
            .get(format!("{}/api/v1/auth/me", srv.base_url))
            .header(header::COOKIE, &bob_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/auth/login", srv.base_url))
            .json(&json!({ "username": "bob", "password": "BobPass!1234" }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
    // New password succeeds!
    let _ = srv.login("bob", "NewBobPassword!99").await;
}
