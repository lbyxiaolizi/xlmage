//! OpenDAL `Operator` construction with strict Cargo feature gating and runtime options.
//!
//! Note on Qiniu Kodo: Apache OpenDAL Issue #2640 has no built-in native `services-kodo`
//! driver in `0.60.0`; Qiniu Kodo is integrated via `storage-s3` (`services-s3`) using
//! its S3-compatible endpoint and `path_style` configuration.

use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::time::Duration;

use opendal::{Execute, Executor, HttpTransporter, OperationContext, Operator, services};
use xlmage_core::CoreError;
use xlmage_shared::{StorageDriver, StorageDriverConfig};

use crate::key::LOCAL_ATOMIC_STAGING_DIR;

/// Default multipart/buffered write chunk size (8 MiB, `docs/design.md` 5.3).
/// Exceeds S3's 5 MiB non-final multipart minimum while fitting the `minimal` RSS budget.
pub const DEFAULT_WRITE_CHUNK_BYTES: usize = 8 * 1024 * 1024;

/// Default concurrent write tasks per stream (2, `docs/design.md` 5.3).
/// Keeps per-stream buffering around 8-16 MiB instead of 32+ MiB.
pub const DEFAULT_WRITE_CONCURRENT: usize = 2;

/// Default timeout for metadata and short storage requests (30s).
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Default timeout for streaming write chunks, close, and abort operations (120s).
pub const DEFAULT_STREAM_TIMEOUT: Duration = Duration::from_secs(120);

/// Default retry count for idempotent transient (`is_temporary()`) storage failures.
pub const DEFAULT_MAX_RETRIES: usize = 2;

/// Default base exponential backoff delay between retries (100ms).
pub const DEFAULT_RETRY_BASE_BACKOFF: Duration = Duration::from_millis(100);

/// Runtime options applied to constructed [`crate::OpenDalBackend`] instances.
#[derive(Clone)]
pub struct BackendOptions {
    pub write_chunk_bytes: usize,
    pub write_concurrent: usize,
    pub request_timeout: Duration,
    pub stream_timeout: Duration,
    pub max_retries: usize,
    pub retry_base_backoff: Duration,
    /// Optional HTTP transport injected into every remote `Operator`.
    ///
    /// Workspace root enables `opendal` with `default-features = false` (no bundled
    /// `http-transport-reqwest`). Callers using S3/R2/OSS/COS must either provide a
    /// transport here, install one globally via [`HttpTransporter::install_default`],
    /// or enable `opendal/http-transport-reqwest` in the binary crate.
    pub http_transport: Option<HttpTransporter>,
}

impl Default for BackendOptions {
    fn default() -> Self {
        Self {
            write_chunk_bytes: DEFAULT_WRITE_CHUNK_BYTES,
            write_concurrent: DEFAULT_WRITE_CONCURRENT,
            request_timeout: DEFAULT_REQUEST_TIMEOUT,
            stream_timeout: DEFAULT_STREAM_TIMEOUT,
            max_retries: DEFAULT_MAX_RETRIES,
            retry_base_backoff: DEFAULT_RETRY_BASE_BACKOFF,
            http_transport: None,
        }
    }
}

impl fmt::Debug for BackendOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("BackendOptions")
            .field("write_chunk_bytes", &self.write_chunk_bytes)
            .field("write_concurrent", &self.write_concurrent)
            .field("request_timeout", &self.request_timeout)
            .field("stream_timeout", &self.stream_timeout)
            .field("max_retries", &self.max_retries)
            .field("retry_base_backoff", &self.retry_base_backoff)
            .field("has_http_transport", &self.http_transport.is_some())
            .finish()
    }
}

/// Lightweight Tokio executor attached per-`Operator` so `concurrent(2)` works even when
/// `opendal/executors-tokio` is not enabled by the workspace root.
#[derive(Debug, Clone, Copy)]
struct TokioExecutor;

impl Execute for TokioExecutor {
    fn execute(&self, f: Pin<Box<dyn Future<Output = ()> + Send + 'static>>) {
        let _handle = tokio::task::spawn(f);
    }

    fn sleep(&self, duration: Duration) -> Option<Pin<Box<dyn Future<Output = ()> + Send + 'static>>> {
        Some(Box::pin(tokio::time::sleep(duration)))
    }
}

