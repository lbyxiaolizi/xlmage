//! `xlmage upload` — standalone HTTP uploader adhering strictly to the Typora stdout contract.
//!
//! Boundary invariant: this module NEVER imports `xlmage-server` or `xlmage-db`, never opens a
//! database connection, never starts an HTTP listener, and writes ONLY one direct URL per line to
//! `stdout` on success (zero logs, zero ANSI codes, zero error text on `stdout`).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use reqwest::header;
use reqwest::multipart::{Form, Part};
use serde_json::Value;
use xlmage_core::security::normalize_public_base_url;
use xlmage_shared::{ImageVisibility, ShortId};

const SERVER_URL_ENV: &str = "XLMAGE_SERVER_URL";
const DEFAULT_UPLOAD_TIMEOUT_SECS: u64 = 120;

#[derive(Debug, Clone)]
pub struct UploadOptions {
    pub endpoint: Option<String>,
    pub token: Option<String>,
    pub token_env: String,
    pub config: Option<PathBuf>,
    pub visibility: Option<ImageVisibility>,
    pub ttl: Option<u64>,
    pub album: Option<String>,
    pub paths: Vec<PathBuf>,
}

#[derive(Debug, Default)]
struct CliFileConfig {
    endpoint: Option<String>,
    token: Option<String>,
}

pub async fn run_upload(opts: UploadOptions) -> Result<(), String> {
    if let Some(ttl) = opts.ttl
        && ttl == 0
    {
        return Err("--ttl must be a positive integer".to_string());
    }
    let album_id = match opts.album.as_deref() {
        Some(raw) => Some(ShortId::parse(raw.trim()).map_err(|e| format!("invalid --album: {e}"))?),
        None => None,
    };

    if opts.paths.is_empty() {
        return Err("at least one file path is required".to_string());
    }
    for path in &opts.paths {
        let meta = fs::metadata(path)
            .map_err(|e| format!("cannot access file '{}': {e}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("path '{}' is not a regular file", path.display()));
        }
    }

    let file_cfg = load_cli_config(opts.config.as_deref())?;

    let endpoint = resolve_endpoint(opts.endpoint.as_deref(), file_cfg.endpoint.as_deref())?;
    let token = resolve_token(
        opts.token.as_deref(),
        &opts.token_env,
        file_cfg.token.as_deref(),
    )?;

    let upload_url = format!("{endpoint}/api/v1/upload");
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(DEFAULT_UPLOAD_TIMEOUT_SECS))
        .build()
        .map_err(|e| format!("failed to build HTTP client: {e}"))?;

    // Collect URLs in input order and emit to stdout only after all uploads succeed,
    // guaranteeing stdout stays completely empty on any failure.
    let mut urls = Vec::with_capacity(opts.paths.len());
    for path in &opts.paths {
        let url = upload_single_file(
            &client,
            &upload_url,
            token.as_deref(),
            path,
            opts.visibility,
            opts.ttl,
            album_id.as_ref(),
        )
        .await?;
        urls.push(url);
    }

    let stdout = io::stdout();
    let mut handle = stdout.lock();
    for url in urls {
        writeln!(handle, "{url}").map_err(|e| format!("failed to write to stdout: {e}"))?;
    }
    handle
        .flush()
        .map_err(|e| format!("failed to flush stdout: {e}"))?;

    Ok(())
}

