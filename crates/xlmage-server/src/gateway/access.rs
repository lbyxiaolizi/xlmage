//! Access policy types, typed [`MediaRequest`], and gateway read-authorization resolution.

use axum::http::HeaderMap;
use xlmage_core::{CoreError, ImageWithObject};
use xlmage_shared::{ImageState, ImageVisibility, MediaVariant, ShortId};

use crate::auth::resolve_optional_auth;
use crate::metrics::{CacheMetric, global as metrics_global};
use crate::state::AppState;
use crate::urls::{authorize_image_read, load_image_with_object};

/// Authorization/caching classification for a media delivery request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AccessMode {
    Public,
    Private,
    Share,
}

impl AccessMode {
    pub const fn from_visibility(visibility: ImageVisibility) -> Self {
        match visibility {
            ImageVisibility::Public => Self::Public,
            ImageVisibility::Private | ImageVisibility::Unlisted => Self::Private,
        }
    }

    /// Whether responses may use public immutable caching, `304 Not Modified`, and RAM caching.
    pub const fn cacheable(self) -> bool {
        matches!(self, Self::Public)
    }

    /// Whether native backend presigned GET redirects are permitted for this access mode.
    pub const fn allow_presign(self) -> bool {
        matches!(self, Self::Public)
    }

    /// Whether the request is private or share-scoped (`private, no-store` + `Vary`).
    pub const fn is_private_or_share(self) -> bool {
        !matches!(self, Self::Public)
    }
}

/// Transport policy deciding whether the gateway may redirect to a native presigned GET URL.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeliveryMode {
    Proxy,
    AllowPresign,
}

impl DeliveryMode {
    pub const fn allow_presign(self) -> bool {
        matches!(self, Self::AllowPresign)
    }
}

/// Typed request descriptor for streaming an image or one of its variants through the gateway.
pub struct MediaRequest<'a> {
    pub state: &'a AppState,
    pub item: &'a ImageWithObject,
    pub variant: MediaVariant,
    pub headers: &'a HeaderMap,
    pub access: AccessMode,
    pub delivery: DeliveryMode,
    pub head_only: bool,
    pub instance: &'a str,
    pub trace_id: &'a str,
}

pub(crate) struct ResolvedMedia {
    pub item: ImageWithObject,
    pub access: AccessMode,
}

/// Resolves image metadata and effective [`AccessMode`], taking the zero-DB/zero-auth fast-path
/// for active, unexpired public images already present in `public_meta`.
pub(crate) async fn resolve_gateway_access(
    state: &AppState,
    short_id: &ShortId,
    headers: &HeaderMap,
    now_ms: i64,
) -> Result<ResolvedMedia, CoreError> {
    let cached_public = state
        .caches
        .public_meta
        .get(short_id.as_str())
        .await
        .filter(|it| {
            it.image.state == ImageState::Active
                && it.image.visibility == ImageVisibility::Public
                && it.image.expires_at.is_none_or(|exp| exp > now_ms)
        });

    if let Some(item) = cached_public {
        metrics_global().record_cache_lookup(CacheMetric::PublicMeta, true);
        return Ok(ResolvedMedia {
            item,
            access: AccessMode::Public,
        });
    }
    metrics_global().record_cache_lookup(CacheMetric::PublicMeta, false);

    // Load metadata first (coalesced via single-flight try_get_with) so cold misses for
    // active public images skip session/token authentication completely.
    let item = load_image_with_object(state, short_id.as_str())
        .await?
        .ok_or_else(|| CoreError::NotFound("image not found".to_string()))?;

    if item.image.state == ImageState::Active
        && item.image.visibility == ImageVisibility::Public
        && item.image.expires_at.is_none_or(|exp| exp > now_ms)
    {
        return Ok(ResolvedMedia {
            item,
            access: AccessMode::Public,
        });
    }

    // Browsers may carry a stale session cookie when viewing a public image in <img>;
    // treat invalid auth on read-gateway as anonymous so public assets stay readable,
    // while private images still fail closed (404).
    let auth = resolve_optional_auth(state, headers)
        .await
        .unwrap_or_default();

    authorize_image_read(&item, auth.as_ref(), now_ms)?;

    let access = AccessMode::from_visibility(item.image.visibility);
    Ok(ResolvedMedia { item, access })
}

#[cfg(test)]
mod tests {
    use super::{AccessMode, DeliveryMode};
    use xlmage_shared::ImageVisibility;

    #[test]
    fn access_and_delivery_modes_encode_security_invariants() {
        assert!(AccessMode::Public.cacheable());
        assert!(AccessMode::Public.allow_presign());
        assert!(!AccessMode::Public.is_private_or_share());

        for mode in [AccessMode::Private, AccessMode::Share] {
            assert!(!mode.cacheable());
            assert!(!mode.allow_presign());
            assert!(mode.is_private_or_share());
        }

        assert_eq!(
            AccessMode::from_visibility(ImageVisibility::Public),
            AccessMode::Public
        );
        assert_eq!(
            AccessMode::from_visibility(ImageVisibility::Private),
            AccessMode::Private
        );
        assert_eq!(
            AccessMode::from_visibility(ImageVisibility::Unlisted),
            AccessMode::Private
        );

        assert!(!DeliveryMode::Proxy.allow_presign());
        assert!(DeliveryMode::AllowPresign.allow_presign());
    }
}
