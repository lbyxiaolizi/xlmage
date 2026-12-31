//! Public URL builders (strictly derived from `config.server.public_base_url`),
//! shared image read authorization guard (`authorize_image_read`), and DTO mappers.

use std::sync::Arc;

use axum::http::{HeaderValue, header};
use axum::response::Response;
use xlmage_core::security::join_public_url;
use xlmage_core::{
    Album, ApiToken, AuditLog, CoreError, ImageVariant, ImageWithObject, Job, RoleGroup, ShareLink,
    StorageStatsOverview, StorageStrategy, User, now_utc_ms,
};
use xlmage_shared::{
    AlbumDto, ApiTokenDto, AuditLogDto, GroupStrategyBindingDto, ImageDetailDto, ImageLinksDto,
    ImageState, ImageSummaryDto, ImageVariantDto, ImageVisibility, JobDto, MimeStatsDto,
    PublicImageDto, RoleGroupDto, ShareLinkDto, ShortId, StorageStatsOverviewDto,
    StorageStrategyDto, StrategyStatsDto, UserDto, format_timestamp_rfc3339, is_svg_mime,
};

use crate::auth::AuthContext;
use crate::state::{AppState, clone_core_error};

/// Generates gateway URLs strictly from `public_base_url`.
pub fn image_gateway_url(public_base_url: &str, short_id: &str) -> Result<String, CoreError> {
    join_public_url(public_base_url, &format!("/r/{short_id}"))
}

pub fn image_variant_url(
    public_base_url: &str,
    short_id: &str,
    variant: &str,
) -> Result<String, CoreError> {
    join_public_url(public_base_url, &format!("/r/{short_id}/{variant}"))
}

pub fn image_viewer_url(public_base_url: &str, short_id: &str) -> Result<String, CoreError> {
    join_public_url(public_base_url, &format!("/i/{short_id}"))
}

pub fn image_delete_url(public_base_url: &str, delete_token: &str) -> Result<String, CoreError> {
    join_public_url(
        public_base_url,
        &format!("/api/v1/images/by-token/{delete_token}"),
    )
}

pub fn share_url(public_base_url: &str, code: &str) -> Result<String, CoreError> {
    join_public_url(public_base_url, &format!("/s/{code}"))
}

/// Computes the primary display URL from individual image/object fields.
///
/// For `public` images on a strategy with an explicit `public_url_base`, returns that CDN/domain
/// URL; otherwise always returns `public_base_url + /r/:short_id`.
pub fn image_primary_url_parts(
    public_base_url: &str,
    strategy: Option<&StorageStrategy>,
    short_id: &str,
    visibility: ImageVisibility,
    object_key: &str,
) -> Result<String, CoreError> {
    if visibility == ImageVisibility::Public
        && let Some(strat) = strategy
        && let Some(cdn_base) = strat.public_url_base.as_deref()
        && !cdn_base.trim().is_empty()
    {
        let mut url = join_public_url(cdn_base, &format!("/{object_key}"))?;
        if let Some(suffix) = strat.url_query_suffix.as_deref()
            && !suffix.trim().is_empty()
        {
            if suffix.starts_with('?') || suffix.starts_with('&') || suffix.starts_with('!') {
                url.push_str(suffix);
            } else {
                url.push('?');
                url.push_str(suffix);
            }
        }
        return Ok(url);
    }
    image_gateway_url(public_base_url, short_id)
}

/// Computes the primary display URL for an image.
///
/// For `public` images on a strategy with an explicit `public_url_base`, returns that CDN/domain
/// URL; otherwise always returns `public_base_url + /r/:short_id`.
pub fn image_primary_url(
    public_base_url: &str,
    strategy: Option<&StorageStrategy>,
    item: &ImageWithObject,
) -> Result<String, CoreError> {
    image_primary_url_parts(
        public_base_url,
        strategy,
        item.image.short_id.as_str(),
        item.image.visibility,
        &item.object.object_key,
    )
}

