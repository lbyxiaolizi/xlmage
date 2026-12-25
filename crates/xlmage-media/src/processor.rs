//! Default Tokio-safe [`MediaProcessor`] implementation with decode concurrency bounding.

use std::sync::Arc;

use async_trait::async_trait;
use bytes::Bytes;
use fast_image_resize::Resizer;
use sha2::{Digest, Sha256};
use tokio::sync::Semaphore;
use xlmage_core::{
    CoreError, DetectedMedia, GeneratedVariant, ImageDimensions, MediaLimits, MediaProcessor,
    PrecomputedHashes, ProcessImageOptions, ProcessedImage, VariantSpec,
};
use xlmage_shared::{SaveFormat, VariantKey};

use crate::codec::{
    decode_with_limits, encode_jpeg, encode_png, encode_webp_lossless, encode_webp_lossy,
    probe_dimensions_with_mime, resize_image, resize_image_ref,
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
        self.process_upload_with_hashes(input, opts, None).await
    }

    async fn process_upload_with_hashes(
        &self,
        input: Bytes,
        opts: ProcessImageOptions,
        precomputed: Option<PrecomputedHashes>,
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
            process_upload_blocking(input, opts, precomputed)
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

    async fn generate_variants_batch(
        &self,
        input: Bytes,
        specs: Vec<VariantSpec>,
        limits: &MediaLimits,
    ) -> Result<Vec<GeneratedVariant>, CoreError> {
        if specs.is_empty() {
            return Ok(Vec::new());
        }
        if specs.iter().any(|s| s.max_px == 0) {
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
            generate_variants_batch_blocking(input, specs, &limits)
        })
        .await
        .map_err(|e| CoreError::Internal(format!("media variant batch worker task failed: {e}")))?
    }
}

