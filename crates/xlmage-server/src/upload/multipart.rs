//! HTTP multipart extraction decoupled from upload business rules and storage persistence.

use std::path::Path;
use std::str::FromStr;

use axum::extract::Multipart;
use xlmage_core::CoreError;
use xlmage_shared::{ImageVisibility, ShortId, sanitize_display_filename};

use super::MAX_EXPIRES_IN_SECONDS;
use super::staging::{StagedUpload, stream_field_to_staged};

#[derive(Default)]
pub(super) struct UploadFormFields {
    pub strategy_id: Option<i64>,
    pub album_id: Option<ShortId>,
    pub visibility: Option<ImageVisibility>,
    pub expires_in_seconds: Option<u64>,
}

pub(super) struct ParsedMultipartUpload {
    pub staged: StagedUpload,
    pub form: UploadFormFields,
}

/// Streams a multipart upload request into memory (up to 4 MiB) or a temp file (> 4 MiB)
/// while parsing permitted metadata fields. Cleans up any staged temp file on parse error.
pub(super) async fn parse_upload_multipart(
    temp_dir: &Path,
    mut multipart: Multipart,
    allow_overrides: bool,
    allow_ttl: bool,
    allow_lsky_permission: bool,
    max_bytes: u64,
) -> Result<ParsedMultipartUpload, CoreError> {
    let mut staged: Option<StagedUpload> = None;
    let mut form = UploadFormFields::default();

    let parse_res: Result<(), CoreError> = async {
        loop {
            let field = match multipart.next_field().await {
                Ok(Some(f)) => f,
                Ok(None) => break,
                Err(err) => {
                    let msg = err.body_text();
                    if msg.to_ascii_lowercase().contains("length limit") {
                        return Err(CoreError::FileTooLarge {
                            actual: max_bytes.saturating_add(1),
                            limit: max_bytes,
                        });
                    }
                    return Err(CoreError::InvalidRequest(format!(
                        "invalid multipart payload: {msg}"
                    )));
                }
            };

            let name = field.name().unwrap_or("").to_string();
            match name.as_str() {
                "file" | "image" | "smfile" => {
                    if staged.is_some() {
                        return Err(CoreError::InvalidRequest(
                            "only one file field is permitted".to_string(),
                        ));
                    }
                    let raw_filename = field.file_name().unwrap_or("image").to_string();
                    let safe_filename = sanitize_display_filename(&raw_filename);
                    let s = stream_field_to_staged(temp_dir, field, safe_filename, max_bytes)
                        .await?;
                    staged = Some(s);
                }
                "strategy_id" if allow_overrides => {
                    let txt = field.text().await.unwrap_or_default();
                    let trimmed = txt.trim();
                    if !trimmed.is_empty() {
                        form.strategy_id = Some(trimmed.parse::<i64>().map_err(|_| {
                            CoreError::InvalidStrategy("strategy_id must be an integer".to_string())
                        })?);
                    }
                }
                "album_id" if allow_overrides => {
                    let txt = field.text().await.unwrap_or_default();
                    let trimmed = txt.trim();
                    if !trimmed.is_empty() {
                        form.album_id = Some(ShortId::parse(trimmed).map_err(CoreError::from)?);
                    }
                }
                "visibility" if allow_overrides => {
                    let txt = field.text().await.unwrap_or_default();
                    let trimmed = txt.trim();
                    if !trimmed.is_empty() {
                        form.visibility =
                            Some(ImageVisibility::from_str(trimmed).map_err(CoreError::from)?);
                    }
                }
                "permission" if allow_overrides && allow_lsky_permission => {
                    let txt = field.text().await.unwrap_or_default();
                    match txt.trim() {
                        "1" => form.visibility = Some(ImageVisibility::Public),
                        "0" => form.visibility = Some(ImageVisibility::Private),
                        "" => {}
                        _ => {
                            return Err(CoreError::InvalidRequest(
                                "permission must be '0' (private) or '1' (public)".to_string(),
                            ));
                        }
                    }
                }
                "expires_in_seconds" if allow_ttl => {
                    let txt = field.text().await.unwrap_or_default();
                    let trimmed = txt.trim();
                    if !trimmed.is_empty() {
                        match trimmed.parse::<u64>() {
                            Ok(secs) if secs > 0 && secs <= MAX_EXPIRES_IN_SECONDS => {
                                form.expires_in_seconds = Some(secs);
                            }
                            _ => {
                                return Err(CoreError::InvalidRequest(
                                    "expires_in_seconds must be a positive integer (max 10 years)"
                                        .to_string(),
                                ));
                            }
                        }
                    }
                }
                _ => {
                    // Ignore unknown metadata fields safely without buffering indefinitely.
                }
            }
        }
        Ok(())
    }
    .await;

    if let Err(err) = parse_res {
        if let Some(s) = staged {
            s.cleanup().await;
        }
        return Err(err);
    }

    let Some(staged) = staged else {
        return Err(CoreError::InvalidRequest(
            "missing file field (expected 'file', 'image', or 'smfile')".to_string(),
        ));
    };

    Ok(ParsedMultipartUpload { staged, form })
}
