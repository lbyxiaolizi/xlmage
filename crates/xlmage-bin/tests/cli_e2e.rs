//! End-to-end tests invoking the real `xlmage` binary (`env!("CARGO_BIN_EXE_xlmage")`).

use std::io::{BufRead, BufReader, Cursor};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use image::{ImageFormat, Rgba, RgbaImage};
use reqwest::{Client, StatusCode, header};
use serde_json::{Value, json};
use xlmage_core::AppConfig;
use xlmage_core::security::{KeyContext, SecretBox};

const BIN: &str = env!("CARGO_BIN_EXE_xlmage");
static SEQ: AtomicU64 = AtomicU64::new(0);

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(name: &str) -> Self {
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "xlmage-bin-e2e-{name}-{}-{id}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct ChildGuard {
    child: Child,
    stderr_lines: Arc<Mutex<Vec<String>>>,
    reader_thread: Option<std::thread::JoinHandle<()>>,
}

impl ChildGuard {
    fn spawn_serve(config_path: &Path) -> Self {
        let mut child = Command::new(BIN)
            .args(["serve", "--config"])
            .arg(config_path)
            .env_remove("RUST_LOG")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn xlmage serve");

        let stderr = child.stderr.take().expect("capture stderr");
        let stderr_lines = Arc::new(Mutex::new(Vec::new()));
        let lines_ref = stderr_lines.clone();
        let reader_thread = std::thread::spawn(move || {
            let reader = BufReader::new(stderr);
            for line in reader.lines().map_while(Result::ok) {
                lines_ref
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .push(line);
            }
        });

        Self {
            child,
            stderr_lines,
            reader_thread: Some(reader_thread),
        }
    }

    fn wait_for_setup_token(&mut self, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            {
                let lines = self.stderr_lines.lock().unwrap_or_else(|p| p.into_inner());
                for line in lines.iter() {
                    if let Ok(json) = serde_json::from_str::<Value>(line)
                        && let Some(tok) = json
                            .get("fields")
                            .and_then(|f| f.get("setup_token"))
                            .and_then(Value::as_str)
                    {
                        return tok.to_string();
                    }
                    if let Some(pos) = line.find("stp_") {
                        let candidate: String = line[pos..]
                            .chars()
                            .take_while(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
                            .collect();
                        if candidate.len() > 20 {
                            return candidate;
                        }
                    }
                }
            }
            if let Ok(Some(status)) = self.child.try_wait() {
                panic!(
                    "xlmage serve exited early with {status}; stderr:\n{}",
                    self.dump_stderr()
                );
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for setup_token; stderr:\n{}",
                self.dump_stderr()
            );
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn dump_stderr(&self) -> String {
        self.stderr_lines
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .join("\n")
    }

    fn shutdown_gracefully(&mut self) -> std::process::ExitStatus {
        #[cfg(unix)]
        {
            let pid = self.child.id().to_string();
            let _ = Command::new("kill")
                .args(["-TERM", &pid])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
        #[cfg(not(unix))]
        {
            let _ = self.child.kill();
        }

        let deadline = Instant::now() + Duration::from_secs(10);
        let status = loop {
            match self.child.try_wait() {
                Ok(Some(st)) => break st,
                Ok(None) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(50));
                }
                _ => {
                    let _ = self.child.kill();
                    break self.child.wait().expect("wait killed child");
                }
            }
        };

        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
        status
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.shutdown_gracefully();
        }
        if let Some(handle) = self.reader_thread.take() {
            let _ = handle.join();
        }
    }
}

fn free_local_addr() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().expect("local addr").to_string()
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

