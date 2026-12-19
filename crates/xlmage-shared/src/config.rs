//! Shared role-group configuration and typed storage driver config schemas.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::enums::{SaveFormat, StorageDriver};
use crate::validation::{ValidationError, is_svg_mime, is_valid_mime};

/// Default MIME allowlist seeded for guest role group `id = 0` in `0001_mvp_init.sql`.
pub const DEFAULT_GUEST_ALLOWED_MIMES: &[&str] =
    &["image/jpeg", "image/png", "image/gif", "image/webp"];

/// Default MIME allowlist seeded for registered user role group `id = 1` in `0001_mvp_init.sql`.
pub const DEFAULT_USER_ALLOWED_MIMES: &[&str] = &[
    "image/jpeg",
    "image/png",
    "image/gif",
    "image/webp",
    "image/avif",
];

/// Role group policy matching the exact MVP columns of `role_groups` in
/// `migrations/{sqlite,postgres}/0001_mvp_init.sql`.
///
/// Zero dead fields: `allowed_mimes` maps directly to `allowed_mimes_json` (JSON array of strings);
/// global thumbnail sizing (`thumb_max_px` / `medium_max_px`) lives in `[media]` `AppConfig`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RoleGroupConfig {
    pub can_upload: bool,
    pub max_file_bytes: i64,
    pub allowed_mimes: Vec<String>,
    pub max_concurrency: i32,
    pub rate_per_minute: i32,
    pub rate_per_hour: i32,
    pub rate_per_day: i32,
    pub strip_exif: bool,
    pub save_format: SaveFormat,
    pub save_quality: u8,
}

impl RoleGroupConfig {
    /// Mirrors the guest group seed (`id = 0`, upload disabled by default) in `0001_mvp_init.sql`.
    pub fn guest_seed() -> Self {
        Self {
            can_upload: false,
            max_file_bytes: 5_242_880, // 5 MiB
            allowed_mimes: DEFAULT_GUEST_ALLOWED_MIMES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            max_concurrency: 1,
            rate_per_minute: 3,
            rate_per_hour: 10,
            rate_per_day: 30,
            strip_exif: true,
            save_format: SaveFormat::Original,
            save_quality: 82,
        }
    }

    /// Mirrors the default registered user group seed (`id = 1`) in `0001_mvp_init.sql`.
    pub fn default_user_seed() -> Self {
        Self {
            can_upload: true,
            max_file_bytes: 20_971_520, // 20 MiB
            allowed_mimes: DEFAULT_USER_ALLOWED_MIMES
                .iter()
                .map(|s| (*s).to_string())
                .collect(),
            max_concurrency: 3,
            rate_per_minute: 20,
            rate_per_hour: 120,
            rate_per_day: 500,
            strip_exif: true,
            save_format: SaveFormat::Original,
            save_quality: 85,
        }
    }

    /// Validates invariants against global body limit and SVG upload policy.
    pub fn validate(
        &self,
        global_max_body_bytes: u64,
        allow_svg_upload: bool,
    ) -> Result<(), ValidationError> {
        if self.max_file_bytes <= 0 {
            return Err(ValidationError::InvalidRoleGroupConfig(
                "max_file_bytes must be positive".to_string(),
            ));
        }
        if (self.max_file_bytes as u64) > global_max_body_bytes {
            return Err(ValidationError::InvalidRoleGroupConfig(format!(
                "max_file_bytes ({}) exceeds global_max_body_bytes ({global_max_body_bytes})",
                self.max_file_bytes
            )));
        }
        if self.max_concurrency < 1 {
            return Err(ValidationError::InvalidRoleGroupConfig(
                "max_concurrency must be >= 1".to_string(),
            ));
        }
        if self.rate_per_minute < 0 || self.rate_per_hour < 0 || self.rate_per_day < 0 {
            return Err(ValidationError::InvalidRoleGroupConfig(
                "rate limits must be non-negative".to_string(),
            ));
        }
        if !(1..=100).contains(&self.save_quality) {
            return Err(ValidationError::InvalidRoleGroupConfig(
                "save_quality must be between 1 and 100".to_string(),
            ));
        }
        if self.allowed_mimes.is_empty() {
            return Err(ValidationError::InvalidRoleGroupConfig(
                "allowed_mimes must not be empty".to_string(),
            ));
        }
        for mime in &self.allowed_mimes {
            if !is_valid_mime(mime) {
                return Err(ValidationError::InvalidMimeType(mime.clone()));
            }
            if is_svg_mime(mime) && !allow_svg_upload {
                return Err(ValidationError::InvalidRoleGroupConfig(
                    "image/svg+xml is disallowed while security.allow_svg_upload is false"
                        .to_string(),
                ));
            }
        }
        Ok(())
    }

    pub fn allows_mime(&self, mime: &str) -> bool {
        let lower = mime.to_ascii_lowercase();
        self.allowed_mimes
            .iter()
            .any(|allowed| allowed.eq_ignore_ascii_case(&lower))
    }
}

impl Default for RoleGroupConfig {
    fn default() -> Self {
        Self::default_user_seed()
    }
}

/// Strongly-typed configuration stored encrypted inside `storage_strategies.config_enc`.
///
/// Custom `Debug` implementations redact secret credentials to prevent accidental log exposure.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "driver", rename_all = "snake_case")]
pub enum StorageDriverConfig {
    Local(LocalStorageConfig),
    S3(S3StorageConfig),
    R2(R2StorageConfig),
    Oss(OssStorageConfig),
    Cos(CosStorageConfig),
}

