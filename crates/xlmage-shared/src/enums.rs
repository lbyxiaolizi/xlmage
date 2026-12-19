//! Domain enumerations aligned with `migrations/{sqlite,postgres}/0001_mvp_init.sql` CHECK constraints.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::validation::ValidationError;

macro_rules! impl_str_enum {
    ($ty:ident { $($variant:ident => $text:literal),+ $(,)? }) => {
        impl $ty {
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)+
                }
            }
        }

        impl fmt::Display for $ty {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl FromStr for $ty {
            type Err = ValidationError;

            fn from_str(s: &str) -> Result<Self, Self::Err> {
                match s {
                    $($text => Ok(Self::$variant),)+
                    _ => Err(ValidationError::InvalidEnumValue {
                        type_name: stringify!($ty),
                        value: s.to_string(),
                    }),
                }
            }
        }
    };
}

/// Logical image visibility.
///
/// Note: `migrations/*/0001_mvp_init.sql` currently enforces `CHECK (visibility IN ('public', 'private'))`.
/// `Unlisted` is modeled here as reserved for future schema widening; use [`Self::is_mvp_db_supported`]
/// before persisting to MVP tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageVisibility {
    #[default]
    Public,
    Private,
    /// Reserved visibility (accessible only with direct short_id, not listed publicly).
    /// Requires widening the SQL CHECK constraint before DB persistence.
    Unlisted,
}

impl ImageVisibility {
    pub const fn is_mvp_db_supported(self) -> bool {
        matches!(self, Self::Public | Self::Private)
    }
}

impl_str_enum!(ImageVisibility {
    Public => "public",
    Private => "private",
    Unlisted => "unlisted",
});

/// Album visibility matching `albums.visibility` CHECK constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlbumVisibility {
    Public,
    #[default]
    Private,
}

impl_str_enum!(AlbumVisibility {
    Public => "public",
    Private => "private",
});

/// Logical image lifecycle state matching `images.state` CHECK constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ImageState {
    PendingUpload,
    #[default]
    Active,
    Quarantined,
    Deleting,
    Deleted,
    Expired,
}

impl ImageState {
    /// Returns whether the image can transition directly to `deleted` in the MVP delete transaction.
    pub const fn can_delete(self) -> bool {
        matches!(self, Self::Active | Self::Quarantined | Self::Expired)
    }

    pub const fn is_readable(self) -> bool {
        matches!(self, Self::Active)
    }
}

impl_str_enum!(ImageState {
    PendingUpload => "pending_upload",
    Active => "active",
    Quarantined => "quarantined",
    Deleting => "deleting",
    Deleted => "deleted",
    Expired => "expired",
});

/// Physical storage object state matching `storage_objects.state` CHECK constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageObjectState {
    #[default]
    Active,
    Deleting,
    Deleted,
}

impl_str_enum!(StorageObjectState {
    Active => "active",
    Deleting => "deleting",
    Deleted => "deleted",
});

/// Storage driver matching `storage_strategies.driver` CHECK constraint.
///
/// `[V1]` Reserved drivers (not yet enabled in MVP schema/features):
/// `obs`, `uss`, `webdav`, `ftp`, `sftp`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageDriver {
    Local,
    S3,
    R2,
    Oss,
    Cos,
}

impl_str_enum!(StorageDriver {
    Local => "local",
    S3 => "s3",
    R2 => "r2",
    Oss => "oss",
    Cos => "cos",
});

/// Persisted derived variant key matching `image_variants.variant_key` CHECK constraint.
///
/// `[V1]` Reserved variant key: `avif`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VariantKey {
    Thumb,
    Medium,
}

impl_str_enum!(VariantKey {
    Thumb => "thumb",
    Medium => "medium",
});

/// Requested media variant at `/r/:short_id[/:variant]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MediaVariant {
    #[default]
    Orig,
    Thumb,
    Medium,
}

impl MediaVariant {
    pub const fn to_variant_key(self) -> Option<VariantKey> {
        match self {
            Self::Orig => None,
            Self::Thumb => Some(VariantKey::Thumb),
            Self::Medium => Some(VariantKey::Medium),
        }
    }
}

impl_str_enum!(MediaVariant {
    Orig => "orig",
    Thumb => "thumb",
    Medium => "medium",
});

/// Share link target matching `share_links.target_type` CHECK constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShareTargetType {
    Image,
    Album,
}

impl_str_enum!(ShareTargetType {
    Image => "image",
    Album => "album",
});