#[test]
fn info_keygen_and_init_behave_safely() {
    // 1. info
    let info_out = Command::new(BIN).arg("info").output().expect("run info");
    assert!(info_out.status.success(), "info failed: {:?}", info_out);
    let info_stdout = String::from_utf8(info_out.stdout).expect("utf8 stdout");
    assert!(info_stdout.contains("version="), "missing version: {info_stdout}");
    assert!(info_stdout.contains("db="), "missing db list: {info_stdout}");
    assert!(info_stdout.contains("storage="), "missing storage list: {info_stdout}");
    assert!(info_stdout.contains("msrv=1.95"), "missing msrv: {info_stdout}");
    #[cfg(feature = "sqlite")]
    assert!(info_stdout.contains("sqlite"), "expected sqlite feature in {info_stdout}");
    assert!(info_stdout.contains("local"), "expected local driver in {info_stdout}");

    // 2. keygen produces a valid 32-byte base64 key accepted by SecretBox
    let key_out = Command::new(BIN).arg("keygen").output().expect("run keygen");
    assert!(key_out.status.success(), "keygen failed");
    assert!(key_out.stderr.is_empty(), "keygen should not pollute stderr");
    let key_str = String::from_utf8(key_out.stdout).expect("utf8 key");
    let key_lines: Vec<&str> = key_str.lines().collect();
    assert_eq!(key_lines.len(), 1, "keygen must output exactly 1 line");
    let sbox = SecretBox::from_base64(key_lines[0], 1).expect("SecretBox must accept keygen output");
    let ct = sbox.encrypt(KeyContext::StorageCreds, b"secret-check").expect("encrypt");
    let pt = sbox.decrypt(KeyContext::StorageCreds, &ct).expect("decrypt");
    assert_eq!(pt.as_slice(), b"secret-check");

    // 3. init creates valid TOML with secure defaults and 0600 permissions on Unix
    let dir = TempDir::new("init");
    let cfg_path = dir.path().join("xlmage.toml");
    let init_out = Command::new(BIN)
        .args(["init", "--output"])
        .arg(&cfg_path)
        .output()
        .expect("run init");
    assert!(
        init_out.status.success(),
        "init failed: {}",
        String::from_utf8_lossy(&init_out.stderr)
    );

    let cfg = AppConfig::load_from_str_and_env(
        Some(&std::fs::read_to_string(&cfg_path).expect("read generated config")),
        std::iter::empty(),
    )
    .expect("generated TOML must parse as AppConfig");
    cfg.validate(true).expect("generated config must pass strict validation");
    assert!(!cfg.security.allow_registration);
    assert!(!cfg.security.allow_url_fetch);
    assert!(!cfg.security.allow_svg_upload);
    assert!(cfg.security.secure_cookies);
    assert!(cfg.security.master_key.is_some());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&cfg_path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "config file must have mode 0600, got {mode:o}");
    }

    // Refuse overwrite without --force
    let refuse = Command::new(BIN)
        .args(["init", "--config"])
        .arg(&cfg_path)
        .output()
        .expect("run init without force");
    assert!(!refuse.status.success(), "init must refuse overwriting existing file");

    // Overwrite with --force restores mode 0600 even if loosened
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&cfg_path, std::fs::Permissions::from_mode(0o644)).unwrap();
    }
    let forced = Command::new(BIN)
        .args(["init", "--output"])
        .arg(&cfg_path)
        .arg("--force")
        .output()
        .expect("run init --force");
    assert!(forced.status.success(), "init --force failed");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&cfg_path).expect("metadata").permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "forced overwrite must restore mode 0600, got {mode:o}");
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn migrate_serve_healthcheck_and_typora_upload_e2e() {
    let dir = TempDir::new("serve-upload");
    let db_path = dir.path().join("xlmage.db");
    let tmp_dir = dir.path().join("tmp");
    let storage_dir = dir.path().join("storage");
    std::fs::create_dir_all(&tmp_dir).unwrap();
    std::fs::create_dir_all(&storage_dir).unwrap();

    // Generate master key via the real binary
    let key_out = Command::new(BIN).arg("keygen").output().expect("keygen");
    assert!(key_out.status.success());
    let master_key = String::from_utf8(key_out.stdout).unwrap().trim().to_string();

    let bind_addr = free_local_addr();
    let base_url = format!("http://{bind_addr}");
    let db_url = format!("sqlite://{}?mode=rwc", db_path.to_str().unwrap());

    let cfg_path = dir.path().join("server.toml");
    let cfg_text = format!(
        r#"[server]
bind = "{bind_addr}"
public_base_url = "{base_url}"
trusted_proxies = ["127.0.0.1/32"]
global_max_body_bytes = 10485760
request_timeout_secs = 30

[security]
master_key = "{master_key}"
allow_registration = false
allow_url_fetch = false
allow_svg_upload = false
secure_cookies = false

[database]
url = "{db_url}"
max_connections = 4

[media]
temp_dir = "{}"
decode_concurrency = 2
max_image_pixels = 25000000
thumb_max_px = 120
medium_max_px = 300

[worker]
enabled = true
concurrency = 1
ttl_sweep_interval_secs = 60

[telemetry]
log_level = "info"
log_format = "json"
"#,
        tmp_dir.to_str().unwrap()
    );
    std::fs::write(&cfg_path, cfg_text).unwrap();

    // Healthcheck against closed port must exit 1
    let closed_hc = Command::new(BIN)
        .args([
            "healthcheck",
            "--url",
            &format!("{base_url}/readyz"),
            "--timeout-secs",
            "1",
        ])
        .output()
        .expect("run closed healthcheck");
    assert!(!closed_hc.status.success(), "healthcheck on closed port must fail");
    assert_eq!(closed_hc.status.code(), Some(1));

    // Migrate subcommand runs cleanly and exits 0 without starting HTTP listener
    let migrate_out = Command::new(BIN)
        .args(["migrate", "--config"])
        .arg(&cfg_path)
        .output()
        .expect("run migrate");
    assert!(
        migrate_out.status.success(),
        "migrate failed: {}",
        String::from_utf8_lossy(&migrate_out.stderr)
    );
    assert!(db_path.exists(), "sqlite db file must be created by migrate");

    // Start real `xlmage serve` child process
    let mut server = ChildGuard::spawn_serve(&cfg_path);

    // Poll `xlmage healthcheck` until ready
    let hc_deadline = Instant::now() + Duration::from_secs(15);
    loop {
        let hc = Command::new(BIN)
            .args([
                "healthcheck",
                "--url",
                &format!("{base_url}/readyz"),
                "--timeout-secs",
                "2",
            ])
            .output()
            .expect("run healthcheck");
        if hc.status.success() {
            break;
        }
        assert!(
            Instant::now() < hc_deadline,
            "server did not become ready in time; stderr:\n{}",
            server.dump_stderr()
        );
        std::thread::sleep(Duration::from_millis(100));
    }

    // Grab real setup_token emitted by `xlmage serve` and initialize admin + local storage
    let setup_token = server.wait_for_setup_token(Duration::from_secs(5));
    let client = Client::new();

    let init_resp = client
        .post(format!("{base_url}/api/v1/setup/init"))
        .json(&json!({
            "setup_token": setup_token,
            "admin_username": "admin",
            "admin_email": "admin@example.com",
            "admin_password": "StrongAdminPassword!1",
            "local_storage_root": storage_dir.to_str().unwrap(),
            "public_base_url": base_url,
        }))
        .send()
        .await
        .expect("setup/init");
    assert_eq!(init_resp.status(), StatusCode::CREATED);

    let login_resp = client
        .post(format!("{base_url}/api/v1/auth/login"))
        .json(&json!({
            "username": "admin",
            "password": "StrongAdminPassword!1",
        }))
        .send()
        .await
        .expect("login");
    assert_eq!(login_resp.status(), StatusCode::OK);
    let session_cookie = login_resp
        .headers()
        .get(header::SET_COOKIE)
        .unwrap()
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_string();
    let csrf = login_resp.json::<Value>().await.unwrap()["data"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_string();

    let tok_resp = client
        .post(format!("{base_url}/api/v1/tokens"))
        .header(header::COOKIE, &session_cookie)
        .header("x-csrf-token", &csrf)
        .json(&json!({
            "name": "typora-cli-test",
            "scopes": ["upload", "read", "delete"],
        }))
        .send()
        .await
        .expect("create token");
    assert_eq!(tok_resp.status(), StatusCode::CREATED);
    let api_token = tok_resp.json::<Value>().await.unwrap()["data"]["plaintext_token"]
        .as_str()
        .unwrap()
        .to_string();

    // Prepare 2 distinct valid PNGs with different dimensions to prove exact output order
    let png1_path = dir.path().join("first.png");
    let png2_path = dir.path().join("second.png");
    std::fs::write(&png1_path, make_png(32, 32, 11)).unwrap();
    std::fs::write(&png2_path, make_png(48, 24, 99)).unwrap();

    // Upload 2 PNGs via `xlmage upload` using `--token-env`
    let up_out = Command::new(BIN)
        .args([
            "upload",
            "--endpoint",
            &base_url,
            "--token-env",
            "CUSTOM_XLMAGE_TOKEN",
            "--visibility",
            "public",
        ])
        .arg(&png1_path)
        .arg(&png2_path)
        .env("CUSTOM_XLMAGE_TOKEN", &api_token)
        .env_remove("XLMAGE_TOKEN")
        .output()
        .expect("run upload");

    assert!(
        up_out.status.success(),
        "upload failed: stdout={:?} stderr={}",
        String::from_utf8_lossy(&up_out.stdout),
        String::from_utf8_lossy(&up_out.stderr)
    );
    let stdout = String::from_utf8(up_out.stdout).expect("utf8 stdout");
    assert!(!stdout.contains('\x1b'), "stdout must not contain ANSI escapes: {stdout:?}");
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "stdout must contain exactly 2 lines, got: {stdout:?}");
    for line in &lines {
        assert!(
            line.starts_with(&format!("{base_url}/r/")),
            "URL must start with public_base_url: {line}"
        );
        assert_eq!(line.trim(), *line, "URL line must have no surrounding whitespace");
    }
    assert_ne!(lines[0], lines[1], "two distinct PNGs should return distinct URLs");

    // Verify both URLs serve 200 image/png in the exact input order
    let r1 = client.get(lines[0]).send().await.expect("GET image 1");
    assert_eq!(r1.status(), StatusCode::OK);
    assert_eq!(r1.headers().get(header::CONTENT_TYPE).unwrap(), "image/png");
    let img1 = image::load_from_memory(&r1.bytes().await.unwrap()).expect("decode png1");
    assert_eq!((img1.width(), img1.height()), (32, 32));

    let r2 = client.get(lines[1]).send().await.expect("GET image 2");
    assert_eq!(r2.status(), StatusCode::OK);
    assert_eq!(r2.headers().get(header::CONTENT_TYPE).unwrap(), "image/png");
    let img2 = image::load_from_memory(&r2.bytes().await.unwrap()).expect("decode png2");
    assert_eq!((img2.width(), img2.height()), (48, 24));

    // Verify upload via cli.toml fallback (no --endpoint/--token env) with unreachable DB field ignored
    let cli_cfg_path = dir.path().join("cli.toml");
    std::fs::write(
        &cli_cfg_path,
        format!(
            r#"[cli]
endpoint = "{base_url}"
token = "{api_token}"

[database]
url = "postgres://nonexistent-host-must-never-open:1/nope"
"#
        ),
    )
    .unwrap();
    let cfg_up = Command::new(BIN)
        .args(["upload", "--config"])
        .arg(&cli_cfg_path)
        .args(["--visibility", "private", "--ttl", "3600"])
        .arg(&png1_path)
        .env_remove("XLMAGE_TOKEN")
        .env_remove("XLMAGE_SERVER_URL")
        .output()
        .expect("run upload via cli.toml");
    assert!(
        cfg_up.status.success(),
        "cli.toml upload failed: {}",
        String::from_utf8_lossy(&cfg_up.stderr)
    );
    let priv_url = String::from_utf8(cfg_up.stdout).unwrap();
    let priv_url = priv_url.trim();
    assert!(priv_url.starts_with(&format!("{base_url}/r/")));
    assert_eq!(client.get(priv_url).send().await.unwrap().status(), StatusCode::NOT_FOUND);
    assert_eq!(
        client
            .get(priv_url)
            .header(header::AUTHORIZATION, format!("Bearer {api_token}"))
            .send()
            .await
            .unwrap()
            .status(),
        StatusCode::OK
    );

    // Failure case 1: missing file paired with valid file -> non-zero exit & EMPTY stdout
    let missing_path = dir.path().join("does-not-exist.png");
    let fail_missing = Command::new(BIN)
        .args(["upload", "--endpoint", &base_url, "--token", &api_token])
        .arg(&png1_path)
        .arg(&missing_path)
        .output()
        .expect("run upload missing file");
    assert!(!fail_missing.status.success(), "missing file must exit non-zero");
    assert!(
        fail_missing.stdout.is_empty(),
        "stdout MUST be empty on failure, got: {:?}",
        String::from_utf8_lossy(&fail_missing.stdout)
    );
    assert!(!fail_missing.stderr.is_empty(), "stderr should explain failure");

    // Failure case 2: invalid token (401) -> non-zero exit & EMPTY stdout
    let fail_401 = Command::new(BIN)
        .args(["upload", "--endpoint", &base_url, "--token", "xlm_invalid_token_xyz"])
        .arg(&png1_path)
        .output()
        .expect("run upload invalid token");
    assert!(!fail_401.status.success(), "401 upload must exit non-zero");
    assert!(
        fail_401.stdout.is_empty(),
        "stdout MUST be empty on 401 failure, got: {:?}",
        String::from_utf8_lossy(&fail_401.stdout)
    );
    assert!(!fail_401.stderr.is_empty(), "stderr should explain 401 failure");

    // Graceful shutdown via SIGTERM
    let status = server.shutdown_gracefully();
    assert!(
        status.success(),
        "expected clean graceful shutdown exit 0, got {status:?}; stderr:\n{}",
        server.dump_stderr()
    );
}