/// Builds a configured `opendal::Operator` for `driver` + `config` without issuing network I/O.
pub fn build_operator(
    driver: StorageDriver,
    config: &StorageDriverConfig,
    options: &BackendOptions,
) -> Result<Operator, CoreError> {
    if config.driver() != driver {
        return Err(CoreError::Config(format!(
            "storage driver mismatch: expected '{}', config is '{}'",
            driver.as_str(),
            config.driver().as_str()
        )));
    }

    let op = match config {
        StorageDriverConfig::Local(cfg) => build_local(&cfg.root)?,
        StorageDriverConfig::S3(cfg) => build_s3(cfg)?,
        StorageDriverConfig::R2(cfg) => build_r2(cfg)?,
        StorageDriverConfig::Oss(cfg) => build_oss(cfg)?,
        StorageDriverConfig::Cos(cfg) => build_cos(cfg)?,
    };

    let mut ctx = OperationContext::new().with_executor(Executor::with(TokioExecutor));
    if let Some(transport) = &options.http_transport {
        ctx = ctx.with_http_transport(transport.clone());
    }
    Ok(op.with_context(ctx))
}

/// Ensures `root_dir` and its same-filesystem staging directory exist, are directories,
/// and resolve to canonical paths before constructing `services::Fs`.
fn prepare_local_dirs(raw_root: &str) -> Result<(PathBuf, PathBuf), CoreError> {
    if raw_root.trim().is_empty() {
        return Err(CoreError::Config(
            "local storage root must not be empty".to_string(),
        ));
    }
    if raw_root.chars().any(char::is_control) {
        return Err(CoreError::Config(
            "local storage root contains control characters".to_string(),
        ));
    }

    let root_path = PathBuf::from(raw_root);
    ensure_dir(&root_path, "root")?;
    let canonical_root = std::fs::canonicalize(&root_path).map_err(|e| {
        CoreError::Config(format!(
            "failed to canonicalize local storage root '{}': {e}",
            root_path.display()
        ))
    })?;

    // Same-filesystem staging directory keeps OpenDAL rename/hardlink commits atomic
    // and enables `writer.abort()` cleanup without failing on cross-device mounts.
    let staging_path = canonical_root.join(LOCAL_ATOMIC_STAGING_DIR);
    ensure_dir(&staging_path, "atomic staging")?;
    let canonical_staging = std::fs::canonicalize(&staging_path).map_err(|e| {
        CoreError::Config(format!(
            "failed to canonicalize local atomic staging dir '{}': {e}",
            staging_path.display()
        ))
    })?;

    Ok((canonical_root, canonical_staging))
}

fn ensure_dir(path: &Path, label: &str) -> Result<(), CoreError> {
    if path.exists() {
        let meta = std::fs::metadata(path).map_err(|e| {
            CoreError::Config(format!(
                "failed to stat local storage {label} dir '{}': {e}",
                path.display()
            ))
        })?;
        if !meta.is_dir() {
            return Err(CoreError::Config(format!(
                "local storage {label} path '{}' is not a directory",
                path.display()
            )));
        }
        return Ok(());
    }
    std::fs::create_dir_all(path).map_err(|e| {
        CoreError::Config(format!(
            "failed to create local storage {label} dir '{}': {e}",
            path.display()
        ))
    })
}

fn build_local(raw_root: &str) -> Result<Operator, CoreError> {
    let (canonical_root, canonical_staging) = prepare_local_dirs(raw_root)?;
    let root_str = canonical_root.to_str().ok_or_else(|| {
        CoreError::Config("local storage root path is not valid UTF-8".to_string())
    })?;
    let staging_str = canonical_staging.to_str().ok_or_else(|| {
        CoreError::Config("local atomic staging path is not valid UTF-8".to_string())
    })?;

    let builder = services::Fs::default()
        .root(root_str)
        .atomic_write_dir(staging_str);
    Operator::new(builder).map_err(|e| {
        crate::error::map_builder_error("local", e, &[])
    })
}