pub fn build_image_links(url: &str, filename: &str) -> ImageLinksDto {
    let safe_alt = escape_html_attr(filename);
    let md_alt = filename.replace(['[', ']', '\r', '\n'], "");
    ImageLinksDto {
        url: url.to_string(),
        markdown: format!("![{md_alt}]({url})"),
        html: format!("<img src=\"{}\" alt=\"{safe_alt}\" />", escape_html_attr(url)),
        bbcode: format!("[img]{url}[/img]"),
    }
}

pub fn escape_html_attr(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

/// Shared read-authorization guard reused by `/i/:short_id`, `/r/:short_id[/:variant]`, and `/oembed`.
///
/// Security invariants (`docs/design.md` chapter 9 / `GHSA-63v3-87wv-724j`):
/// - `Expired` images return `CoreError::Expired` (HTTP 410).
/// - `Deleted`, `Quarantined`, or `PendingUpload` return `CoreError::NotFound` (HTTP 404)
///   for non-admins so resource existence is never leaked.
/// - `Private` images are readable ONLY by their owner or an admin; anonymous callers and other
///   users receive `CoreError::NotFound` (HTTP 404) to prevent enumeration!
pub fn authorize_image_read(
    item: &ImageWithObject,
    auth: Option<&AuthContext>,
    now_ms: i64,
) -> Result<(), CoreError> {
    if item.image.state == ImageState::Expired
        || (item.image.state == ImageState::Active
            && item.image.expires_at.is_some_and(|exp| exp <= now_ms))
    {
        return Err(CoreError::Expired("image has expired".to_string()));
    }

    let is_admin = auth.is_some_and(AuthContext::is_admin);
    let is_owner = auth
        .zip(item.image.owner_id)
        .is_some_and(|(a, owner)| a.user.id == owner);

    if item.image.state != ImageState::Active {
        if is_admin && item.image.state == ImageState::Quarantined {
            return Ok(());
        }
        return Err(CoreError::NotFound("image not found".to_string()));
    }

    match item.image.visibility {
        ImageVisibility::Public => Ok(()),
        ImageVisibility::Private | ImageVisibility::Unlisted => {
            if is_admin || is_owner {
                Ok(())
            } else {
                Err(CoreError::NotFound("image not found".to_string()))
            }
        }
    }
}

/// Loads an image + physical object by `short_id`, consulting the public-only `moka` cache first
/// and coalescing concurrent cold misses via `try_get_with`.
///
/// Non-public, expired, deleted, quarantined, and missing rows are never inserted into `public_meta`.
pub async fn load_image_with_object(
    state: &AppState,
    short_id: &str,
) -> Result<Option<ImageWithObject>, CoreError> {
    enum PublicMetaLoadErr {
        NotFound,
        NonPublic(Box<ImageWithObject>),
        Db(CoreError),
    }

    if let Some(cached) = state.caches.public_meta.get(short_id).await {
        let now_ms = now_utc_ms();
        if cached.image.state == ImageState::Active
            && cached.image.visibility == ImageVisibility::Public
            && cached.image.expires_at.is_none_or(|exp| exp > now_ms)
        {
            return Ok(Some(cached));
        }
        state.caches.invalidate_public_meta(short_id).await;
    }

    let repos = &state.repos;
    let result = state
        .caches
        .public_meta
        .try_get_with(short_id.to_string(), async {
            let item = repos
                .images
                .find_with_object_by_short_id(short_id)
                .await
                .map_err(PublicMetaLoadErr::Db)?
                .ok_or(PublicMetaLoadErr::NotFound)?;

            if item.image.state == ImageState::Active
                && item.image.visibility == ImageVisibility::Public
                && item.image.expires_at.is_none_or(|exp| exp > now_utc_ms())
            {
                Ok(item)
            } else {
                Err(PublicMetaLoadErr::NonPublic(Box::new(item)))
            }
        })
        .await;

    match result {
        Ok(item) => Ok(Some(item)),
        Err(arc_err) => match Arc::try_unwrap(arc_err) {
            Ok(PublicMetaLoadErr::NotFound) => Ok(None),
            Ok(PublicMetaLoadErr::NonPublic(item)) => Ok(Some(*item)),
            Ok(PublicMetaLoadErr::Db(err)) => Err(err),
            Err(shared) => match shared.as_ref() {
                PublicMetaLoadErr::NotFound => Ok(None),
                PublicMetaLoadErr::NonPublic(item) => Ok(Some(item.as_ref().clone())),
                PublicMetaLoadErr::Db(err) => Err(clone_core_error(err)),
            },
        },
    }
}

/// Applies strict `Content-Type`, `Cache-Control`, `X-Content-Type-Options`, and SVG sandbox headers.
pub fn apply_media_response_headers(
    resp: &mut Response,
    mime: &str,
    etag: &str,
    is_private_or_share: bool,
    fallback_no_store: bool,
) {
    let headers = resp.headers_mut();
    let content_type = HeaderValue::from_str(mime)
        .unwrap_or_else(|_| HeaderValue::from_static("application/octet-stream"));
    headers.insert(header::CONTENT_TYPE, content_type);
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );

    if let Ok(val) = HeaderValue::from_str(etag) {
        headers.insert(header::ETAG, val);
    }

    if is_private_or_share || fallback_no_store {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-store"),
        );
        if is_private_or_share {
            headers.insert(
                header::VARY,
                HeaderValue::from_static("Cookie, Authorization"),
            );
        }
    } else {
        headers.insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("public, max-age=31536000, immutable"),
        );
    }

    // Security invariant: SVG MUST NEVER render inline on the app origin!
    if is_svg_mime(mime) {
        headers.insert(
            header::CONTENT_DISPOSITION,
            HeaderValue::from_static("attachment"),
        );
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static("sandbox; default-src 'none'"),
        );
    }
}

