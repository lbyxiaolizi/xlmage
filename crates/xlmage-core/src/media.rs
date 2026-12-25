//! Media processing trait abstraction implemented by `xlmage-media`.

use async_trait::async_trait;
use bytes::Bytes;
use xlmage_shared::{SaveFormat, VariantKey};

use crate::error::CoreError;

/// Default maximum total decoded pixels (50 MP) to guard against decompression bombs.
pub const DEFAULT_MAX_IMAGE_PIXELS: u64 = 50_000_000;
/// Default maximum single dimension (width or height).
pub const DEFAULT_MAX_IMAGE_DIMENSION: u32 = 16_384;
/// Default per-image decode memory budget (256 MiB).
pub const DEFAULT_MAX_IMAGE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;

/// Magic-byte sniffing result (never trust client-supplied `Content-Type`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DetectedMedia {
    pub mime: String,
    pub ext: String,
    pub is_animated: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageDimensions {
    pub width: u32,
    pub height: u32,
}

/// Resource limits enforced before full pixel decoding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaLimits {
    pub max_pixels: u64,
    pub max_dimension: u32,
    pub max_alloc_bytes: u64,
}

impl Default for MediaLimits {
    fn default() -> Self {
        Self {
            max_pixels: DEFAULT_MAX_IMAGE_PIXELS,
            max_dimension: DEFAULT_MAX_IMAGE_DIMENSION,
            max_alloc_bytes: DEFAULT_MAX_IMAGE_ALLOC_BYTES,
        }
    }
}

/// Options controlling upload normalization (EXIF orientation + strip, optional WebP transcode).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProcessImageOptions {
    pub strip_exif: bool,
    pub save_format: SaveFormat,
    pub save_quality: u8,
    pub is_animated: bool,
    pub limits: MediaLimits,
}

/// Normalized image payload ready for object storage and DB persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessedImage {
    pub bytes: Bytes,
    pub mime: String,
    pub ext: String,
    pub width: u32,
    pub height: u32,
    pub blake3: String,
    pub sha256: String,
    /// True if server-side EXIF stripping or re-encoding changed the original uploaded bytes.
    pub modified: bool,
}

/// Generated derived variant (`thumb` / `medium`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeneratedVariant {
    pub variant_key: VariantKey,
    pub bytes: Bytes,
    pub mime: String,
    pub ext: String,
    pub width: u32,
    pub height: u32,
}

/// Target specification for generating a resized image variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VariantSpec {
    pub variant_key: VariantKey,
    pub max_px: u32,
    pub quality: u8,
}

/// Precomputed content digests from streaming upload ingestion so passthrough paths avoid
/// scanning the payload twice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrecomputedHashes {
    pub blake3: String,
    pub sha256: String,
}

/// Abstraction over image magic sniffing, animation detection, header validation,
/// EXIF orientation normalization + stripping, resizing, and WebP encoding.
#[async_trait]
pub trait MediaProcessor: Send + Sync {
    /// Detects MIME type, canonical extension, and animation flag from leading bytes (up to 64 KiB).
    fn detect_media(&self, header: &[u8]) -> Result<DetectedMedia, CoreError>;

    /// Reads image header dimensions while enforcing `limits` against decompression bombs.
    fn probe_dimensions(&self, bytes: &[u8], limits: &MediaLimits)
        -> Result<ImageDimensions, CoreError>;

    /// Normalizes an uploaded image: must apply EXIF orientation BEFORE stripping privacy tags,
    /// pass animated images through without dropping frames, and recompute hashes if modified.
    async fn process_upload(
        &self,
        input: Bytes,
        opts: ProcessImageOptions,
    ) -> Result<ProcessedImage, CoreError>;

    /// Like `process_upload`, but accepts precomputed digests that are reused whenever
    /// normalization leaves `input` unmodified (`modified == false`).
    async fn process_upload_with_hashes(
        &self,
        input: Bytes,
        opts: ProcessImageOptions,
        precomputed: Option<PrecomputedHashes>,
    ) -> Result<ProcessedImage, CoreError> {
        let _ = precomputed;
        self.process_upload(input, opts).await
    }

    /// Generates a resized derivative (`thumb` / `medium`) respecting `limits` and `max_px`.
    async fn generate_variant(
        &self,
        input: Bytes,
        variant: VariantKey,
        max_px: u32,
        quality: u8,
        limits: &MediaLimits,
    ) -> Result<GeneratedVariant, CoreError>;

    /// Generates multiple resized derivatives from a single source decode (descending `max_px`
    /// cascade by default).
    async fn generate_variants_batch(
        &self,
        input: Bytes,
        specs: Vec<VariantSpec>,
        limits: &MediaLimits,
    ) -> Result<Vec<GeneratedVariant>, CoreError> {
        let mut out = Vec::with_capacity(specs.len());
        for spec in specs {
            out.push(
                self.generate_variant(
                    input.clone(),
                    spec.variant_key,
                    spec.max_px,
                    spec.quality,
                    limits,
                )
                .await?,
            );
        }
        Ok(out)
    }
}