#[allow(dead_code)]
fn validate_credential_pair(
    driver: &str,
    key_id: &str,
    secret_key: &str,
    key_id_name: &str,
    secret_name: &str,
) -> Result<bool, CoreError> {
    let has_id = !key_id.trim().is_empty();
    let has_secret = !secret_key.trim().is_empty();
    match (has_id, has_secret) {
        (true, true) => Ok(true),
        (false, false) => Ok(false),
        _ => Err(CoreError::Config(format!(
            "{driver} credentials are incomplete: both '{key_id_name}' and '{secret_name}' must be set together"
        ))),
    }
}

#[allow(dead_code)]
fn require_non_empty(value: &str, driver: &str, field: &str) -> Result<String, CoreError> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Config(format!(
            "{driver} configuration requires non-empty '{field}'"
        )));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(CoreError::Config(format!(
            "{driver} configuration field '{field}' contains control characters"
        )));
    }
    Ok(trimmed.to_string())
}

#[cfg(feature = "storage-s3")]
fn build_s3(cfg: &xlmage_shared::S3StorageConfig) -> Result<Operator, CoreError> {
    use crate::error::map_builder_error;
    use crate::key::{normalize_optional_root, validate_endpoint_url};

    let bucket = require_non_empty(&cfg.bucket, "s3", "bucket")?;
    let region = require_non_empty(&cfg.region, "s3", "region")?;
    let root = normalize_optional_root(cfg.root.as_deref())?;
    let endpoint = match cfg.endpoint.as_deref() {
        Some(ep) => Some(validate_endpoint_url(ep, "s3.endpoint")?),
        None => None,
    };

    let has_creds = validate_credential_pair(
        "s3",
        &cfg.access_key_id,
        &cfg.secret_access_key,
        "access_key_id",
        "secret_access_key",
    )?;
    if cfg.session_token.as_deref().is_some_and(|t| !t.trim().is_empty()) && !has_creds {
        return Err(CoreError::Config(
            "s3 session_token requires both 'access_key_id' and 'secret_access_key'".to_string(),
        ));
    }

    let mut builder = services::S3::default().bucket(&bucket).region(&region);
    if let Some(ep) = endpoint.as_deref() {
        builder = builder.endpoint(ep);
    }
    if let Some(prefix) = root.as_deref() {
        builder = builder.root(prefix);
    }
    // OpenDAL 0.60 defaults to path-style; enable virtual-hosted style only when path_style is false.
    if !cfg.path_style {
        builder = builder.enable_virtual_host_style();
    }
    if has_creds {
        builder = builder
            .access_key_id(cfg.access_key_id.trim())
            .secret_access_key(cfg.secret_access_key.trim())
            .disable_config_load()
            .disable_ec2_metadata();
        if let Some(token) = cfg.session_token.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            builder = builder.session_token(token);
        }
    }

    let mut secrets = vec![cfg.secret_access_key.as_str(), cfg.access_key_id.as_str()];
    if let Some(token) = cfg.session_token.as_deref() {
        secrets.push(token);
    }
    Operator::new(builder).map_err(|e| map_builder_error("s3", e, &secrets))
}

#[cfg(not(feature = "storage-s3"))]
fn build_s3(_cfg: &xlmage_shared::S3StorageConfig) -> Result<Operator, CoreError> {
    Err(CoreError::Config(
        "storage driver 's3' is not compiled in (enable feature 'storage-s3')".to_string(),
    ))
}

#[cfg(feature = "storage-r2")]
fn build_r2(cfg: &xlmage_shared::R2StorageConfig) -> Result<Operator, CoreError> {
    use crate::error::map_builder_error;
    use crate::key::normalize_optional_root;

    let account_id = require_non_empty(&cfg.account_id, "r2", "account_id")?;
    if !account_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(CoreError::Config(
            "r2 configuration field 'account_id' must be ASCII alphanumeric or hyphen".to_string(),
        ));
    }
    let bucket = require_non_empty(&cfg.bucket, "r2", "bucket")?;
    let root = normalize_optional_root(cfg.root.as_deref())?;
    let jurisdiction = match cfg.jurisdiction.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(j @ ("eu" | "fedramp" | "us")) => Some(j),
        Some(_) => {
            return Err(CoreError::Config(
                "r2 configuration field 'jurisdiction' must be one of 'eu', 'fedramp', or 'us'"
                    .to_string(),
            ));
        }
        None => None,
    };

    let has_creds = validate_credential_pair(
        "r2",
        &cfg.access_key_id,
        &cfg.secret_access_key,
        "access_key_id",
        "secret_access_key",
    )?;

    let mut builder = services::R2::default()
        .account_id(&account_id)
        .bucket(&bucket);
    if let Some(j) = jurisdiction {
        builder = builder.jurisdiction(j);
    }
    if let Some(prefix) = root.as_deref() {
        builder = builder.root(prefix);
    }
    if has_creds {
        builder = builder
            .access_key_id(cfg.access_key_id.trim())
            .secret_access_key(cfg.secret_access_key.trim())
            .disable_config_load();
    }

    let secrets = [cfg.secret_access_key.as_str(), cfg.access_key_id.as_str()];
    Operator::new(builder).map_err(|e| map_builder_error("r2", e, &secrets))
}