// ---------------------------------------------------------------------------
// Entity -> Shared DTO mappers
// ---------------------------------------------------------------------------

pub fn to_public_image_dto(
    public_base_url: &str,
    strategy: Option<&StorageStrategy>,
    item: &ImageWithObject,
) -> Result<PublicImageDto, CoreError> {
    let id_str = item.image.short_id.as_str();
    let url = image_primary_url(public_base_url, strategy, item)?;
    let links = build_image_links(&url, &item.image.original_filename);
    Ok(PublicImageDto {
        id: item.image.short_id.clone(),
        filename: item.image.original_filename.clone(),
        mime: item.object.mime.clone(),
        size: item.object.size_bytes.max(0) as u64,
        width: item.object.width.map(|v| v.max(0) as u32),
        height: item.object.height.map(|v| v.max(0) as u32),
        is_animated: item.object.is_animated,
        url,
        viewer_url: image_viewer_url(public_base_url, id_str)?,
        thumbnail_url: image_variant_url(public_base_url, id_str, "thumb")?,
        medium_url: image_variant_url(public_base_url, id_str, "medium")?,
        links,
        created_at: format_timestamp_rfc3339(item.image.created_at),
    })
}

pub fn to_image_summary_dto(
    public_base_url: &str,
    strategy: Option<&StorageStrategy>,
    item: &ImageWithObject,
) -> Result<ImageSummaryDto, CoreError> {
    let id_str = item.image.short_id.as_str();
    Ok(ImageSummaryDto {
        id: item.image.short_id.clone(),
        filename: item.image.original_filename.clone(),
        mime: item.object.mime.clone(),
        size: item.object.size_bytes.max(0) as u64,
        width: item.object.width.map(|v| v.max(0) as u32),
        height: item.object.height.map(|v| v.max(0) as u32),
        is_animated: item.object.is_animated,
        visibility: item.image.visibility,
        state: item.image.state,
        url: image_primary_url(public_base_url, strategy, item)?,
        viewer_url: image_viewer_url(public_base_url, id_str)?,
        thumbnail_url: image_variant_url(public_base_url, id_str, "thumb")?,
        medium_url: image_variant_url(public_base_url, id_str, "medium")?,
        expires_at: item.image.expires_at.map(format_timestamp_rfc3339),
        created_at: format_timestamp_rfc3339(item.image.created_at),
    })
}

