//! Upload API response construction without dummy `StorageObject` wrappers.

use xlmage_core::{CoreError, ImageRecord, StorageStrategy};
use xlmage_shared::{ImageVisibility, UploadDataDto, format_timestamp_rfc3339};

use crate::state::AppState;
use crate::urls::{
    build_image_links, image_delete_url, image_primary_url_parts, image_variant_url,
    image_viewer_url,
};

pub(super) struct UploadResponseParams<'a> {
    pub strategy: &'a StorageStrategy,
    pub image: &'a ImageRecord,
    pub object_key: &'a str,
    pub delete_token: &'a str,
    pub mime: &'a str,
    pub size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub is_animated: bool,
    pub blake3: &'a str,
    pub sha256: &'a str,
    pub deduplicated: bool,
    pub visibility: ImageVisibility,
    pub expires_at: Option<i64>,
}

pub(super) fn build_upload_response(
    state: &AppState,
    params: UploadResponseParams<'_>,
) -> Result<UploadDataDto, CoreError> {
    let base = &state.config.server.public_base_url;
    let strategy_for_url = if params.visibility == ImageVisibility::Public {
        Some(params.strategy)
    } else {
        None
    };
    let url = image_primary_url_parts(
        base,
        strategy_for_url,
        params.image.short_id.as_str(),
        params.visibility,
        params.object_key,
    )?;
    let viewer_url = image_viewer_url(base, params.image.short_id.as_str())?;
    let thumb_url = image_variant_url(base, params.image.short_id.as_str(), "thumb")?;
    let medium_url = image_variant_url(base, params.image.short_id.as_str(), "medium")?;
    let del_url = image_delete_url(base, params.delete_token)?;

    let links = build_image_links(&url, &params.image.original_filename);
    Ok(UploadDataDto {
        id: params.image.short_id.clone(),
        url,
        viewer_url,
        thumbnail_url: thumb_url,
        medium_url,
        deletion_url: Some(del_url),
        delete_hash: Some(params.delete_token.to_string()),
        filename: params.image.original_filename.clone(),
        mime: params.mime.to_string(),
        size: params.size,
        width: params.width,
        height: params.height,
        is_animated: params.is_animated,
        blake3: params.blake3.to_string(),
        sha256: params.sha256.to_string(),
        deduplicated: params.deduplicated,
        visibility: params.visibility,
        expires_at: params.expires_at.map(format_timestamp_rfc3339),
        links,
    })
}
