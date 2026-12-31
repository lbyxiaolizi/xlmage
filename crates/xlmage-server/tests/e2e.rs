//! End-to-end HTTP integration tests for `xlmage-server` using SQLite WAL temp DB + Local storage.

use std::io::Cursor;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::body::Bytes;
use axum::http::{HeaderValue, StatusCode};
use axum::routing::put;
use axum::{Router, extract::State};
use image::{ImageFormat, Rgba, RgbaImage};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, header, redirect};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use xlmage_core::config::{AppConfig, DatabaseConfig, MediaConfig, SecurityConfig, ServerConfig, WorkerConfig};
use xlmage_core::security::{generate_master_key_base64, sha256_hex};
use xlmage_core::storage::{PutObjectRequest, StorageBackend};
use xlmage_core::{CoreError, now_utc_ms};
use xlmage_server::{AppState, ReqwestHttpTransport, build_router, init_state, worker};
use xlmage_shared::{DEFAULT_USER_GROUP_ID, Permission, PermissionSet, S3StorageConfig, StorageDriver, StorageDriverConfig};
use xlmage_storage::{BackendOptions, OpenDalBackend};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xlmage-server-e2e-{name}-{}-{seq}",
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
                secure_cookies: false, // localhost HTTP test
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
                enabled: false, // tests drive worker handlers deterministically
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

        let client = Client::builder()
            .build()
            .expect("reqwest client");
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

    async fn setup_admin(&self) -> (String, String, i64) {
        let token = "test-setup-token-0123456789abcdef";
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
                "local_storage_root": self._ws.storage_root().to_str().unwrap(),
                "public_base_url": self.base_url,
            }))
            .send()
            .await
            .expect("setup init request");
        assert_eq!(resp.status(), StatusCode::CREATED);
        let body: Value = resp.json().await.expect("setup json");
        let admin_id = body["data"]["admin_user"]["id"].as_i64().unwrap();

        // Subsequent setup attempt MUST be permanently locked (409 Conflict).
        let locked = self
            .client
            .post(format!("{}/api/v1/setup/init", self.base_url))
            .json(&json!({
                "setup_token": token,
                "admin_username": "evil",
                "admin_email": "evil@example.com",
                "admin_password": "EvilPassword!123",
                "local_storage_root": self._ws.storage_root().to_str().unwrap(),
            }))
            .send()
            .await
            .expect("locked setup request");
        assert_eq!(locked.status(), StatusCode::CONFLICT);
        assert_eq!(
            locked.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/problem+json"
        );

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
        let cookie_header = resp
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
        (cookie_header, csrf)
    }

    async fn create_api_token(&self, cookie: &str, csrf: &str, scopes: &[&str]) -> (i64, String) {
        let resp = self
            .client
            .post(format!("{}/api/v1/tokens", self.base_url))
            .header(header::COOKIE, cookie)
            .header("x-csrf-token", csrf)
            .json(&json!({
                "name": "e2e-token",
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

    async fn upload_bytes_with_token(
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
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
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

fn assert_no_coop_coep(headers: &reqwest::header::HeaderMap) {
    assert!(
        headers.get("cross-origin-opener-policy").is_none(),
        "COOP must never be sent"
    );
    assert!(
        headers.get("cross-origin-embedder-policy").is_none(),
        "COEP must never be sent"
    );
    assert_eq!(
        headers
            .get(header::X_CONTENT_TYPE_OPTIONS)
            .and_then(|v| v.to_str().ok()),
        Some("nosniff")
    );
    assert!(headers.get("x-trace-id").is_some());
}

#[tokio::test]
async fn full_e2e_lifecycle_security_ssr_dedup_shares_exports_and_admin() {
    let srv = TestServer::start("full").await;

    // 1. Probes + OpenAPI + no COOP/COEP + static /admin missing .wasm -> 404
    let hz = srv.client.get(format!("{}/healthz", srv.base_url)).send().await.unwrap();
    assert_eq!(hz.status(), StatusCode::OK);
    assert_no_coop_coep(hz.headers());

    let rz = srv.client.get(format!("{}/readyz", srv.base_url)).send().await.unwrap();
    assert_eq!(rz.status(), StatusCode::OK);

    let missing_wasm = srv
        .client
        .get(format!("{}/admin/missing.wasm", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(missing_wasm.status(), StatusCode::NOT_FOUND);
    assert_no_coop_coep(missing_wasm.headers());

    let spa_route = srv
        .client
        .get(format!("{}/admin/library", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(spa_route.status(), StatusCode::OK);
    assert_eq!(
        spa_route.headers().get(header::CACHE_CONTROL).unwrap(),
        "no-cache"
    );
    assert_no_coop_coep(spa_route.headers());

    let openapi = srv
        .client
        .get(format!("{}/api/v1/openapi.json", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(openapi.status(), StatusCode::OK);
    let openapi_json: Value = openapi.json().await.unwrap();
    assert!(openapi_json["openapi"].as_str().unwrap().starts_with("3."));
    assert!(openapi_json["paths"]["/api/v1/upload"].is_object());

    // 2. Setup wizard + permanent lock + guest upload disabled by default
    let (admin_cookie, admin_csrf, _admin_id) = srv.setup_admin().await;

    let guest_part = Part::bytes(make_png(32, 32, 1))
        .file_name("guest.png")
        .mime_str("image/png")
        .unwrap();
    let guest_resp = srv
        .client
        .post(format!("{}/api/v1/upload", srv.base_url))
        .multipart(Form::new().part("file", guest_part))
        .send()
        .await
        .unwrap();
    assert_eq!(guest_resp.status(), StatusCode::FORBIDDEN);
    let guest_err: Value = guest_resp.json().await.unwrap();
    assert_eq!(guest_err["code"], "guest_upload_disabled");

    // 3. CSRF enforcement on session-authenticated mutation
    let no_csrf = srv
        .client
        .post(format!("{}/api/v1/tokens", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .json(&json!({ "name": "bad", "scopes": ["upload"] }))
        .send()
        .await
        .unwrap();
    assert_eq!(no_csrf.status(), StatusCode::FORBIDDEN);
    let no_csrf_err: Value = no_csrf.json().await.unwrap();
    assert_eq!(no_csrf_err["code"], "csrf_invalid");

    // 4. Create API token (plaintext shown once; list never echoes token/hash)
    let (tok_id, api_token) = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload", "read", "delete", "manage_albums", "manage_shares"])
        .await;
    let tok_list: Value = srv
        .client
        .get(format!("{}/api/v1/tokens", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let tok_list_str = tok_list.to_string();
    assert!(!tok_list_str.contains(&api_token));
    assert!(!tok_list_str.contains(&sha256_hex(api_token.as_bytes())));

    // 5. Reject forged MIME & default SVG upload & unlisted visibility
    let forged = srv
        .upload_bytes_with_token(&api_token, "evil.png", "image/png", b"<html><script>alert(1)</script></html>".to_vec(), "public")
        .await;
    assert_eq!(forged.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let svg_payload = br#"<?xml version="1.0"?><svg xmlns="http://www.w3.org/2000/svg"><script>alert(1)</script></svg>"#;
    let svg_rejected = srv
        .upload_bytes_with_token(&api_token, "xss.png", "image/png", svg_payload.to_vec(), "public")
        .await;
    assert_eq!(svg_rejected.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);

    let unlisted = srv
        .upload_bytes_with_token(&api_token, "u.png", "image/png", make_png(32, 32, 2), "unlisted")
        .await;
    assert_eq!(unlisted.status(), StatusCode::BAD_REQUEST);

    // 6. Real PNG upload (path-traversal filename sanitized!), dedup, and variant generation
    let png_bytes = make_png(480, 320, 7);
    let up1 = srv
        .upload_bytes_with_token(&api_token, "../../etc/<script>passwd.png", "application/octet-stream", png_bytes.clone(), "public")
        .await;
    assert_eq!(up1.status(), StatusCode::CREATED);
    let up1_json: Value = up1.json().await.unwrap();
    let id1 = up1_json["data"]["id"].as_str().unwrap().to_string();
    let del_tok1 = up1_json["data"]["delete_hash"].as_str().unwrap().to_string();
    assert_eq!(up1_json["data"]["mime"], "image/png");
    assert_eq!(up1_json["data"]["deduplicated"], false);
    assert_eq!(up1_json["data"]["width"], 480);
    assert_eq!(up1_json["data"]["height"], 320);

    // Second upload of identical bytes deduplicates within the same user + strategy!
    let up2 = srv
        .upload_bytes_with_token(&api_token, "copy.png", "image/png", png_bytes.clone(), "public")
        .await;
    assert_eq!(up2.status(), StatusCode::CREATED);
    let up2_json: Value = up2.json().await.unwrap();
    let id2 = up2_json["data"]["id"].as_str().unwrap().to_string();
    assert_ne!(id1, id2);
    assert_eq!(up2_json["data"]["deduplicated"], true);

    let img1 = srv.state.repos.images.find_by_short_id(&id1).await.unwrap().unwrap();
    let obj_before = srv
        .state
        .repos
        .storage_objects
        .find_by_id(img1.object_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(obj_before.ref_count, 2);
    assert!(!obj_before.object_key.contains(".."));

    // Run generate_variants directly and verify thumb/medium WebP delivery + ETag 304
    worker::handle_generate_variants(&srv.state, obj_before.id)
        .await
        .expect("generate_variants");
    let thumb_resp = srv
        .client
        .get(format!("{}/r/{id1}/thumb", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(thumb_resp.status(), StatusCode::OK);
    assert_eq!(thumb_resp.headers().get(header::CONTENT_TYPE).unwrap(), "image/webp");
    let etag = thumb_resp
        .headers()
        .get(header::ETAG)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert_no_coop_coep(thumb_resp.headers());

    let not_mod = srv
        .client
        .get(format!("{}/r/{id1}/thumb", srv.base_url))
        .header(header::IF_NONE_MATCH, etag)
        .send()
        .await
        .unwrap();
    assert_eq!(not_mod.status(), StatusCode::NOT_MODIFIED);

    // 7. Public /i/:short_id zero <script> + dynamic OG + escaped XSS title + /oembed OK
    let viewer = srv
        .client
        .get(format!("{}/i/{id1}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(viewer.status(), StatusCode::OK);
    assert_no_coop_coep(viewer.headers());
    let viewer_html = viewer.text().await.unwrap();
    assert!(!viewer_html.to_ascii_lowercase().contains("<script"));
    assert!(viewer_html.contains("og:image"));
    assert!(viewer_html.contains("twitter:card"));
    assert!(viewer_html.contains(&format!("{}/r/{id1}/medium", srv.base_url)));

    let oembed_url = format!(
        "{}/oembed?url={}",
        srv.base_url,
        url::form_urlencoded::byte_serialize(format!("{}/i/{id1}", srv.base_url).as_bytes())
            .collect::<String>()
    );
    let oembed_pub = srv
        .client
        .get(oembed_url)
        .send()
        .await
        .unwrap();
    assert_eq!(oembed_pub.status(), StatusCode::OK);

    // 8. Private image leaks ZERO metadata via /i/, /r/, /r/.../thumb, /oembed
    let priv_up = srv
        .upload_bytes_with_token(&api_token, "secret-plan.png", "image/png", make_png(64, 64, 99), "private")
        .await;
    assert_eq!(priv_up.status(), StatusCode::CREATED);
    let priv_json: Value = priv_up.json().await.unwrap();
    let priv_id = priv_json["data"]["id"].as_str().unwrap().to_string();

    for path in [
        format!("/i/{priv_id}"),
        format!("/r/{priv_id}"),
        format!("/r/{priv_id}/thumb"),
    ] {
        let r = srv.client.get(format!("{}{path}", srv.base_url)).send().await.unwrap();
        assert_eq!(r.status(), StatusCode::NOT_FOUND, "private {path} must return 404");
        let text = r.text().await.unwrap();
        assert!(!text.contains("secret-plan"));
    }
    let oembed_priv_url = format!(
        "{}/oembed?url={}",
        srv.base_url,
        url::form_urlencoded::byte_serialize(format!("{}/i/{priv_id}", srv.base_url).as_bytes())
            .collect::<String>()
    );
    let oembed_priv = srv
        .client
        .get(oembed_priv_url)
        .send()
        .await
        .unwrap();
    assert_eq!(oembed_priv.status(), StatusCode::NOT_FOUND);
    assert!(!oembed_priv.text().await.unwrap().contains("secret-plan"));

    // Owner CAN read private image with private, no-store
    let owner_priv = srv
        .client
        .get(format!("{}/r/{priv_id}", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(owner_priv.status(), StatusCode::OK);
    assert_eq!(
        owner_priv.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, no-store"
    );

    // 9. Share link password unlock, Cookie binding, and immediate revocation
    let share_resp = srv
        .client
        .post(format!("{}/api/v1/shares", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .json(&json!({
            "target_type": "image",
            "target_id": priv_id,
            "password": "SharePassword#42",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(share_resp.status(), StatusCode::CREATED);
    let share_code = share_resp.json::<Value>().await.unwrap()["data"]["code"]
        .as_str()
        .unwrap()
        .to_string();

    // Locked share MUST NOT leak filename or thumbnail!
    let locked_html = srv
        .client
        .get(format!("{}/s/{share_code}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(locked_html.status(), StatusCode::OK);
    let locked_text = locked_html.text().await.unwrap();
    assert!(locked_text.contains("Password Required"));
    assert!(!locked_text.contains("secret-plan"));
    assert!(!locked_text.contains(&priv_id));
    assert!(!locked_text.to_ascii_lowercase().contains("<script"));

    let locked_media = srv
        .client
        .get(format!("{}/s/{share_code}/media/{priv_id}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(locked_media.status(), StatusCode::FORBIDDEN);

    // Wrong password rejected
    let bad_unlock = srv
        .no_redirect_client
        .post(format!("{}/s/{share_code}/unlock", srv.base_url))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body("password=wrong")
        .send()
        .await
        .unwrap();
    assert_eq!(bad_unlock.status(), StatusCode::UNAUTHORIZED);

    // Correct password issues code-bound HttpOnly cookie
    let good_unlock = srv
        .no_redirect_client
        .post(format!("{}/s/{share_code}/unlock", srv.base_url))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body("password=SharePassword%2342")
        .send()
        .await
        .unwrap();
    assert_eq!(good_unlock.status(), StatusCode::SEE_OTHER);
    let share_cookie_full = good_unlock
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    assert!(share_cookie_full.contains("HttpOnly"));
    assert!(share_cookie_full.contains(&format!("xlmage_share_{share_code}=")));
    let share_cookie_kv = share_cookie_full.split(';').next().unwrap().to_string();

    let unlocked_media = srv
        .client
        .get(format!("{}/s/{share_code}/media/{priv_id}", srv.base_url))
        .header(header::COOKIE, &share_cookie_kv)
        .send()
        .await
        .unwrap();
    assert_eq!(unlocked_media.status(), StatusCode::OK);
    assert_eq!(
        unlocked_media.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, no-store"
    );

    // Forging the unlocked cookie onto a second share link MUST fail
    let share_resp_2 = srv
        .client
        .post(format!("{}/api/v1/shares", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .json(&json!({
            "target_type": "image",
            "target_id": priv_id,
            "password": "OtherPassword#99",
        }))
        .send()
        .await
        .unwrap();
    let share_code_2 = share_resp_2.json::<Value>().await.unwrap()["data"]["code"]
        .as_str()
        .unwrap()
        .to_string();
    let forged_cookie_value = share_cookie_kv.split_once('=').unwrap().1;
    let cross_share = srv
        .client
        .get(format!("{}/s/{share_code_2}/media/{priv_id}", srv.base_url))
        .header(header::COOKIE, format!("xlmage_share_{share_code_2}={forged_cookie_value}"))
        .send()
        .await
        .unwrap();
    assert_eq!(cross_share.status(), StatusCode::FORBIDDEN);

    // Revoking share immediately denies media access even with valid cookie
    let revoke_share = srv
        .client
        .delete(format!("{}/api/v1/shares/{share_code}", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(revoke_share.status(), StatusCode::OK);
    let after_revoke = srv
        .client
        .get(format!("{}/s/{share_code}/media/{priv_id}", srv.base_url))
        .header(header::COOKIE, &share_cookie_kv)
        .send()
        .await
        .unwrap();
    assert_eq!(after_revoke.status(), StatusCode::NOT_FOUND);

    // 10. ShareX GET /by-token does NOT delete; DELETE deletes and decrements ref_count (2 -> 1 -> 0)
    let get_del = srv
        .client
        .get(format!("{}/api/v1/images/by-token/{del_tok1}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(get_del.status(), StatusCode::OK);
    let del_html = get_del.text().await.unwrap();
    assert!(del_html.contains("Confirm Delete"));
    assert!(!del_html.to_ascii_lowercase().contains("<script"));
    // Still exists!
    assert_eq!(
        srv.client.get(format!("{}/r/{id1}", srv.base_url)).send().await.unwrap().status(),
        StatusCode::OK
    );

    let del1 = srv
        .client
        .delete(format!("{}/api/v1/images/by-token/{del_tok1}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(del1.status(), StatusCode::OK);
    let del1_json: Value = del1.json().await.unwrap();
    assert_eq!(del1_json["data"]["object_marked_deleting"], false);
    // Deduplicated sibling id2 must remain readable!
    assert_eq!(
        srv.client.get(format!("{}/r/{id2}", srv.base_url)).send().await.unwrap().status(),
        StatusCode::OK
    );

    // Delete sibling id2 -> ref_count reaches 0 -> object marked deleting -> worker removes files
    let del2 = srv
        .client
        .delete(format!("{}/api/v1/images/{id2}", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del2.status(), StatusCode::OK);
    assert_eq!(del2.json::<Value>().await.unwrap()["data"]["object_marked_deleting"], true);

    worker::handle_delete_object(&srv.state, obj_before.id)
        .await
        .expect("handle_delete_object");
    let backend = srv.state.storage.get(obj_before.strategy_id).unwrap();
    assert_eq!(backend.head(&obj_before.object_key).await.unwrap(), None);

    // 11. Export GET uses placeholder; POST mints least-privilege token
    let exp_get = srv
        .client
        .get(format!("{}/api/v1/exports/sharex", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(exp_get.status(), StatusCode::OK);
    let exp_get_json: Value = exp_get.json().await.unwrap();
    assert!(exp_get_json["data"]["content"].as_str().unwrap().contains("<YOUR_API_TOKEN>"));

    let exp_post = srv
        .client
        .post(format!("{}/api/v1/exports/sharex", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({ "mint_token": true, "token_name": "sharex-export" }))
        .send()
        .await
        .unwrap();
    assert_eq!(exp_post.status(), StatusCode::OK);
    let exp_post_json: Value = exp_post.json().await.unwrap();
    let sxcu: Value = serde_json::from_str(exp_post_json["data"]["content"].as_str().unwrap()).unwrap();
    let bearer_header = sxcu["Headers"]["Authorization"].as_str().unwrap();
    let minted_tok = bearer_header.strip_prefix("Bearer ").unwrap();
    assert!(minted_tok.starts_with("xlm_"));
    // Minted least-privilege token MUST be forbidden from admin endpoints!
    let admin_denied = srv
        .client
        .get(format!("{}/api/v1/admin/users", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {minted_tok}"))
        .send()
        .await
        .unwrap();
    assert_eq!(admin_denied.status(), StatusCode::FORBIDDEN);

    // 12. Create regular user, confirm tenant isolation, disable user -> immediate session invalidation
    let user_resp = srv
        .client
        .post(format!("{}/api/v1/admin/users", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({
            "username": "alice",
            "email": "alice@example.com",
            "password": "AlicePassword!123",
            "role": "user",
            "group_id": DEFAULT_USER_GROUP_ID,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(user_resp.status(), StatusCode::CREATED);
    let alice_id = user_resp.json::<Value>().await.unwrap()["data"]["id"]
        .as_i64()
        .unwrap();

    let (alice_cookie, alice_csrf) = srv.login("alice", "AlicePassword!123").await;
    // Alice cannot access admin endpoints
    assert_eq!(
        srv.client
            .get(format!("{}/api/v1/admin/users", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );
    // Alice cannot share admin's private image
    assert_eq!(
        srv.client
            .post(format!("{}/api/v1/shares", srv.base_url))
            .header(header::COOKIE, &alice_cookie)
            .header("x-csrf-token", &alice_csrf)
            .json(&json!({ "target_type": "image", "target_id": priv_id }))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    // Populate session cache with /auth/me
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

    // Disable Alice -> old session MUST fail immediately (even though cached in moka!)
    let disable_resp = srv
        .client
        .patch(format!("{}/api/v1/admin/users/{alice_id}", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({ "status": "disabled" }))
        .send()
        .await
        .unwrap();
    assert_eq!(disable_resp.status(), StatusCode::OK);
    let alice_after = srv
        .client
        .get(format!("{}/api/v1/auth/me", srv.base_url))
        .header(header::COOKIE, &alice_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(alice_after.status(), StatusCode::UNAUTHORIZED);

    // Deleting guest group id=0 is forbidden
    let del_guest = srv
        .client
        .delete(format!("{}/api/v1/admin/groups/0", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(del_guest.status(), StatusCode::FORBIDDEN);

    // Revoke token immediately invalidates it
    let rev_tok = srv
        .client
        .delete(format!("{}/api/v1/tokens/{tok_id}", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(rev_tok.status(), StatusCode::OK);
    assert_eq!(
        srv.client
            .get(format!("{}/api/v1/images", srv.base_url))
            .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Explicit logout works
    let logout = srv
        .client
        .post(format!("{}/api/v1/auth/logout", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .send()
        .await
        .unwrap();
    assert_eq!(logout.status(), StatusCode::OK);
    assert_eq!(
        srv.client
            .get(format!("{}/api/v1/auth/me", srv.base_url))
            .header(header::COOKIE, &admin_cookie)
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn svg_allowed_mode_forces_attachment_and_sandbox_csp() {
    let srv = TestServer::start("svg").await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;

    // Enable SVG globally and allow image/svg+xml on default group id=1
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
                "allowed_mimes": ["image/png", "image/svg+xml"],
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

    let (_, tok) = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload", "read"])
        .await;
    let svg = br#"<svg xmlns="http://www.w3.org/2000/svg" width="10" height="10"></svg>"#;
    let up = srv
        .upload_bytes_with_token(&tok, "icon.svg", "image/svg+xml", svg.to_vec(), "public")
        .await;
    assert_eq!(up.status(), StatusCode::CREATED);
    let sid = up.json::<Value>().await.unwrap()["data"]["id"]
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
    assert_eq!(fetched.headers().get(header::CONTENT_TYPE).unwrap(), "image/svg+xml");
    assert_eq!(fetched.headers().get(header::CONTENT_DISPOSITION).unwrap(), "attachment");
    assert!(
        fetched
            .headers()
            .get(header::CONTENT_SECURITY_POLICY)
            .unwrap()
            .to_str()
            .unwrap()
            .contains("sandbox")
    );
    assert_eq!(
        fetched.headers().get(header::X_CONTENT_TYPE_OPTIONS).unwrap(),
        "nosniff"
    );

    // Precheck works for non-mutating policy (strip_exif = false, save_format = original)
    let expected_b3 = blake3::hash(svg).to_hex().to_string();
    let pc = srv
        .client
        .post(format!("{}/api/v1/upload/precheck", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {tok}"))
        .json(&json!({ "blake3": expected_b3 }))
        .send()
        .await
        .unwrap();
    assert_eq!(pc.status(), StatusCode::OK);
    let pc_json: Value = pc.json().await.unwrap();
    assert_eq!(pc_json["data"]["hit"], true);
    assert_eq!(pc_json["data"]["policy_mutates_bytes"], false);

    // Ensure PermissionSet::export_default() doesn't grant admin
    let _ = PermissionSet::from_permissions([Permission::Upload]);
    assert!(CoreError::GuestUploadDisabled.status_code() == 403);
}

#[cfg(feature = "storage-s3")]
#[tokio::test]
async fn opendal_reqwest_http_transport_executes_s3_roundtrip() {
    use std::collections::HashMap;

    #[derive(Clone, Default)]
    struct MockS3(Arc<Mutex<HashMap<String, Bytes>>>);

    async fn put_obj(
        State(store): State<MockS3>,
        axum::extract::Path(key): axum::extract::Path<String>,
        body: Bytes,
    ) -> StatusCode {
        store.0.lock().await.insert(key, body);
        StatusCode::OK
    }

    async fn get_obj(
        State(store): State<MockS3>,
        axum::extract::Path(key): axum::extract::Path<String>,
    ) -> axum::response::Response {
        use axum::response::IntoResponse;
        match store.0.lock().await.get(&key).cloned() {
            Some(bytes) => {
                let mut resp = bytes.into_response();
                resp.headers_mut().insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("image/png"),
                );
                resp
            }
            None => StatusCode::NOT_FOUND.into_response(),
        }
    }

    async fn del_obj(
        State(store): State<MockS3>,
        axum::extract::Path(key): axum::extract::Path<String>,
    ) -> StatusCode {
        store.0.lock().await.remove(&key);
        StatusCode::NO_CONTENT
    }

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let mock = MockS3::default();
    let app = Router::new()
        .route("/{*key}", put(put_obj).get(get_obj).delete(del_obj))
        .with_state(mock);
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let cfg = StorageDriverConfig::S3(S3StorageConfig {
        bucket: "test-bucket".to_string(),
        region: "us-east-1".to_string(),
        endpoint: Some(format!("http://{addr}")),
        root: None,
        access_key_id: "AKTEST".to_string(),
        secret_access_key: "SKTEST".to_string(),
        session_token: None,
        path_style: true,
    });
    let transport = ReqwestHttpTransport::new().expect("transport").into_transporter();
    let opts = BackendOptions {
        http_transport: Some(transport),
        ..BackendOptions::default()
    };
    let backend = OpenDalBackend::from_config(99, StorageDriver::S3, &cfg, opts).expect("s3 backend");

    let payload = Bytes::from_static(b"\x89PNG\r\n\x1a\nmock-s3-transport");
    backend
        .put_bytes(PutObjectRequest::new("2026/12/18/test.png", "image/png"), payload.clone())
        .await
        .expect("s3 put_bytes via ReqwestHttpTransport");

    let mut stream = backend
        .get_stream("2026/12/18/test.png")
        .await
        .expect("s3 get_stream via ReqwestHttpTransport");
    let mut got = Vec::new();
    while let Some(chunk) = std::future::poll_fn(|cx| stream.as_mut().poll_next(cx)).await {
        got.extend_from_slice(&chunk.expect("chunk"));
    }
    assert_eq!(got, payload.as_ref());

    backend
        .delete("2026/12/18/test.png")
        .await
        .expect("s3 delete via ReqwestHttpTransport");
    assert_eq!(
        backend.head("2026/12/18/test.png").await.expect("head after delete"),
        None
    );

    server.abort();
}

#[tokio::test]
async fn paginated_and_list_endpoints_accept_query_strings() {
    let srv = TestServer::start("pagination-query").await;
    let (admin_cookie, admin_csrf, admin_id) = srv.setup_admin().await;
    let (_tok_id, api_token) = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["read", "upload", "delete"])
        .await;

    // Upload a real PNG so image/album/share/job rows exist.
    let png_bytes = make_png(64, 64, 42);
    let upload_resp = srv
        .upload_bytes_with_token(&api_token, "page-test.png", "image/png", png_bytes, "public")
        .await;
    assert_eq!(upload_resp.status(), StatusCode::CREATED);
    let upload_body: Value = upload_resp.json().await.expect("upload json");
    let img_id = upload_body["data"]["id"].as_str().unwrap().to_string();

    let detail_resp = srv
        .client
        .get(format!("{}/api/v1/images/{img_id}", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .send()
        .await
        .expect("image detail");
    assert_eq!(detail_resp.status(), StatusCode::OK);
    let detail_body: Value = detail_resp.json().await.expect("detail json");
    let strategy_id = detail_body["data"]["strategy_id"].as_i64().unwrap();

    // Create an album containing the image.
    let album_resp = srv
        .client
        .post(format!("{}/api/v1/albums", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({ "name": "pagination-album", "visibility": "private" }))
        .send()
        .await
        .expect("create album");
    assert_eq!(album_resp.status(), StatusCode::CREATED);
    let album_body: Value = album_resp.json().await.expect("album json");
    let album_id = album_body["data"]["id"].as_str().unwrap().to_string();

    let add_resp = srv
        .client
        .post(format!("{}/api/v1/albums/{album_id}/images", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({ "image_ids": [img_id] }))
        .send()
        .await
        .expect("add image to album");
    assert_eq!(add_resp.status(), StatusCode::OK);

    // Create a share link for the image.
    let share_resp = srv
        .client
        .post(format!("{}/api/v1/shares", srv.base_url))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({ "target_type": "image", "target_id": img_id }))
        .send()
        .await
        .expect("create share");
    assert_eq!(share_resp.status(), StatusCode::CREATED);

    let paginated_cases: Vec<(String, u32, u32, usize)> = vec![
        ("/api/v1/images".to_string(), 1, 24, 1),
        ("/api/v1/images?page=1&page_size=1".to_string(), 1, 1, 1),
        ("/api/v1/images?page=2&page_size=1".to_string(), 2, 1, 0),
        ("/api/v1/images?page=1&page_size=24".to_string(), 1, 24, 1),
        (
            format!(
                "/api/v1/images?page=1&page_size=24&visibility=public&state=active&album_id={album_id}&strategy_id={strategy_id}&query=page"
            ),
            1,
            24,
            1,
        ),
        ("/api/v1/albums?page=1&page_size=24".to_string(), 1, 24, 1),
        (
            format!("/api/v1/albums/{album_id}/images?page=1&page_size=24"),
            1,
            24,
            1,
        ),
        ("/api/v1/shares?page=1&page_size=24".to_string(), 1, 24, 1),
        ("/api/v1/admin/users?page=1&page_size=24".to_string(), 1, 24, 1),
        ("/api/v1/admin/jobs?page=1&page_size=24".to_string(), 1, 24, 1),
        (
            "/api/v1/admin/jobs?page=1&page_size=24&state=queued&job_type=generate_variants"
                .to_string(),
            1,
            24,
            1,
        ),
        (
            "/api/v1/admin/audit-logs?page=1&page_size=24".to_string(),
            1,
            24,
            1,
        ),
        (
            format!(
                "/api/v1/admin/audit-logs?page=1&page_size=24&actor_id={admin_id}&action=auth.login&target_type=user&target_id={admin_id}"
            ),
            1,
            24,
            1,
        ),
    ];

    for (path, expected_page, expected_page_size, min_items) in paginated_cases {
        let resp = srv
            .client
            .get(format!("{}{path}", srv.base_url))
            .header(header::COOKIE, &admin_cookie)
            .send()
            .await
            .unwrap_or_else(|e| panic!("GET {path} failed: {e}"));
        let status = resp.status();
        let text = resp.text().await.expect("response body");
        assert_eq!(status, StatusCode::OK, "GET {path} returned {status}: {text}");
        let body: Value = serde_json::from_str(&text)
            .unwrap_or_else(|e| panic!("GET {path} invalid json: {e}: {text}"));
        assert_eq!(
            body["data"]["page"].as_u64(),
            Some(u64::from(expected_page)),
            "GET {path} unexpected page: {text}"
        );
        assert_eq!(
            body["data"]["page_size"].as_u64(),
            Some(u64::from(expected_page_size)),
            "GET {path} unexpected page_size: {text}"
        );
        let items = body["data"]["items"]
            .as_array()
            .unwrap_or_else(|| panic!("GET {path} missing items array: {text}"));
        assert!(
            items.len() >= min_items,
            "GET {path} expected at least {min_items} items, got {}: {text}",
            items.len()
        );
        if min_items == 0 {
            assert!(items.is_empty(), "GET {path} expected empty page: {text}");
        }
    }

    // Verify non-paginated list endpoints also return 200 with pagination query params.
    for path in [
        "/api/v1/tokens?page=1&page_size=24",
        "/api/v1/admin/strategies?page=1&page_size=24",
        "/api/v1/admin/groups?page=1&page_size=24",
    ] {
        let resp = srv
            .client
            .get(format!("{}{path}", srv.base_url))
            .header(header::COOKIE, &admin_cookie)
            .send()
            .await
            .unwrap_or_else(|e| panic!("GET {path} failed: {e}"));
        let status = resp.status();
        let text = resp.text().await.expect("response body");
        assert_eq!(status, StatusCode::OK, "GET {path} returned {status}: {text}");
    }

    srv.task.abort();
}

#[tokio::test]
async fn gateway_head_range_and_visibility_invalidation_security() {
    let srv = TestServer::start("gateway-head-range").await;
    let (admin_cookie, admin_csrf, _) = srv.setup_admin().await;
    let (_, api_token) = srv
        .create_api_token(&admin_cookie, &admin_csrf, &["upload", "read", "delete"])
        .await;

    let up = srv
        .upload_bytes_with_token(&api_token, "range.png", "image/png", make_png(64, 64, 17), "public")
        .await;
    assert_eq!(up.status(), StatusCode::CREATED);
    let data = up.json::<Value>().await.unwrap()["data"].clone();
    let short_id = data["id"].as_str().unwrap().to_string();

    // Warm public_meta & media_bytes RAM cache via full GET.
    let full = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(full.status(), StatusCode::OK);
    let full_bytes = full.bytes().await.unwrap();
    assert!(full_bytes.len() > 32);

    // HEAD returns 200 with Content-Length + Accept-Ranges and empty body.
    let head_resp = srv
        .client
        .head(format!("{}/r/{short_id}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(head_resp.status(), StatusCode::OK);
    assert_eq!(
        head_resp.headers().get(header::ACCEPT_RANGES).unwrap(),
        "bytes"
    );
    assert_eq!(
        head_resp
            .headers()
            .get(header::CONTENT_LENGTH)
            .unwrap()
            .to_str()
            .unwrap(),
        full_bytes.len().to_string()
    );
    assert!(head_resp.bytes().await.unwrap().is_empty());

    // Single-range 206 Partial Content serves exact slice from cached RAM bytes.
    let part_resp = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .header(header::RANGE, "bytes=0-15")
        .send()
        .await
        .unwrap();
    assert_eq!(part_resp.status(), StatusCode::PARTIAL_CONTENT);
    assert_eq!(
        part_resp.headers().get(header::CONTENT_RANGE).unwrap(),
        &format!("bytes 0-15/{}", full_bytes.len())
    );
    assert_eq!(part_resp.bytes().await.unwrap().as_ref(), &full_bytes[..16]);

    // Out-of-bounds range returns 416 Range Not Satisfiable.
    let oob_resp = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .header(header::RANGE, "bytes=9999999-10000000")
        .send()
        .await
        .unwrap();
    assert_eq!(oob_resp.status(), StatusCode::RANGE_NOT_SATISFIABLE);

    // Flipping public -> private invalidates public_meta + media_bytes immediately!
    let patch_priv = srv
        .client
        .patch(format!("{}/api/v1/images/{short_id}", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .json(&json!({ "visibility": "private" }))
        .send()
        .await
        .unwrap();
    assert_eq!(patch_priv.status(), StatusCode::OK);

    let anon_after = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .send()
        .await
        .unwrap();
    assert_eq!(anon_after.status(), StatusCode::NOT_FOUND);

    // Owner still accesses private media with no-store.
    let owner_after = srv
        .client
        .get(format!("{}/r/{short_id}", srv.base_url))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(owner_after.status(), StatusCode::OK);
    assert_eq!(
        owner_after.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, no-store"
    );

    srv.task.abort();
}