pub fn to_image_detail_dto(
    public_base_url: &str,
    strategy: Option<&StorageStrategy>,
    item: &ImageWithObject,
    variants: &[ImageVariant],
    album_ids: Vec<ShortId>,
) -> Result<ImageDetailDto, CoreError> {
    let id_str = item.image.short_id.as_str();
    let url = image_primary_url(public_base_url, strategy, item)?;
    let links = build_image_links(&url, &item.image.original_filename);
    let variant_dtos = variants
        .iter()
        .map(|v| {
            Ok(ImageVariantDto {
                variant_key: v.variant_key,
                mime: v.mime.clone(),
                width: v.width.max(0) as u32,
                height: v.height.max(0) as u32,
                size_bytes: v.size_bytes.max(0) as u64,
                url: image_variant_url(public_base_url, id_str, v.variant_key.as_str())?,
            })
        })
        .collect::<Result<Vec<_>, CoreError>>()?;

    Ok(ImageDetailDto {
        id: item.image.short_id.clone(),
        owner_id: item.image.owner_id,
        strategy_id: item.object.strategy_id,
        filename: item.image.original_filename.clone(),
        mime: item.object.mime.clone(),
        size: item.object.size_bytes.max(0) as u64,
        width: item.object.width.map(|v| v.max(0) as u32),
        height: item.object.height.map(|v| v.max(0) as u32),
        is_animated: item.object.is_animated,
        blake3: item.object.blake3.clone(),
        sha256: item.object.sha256.clone(),
        visibility: item.image.visibility,
        state: item.image.state,
        url,
        viewer_url: image_viewer_url(public_base_url, id_str)?,
        thumbnail_url: image_variant_url(public_base_url, id_str, "thumb")?,
        medium_url: image_variant_url(public_base_url, id_str, "medium")?,
        links,
        variants: variant_dtos,
        album_ids,
        expires_at: item.image.expires_at.map(format_timestamp_rfc3339),
        created_at: format_timestamp_rfc3339(item.image.created_at),
        updated_at: format_timestamp_rfc3339(item.image.updated_at),
    })
}

pub fn to_album_dto(album: &Album, image_count: i64) -> AlbumDto {
    AlbumDto {
        id: album.short_id.clone(),
        owner_id: album.owner_id,
        name: album.name.clone(),
        description: album.description.clone(),
        visibility: album.visibility,
        image_count: image_count.max(0) as u64,
        created_at: format_timestamp_rfc3339(album.created_at),
        updated_at: format_timestamp_rfc3339(album.updated_at),
    }
}

pub fn to_share_link_dto(
    public_base_url: &str,
    link: &ShareLink,
    target_short_id: ShortId,
) -> Result<ShareLinkDto, CoreError> {
    Ok(ShareLinkDto {
        code: link.code.clone(),
        target_type: link.target_type,
        target_short_id,
        share_url: share_url(public_base_url, link.code.as_str())?,
        has_password: link.password_hash.is_some(),
        expires_at: link.expires_at.map(format_timestamp_rfc3339),
        revoked_at: link.revoked_at.map(format_timestamp_rfc3339),
        created_at: format_timestamp_rfc3339(link.created_at),
    })
}

pub fn to_api_token_dto(tok: &ApiToken) -> ApiTokenDto {
    ApiTokenDto {
        id: tok.id,
        name: tok.name.clone(),
        token_prefix: tok.token_prefix.clone(),
        scopes: tok.scopes,
        last_used_at: tok.last_used_at.map(format_timestamp_rfc3339),
        expires_at: tok.expires_at.map(format_timestamp_rfc3339),
        revoked_at: tok.revoked_at.map(format_timestamp_rfc3339),
        created_at: format_timestamp_rfc3339(tok.created_at),
    }
}

pub fn to_user_dto(user: &User) -> UserDto {
    UserDto {
        id: user.id,
        username: user.username.clone(),
        email: user.email.clone(),
        role: user.role,
        group_id: user.group_id,
        status: user.status,
        created_at: format_timestamp_rfc3339(user.created_at),
        updated_at: format_timestamp_rfc3339(user.updated_at),
    }
}

