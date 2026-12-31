//! Application configuration (`xlmage.toml` + `XLMAGE__*` environment variable overrides).
//!
//! Aligned with `docs/design.md` section 10.1.

use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Serialize};
use xlmage_shared::RoleGroupConfig;
use zeroize::Zeroizing;

use crate::error::CoreError;
use crate::security::crypto::MIN_MASTER_KEY_BYTES;
use crate::security::proxy::{TrustedProxies, normalize_public_base_url};

const ENV_PREFIX: &str = "XLMAGE__";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub security: SecurityConfig,
    pub database: DatabaseConfig,
    pub media: MediaConfig,
    pub cache: CacheConfig,
    pub worker: WorkerConfig,
    pub compat: CompatConfig,
    pub telemetry: TelemetryConfig,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ServerConfig {
    pub bind: String,
    pub public_base_url: String,
    pub trusted_proxies: Vec<String>,
    pub global_max_body_bytes: u64,
    pub request_timeout_secs: u64,
    pub max_in_flight_requests: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            bind: "0.0.0.0:8080".to_string(),
            public_base_url: String::new(),
            trusted_proxies: vec!["127.0.0.1/32".to_string(), "10.0.0.0/8".to_string()],
            global_max_body_bytes: 52_428_800, // 50 MiB
            request_timeout_secs: 60,
            max_in_flight_requests: 1024,
        }
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SecurityConfig {
    /// Base64-encoded master key (>= 32 bytes). Redacted in `Debug`.
    pub master_key: Option<String>,
    /// Path to file containing Base64-encoded master key.
    pub master_key_file: Option<PathBuf>,
    pub allow_registration: bool,
    pub allow_url_fetch: bool,
    pub allow_svg_upload: bool,
    pub secure_cookies: bool,
}

impl Default for SecurityConfig {
    fn default() -> Self {
        Self {
            master_key: None,
            master_key_file: None,
            allow_registration: false,
            allow_url_fetch: false,
            allow_svg_upload: false,
            secure_cookies: true,
        }
    }
}

impl fmt::Debug for SecurityConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecurityConfig")
            .field("master_key", &self.master_key.as_ref().map(|_| "[REDACTED]"))
            .field("master_key_file", &self.master_key_file)
            .field("allow_registration", &self.allow_registration)
            .field("allow_url_fetch", &self.allow_url_fetch)
            .field("allow_svg_upload", &self.allow_svg_upload)
            .field("secure_cookies", &self.secure_cookies)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DatabaseConfig {
    pub url: String,
    pub max_connections: u32,
}