async fn upload_single_file(
    client: &reqwest::Client,
    upload_url: &str,
    token: Option<&str>,
    path: &Path,
    visibility: Option<ImageVisibility>,
    ttl: Option<u64>,
    album_id: Option<&ShortId>,
) -> Result<String, String> {
    let bytes = tokio::fs::read(path)
        .await
        .map_err(|e| format!("failed to read '{}': {e}", path.display()))?;
    if bytes.is_empty() {
        return Err(format!("file '{}' is empty", path.display()));
    }

    let filename = path
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("image")
        .to_string();

    let mut part = Part::bytes(bytes).file_name(filename);
    if let Some(mime) = hint_mime_from_extension(path) {
        part = part
            .mime_str(mime)
            .map_err(|e| format!("invalid MIME hint '{mime}': {e}"))?;
    }

    let mut form = Form::new().part("file", part);
    if let Some(vis) = visibility {
        form = form.text("visibility", vis.as_str().to_string());
    }
    if let Some(secs) = ttl {
        form = form.text("expires_in_seconds", secs.to_string());
    }
    if let Some(album) = album_id {
        form = form.text("album_id", album.as_str().to_string());
    }

    let mut req = client.post(upload_url).multipart(form);
    if let Some(tok) = token {
        req = req.header(header::AUTHORIZATION, format!("Bearer {tok}"));
    }

    let resp = req
        .send()
        .await
        .map_err(|e| format!("upload failed for '{}': {e}", path.display()))?;

    let status = resp.status();
    let body_text = resp
        .text()
        .await
        .map_err(|e| format!("failed reading response for '{}': {e}", path.display()))?;

    if !status.is_success() {
        let detail = extract_error_detail(&body_text);
        return Err(format!(
            "upload failed for '{}' (HTTP {status}): {detail}",
            path.display()
        ));
    }

    let parsed: Value = serde_json::from_str(&body_text)
        .map_err(|e| format!("invalid JSON response for '{}': {e}", path.display()))?;

    extract_uploaded_url(&parsed)
        .ok_or_else(|| format!("upload response for '{}' missing URL field", path.display()))
}

fn resolve_endpoint(flag: Option<&str>, file_endpoint: Option<&str>) -> Result<String, String> {
    let env_endpoint = std::env::var(SERVER_URL_ENV)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let raw = flag
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .or(env_endpoint)
        .or_else(|| file_endpoint.map(ToString::to_string))
        .ok_or_else(|| {
            format!(
                "missing server endpoint: pass --endpoint, set {SERVER_URL_ENV}, or provide --config"
            )
        })?;

    normalize_public_base_url(&raw).map_err(|e| format!("invalid endpoint URL '{raw}': {e}"))
}

fn resolve_token(
    flag: Option<&str>,
    token_env: &str,
    file_token: Option<&str>,
) -> Result<Option<String>, String> {
    if let Some(tok) = flag {
        let trimmed = tok.trim();
        if trimmed.is_empty() {
            return Err("--token must not be empty".to_string());
        }
        return Ok(Some(trimmed.to_string()));
    }

    let env_name = token_env.trim();
    if !env_name.is_empty()
        && let Ok(val) = std::env::var(env_name)
    {
        let trimmed = val.trim();
        if !trimmed.is_empty() {
            return Ok(Some(trimmed.to_string()));
        }
    }

    Ok(file_token
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string))
}

fn load_cli_config(explicit_path: Option<&Path>) -> Result<CliFileConfig, String> {
    let path = match explicit_path {
        Some(p) => p.to_path_buf(),
        None => {
            let Some(default_path) = default_cli_config_path() else {
                return Ok(CliFileConfig::default());
            };
            if !default_path.exists() {
                return Ok(CliFileConfig::default());
            }
            default_path
        }
    };

    let raw = fs::read_to_string(&path)
        .map_err(|e| format!("failed to read config file '{}': {e}", path.display()))?;
    parse_cli_config_toml(&raw, path.parent())
}

fn default_cli_config_path() -> Option<PathBuf> {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME")
        && !xdg.trim().is_empty()
    {
        return Some(PathBuf::from(xdg.trim()).join("xlmage").join("cli.toml"));
    }
    let home = std::env::var("HOME").ok()?;
    let trimmed = home.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(
        PathBuf::from(trimmed)
            .join(".config")
            .join("xlmage")
            .join("cli.toml"),
    )
}