pub fn to_strategy_dto(
    state: &AppState,
    strategy: &StorageStrategy,
) -> Result<StorageStrategyDto, CoreError> {
    let config = state.decrypt_strategy_config(strategy)?;
    Ok(StorageStrategyDto {
        id: strategy.id,
        name: strategy.name.clone(),
        driver: strategy.driver,
        config: config.summary(),
        key_version: strategy.key_version,
        public_url_base: strategy.public_url_base.clone(),
        url_query_suffix: strategy.url_query_suffix.clone(),
        key_template: strategy.key_template.clone(),
        is_enabled: strategy.is_enabled,
        is_default: strategy.is_default,
        created_at: format_timestamp_rfc3339(strategy.created_at),
        updated_at: format_timestamp_rfc3339(strategy.updated_at),
    })
}

pub fn to_role_group_dto(
    group: &RoleGroup,
    bindings: Vec<GroupStrategyBindingDto>,
) -> RoleGroupDto {
    RoleGroupDto {
        id: group.id,
        slug: group.slug.clone(),
        name: group.name.clone(),
        is_guest: group.is_guest,
        is_default_user: group.is_default_user,
        config: group.config(),
        strategies: bindings,
        created_at: format_timestamp_rfc3339(group.created_at),
        updated_at: format_timestamp_rfc3339(group.updated_at),
    }
}

pub fn to_job_dto(job: &Job) -> JobDto {
    JobDto {
        id: job.id,
        job_type: job.job_type,
        payload: job.payload_json.clone(),
        state: job.state,
        attempts: job.attempts,
        max_attempts: job.max_attempts,
        run_after: format_timestamp_rfc3339(job.run_after),
        locked_by: job.locked_by.clone(),
        locked_until: job.locked_until.map(format_timestamp_rfc3339),
        last_error: job.last_error.clone(),
        created_at: format_timestamp_rfc3339(job.created_at),
        updated_at: format_timestamp_rfc3339(job.updated_at),
    }
}

pub fn to_audit_log_dto(entry: &AuditLog) -> AuditLogDto {
    AuditLogDto {
        id: entry.id,
        actor_id: entry.actor_id,
        action: entry.action.clone(),
        target_type: entry.target_type.clone(),
        target_id: entry.target_id.clone(),
        client_ip: entry.client_ip.clone(),
        details: entry.details_json.clone(),
        created_at: format_timestamp_rfc3339(entry.created_at),
    }
}

pub fn to_storage_stats_dto(scope: &str, stats: &StorageStatsOverview) -> StorageStatsOverviewDto {
    let logical_bytes = stats.logical_bytes.max(0) as u64;
    let physical_bytes = stats.physical_bytes.max(0) as u64;
    let dedup_savings_bytes = logical_bytes.saturating_sub(physical_bytes);
    let dedup_ratio_pct = if logical_bytes == 0 {
        0.0
    } else {
        ((dedup_savings_bytes as f64 / logical_bytes as f64) * 10_000.0).round() / 100.0
    };

    StorageStatsOverviewDto {
        scope: scope.to_string(),
        total_images: stats.total_images.max(0) as u64,
        active_images: stats.active_images.max(0) as u64,
        deleted_images: stats.deleted_images.max(0) as u64,
        expired_images: stats.expired_images.max(0) as u64,
        unique_objects: stats.unique_objects.max(0) as u64,
        logical_bytes,
        physical_bytes,
        dedup_savings_bytes,
        dedup_ratio_pct,
        by_strategy: stats
            .by_strategy
            .iter()
            .map(|s| StrategyStatsDto {
                strategy_id: s.strategy_id,
                strategy_name: s.strategy_name.clone(),
                driver: s.driver,
                image_count: s.image_count.max(0) as u64,
                unique_objects: s.unique_objects.max(0) as u64,
                logical_bytes: s.logical_bytes.max(0) as u64,
                physical_bytes: s.physical_bytes.max(0) as u64,
            })
            .collect(),
        by_mime: stats
            .by_mime
            .iter()
            .map(|m| MimeStatsDto {
                mime: m.mime.clone(),
                image_count: m.image_count.max(0) as u64,
                logical_bytes: m.logical_bytes.max(0) as u64,
                physical_bytes: m.physical_bytes.max(0) as u64,
            })
            .collect(),
    }
}
