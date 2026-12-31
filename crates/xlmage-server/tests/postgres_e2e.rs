//! Full end-to-end integration test backed by a real ephemeral `postgres:17-alpine`
//! Docker container + `xlmage-server` Axum Router + Local temporary storage.
//!
//! Guarantees cleanup via `Drop` (`docker rm -f`), leaving zero stray containers.

#![cfg(feature = "postgres")]

use std::io::Cursor;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use axum::http::StatusCode;
use image::{ImageFormat, Rgba, RgbaImage};
use reqwest::multipart::{Form, Part};
use reqwest::{Client, header, redirect};
use serde_json::{Value, json};
use xlmage_core::config::{
    AppConfig, DatabaseConfig, MediaConfig, SecurityConfig, ServerConfig, WorkerConfig,
};
use xlmage_core::security::generate_master_key_base64;
use xlmage_core::{
    Database, ImageFilter, Pagination, UpdateImageRecord, now_utc_ms,
};
use xlmage_server::{AppState, build_router, init_state, worker};
use xlmage_shared::{DEFAULT_USER_GROUP_ID, ImageSort, ImageState, ImageVisibility, StorageObjectState};

static TEST_SEQ: AtomicU64 = AtomicU64::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(name: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "xlmage-pg-e2e-{name}-{}-{seq}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("create temp workspace");
        Self { root }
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

struct EphemeralPostgres {
    container_name: String,
    database_url: String,
}

impl EphemeralPostgres {
    fn start(label: &str) -> Self {
        let seq = TEST_SEQ.fetch_add(1, Ordering::Relaxed);
        let container_name = format!("xlmage-pg-e2e-{label}-{}-{seq}", std::process::id());
        let password = "xlmage_e2e_pg_password";

        let output = Command::new("docker")
            .args([
                "run",
                "-d",
                "--pull=never",
                "--name",
                &container_name,
                "-e",
                "POSTGRES_DB=xlmage",
                "-e",
                "POSTGRES_USER=xlmage",
                "-e",
                &format!("POSTGRES_PASSWORD={password}"),
                "-p",
                "127.0.0.1::5432",
                "postgres:17-alpine",
            ])
            .output()
            .expect("invoke docker run postgres:17-alpine");
        assert!(
            output.status.success(),
            "docker run failed: stdout={} stderr={}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );

        let guard = Self {
            container_name: container_name.clone(),
            database_url: String::new(),
        };

        let port_out = Command::new("docker")
            .args(["port", &container_name, "5432/tcp"])
            .output()
            .expect("docker port");
        assert!(
            port_out.status.success(),
            "docker port failed: {}",
            String::from_utf8_lossy(&port_out.stderr)
        );
        let port_line = String::from_utf8_lossy(&port_out.stdout)
            .lines()
            .next()
            .expect("mapped port line")
            .trim()
            .to_string();
        let host_port: u16 = port_line
            .rsplit(':')
            .next()
            .expect("port suffix")
            .parse()
            .expect("valid host port");

        // Wait until postgres accepts SQL connections inside the container.
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut ready = false;
        while Instant::now() < deadline {
            let check = Command::new("docker")
                .args([
                    "exec",
                    &container_name,
                    "pg_isready",
                    "-U",
                    "xlmage",
                    "-d",
                    "xlmage",
                ])
                .output();
            if let Ok(res) = check
                && res.status.success()
            {
                ready = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        assert!(ready, "postgres container did not become ready within 30s");

        let database_url = format!("postgres://xlmage:{password}@127.0.0.1:{host_port}/xlmage");
        Self {
            container_name: guard.container_name.clone(),
            database_url,
        }
        .tap_disarm(guard)
    }

    fn tap_disarm(self, mut old: Self) -> Self {
        old.container_name.clear();
        self
    }
}

impl Drop for EphemeralPostgres {
    fn drop(&mut self) {
        if !self.container_name.is_empty() {
            let _ = Command::new("docker")
                .args(["rm", "-f", &self.container_name])
                .output();
        }
    }
}

async fn init_state_with_pg_retry(config: AppConfig) -> AppState {
    let deadline = Instant::now() + Duration::from_secs(20);
    let mut last_err = None;
    while Instant::now() < deadline {
        match init_state(config.clone()).await {
            Ok(state) => return state,
            Err(err) => {
                // During container bootstrap pg_isready can briefly pass before TCP restart completes.
                last_err = Some(err);
                tokio::time::sleep(Duration::from_millis(300)).await;
            }
        }
    }
    panic!("failed initializing AppState against postgres: {last_err:?}");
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

fn urlencoded(input: &str) -> String {
    url::form_urlencoded::byte_serialize(input.as_bytes()).collect()
}

#[tokio::test]
async fn postgres_full_e2e_dedup_album_password_share_and_refcount_gc() {
    let pg = EphemeralPostgres::start("core");
    let ws = TempWorkspace::new("core");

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
            url: pg.database_url.clone(),
            max_connections: 8,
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

    let state = init_state_with_pg_retry(config).await;
    assert_eq!(state.db.backend_name(), "postgres");
    let router = build_router(state.clone());
    let server_task = tokio::spawn(async move {
        let _ = axum::serve(
            listener,
            router.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .await;
    });

    let client = Client::builder().build().expect("client");
    let no_redirect = Client::builder()
        .redirect(redirect::Policy::none())
        .build()
        .expect("no-redirect client");

    // 1. Probes + guest group id=0 disabled by default
    assert_eq!(
        client
            .get(format!("{base_url}/healthz"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        client
            .get(format!("{base_url}/readyz"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );
    let guest_upload = client
        .post(format!("{base_url}/api/v1/upload"))
        .multipart(
            Form::new().part(
                "file",
                Part::bytes(make_png(16, 16, 1))
                    .file_name("g.png")
                    .mime_str("image/png")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(guest_upload.status(), StatusCode::FORBIDDEN);

    // 2. Setup admin + permanent lock
    let setup_token = "pg-e2e-setup-token-0123456789abcdef";
    state
        .setup
        .set_explicit_token_for_bootstrap(setup_token, now_utc_ms())
        .await;
    let init_resp = client
        .post(format!("{base_url}/api/v1/setup/init"))
        .json(&json!({
            "setup_token": setup_token,
            "admin_username": "pgadmin",
            "admin_email": "pgadmin@example.com",
            "admin_password": "PgStrongPassword!1",
            "local_storage_root": ws.storage_root().to_str().unwrap(),
            "public_base_url": base_url,
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(init_resp.status(), StatusCode::CREATED);

    let relock = client
        .post(format!("{base_url}/api/v1/setup/init"))
        .json(&json!({
            "setup_token": setup_token,
            "admin_username": "evil",
            "admin_email": "evil@example.com",
            "admin_password": "EvilPassword!123",
            "local_storage_root": ws.storage_root().to_str().unwrap(),
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(relock.status(), StatusCode::CONFLICT);

    // 3. Login + create API token
    let login_resp = client
        .post(format!("{base_url}/api/v1/auth/login"))
        .json(&json!({
            "username": "pgadmin",
            "password": "PgStrongPassword!1",
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(login_resp.status(), StatusCode::OK);
    let admin_cookie = first_cookie_kv(login_resp.headers(), "xlmage_session");
    let admin_csrf = login_resp.json::<Value>().await.unwrap()["data"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_string();

    let tok_resp = client
        .post(format!("{base_url}/api/v1/tokens"))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({
            "name": "pg-e2e",
            "scopes": ["upload", "read", "delete", "manage_albums", "manage_shares"]
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(tok_resp.status(), StatusCode::CREATED);
    let api_token = tok_resp.json::<Value>().await.unwrap()["data"]["plaintext_token"]
        .as_str()
        .unwrap()
        .to_string();

    // 4. Upload PNG #1 -> ref_count = 1
    let png = make_png(320, 200, 12);
    let up1_resp = client
        .post(format!("{base_url}/api/v1/upload"))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .multipart(
            Form::new().text("visibility", "private").part(
                "file",
                Part::bytes(png.clone())
                    .file_name("first.png")
                    .mime_str("image/png")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(up1_resp.status(), StatusCode::CREATED);
    let up1_json: Value = up1_resp.json().await.unwrap();
    let id1 = up1_json["data"]["id"].as_str().unwrap().to_string();
    assert_eq!(up1_json["data"]["deduplicated"], false);

    // 5. Upload identical PNG #2 -> same-tenant dedup, ref_count = 2
    let up2_resp = client
        .post(format!("{base_url}/api/v1/upload"))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .multipart(
            Form::new().text("visibility", "private").part(
                "file",
                Part::bytes(png.clone())
                    .file_name("second.png")
                    .mime_str("image/png")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(up2_resp.status(), StatusCode::CREATED);
    let up2_json: Value = up2_resp.json().await.unwrap();
    let id2 = up2_json["data"]["id"].as_str().unwrap().to_string();
    assert_ne!(id1, id2);
    assert_eq!(up2_json["data"]["deduplicated"], true);

    let img1 = state.repos.images.find_by_short_id(&id1).await.unwrap().unwrap();
    let img2 = state.repos.images.find_by_short_id(&id2).await.unwrap().unwrap();
    assert_eq!(img1.object_id, img2.object_id);
    let obj_before = state
        .repos
        .storage_objects
        .find_by_id(img1.object_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(obj_before.ref_count, 2);

    // 6. Cross-tenant isolation on PG: separate user uploading identical bytes does NOT dedup!
    let bob_create = client
        .post(format!("{base_url}/api/v1/admin/users"))
        .header(header::COOKIE, &admin_cookie)
        .header("x-csrf-token", &admin_csrf)
        .json(&json!({
            "username": "pgbob",
            "email": "pgbob@example.com",
            "password": "PgBobPassword!123",
            "role": "user",
            "group_id": DEFAULT_USER_GROUP_ID
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(bob_create.status(), StatusCode::CREATED);
    let bob_login = client
        .post(format!("{base_url}/api/v1/auth/login"))
        .json(&json!({ "username": "pgbob", "password": "PgBobPassword!123" }))
        .send()
        .await
        .unwrap();
    let bob_cookie = first_cookie_kv(bob_login.headers(), "xlmage_session");
    let bob_csrf = bob_login.json::<Value>().await.unwrap()["data"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_string();
    let bob_up = client
        .post(format!("{base_url}/api/v1/upload"))
        .header(header::COOKIE, &bob_cookie)
        .header("x-csrf-token", &bob_csrf)
        .multipart(
            Form::new().text("visibility", "private").part(
                "file",
                Part::bytes(png)
                    .file_name("bob-same.png")
                    .mime_str("image/png")
                    .unwrap(),
            ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(bob_up.status(), StatusCode::CREATED);
    let bob_up_json: Value = bob_up.json().await.unwrap();
    assert_eq!(bob_up_json["data"]["deduplicated"], false);
    let bob_img = state
        .repos
        .images
        .find_by_short_id(bob_up_json["data"]["id"].as_str().unwrap())
        .await
        .unwrap()
        .unwrap();
    assert_ne!(bob_img.object_id, obj_before.id);

    // Generate variants for admin's shared object.
    worker::handle_generate_variants(&state, obj_before.id)
        .await
        .expect("generate variants on PG");
    let variants = state
        .repos
        .image_variants
        .list_by_object(obj_before.id)
        .await
        .unwrap();
    assert!(!variants.is_empty());

    // 7. Create album, attach PNG #1, create password-protected share link.
    let alb_resp = client
        .post(format!("{base_url}/api/v1/albums"))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .json(&json!({ "name": "PG Secret Album", "visibility": "private" }))
        .send()
        .await
        .unwrap();
    assert_eq!(alb_resp.status(), StatusCode::CREATED);
    let album_id = alb_resp.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let add_resp = client
        .post(format!("{base_url}/api/v1/albums/{album_id}/images"))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .json(&json!({ "image_ids": [id1] }))
        .send()
        .await
        .unwrap();
    assert_eq!(add_resp.status(), StatusCode::OK);

    let share_resp = client
        .post(format!("{base_url}/api/v1/shares"))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .json(&json!({
            "target_type": "album",
            "target_id": album_id,
            "password": "PgShareSecret#99"
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(share_resp.status(), StatusCode::CREATED);
    let share_code = share_resp.json::<Value>().await.unwrap()["data"]["code"]
        .as_str()
        .unwrap()
        .to_string();

    // Locked share hides metadata and blocks media.
    let locked_page = client
        .get(format!("{base_url}/s/{share_code}"))
        .send()
        .await
        .unwrap();
    assert_eq!(locked_page.status(), StatusCode::OK);
    let locked_html = locked_page.text().await.unwrap();
    assert!(!locked_html.contains("PG Secret Album"));
    assert!(!locked_html.contains(&id1));
    assert_eq!(
        client
            .get(format!("{base_url}/s/{share_code}/media/{id1}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::FORBIDDEN
    );

    // Unlock share with correct password and read media + thumb.
    let unlock = no_redirect
        .post(format!("{base_url}/s/{share_code}/unlock"))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(format!("password={}", urlencoded("PgShareSecret#99")))
        .send()
        .await
        .unwrap();
    assert_eq!(unlock.status(), StatusCode::SEE_OTHER);
    let share_cookie = first_cookie_kv(unlock.headers(), &format!("xlmage_share_{share_code}"));

    let unlocked_page = client
        .get(format!("{base_url}/s/{share_code}"))
        .header(header::COOKIE, &share_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(unlocked_page.status(), StatusCode::OK);
    let unlocked_html = unlocked_page.text().await.unwrap();
    assert!(unlocked_html.contains("PG Secret Album"));
    assert!(unlocked_html.contains(&id1));

    let media = client
        .get(format!("{base_url}/s/{share_code}/media/{id1}"))
        .header(header::COOKIE, &share_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(media.status(), StatusCode::OK);
    assert_eq!(
        media.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/png"
    );
    assert_eq!(
        media.headers().get(header::CACHE_CONTROL).unwrap(),
        "private, no-store"
    );

    let thumb = client
        .get(format!("{base_url}/s/{share_code}/media/{id1}/thumb"))
        .header(header::COOKIE, &share_cookie)
        .send()
        .await
        .unwrap();
    assert_eq!(thumb.status(), StatusCode::OK);
    assert_eq!(
        thumb.headers().get(header::CONTENT_TYPE).unwrap(),
        "image/webp"
    );

    // 8. Delete PNG #1 -> ref_count drops 2 -> 1; PNG #2 stays intact and readable!
    let del1 = client
        .delete(format!("{base_url}/api/v1/images/{id1}"))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del1.status(), StatusCode::OK);
    assert_eq!(
        del1.json::<Value>().await.unwrap()["data"]["object_marked_deleting"],
        false
    );

    let obj_mid = state
        .repos
        .storage_objects
        .find_by_id(obj_before.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(obj_mid.ref_count, 1);
    assert_eq!(obj_mid.state, StorageObjectState::Active);

    assert_eq!(
        client
            .get(format!("{base_url}/r/{id1}"))
            .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        client
            .get(format!("{base_url}/r/{id2}"))
            .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // 8b. Verify new ImageFilter SQL fields (`unexpired_at_ms`, `mime_eq`, `animated_only`, `sort`)
    // directly against PostgreSQL before deleting objects.
    let small_up = client
        .post(format!("{base_url}/api/v1/upload"))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .multipart(
            Form::new()
                .text("visibility", "public")
                .part(
                    "file",
                    Part::bytes(make_png(16, 16, 99))
                        .file_name("pg-small-public.png")
                        .mime_str("image/png")
                        .unwrap(),
                ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(small_up.status(), StatusCode::CREATED);
    let small_id = small_up.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let mut gif_bytes = Vec::new();
    {
        let mut enc = image::codecs::gif::GifEncoder::new(&mut gif_bytes);
        enc.set_repeat(image::codecs::gif::Repeat::Infinite).unwrap();
        let f1 = RgbaImage::from_pixel(8, 8, Rgba([255, 0, 0, 255]));
        let f2 = RgbaImage::from_pixel(8, 8, Rgba([0, 255, 0, 255]));
        enc.encode_frames([image::Frame::new(f1), image::Frame::new(f2)])
            .unwrap();
    }
    let gif_up = client
        .post(format!("{base_url}/api/v1/upload"))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .multipart(
            Form::new()
                .text("visibility", "public")
                .part(
                    "file",
                    Part::bytes(gif_bytes)
                        .file_name("pg-animated.gif")
                        .mime_str("image/gif")
                        .unwrap(),
                ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(gif_up.status(), StatusCode::CREATED);
    let gif_id = gif_up.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();

    let expired_up = client
        .post(format!("{base_url}/api/v1/upload"))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .multipart(
            Form::new()
                .text("visibility", "public")
                .text("expires_in_seconds", "60")
                .part(
                    "file",
                    Part::bytes(make_png(24, 24, 77))
                        .file_name("pg-expired.png")
                        .mime_str("image/png")
                        .unwrap(),
                ),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(expired_up.status(), StatusCode::CREATED);
    let expired_id = expired_up.json::<Value>().await.unwrap()["data"]["id"]
        .as_str()
        .unwrap()
        .to_string();
    let expired_rec = state
        .repos
        .images
        .find_by_short_id(&expired_id)
        .await
        .unwrap()
        .unwrap();
    let filter_now = now_utc_ms();
    state
        .repos
        .images
        .update(
            expired_rec.id,
            None,
            UpdateImageRecord {
                expires_at: Some(Some(filter_now - 60_000)),
                ..Default::default()
            },
            filter_now,
        )
        .await
        .unwrap();

    let pg_unexpired = state
        .repos
        .images
        .list(
            &ImageFilter {
                visibility: Some(ImageVisibility::Public),
                state: Some(ImageState::Active),
                exclude_deleted: true,
                unexpired_at_ms: Some(filter_now),
                sort: ImageSort::SizeAsc,
                ..Default::default()
            },
            Pagination::new(20, 0),
        )
        .await
        .unwrap();
    assert_eq!(pg_unexpired.total, 2);
    assert!(pg_unexpired.items.iter().all(|it| it.image.short_id.as_str() != expired_id));
    assert!(pg_unexpired.items[0].object.size_bytes <= pg_unexpired.items[1].object.size_bytes);

    let pg_mime = state
        .repos
        .images
        .list(
            &ImageFilter {
                visibility: Some(ImageVisibility::Public),
                state: Some(ImageState::Active),
                exclude_deleted: true,
                unexpired_at_ms: Some(filter_now),
                mime_eq: Some("image/png".to_string()),
                sort: ImageSort::Oldest,
                ..Default::default()
            },
            Pagination::new(20, 0),
        )
        .await
        .unwrap();
    assert_eq!(pg_mime.total, 1);
    assert_eq!(pg_mime.items[0].image.short_id.as_str(), small_id);

    let pg_anim = state
        .repos
        .images
        .list(
            &ImageFilter {
                visibility: Some(ImageVisibility::Public),
                state: Some(ImageState::Active),
                exclude_deleted: true,
                unexpired_at_ms: Some(filter_now),
                animated_only: true,
                sort: ImageSort::SizeDesc,
                ..Default::default()
            },
            Pagination::new(20, 0),
        )
        .await
        .unwrap();
    assert_eq!(pg_anim.total, 1);
    assert_eq!(pg_anim.items[0].image.short_id.as_str(), gif_id);

    // 9. Delete PNG #2 -> ref_count hits 0 -> marked deleting -> physical file & variants removed!
    let del2 = client
        .delete(format!("{base_url}/api/v1/images/{id2}"))
        .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
        .send()
        .await
        .unwrap();
    assert_eq!(del2.status(), StatusCode::OK);
    assert_eq!(
        del2.json::<Value>().await.unwrap()["data"]["object_marked_deleting"],
        true
    );

    let obj_deleting = state
        .repos
        .storage_objects
        .find_by_id(obj_before.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(obj_deleting.ref_count, 0);
    assert_eq!(obj_deleting.state, StorageObjectState::Deleting);

    worker::handle_delete_object(&state, obj_before.id)
        .await
        .expect("handle_delete_object on PG");
    let backend = state.storage.get(obj_before.strategy_id).unwrap();
    assert_eq!(backend.head(&obj_before.object_key).await.unwrap(), None);
    for v in variants {
        assert_eq!(backend.head(&v.object_key).await.unwrap(), None);
    }

    let obj_deleted = state
        .repos
        .storage_objects
        .find_by_id(obj_before.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(obj_deleted.state, StorageObjectState::Deleted);

    // Cleanly stop server & close PG pool before container Drop removes container.
    server_task.abort();
    state.db.close().await;
    drop(pg);
}