fn process_upload_blocking(
    input: Bytes,
    opts: ProcessImageOptions,
    precomputed: Option<PrecomputedHashes>,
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
                    None,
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
            precomputed,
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
            None,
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
            precomputed,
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
                None,
            ));
        }
        return Ok(build_processed_image(
            input,
            detected.mime,
            detected.ext,
            dims.width,
            dims.height,
            false,
            precomputed,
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
                None,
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
                None,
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
                None,
            ))
        }
        _ => Ok(build_processed_image(
            input,
            detected.mime,
            detected.ext,
            dims.width,
            dims.height,
            false,
            precomputed,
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

fn generate_variants_batch_blocking(
    input: Bytes,
    mut specs: Vec<VariantSpec>,
    limits: &MediaLimits,
) -> Result<Vec<GeneratedVariant>, CoreError> {
    let detected = detect_media(&input)?;
    let orientation = read_orientation(&input);
    let decoded = decode_with_limits(&input, &detected.mime, limits)?;
    let icc = decoded.icc_profile;
    let mut current = apply_orientation(decoded.image, orientation);

    // Cascade largest target -> smaller targets so `decode_with_limits` runs ONCE and smaller
    // variants (e.g. thumb 400px) downsample from already-shrunk buffers (e.g. medium 1280px).
    specs.sort_by_key(|a| std::cmp::Reverse(a.max_px));

    let mut resizer = Resizer::new();
    let mut out = Vec::with_capacity(specs.len());
    for spec in specs {
        let longest = current.width().max(current.height());
        if spec.max_px < longest {
            current = resize_image_ref(&current, spec.max_px, &mut resizer)?;
        }
        let width = current.width();
        let height = current.height();
        let encoded = encode_webp_lossy(&current, spec.quality, icc.as_deref(), limits)?;
        out.push(GeneratedVariant {
            variant_key: spec.variant_key,
            bytes: Bytes::from(encoded),
            mime: "image/webp".to_string(),
            ext: "webp".to_string(),
            width,
            height,
        });
    }
    Ok(out)
}

fn build_processed_image(
    bytes: Bytes,
    mime: String,
    ext: String,
    width: u32,
    height: u32,
    modified: bool,
    precomputed: Option<PrecomputedHashes>,
) -> ProcessedImage {
    let (blake3, sha256) = match (!modified, precomputed) {
        (true, Some(hashes)) => (hashes.blake3, hashes.sha256),
        _ => (compute_blake3_hex(&bytes), compute_sha256_hex(&bytes)),
    };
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

#[cfg(test)]
mod tests {
    use super::DefaultMediaProcessor;
    use bytes::Bytes;
    use image::codecs::png::PngEncoder;
    use image::{DynamicImage, ExtendedColorType, ImageEncoder, Rgb, RgbImage};
    use xlmage_core::{
        MediaLimits, MediaProcessor, PrecomputedHashes, ProcessImageOptions, VariantSpec,
    };
    use xlmage_shared::{SaveFormat, VariantKey};

    fn make_png(w: u32, h: u32) -> Bytes {
        let mut img = RgbImage::new(w, h);
        for (x, y, p) in img.enumerate_pixels_mut() {
            *p = Rgb([(x % 255) as u8, (y % 255) as u8, ((x + y) % 255) as u8]);
        }
        let dyn_img = DynamicImage::ImageRgb8(img);
        let rgb = dyn_img.as_rgb8().unwrap();
        let mut out = Vec::new();
        PngEncoder::new(&mut out)
            .write_image(rgb.as_raw(), w, h, ExtendedColorType::Rgb8)
            .unwrap();
        Bytes::from(out)
    }

    #[tokio::test]
    async fn generate_variants_batch_cascades_descending_specs() {
        let limits = MediaLimits::default();
        let proc = DefaultMediaProcessor::with_limits(2, limits);
        let png = make_png(1600, 1000);

        let variants = proc
            .generate_variants_batch(
                png,
                vec![
                    VariantSpec {
                        variant_key: VariantKey::Thumb,
                        max_px: 400,
                        quality: 80,
                    },
                    VariantSpec {
                        variant_key: VariantKey::Medium,
                        max_px: 1200,
                        quality: 82,
                    },
                ],
                &limits,
            )
            .await
            .expect("batch generate");

        assert_eq!(variants.len(), 2);
        let medium = variants
            .iter()
            .find(|v| v.variant_key == VariantKey::Medium)
            .unwrap();
        let thumb = variants
            .iter()
            .find(|v| v.variant_key == VariantKey::Thumb)
            .unwrap();
        assert_eq!(medium.mime, "image/webp");
        assert_eq!((medium.width, medium.height), (1200, 750));
        assert_eq!(thumb.mime, "image/webp");
        assert_eq!((thumb.width, thumb.height), (400, 250));
    }

    #[tokio::test]
    async fn process_upload_with_hashes_reuses_precomputed_only_when_unmodified() {
        let limits = MediaLimits::default();
        let proc = DefaultMediaProcessor::with_limits(2, limits);
        let png = make_png(32, 32);

        let res = proc
            .process_upload_with_hashes(
                png,
                ProcessImageOptions {
                    strip_exif: false,
                    save_format: SaveFormat::Original,
                    save_quality: 85,
                    is_animated: false,
                    limits,
                },
                Some(PrecomputedHashes {
                    blake3: "pre-b3".to_string(),
                    sha256: "pre-s256".to_string(),
                }),
            )
            .await
            .unwrap();
        assert!(!res.modified);
        assert_eq!(res.blake3, "pre-b3");
        assert_eq!(res.sha256, "pre-s256");

        let res_webp = proc
            .process_upload_with_hashes(
                make_png(32, 32),
                ProcessImageOptions {
                    strip_exif: true,
                    save_format: SaveFormat::Webp,
                    save_quality: 85,
                    is_animated: false,
                    limits,
                },
                Some(PrecomputedHashes {
                    blake3: "pre-b3".to_string(),
                    sha256: "pre-s256".to_string(),
                }),
            )
            .await
            .unwrap();
        assert!(res_webp.modified);
        assert_ne!(res_webp.blake3, "pre-b3");
        assert_ne!(res_webp.sha256, "pre-s256");
    }
}
