//! Default Tokio-safe [`MediaProcessor`] implementation with decode concurrency bounding.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use xlmage_core::{
    CoreError, DetectedMedia, GeneratedVariant, ImageDimensions, MediaLimits, MediaProcessor,
    ProcessImageOptions, ProcessedImage,
};
use xlmage_shared::{SaveFormat, VariantKey};

use crate::codec::{
    decode_with_limits, encode_jpeg, encode_png, encode_webp_lossless, encode_webp_lossy,
    probe_dimensions_with_mime, resize_image,
};
use crate::detect::detect_media;
use crate::exif::{apply_orientation, read_orientation};
use crate::strip::{strip_jpeg_metadata, strip_png_metadata, strip_webp_metadata};

/// Conservative default concurrency cap for CPU/RAM-heavy image decode operations.
pub const DEFAULT_DECODE_CONCURRENCY: usize = 2;

/// Pure-Rust [`MediaProcessor`] guarded by a bounded [`Semaphore`] and `spawn_blocking`.
///
/// Enforces:
/// - Magic-byte MIME sniffing with SVG detection before XML fallback.
/// - Multi-frame animation detection (GIF / APNG / animated WebP); animated images are never
///   flattened during upload normalization.
/// - Header-only dimension checks prior to full pixel allocation.
/// - Strict EXIF orientation ordering: rotate pixels to upright **before** stripping EXIF tags.
/// - Lossless metadata stripping for JPEG (`Orientation == 1`), PNG/APNG, and WebP when
///   `save_format == SaveFormat::Original && strip_exif == true`.
#[derive(Debug, Clone)]
pub struct DefaultMediaProcessor {
    decode_semaphore: Arc<Semaphore>,
    default_limits: MediaLimits,
}

impl Default for DefaultMediaProcessor {
    fn default() -> Self {
        Self::new()
    }
}

impl DefaultMediaProcessor {
    /// Creates a processor with [`DEFAULT_DECODE_CONCURRENCY`] and [`MediaLimits::default`].
    pub fn new() -> Self {
        Self::with_limits(DEFAULT_DECODE_CONCURRENCY, MediaLimits::default())
    }

    /// Creates a processor with a custom decode concurrency cap (clamped to `>= 1`).
    pub fn with_concurrency(max_concurrent_decodes: usize) -> Self {
        Self::with_limits(max_concurrent_decodes, MediaLimits::default())
    }

    /// Creates a processor with custom concurrency and default [`MediaLimits`].
    pub fn with_limits(max_concurrent_decodes: usize, default_limits: MediaLimits) -> Self {
        Self {
            decode_semaphore: Arc::new(Semaphore::new(max_concurrent_decodes.max(1))),
            default_limits,
        }
    }

    /// Returns the processor's default resource limits.
    pub const fn default_limits(&self) -> MediaLimits {
        self.default_limits
    }

    /// Returns the number of currently available decode permits.
    pub fn available_decode_permits(&self) -> usize {
        self.decode_semaphore.available_permits()
    }
}

#[async_trait]
impl MediaProcessor for DefaultMediaProcessor {
    fn detect_media(&self, header: &[u8]) -> Result<DetectedMedia, CoreError> {
        detect_media(header)
    }

    fn probe_dimensions(
        &self,
        bytes: &[u8],
        limits: &MediaLimits,
    ) -> Result<ImageDimensions, CoreError> {
        let detected = detect_media(bytes)?;
        probe_dimensions_with_mime(bytes, &detected.mime, limits)
    }

    async fn process_upload(
        &self,
        input: Bytes,
        opts: ProcessImageOptions,
    ) -> Result<ProcessedImage, CoreError> {
        let permit = self
            .decode_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| {
                CoreError::ServiceUnavailable("media decode semaphore closed".to_string())
            })?;

        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            process_upload_blocking(input, opts)
        })
        .await
        .map_err(|e| CoreError::Internal(format!("media worker task failed: {e}")))?
    }

    async fn generate_variant(
        &self,
        input: Bytes,
        variant: VariantKey,
        max_px: u32,
        quality: u8,
        limits: &MediaLimits,
    ) -> Result<GeneratedVariant, CoreError> {
        if max_px == 0 {
            return Err(CoreError::InvalidRequest(
                "variant max_px must be greater than 0".to_string(),
            ));
        }

        let limits = *limits;
        let permit = self
            .decode_semaphore
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| {
                CoreError::ServiceUnavailable("media decode semaphore closed".to_string())
            })?;

        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            generate_variant_blocking(input, variant, max_px, quality, &limits)
        })
        .await
        .map_err(|e| CoreError::Internal(format!("media variant worker task failed: {e}")))?
    }
}