#[cfg(not(feature = "storage-r2"))]
fn build_r2(_cfg: &xlmage_shared::R2StorageConfig) -> Result<Operator, CoreError> {
    Err(CoreError::Config(
        "storage driver 'r2' is not compiled in (enable feature 'storage-r2')".to_string(),
    ))
}

#[cfg(feature = "storage-oss")]
fn build_oss(cfg: &xlmage_shared::OssStorageConfig) -> Result<Operator, CoreError> {
    use crate::error::map_builder_error;
    use crate::key::{normalize_optional_root, validate_endpoint_url};

    let bucket = require_non_empty(&cfg.bucket, "oss", "bucket")?;
    let endpoint = validate_endpoint_url(&cfg.endpoint, "oss.endpoint")?;
    let root = normalize_optional_root(cfg.root.as_deref())?;
    let has_creds = validate_credential_pair(
        "oss",
        &cfg.access_key_id,
        &cfg.access_key_secret,
        "access_key_id",
        "access_key_secret",
    )?;

    let mut builder = services::Oss::default().bucket(&bucket).endpoint(&endpoint);
    if let Some(prefix) = root.as_deref() {
        builder = builder.root(prefix);
    }
    if has_creds {
        builder = builder
            .access_key_id(cfg.access_key_id.trim())
            .access_key_secret(cfg.access_key_secret.trim())
            .disable_config_load();
    }

    let secrets = [cfg.access_key_secret.as_str(), cfg.access_key_id.as_str()];
    Operator::new(builder).map_err(|e| map_builder_error("oss", e, &secrets))
}

#[cfg(not(feature = "storage-oss"))]
fn build_oss(_cfg: &xlmage_shared::OssStorageConfig) -> Result<Operator, CoreError> {
    Err(CoreError::Config(
        "storage driver 'oss' is not compiled in (enable feature 'storage-oss')".to_string(),
    ))
}

#[cfg(feature = "storage-cos")]
fn build_cos(cfg: &xlmage_shared::CosStorageConfig) -> Result<Operator, CoreError> {
    use crate::error::map_builder_error;
    use crate::key::{normalize_optional_root, validate_endpoint_url};

    let bucket = require_non_empty(&cfg.bucket, "cos", "bucket")?;
    let endpoint = validate_endpoint_url(&cfg.endpoint, "cos.endpoint")?;
    let root = normalize_optional_root(cfg.root.as_deref())?;
    let has_creds = validate_credential_pair(
        "cos",
        &cfg.secret_id,
        &cfg.secret_key,
        "secret_id",
        "secret_key",
    )?;

    let mut builder = services::Cos::default().bucket(&bucket).endpoint(&endpoint);
    if let Some(prefix) = root.as_deref() {
        builder = builder.root(prefix);
    }
    if has_creds {
        builder = builder
            .secret_id(cfg.secret_id.trim())
            .secret_key(cfg.secret_key.trim())
            .disable_config_load();
    }

    let secrets = [cfg.secret_key.as_str(), cfg.secret_id.as_str()];
    Operator::new(builder).map_err(|e| map_builder_error("cos", e, &secrets))
}

#[cfg(not(feature = "storage-cos"))]
fn build_cos(_cfg: &xlmage_shared::CosStorageConfig) -> Result<Operator, CoreError> {
    Err(CoreError::Config(
        "storage driver 'cos' is not compiled in (enable feature 'storage-cos')".to_string(),
    ))
}