impl StorageDriverConfig {
    pub const fn driver(&self) -> StorageDriver {
        match self {
            Self::Local(_) => StorageDriver::Local,
            Self::S3(_) => StorageDriver::S3,
            Self::R2(_) => StorageDriver::R2,
            Self::Oss(_) => StorageDriver::Oss,
            Self::Cos(_) => StorageDriver::Cos,
        }
    }

    /// Returns a secret-free summary safe for API responses and audit logs.
    pub fn summary(&self) -> StrategyConfigSummary {
        match self {
            Self::Local(cfg) => StrategyConfigSummary::Local {
                root: cfg.root.clone(),
            },
            Self::S3(cfg) => StrategyConfigSummary::S3 {
                bucket: cfg.bucket.clone(),
                region: cfg.region.clone(),
                endpoint: cfg.endpoint.clone(),
                root: cfg.root.clone(),
                path_style: cfg.path_style,
                has_credentials: !cfg.access_key_id.is_empty() && !cfg.secret_access_key.is_empty(),
            },
            Self::R2(cfg) => StrategyConfigSummary::R2 {
                account_id: cfg.account_id.clone(),
                bucket: cfg.bucket.clone(),
                jurisdiction: cfg.jurisdiction.clone(),
                root: cfg.root.clone(),
                has_credentials: !cfg.access_key_id.is_empty() && !cfg.secret_access_key.is_empty(),
            },
            Self::Oss(cfg) => StrategyConfigSummary::Oss {
                bucket: cfg.bucket.clone(),
                endpoint: cfg.endpoint.clone(),
                root: cfg.root.clone(),
                has_credentials: !cfg.access_key_id.is_empty() && !cfg.access_key_secret.is_empty(),
            },
            Self::Cos(cfg) => StrategyConfigSummary::Cos {
                bucket: cfg.bucket.clone(),
                endpoint: cfg.endpoint.clone(),
                root: cfg.root.clone(),
                has_credentials: !cfg.secret_id.is_empty() && !cfg.secret_key.is_empty(),
            },
        }
    }
}

impl fmt::Debug for StorageDriverConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(c) => f.debug_tuple("Local").field(c).finish(),
            Self::S3(c) => f.debug_tuple("S3").field(c).finish(),
            Self::R2(c) => f.debug_tuple("R2").field(c).finish(),
            Self::Oss(c) => f.debug_tuple("Oss").field(c).finish(),
            Self::Cos(c) => f.debug_tuple("Cos").field(c).finish(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalStorageConfig {
    pub root: String,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct S3StorageConfig {
    pub bucket: String,
    pub region: String,
    pub endpoint: Option<String>,
    pub root: Option<String>,
    pub access_key_id: String,
    pub secret_access_key: String,
    pub session_token: Option<String>,
    #[serde(default)]
    pub path_style: bool,
}

impl fmt::Debug for S3StorageConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("S3StorageConfig")
            .field("bucket", &self.bucket)
            .field("region", &self.region)
            .field("endpoint", &self.endpoint)
            .field("root", &self.root)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"[REDACTED]")
            .field(
                "session_token",
                &self.session_token.as_ref().map(|_| "[REDACTED]"),
            )
            .field("path_style", &self.path_style)
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct R2StorageConfig {
    pub account_id: String,
    pub bucket: String,
    pub jurisdiction: Option<String>,
    pub root: Option<String>,
    pub access_key_id: String,
    pub secret_access_key: String,
}

impl fmt::Debug for R2StorageConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("R2StorageConfig")
            .field("account_id", &self.account_id)
            .field("bucket", &self.bucket)
            .field("jurisdiction", &self.jurisdiction)
            .field("root", &self.root)
            .field("access_key_id", &self.access_key_id)
            .field("secret_access_key", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OssStorageConfig {
    pub bucket: String,
    pub endpoint: String,
    pub root: Option<String>,
    pub access_key_id: String,
    pub access_key_secret: String,
}

impl fmt::Debug for OssStorageConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OssStorageConfig")
            .field("bucket", &self.bucket)
            .field("endpoint", &self.endpoint)
            .field("root", &self.root)
            .field("access_key_id", &self.access_key_id)
            .field("access_key_secret", &"[REDACTED]")
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CosStorageConfig {
    pub bucket: String,
    pub endpoint: String,
    pub root: Option<String>,
    pub secret_id: String,
    pub secret_key: String,
}

impl fmt::Debug for CosStorageConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CosStorageConfig")
            .field("bucket", &self.bucket)
            .field("endpoint", &self.endpoint)
            .field("root", &self.root)
            .field("secret_id", &self.secret_id)
            .field("secret_key", &"[REDACTED]")
            .finish()
    }
}

/// Non-secret summary of a storage strategy returned by admin read endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "driver", rename_all = "snake_case")]
pub enum StrategyConfigSummary {
    Local {
        root: String,
    },
    S3 {
        bucket: String,
        region: String,
        endpoint: Option<String>,
        root: Option<String>,
        path_style: bool,
        has_credentials: bool,
    },
    R2 {
        account_id: String,
        bucket: String,
        jurisdiction: Option<String>,
        root: Option<String>,
        has_credentials: bool,
    },
    Oss {
        bucket: String,
        endpoint: String,
        root: Option<String>,
        has_credentials: bool,
    },
    Cos {
        bucket: String,
        endpoint: String,
        root: Option<String>,
        has_credentials: bool,
    },
}