fn parse_cli_config_toml(raw: &str, base_dir: Option<&Path>) -> Result<CliFileConfig, String> {
    let value: toml::Value =
        toml::from_str(raw).map_err(|e| format!("invalid TOML in config file: {e}"))?;

    let endpoint = lookup_non_empty_str(&value, &["cli", "endpoint"])
        .or_else(|| lookup_non_empty_str(&value, &["cli", "server_url"]))
        .or_else(|| lookup_non_empty_str(&value, &["endpoint"]))
        .or_else(|| lookup_non_empty_str(&value, &["server_url"]))
        .or_else(|| lookup_non_empty_str(&value, &["server", "public_base_url"]));

    let mut token = lookup_non_empty_str(&value, &["cli", "token"])
        .or_else(|| lookup_non_empty_str(&value, &["token"]));

    if token.is_none()
        && let Some(token_file_str) = lookup_non_empty_str(&value, &["cli", "token_file"])
            .or_else(|| lookup_non_empty_str(&value, &["token_file"]))
    {
        let token_path = {
            let p = PathBuf::from(&token_file_str);
            if p.is_relative()
                && let Some(dir) = base_dir
            {
                dir.join(p)
            } else {
                p
            }
        };
        let content = fs::read_to_string(&token_path).map_err(|e| {
            format!(
                "failed to read token_file '{}': {e}",
                token_path.display()
            )
        })?;
        let trimmed = content.trim();
        if !trimmed.is_empty() {
            token = Some(trimmed.to_string());
        }
    }

    Ok(CliFileConfig { endpoint, token })
}

fn lookup_non_empty_str(root: &toml::Value, path: &[&str]) -> Option<String> {
    let mut cur = root;
    for key in path {
        cur = cur.get(*key)?;
    }
    cur.as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn extract_uploaded_url(value: &Value) -> Option<String> {
    value
        .get("data")
        .and_then(|d| d.get("url"))
        .and_then(Value::as_str)
        .or_else(|| value.get("url").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
}

fn extract_error_detail(body: &str) -> String {
    if let Ok(json) = serde_json::from_str::<Value>(body) {
        if let Some(detail) = json.get("detail").and_then(Value::as_str) {
            return detail.to_string();
        }
        if let Some(message) = json.get("message").and_then(Value::as_str) {
            return message.to_string();
        }
        if let Some(title) = json.get("title").and_then(Value::as_str) {
            return title.to_string();
        }
    }
    let trimmed = body.trim();
    if trimmed.is_empty() {
        "empty error response".to_string()
    } else {
        trimmed.chars().take(240).collect()
    }
}

fn hint_mime_from_extension(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    match ext.as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "gif" => Some("image/gif"),
        "webp" => Some("image/webp"),
        "avif" => Some("image/avif"),
        "svg" => Some("image/svg+xml"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_url_supports_envelope_and_flat_payload() {
        let env_json: Value = serde_json::json!({
            "success": true,
            "data": { "url": "https://img.example.com/r/abc123def456" }
        });
        assert_eq!(
            extract_uploaded_url(&env_json).as_deref(),
            Some("https://img.example.com/r/abc123def456")
        );

        let flat_json: Value = serde_json::json!({
            "url": "https://img.example.com/r/xyz789"
        });
        assert_eq!(
            extract_uploaded_url(&flat_json).as_deref(),
            Some("https://img.example.com/r/xyz789")
        );

        assert_eq!(extract_uploaded_url(&serde_json::json!({})), None);
    }

    #[test]
    fn parse_cli_toml_supports_both_cli_and_server_layouts() {
        let cli_toml = r#"
[cli]
endpoint = "https://img.example.com/"
token = "xlm_sample_placeholder"
"#;
        let parsed = parse_cli_config_toml(cli_toml, None).unwrap();
        assert_eq!(parsed.endpoint.as_deref(), Some("https://img.example.com/"));
        assert_eq!(parsed.token.as_deref(), Some("xlm_sample_placeholder"));

        let server_toml = r#"
[server]
public_base_url = "https://cdn.example.com"
"#;
        let parsed_srv = parse_cli_config_toml(server_toml, None).unwrap();
        assert_eq!(parsed_srv.endpoint.as_deref(), Some("https://cdn.example.com"));
        assert_eq!(parsed_srv.token, None);
    }
}