fn process_upload_blocking(
    input: Bytes,
    opts: ProcessImageOptions,
) -> Result<ProcessedImage, CoreError> {
    let detected = detect_media(&input)?;
    let dims = probe_dimensions_with_mime(&input, &detected.mime, &opts.limits)?;
    let is_animated = opts.is_animated || detected.is_animated;

    // Animated images are NEVER flattened or transcoded to static WebP.
    if is_animated {
        if opts.strip_exif {
            // Strip only metadata chunks losslessly (APNG eXIf/text, WebP EXIF/XMP) so every
            // animation frame stays bit-for-bit intact.
            let stripped = match detected.mime.as_str() {
                "image/png" => Some(strip_png_metadata(&input)?),
                "image/webp" => Some(strip_webp_metadata(&input)?),
                _ => None,
            };
            if let Some((bytes, true)) = stripped {
                return Ok(build_processed_image(
                    Bytes::from(bytes),
                    detected.mime,
                    detected.ext,
                    dims.width,
                    dims.height,
                    true,
                ));
            }
        }

        return Ok(build_processed_image(
            input,
            detected.mime,
            detected.ext,
            dims.width,
            dims.height,
            false,
        ));
    }

    // Static WebP transcoding requested.
    if opts.save_format == SaveFormat::Webp {
        let orientation = read_orientation(&input);
        let decoded = decode_with_limits(&input, &detected.mime, &opts.limits)?;
        let oriented = apply_orientation(decoded.image, orientation);
        let out_w = oriented.width();
        let out_h = oriented.height();
        let icc = decoded.icc_profile.as_deref();
        let encoded = if opts.save_quality >= 100 || decoded.was_lossless_webp {
            encode_webp_lossless(&oriented, icc, &opts.limits)?
        } else {
            encode_webp_lossy(&oriented, opts.save_quality, icc, &opts.limits)?
        };
        return Ok(build_processed_image(
            Bytes::from(encoded),
            "image/webp".to_string(),
            "webp".to_string(),
            out_w,
            out_h,
            true,
        ));
    }

    // SaveFormat::Original with EXIF stripping disabled: pass through verbatim.
    if !opts.strip_exif {
        return Ok(build_processed_image(
            input,
            detected.mime,
            detected.ext,
            dims.width,
            dims.height,
            false,
        ));
    }

    // SaveFormat::Original with strip_exif == true:
    // Read EXIF Orientation BEFORE deciding between lossless strip and oriented re-encode.
    let orientation = read_orientation(&input);
    if orientation == 1 {
        let stripped = match detected.mime.as_str() {
            "image/jpeg" => Some(strip_jpeg_metadata(&input)?),
            "image/png" => Some(strip_png_metadata(&input)?),
            "image/webp" => Some(strip_webp_metadata(&input)?),
            _ => None,
        };
        if let Some((bytes, true)) = stripped {
            return Ok(build_processed_image(
                Bytes::from(bytes),
                detected.mime,
                detected.ext,
                dims.width,
                dims.height,
                true,
            ));
        }
        return Ok(build_processed_image(
            input,
            detected.mime,
            detected.ext,
            dims.width,
            dims.height,
            false,
        ));
    }

    // Orientation != 1: MUST decode and apply orientation BEFORE stripping EXIF.
    // For JPEG/PNG/WebP, re-encode cleanly without EXIF/IPTC/COM while preserving ICC profile.
    match detected.mime.as_str() {
        "image/jpeg" => {
            let decoded = decode_with_limits(&input, &detected.mime, &opts.limits)?;
            let oriented = apply_orientation(decoded.image, orientation);
            let out_w = oriented.width();
            let out_h = oriented.height();
            let encoded = encode_jpeg(
                &oriented,
                opts.save_quality,
                decoded.icc_profile.as_deref(),
            )?;
            Ok(build_processed_image(
                Bytes::from(encoded),
                detected.mime,
                detected.ext,
                out_w,
                out_h,
                true,
            ))
        }
        "image/png" => {
            let decoded = decode_with_limits(&input, &detected.mime, &opts.limits)?;
            let oriented = apply_orientation(decoded.image, orientation);
            let out_w = oriented.width();
            let out_h = oriented.height();
            let encoded = encode_png(&oriented, decoded.icc_profile.as_deref())?;
            Ok(build_processed_image(
                Bytes::from(encoded),
                detected.mime,
                detected.ext,
                out_w,
                out_h,
                true,
            ))
        }
        "image/webp" => {
            let decoded = decode_with_limits(&input, &detected.mime, &opts.limits)?;
            let oriented = apply_orientation(decoded.image, orientation);
            let out_w = oriented.width();
            let out_h = oriented.height();
            let icc = decoded.icc_profile.as_deref();
            let encoded = if decoded.was_lossless_webp {
                encode_webp_lossless(&oriented, icc, &opts.limits)?
            } else {
                encode_webp_lossy(&oriented, opts.save_quality, icc, &opts.limits)?
            };
            Ok(build_processed_image(
                Bytes::from(encoded),
                detected.mime,
                detected.ext,
                out_w,
                out_h,
                true,
            ))
        }
        _ => Ok(build_processed_image(
            input,
            detected.mime,
            detected.ext,
            dims.width,
            dims.height,
            false,
        )),
    }
}

fn generate_variant_blocking(
    input: Bytes,
    variant: VariantKey,
    max_px: u32,
    quality: u8,
    limits: &MediaLimits,
) -> Result<GeneratedVariant, CoreError> {
    let detected = detect_media(&input)?;
    let orientation = read_orientation(&input);
    let decoded = decode_with_limits(&input, &detected.mime, limits)?;
    let oriented = apply_orientation(decoded.image, orientation);
    let resized = resize_image(oriented, max_px)?;
    let width = resized.width();
    let height = resized.height();

    let encoded = encode_webp_lossy(&resized, quality, decoded.icc_profile.as_deref(), limits)?;
    Ok(GeneratedVariant {
        variant_key: variant,
        bytes: Bytes::from(encoded),
        mime: "image/webp".to_string(),
        ext: "webp".to_string(),
        width,
        height,
    })
}

fn build_processed_image(
    bytes: Bytes,
    mime: String,
    ext: String,
    width: u32,
    height: u32,
    modified: bool,
) -> ProcessedImage {
    let blake3 = compute_blake3_hex(&bytes);
    let sha256 = compute_sha256_hex(&bytes);
    ProcessedImage {
        bytes,
        mime,
        ext,
        width,
        height,
        blake3,
        sha256,
        modified,
    }
}

/// Computes lowercase hex `BLAKE3` digest.
pub fn compute_blake3_hex(bytes: &[u8]) -> String {
    blake3::hash(bytes).to_hex().to_string()
}

/// Computes lowercase hex `SHA-256` digest.
pub fn compute_sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}