/// Persistent async job type matching `jobs.job_type` CHECK constraint.
///
/// `[V1]` Reserved job types: `transcode_avif`, `moderate_image`, `fetch_remote_url`, `compute_phash`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobType {
    GenerateVariants,
    DeleteObject,
}

impl_str_enum!(JobType {
    GenerateVariants => "generate_variants",
    DeleteObject => "delete_object",
});

/// Persistent async job state matching `jobs.state` CHECK constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum JobState {
    #[default]
    Queued,
    Running,
    Done,
    Failed,
}

impl_str_enum!(JobState {
    Queued => "queued",
    Running => "running",
    Done => "done",
    Failed => "failed",
});

/// User role matching `users.role` CHECK constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserRole {
    #[default]
    User,
    Admin,
}

impl_str_enum!(UserRole {
    User => "user",
    Admin => "admin",
});

/// User account status matching `users.status` CHECK constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserStatus {
    #[default]
    Active,
    Disabled,
}

impl_str_enum!(UserStatus {
    Active => "active",
    Disabled => "disabled",
});

/// Saved output format matching `role_groups.save_format` CHECK constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SaveFormat {
    #[default]
    Original,
    Webp,
}

impl_str_enum!(SaveFormat {
    Original => "original",
    Webp => "webp",
});

/// API token / permission scope.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Upload,
    Read,
    Delete,
    ManageAlbums,
    ManageShares,
    Admin,
}

impl Permission {
    pub const ALL: [Self; 6] = [
        Self::Upload,
        Self::Read,
        Self::Delete,
        Self::ManageAlbums,
        Self::ManageShares,
        Self::Admin,
    ];

    pub const fn bit(self) -> u32 {
        match self {
            Self::Upload => 1 << 0,
            Self::Read => 1 << 1,
            Self::Delete => 1 << 2,
            Self::ManageAlbums => 1 << 3,
            Self::ManageShares => 1 << 4,
            Self::Admin => 1 << 5,
        }
    }
}

impl_str_enum!(Permission {
    Upload => "upload",
    Read => "read",
    Delete => "delete",
    ManageAlbums => "manage_albums",
    ManageShares => "manage_shares",
    Admin => "admin",
});

/// Compact bitmask representing a set of [`Permission`] scopes.
///
/// Serializes to/from a JSON array of `snake_case` scope strings to match
/// `api_tokens.scopes_json` (e.g. `["upload","read","delete"]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct PermissionSet(u32);

impl PermissionSet {
    pub const EMPTY: Self = Self(0);

    pub const fn from_bits_truncate(bits: u32) -> Self {
        let valid = Permission::Upload.bit()
            | Permission::Read.bit()
            | Permission::Delete.bit()
            | Permission::ManageAlbums.bit()
            | Permission::ManageShares.bit()
            | Permission::Admin.bit();
        Self(bits & valid)
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn from_permissions(perms: impl IntoIterator<Item = Permission>) -> Self {
        let mut set = Self::EMPTY;
        for perm in perms {
            set.insert(perm);
        }
        set
    }

    /// Least-privilege scopes for exported client configs (ShareX / PicGo / uPic).
    pub const fn export_default() -> Self {
        Self(Permission::Upload.bit() | Permission::Read.bit() | Permission::Delete.bit())
    }

    pub fn insert(&mut self, perm: Permission) {
        self.0 |= perm.bit();
    }

    pub fn remove(&mut self, perm: Permission) {
        self.0 &= !perm.bit();
    }

    pub const fn contains(self, perm: Permission) -> bool {
        (self.0 & perm.bit()) != 0
    }

    /// Returns true if the set explicitly holds `perm` or holds `Admin`.
    pub const fn allows(self, perm: Permission) -> bool {
        self.contains(perm) || self.contains(Permission::Admin)
    }

    pub fn to_vec(self) -> Vec<Permission> {
        Permission::ALL
            .into_iter()
            .filter(|perm| self.contains(*perm))
            .collect()
    }

    pub fn to_scope_strings(self) -> Vec<String> {
        self.to_vec()
            .into_iter()
            .map(|p| p.as_str().to_string())
            .collect()
    }

    pub fn try_from_scopes<S: AsRef<str>>(scopes: &[S]) -> Result<Self, ValidationError> {
        let mut set = Self::EMPTY;
        for scope in scopes {
            set.insert(Permission::from_str(scope.as_ref())?);
        }
        Ok(set)
    }
}

impl Serialize for PermissionSet {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_vec().serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for PermissionSet {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let perms = Vec::<Permission>::deserialize(deserializer)?;
        Ok(Self::from_permissions(perms))
    }
}