impl Default for DatabaseConfig {
    fn default() -> Self {
        Self {
            url: "sqlite:///data/xlmage.db?mode=rwc".to_string(),
            max_connections: 8,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MediaConfig {
    pub temp_dir: PathBuf,
    pub decode_concurrency: usize,
    pub max_image_pixels: u64,
    pub thumb_max_px: u32,
    pub medium_max_px: u32,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            temp_dir: PathBuf::from("/data/tmp"),
            decode_concurrency: 2,
            max_image_pixels: 50_000_000,
            thumb_max_px: 400,
            medium_max_px: 1_280,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct CacheConfig {
    pub memory_max_bytes: u64,
}

impl Default for CacheConfig {
    fn default() -> Self {
        Self {
            memory_max_bytes: 67_108_864, // 64 MiB
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WorkerConfig {
    pub enabled: bool,
    pub concurrency: usize,
    pub ttl_sweep_interval_secs: u64,
    pub delete_grace_period_secs: u64,
}

const fn default_delete_grace_period_secs() -> u64 {
    3600
}

impl Default for WorkerConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            concurrency: 2,
            ttl_sweep_interval_secs: 60,
            delete_grace_period_secs: default_delete_grace_period_secs(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MountAtRoot {
    #[default]
    None,
    LskyV1,
    SmmsV2,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct CompatConfig {
    pub smms_enabled: bool,
    pub lsky_enabled: bool,
    pub mount_at_root: MountAtRoot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LogFormat {
    #[default]
    Json,
    Pretty,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TelemetryConfig {
    pub log_level: String,
    pub log_format: LogFormat,
    pub metrics_enabled: bool,
    pub metrics_bind: String,
}

impl Default for TelemetryConfig {
    fn default() -> Self {
        Self {
            log_level: "info".to_string(),
            log_format: LogFormat::Json,
            metrics_enabled: false,
            metrics_bind: "127.0.0.1:9090".to_string(),
        }
    }
}

impl AppConfig {
    /// Loads configuration from an optional TOML file and applies `XLMAGE__*` env overrides.
    pub fn load(path: Option<&Path>) -> Result<Self, CoreError> {
        let content = match path {
            Some(p) => Some(fs::read_to_string(p).map_err(|e| {
                CoreError::Config(format!("failed to read config file {}: {e}", p.display()))
            })?),
            None => None,
        };
        Self::load_from_str_and_env(content.as_deref(), std::env::vars())
    }

    /// Parses optional TOML text and applies an explicit iterator of environment variables.
    pub fn load_from_str_and_env(
        toml_str: Option<&str>,
        env_iter: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, CoreError> {
        let mut cfg: Self = match toml_str {
            Some(raw) => toml::from_str(raw)
                .map_err(|e| CoreError::Config(format!("invalid TOML configuration: {e}")))?,
            None => Self::default(),
        };

        for (key, value) in env_iter {
            if let Some(rest) = key.strip_prefix(ENV_PREFIX) {
                cfg.apply_env_override(rest, &value)?;
            }
        }

        if !cfg.server.public_base_url.trim().is_empty() {
            cfg.server.public_base_url = normalize_public_base_url(&cfg.server.public_base_url)?;
        }

        Ok(cfg)
    }

    fn apply_env_override(&mut self, key: &str, value: &str) -> Result<(), CoreError> {
        let normalized = key.to_ascii_uppercase();
        match normalized.as_str() {
            "SERVER__BIND" => self.server.bind = value.to_string(),
            "SERVER__PUBLIC_BASE_URL" => self.server.public_base_url = value.to_string(),
            "SERVER__TRUSTED_PROXIES" => {
                self.server.trusted_proxies = value
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(ToString::to_string)
                    .collect();
            }
            "SERVER__GLOBAL_MAX_BODY_BYTES" => {
                self.server.global_max_body_bytes = parse_env_u64(&normalized, value)?;
            }
            "SERVER__REQUEST_TIMEOUT_SECS" => {
                self.server.request_timeout_secs = parse_env_u64(&normalized, value)?;
            }
            "SERVER__MAX_IN_FLIGHT_REQUESTS" => {
                self.server.max_in_flight_requests = parse_env_usize(&normalized, value)?;
            }
            "SECURITY__MASTER_KEY" => {
                self.security.master_key = if value.trim().is_empty() {
                    None
                } else {
                    Some(value.trim().to_string())
                };
            }
            "SECURITY__MASTER_KEY_FILE" => {
                self.security.master_key_file = if value.trim().is_empty() {
                    None
                } else {
                    Some(PathBuf::from(value.trim()))
                };
            }
            "SECURITY__ALLOW_REGISTRATION" => {
                self.security.allow_registration = parse_env_bool(&normalized, value)?;
            }
            "SECURITY__ALLOW_URL_FETCH" => {
                self.security.allow_url_fetch = parse_env_bool(&normalized, value)?;
            }
            "SECURITY__ALLOW_SVG_UPLOAD" => {
                self.security.allow_svg_upload = parse_env_bool(&normalized, value)?;
            }
            "SECURITY__SECURE_COOKIES" => {
                self.security.secure_cookies = parse_env_bool(&normalized, value)?;
            }
            "DATABASE__URL" => self.database.url = value.to_string(),
            "DATABASE__MAX_CONNECTIONS" => {
                self.database.max_connections = parse_env_u32(&normalized, value)?;
            }
            "MEDIA__TEMP_DIR" => self.media.temp_dir = PathBuf::from(value),
            "MEDIA__DECODE_CONCURRENCY" => {
                self.media.decode_concurrency = parse_env_usize(&normalized, value)?;
            }
            "MEDIA__MAX_IMAGE_PIXELS" => {
                self.media.max_image_pixels = parse_env_u64(&normalized, value)?;
            }
            "MEDIA__THUMB_MAX_PX" => {
                self.media.thumb_max_px = parse_env_u32(&normalized, value)?;
            }
            "MEDIA__MEDIUM_MAX_PX" => {
                self.media.medium_max_px = parse_env_u32(&normalized, value)?;
            }
            "CACHE__MEMORY_MAX_BYTES" => {
                self.cache.memory_max_bytes = parse_env_u64(&normalized, value)?;
            }
            "WORKER__ENABLED" => {
                self.worker.enabled = parse_env_bool(&normalized, value)?;
            }
            "WORKER__CONCURRENCY" => {
                self.worker.concurrency = parse_env_usize(&normalized, value)?;
            }
            "WORKER__TTL_SWEEP_INTERVAL_SECS" => {
                self.worker.ttl_sweep_interval_secs = parse_env_u64(&normalized, value)?;
            }
            "WORKER__DELETE_GRACE_PERIOD_SECS" => {
                self.worker.delete_grace_period_secs = parse_env_u64(&normalized, value)?;
            }
            "COMPAT__SMMS_ENABLED" => {
                self.compat.smms_enabled = parse_env_bool(&normalized, value)?;
            }
            "COMPAT__LSKY_ENABLED" => {
                self.compat.lsky_enabled = parse_env_bool(&normalized, value)?;
            }
            "COMPAT__MOUNT_AT_ROOT" => {
                self.compat.mount_at_root = match value.trim().to_ascii_lowercase().as_str() {
                    "none" | "" => MountAtRoot::None,
                    "lsky-v1" | "lsky_v1" => MountAtRoot::LskyV1,
                    "smms-v2" | "smms_v2" => MountAtRoot::SmmsV2,
                    other => {
                        return Err(CoreError::Config(format!(
                            "invalid {ENV_PREFIX}{normalized}: {other}"
                        )));
                    }
                };
            }
            "TELEMETRY__LOG_LEVEL" => self.telemetry.log_level = value.to_string(),
            "TELEMETRY__LOG_FORMAT" => {
                self.telemetry.log_format = match value.trim().to_ascii_lowercase().as_str() {
                    "json" => LogFormat::Json,
                    "pretty" => LogFormat::Pretty,
                    other => {
                        return Err(CoreError::Config(format!(
                            "invalid {ENV_PREFIX}{normalized}: {other}"
                        )));
                    }
                };
            }
            "TELEMETRY__METRICS_ENABLED" => {
                self.telemetry.metrics_enabled = parse_env_bool(&normalized, value)?;
            }
            "TELEMETRY__METRICS_BIND" => self.telemetry.metrics_bind = value.to_string(),
            _ => {
                // Ignore unknown XLMAGE__* variables (e.g. CLI-only flags like XLMAGE__CONFIG).
            }
        }
        Ok(())
    }

    /// Strongly validates startup configuration invariants.
    pub fn validate(&self, require_master_key: bool) -> Result<(), CoreError> {
        if self.server.bind.trim().is_empty() {
            return Err(CoreError::Config("server.bind must not be empty".to_string()));
        }
        if self.server.public_base_url.trim().is_empty() {
            return Err(CoreError::Config(
                "server.public_base_url must be explicitly configured".to_string(),
            ));
        }
        normalize_public_base_url(&self.server.public_base_url)?;
        TrustedProxies::parse(&self.server.trusted_proxies)?;

        if self.server.global_max_body_bytes == 0 {
            return Err(CoreError::Config(
                "server.global_max_body_bytes must be > 0".to_string(),
            ));
        }
        if self.server.request_timeout_secs == 0 {
            return Err(CoreError::Config(
                "server.request_timeout_secs must be > 0".to_string(),
            ));
        }
        if self.database.max_connections == 0 {
            return Err(CoreError::Config(
                "database.max_connections must be >= 1".to_string(),
            ));
        }
        if !(self.database.url.starts_with("sqlite:")
            || self.database.url.starts_with("postgres://")
            || self.database.url.starts_with("postgresql://"))
        {
            return Err(CoreError::Config(
                "database.url must start with 'sqlite:', 'postgres://', or 'postgresql://'"
                    .to_string(),
            ));
        }
        if self.media.decode_concurrency == 0 {
            return Err(CoreError::Config(
                "media.decode_concurrency must be >= 1".to_string(),
            ));
        }
        if self.media.max_image_pixels == 0 {
            return Err(CoreError::Config(
                "media.max_image_pixels must be > 0".to_string(),
            ));
        }
        if self.media.thumb_max_px == 0 || self.media.medium_max_px < self.media.thumb_max_px {
            return Err(CoreError::Config(
                "media.thumb_max_px must be > 0 and <= media.medium_max_px".to_string(),
            ));
        }
        if self.worker.enabled && self.worker.concurrency == 0 {
            return Err(CoreError::Config(
                "worker.concurrency must be >= 1 when worker.enabled is true".to_string(),
            ));
        }
        if self.worker.enabled && self.worker.ttl_sweep_interval_secs == 0 {
            return Err(CoreError::Config(
                "worker.ttl_sweep_interval_secs must be > 0 when worker.enabled is true"
                    .to_string(),
            ));
        }

        if let Some(ref inline) = self.security.master_key {
            decode_master_key_base64(inline)?;
        }
        if require_master_key
            && self.security.master_key.is_none()
            && self.security.master_key_file.is_none()
        {
            return Err(CoreError::Config(
                "security.master_key or security.master_key_file is required".to_string(),
            ));
        }

        Ok(())
    }

    /// Loads and decodes the configured master key (preferring inline `master_key` over file).
    pub fn resolve_master_key(&self) -> Result<Option<Zeroizing<Vec<u8>>>, CoreError> {
        if let Some(ref inline) = self.security.master_key {
            return Ok(Some(decode_master_key_base64(inline)?));
        }
        if let Some(ref path) = self.security.master_key_file {
            let raw = fs::read_to_string(path).map_err(|e| {
                CoreError::Config(format!(
                    "failed to read master_key_file {}: {e}",
                    path.display()
                ))
            })?;
            return Ok(Some(decode_master_key_base64(&raw)?));
        }
        Ok(None)
    }

    /// Validates a role group's policy against global server limits.
    pub fn validate_role_group_limits(&self, group: &RoleGroupConfig) -> Result<(), CoreError> {
        group
            .validate(
                self.server.global_max_body_bytes,
                self.security.allow_svg_upload,
            )
            .map_err(CoreError::from)
    }
}

/// Decodes a Base64 master key and enforces at least [`MIN_MASTER_KEY_BYTES`] (32) bytes.
pub fn decode_master_key_base64(encoded: &str) -> Result<Zeroizing<Vec<u8>>, CoreError> {
    let trimmed = Zeroizing::new(encoded.trim().to_string());
    let decoded = Zeroizing::new(
        STANDARD
            .decode(trimmed.as_bytes())
            .map_err(|e| CoreError::Config(format!("invalid base64 master key: {e}")))?,
    );
    if decoded.len() < MIN_MASTER_KEY_BYTES {
        return Err(CoreError::Config(format!(
            "master key must decode to at least {MIN_MASTER_KEY_BYTES} bytes, got {}",
            decoded.len()
        )));
    }
    Ok(decoded)
}

fn parse_env_bool(key: &str, value: &str) -> Result<bool, CoreError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" | "on" => Ok(true),
        "false" | "0" | "no" | "off" => Ok(false),
        other => Err(CoreError::Config(format!(
            "invalid boolean for {ENV_PREFIX}{key}: {other}"
        ))),
    }
}

fn parse_env_u64(key: &str, value: &str) -> Result<u64, CoreError> {
    value
        .trim()
        .parse::<u64>()
        .map_err(|e| CoreError::Config(format!("invalid integer for {ENV_PREFIX}{key}: {e}")))
}

fn parse_env_u32(key: &str, value: &str) -> Result<u32, CoreError> {
    value
        .trim()
        .parse::<u32>()
        .map_err(|e| CoreError::Config(format!("invalid integer for {ENV_PREFIX}{key}: {e}")))
}

fn parse_env_usize(key: &str, value: &str) -> Result<usize, CoreError> {
    value
        .trim()
        .parse::<usize>()
        .map_err(|e| CoreError::Config(format!("invalid integer for {ENV_PREFIX}{key}: {e}")))
}
