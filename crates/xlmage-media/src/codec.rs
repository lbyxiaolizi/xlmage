//! Header-validated decoding, Lanczos3 resizing (`fast_image_resize 6.2.0`),
//! and JPEG / PNG / WebP (`zenwebp 0.5.0`) encoding.

use std::borrow::Cow;
use std::io::Cursor;

use fast_image_resize::images::{Image as FirImage, ImageRef as FirImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{
    DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageError, ImageFormat,
    ImageReader, Limits as ImageLimits,
};
use xlmage_core::{CoreError, ImageDimensions, MediaLimits};
use zenwebp::{
    EncodeRequest, LosslessConfig, LossyConfig, PixelLayout, WebPDecoder,
};

/// Decoded raster image along with optional container ICC profile and WebP losslessness hint.
pub struct DecodedImage {
    pub image: DynamicImage,
    pub icc_profile: Option<Vec<u8>>,
    pub was_lossless_webp: bool,
}

/// Converts [`MediaLimits`] into `image::Limits`.
pub fn to_image_limits(limits: &MediaLimits) -> ImageLimits {
    let mut out = ImageLimits::default();
    out.max_image_width = Some(limits.max_dimension);
    out.max_image_height = Some(limits.max_dimension);
    out.max_alloc = Some(limits.max_alloc_bytes);
    out
}

/// Converts [`MediaLimits`] into `zenwebp`'s resource limits.
pub fn to_zenwebp_limits(limits: &MediaLimits) -> zenwebp::decoder::Limits {
    zenwebp::decoder::Limits::none()
        .max_dimensions(limits.max_dimension, limits.max_dimension)
        .max_total_pixels(limits.max_pixels)
        .max_memory(limits.max_alloc_bytes)
}

/// Validates decoded or header-probed dimensions against [`MediaLimits`].
pub fn validate_dimensions(
    width: u32,
    height: u32,
    limits: &MediaLimits,
) -> Result<ImageDimensions, CoreError> {
    if width == 0 || height == 0 {
        return Err(CoreError::InvalidImage(
            "image has zero width or height".to_string(),
        ));
    }
    if width > limits.max_dimension || height > limits.max_dimension {
        return Err(CoreError::ImageLimitExceeded(format!(
            "image dimensions {width}x{height} exceed maximum dimension {}",
            limits.max_dimension
        )));
    }
    let pixels = u64::from(width).saturating_mul(u64::from(height));
    if pixels > limits.max_pixels {
        return Err(CoreError::ImageLimitExceeded(format!(
            "image pixel count {pixels} exceeds maximum {}",
            limits.max_pixels
        )));
    }
    Ok(ImageDimensions { width, height })
}

/// Maps a MIME string detected from magic bytes to `image::ImageFormat`.
pub fn mime_to_image_format(mime: &str) -> Result<ImageFormat, CoreError> {
    match mime {
        "image/jpeg" => Ok(ImageFormat::Jpeg),
        "image/png" => Ok(ImageFormat::Png),
        "image/gif" => Ok(ImageFormat::Gif),
        "image/webp" => Ok(ImageFormat::WebP),
        other => Err(CoreError::InvalidImage(format!(
            "unsupported raster format: {other}"
        ))),
    }
}

/// Reads image dimensions from header bytes only (no full pixel allocation) and enforces `limits`.
pub fn probe_dimensions_with_mime(
    bytes: &[u8],
    mime: &str,
    limits: &MediaLimits,
) -> Result<ImageDimensions, CoreError> {
    if mime == "image/webp" {
        // Fast header-only VP8X dimension guard before invoking the full WebP decoder.
        if bytes.len() >= 30
            && &bytes[0..4] == b"RIFF"
            && &bytes[8..12] == b"WEBP"
            && &bytes[12..16] == b"VP8X"
            && u32::from_le_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]) >= 10
        {
            let w = u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]) + 1;
            let h = u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]) + 1;
            validate_dimensions(w, h, limits)?;
        }

        let decoder = WebPDecoder::build(bytes)
            .map_err(|e| CoreError::InvalidImage(format!("invalid WebP header: {e}")))?;
        let (w, h) = decoder.dimensions();
        return validate_dimensions(w, h, limits);
    }

    let format = mime_to_image_format(mime)?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(to_image_limits(limits));

    let (w, h) = reader.into_dimensions().map_err(map_image_error)?;
    validate_dimensions(w, h, limits)
}

/// Decodes a raster image after header-only dimension validation and with strict decoder limits.
///
/// For animated GIF/APNG/WebP inputs, decodes only the **first frame** (suitable for static
/// thumbnail generation).
pub fn decode_with_limits(
    bytes: &[u8],
    mime: &str,
    limits: &MediaLimits,
) -> Result<DecodedImage, CoreError> {
    // Always validate header dimensions BEFORE allocating full pixel buffers.
    let dims = probe_dimensions_with_mime(bytes, mime, limits)?;

    if mime == "image/webp" {
        return decode_webp_with_limits(bytes, dims, limits);
    }

    let format = mime_to_image_format(mime)?;
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    reader.limits(to_image_limits(limits));

    let mut decoder = reader.into_decoder().map_err(map_image_error)?;
    let (dec_w, dec_h) = decoder.dimensions();
    validate_dimensions(dec_w, dec_h, limits)?;

    let icc_profile = decoder.icc_profile().ok().flatten();
    let image = DynamicImage::from_decoder(decoder).map_err(map_image_error)?;

    Ok(DecodedImage {
        image,
        icc_profile,
        was_lossless_webp: false,
    })
}

/// Safely decodes a WebP image (first frame for animated WebP) via `zenwebp 0.5.0`.
///
/// Returns a safe [`CoreError`] on malformed or oversized inputs.
pub fn decode_webp_with_limits(
    bytes: &[u8],
    dims: ImageDimensions,
    limits: &MediaLimits,
) -> Result<DecodedImage, CoreError> {
    let mut decoder = WebPDecoder::build(bytes)
        .map_err(|e| CoreError::InvalidImage(format!("failed to parse WebP: {e}")))?;

    let (w, h) = decoder.dimensions();
    validate_dimensions(w, h, limits)?;
    if w != dims.width || h != dims.height {
        return Err(CoreError::InvalidImage(
            "WebP header dimensions mismatch".to_string(),
        ));
    }

    decoder.set_limits(to_zenwebp_limits(limits));

    let Some(buf_len) = decoder.output_buffer_size() else {
        return Err(CoreError::ImageLimitExceeded(
            "WebP output buffer size overflow".to_string(),
        ));
    };
    if (buf_len as u64) > limits.max_alloc_bytes {
        return Err(CoreError::ImageLimitExceeded(format!(
            "WebP decoded buffer ({buf_len} bytes) exceeds max_alloc_bytes ({})",
            limits.max_alloc_bytes
        )));
    }

    let has_alpha = decoder.has_alpha();
    let was_lossless_webp = !decoder.is_lossy();
    let icc_profile = decoder.icc_profile().ok().flatten();

    let mut pixels = vec![0u8; buf_len];
    decoder
        .read_image(&mut pixels)
        .map_err(|e| CoreError::InvalidImage(format!("failed to decode WebP pixels: {e}")))?;

    let image = if has_alpha {
        let rgba = image::RgbaImage::from_raw(w, h, pixels).ok_or_else(|| {
            CoreError::InvalidImage("WebP RGBA buffer length mismatch".to_string())
        })?;
        DynamicImage::ImageRgba8(rgba)
    } else {
        let rgb = image::RgbImage::from_raw(w, h, pixels).ok_or_else(|| {
            CoreError::InvalidImage("WebP RGB buffer length mismatch".to_string())
        })?;
        DynamicImage::ImageRgb8(rgb)
    };

    Ok(DecodedImage {
        image,
        icc_profile,
        was_lossless_webp,
    })
}

/// Computes aspect-preserving target dimensions bounded by `max_px` without upscaling.
pub fn fit_within(width: u32, height: u32, max_px: u32) -> (u32, u32) {
    if width == 0 || height == 0 || max_px == 0 {
        return (width.max(1), height.max(1));
    }
    let longest = width.max(height);
    if longest <= max_px {
        return (width, height);
    }

    let scale = f64::from(max_px) / f64::from(longest);
    let dst_w = (f64::from(width) * scale).round().max(1.0) as u32;
    let dst_h = (f64::from(height) * scale).round().max(1.0) as u32;
    (dst_w.min(max_px), dst_h.min(max_px))
}

/// Resizes an image to fit within `max_px` using `fast_image_resize 6.2.0` (`Lanczos3`),
/// moving the source buffer without extra pixel copies when already `Rgb8`/`Rgba8`.
pub fn resize_image(image: DynamicImage, max_px: u32) -> Result<DynamicImage, CoreError> {
    let src_w = image.width();
    let src_h = image.height();
    let (dst_w, dst_h) = fit_within(src_w, src_h, max_px);

    if dst_w == src_w && dst_h == src_h {
        return Ok(image);
    }

    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));
    let mut resizer = Resizer::new();

    if image.color().has_alpha() {
        let src_buf = match image {
            DynamicImage::ImageRgba8(img) => img.into_raw(),
            other => other.into_rgba8().into_raw(),
        };
        let src_img = FirImage::from_vec_u8(src_w, src_h, src_buf, PixelType::U8x4)
            .map_err(|e| CoreError::InvalidImage(format!("resize source buffer error: {e}")))?;
        let mut dst_img = FirImage::new(dst_w, dst_h, PixelType::U8x4);
        resizer
            .resize(&src_img, &mut dst_img, &options)
            .map_err(|e| CoreError::Internal(format!("image resize failed: {e}")))?;
        let rgba = image::RgbaImage::from_raw(dst_w, dst_h, dst_img.into_vec())
            .ok_or_else(|| CoreError::Internal("resized RGBA buffer mismatch".to_string()))?;
        Ok(DynamicImage::ImageRgba8(rgba))
    } else {
        let src_buf = match image {
            DynamicImage::ImageRgb8(img) => img.into_raw(),
            other => other.into_rgb8().into_raw(),
        };
        let src_img = FirImage::from_vec_u8(src_w, src_h, src_buf, PixelType::U8x3)
            .map_err(|e| CoreError::InvalidImage(format!("resize source buffer error: {e}")))?;
        let mut dst_img = FirImage::new(dst_w, dst_h, PixelType::U8x3);
        resizer
            .resize(&src_img, &mut dst_img, &options)
            .map_err(|e| CoreError::Internal(format!("image resize failed: {e}")))?;
        let rgb = image::RgbImage::from_raw(dst_w, dst_h, dst_img.into_vec())
            .ok_or_else(|| CoreError::Internal("resized RGB buffer mismatch".to_string()))?;
        Ok(DynamicImage::ImageRgb8(rgb))
    }
}

/// Zero-copy borrowed resize reusing an existing `Resizer` across cascaded downscale steps.
pub fn resize_image_ref(
    image: &DynamicImage,
    max_px: u32,
    resizer: &mut Resizer,
) -> Result<DynamicImage, CoreError> {
    let src_w = image.width();
    let src_h = image.height();
    let (dst_w, dst_h) = fit_within(src_w, src_h, max_px);

    if dst_w == src_w && dst_h == src_h {
        return Ok(image.clone());
    }

    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(FilterType::Lanczos3));

    if image.color().has_alpha() {
        let rgba = borrow_or_convert_rgba8(image);
        let src_img = FirImageRef::new(src_w, src_h, rgba.as_raw(), PixelType::U8x4)
            .map_err(|e| CoreError::InvalidImage(format!("resize source buffer error: {e}")))?;
        let mut dst_img = FirImage::new(dst_w, dst_h, PixelType::U8x4);
        resizer
            .resize(&src_img, &mut dst_img, &options)
            .map_err(|e| CoreError::Internal(format!("image resize failed: {e}")))?;
        let out = image::RgbaImage::from_raw(dst_w, dst_h, dst_img.into_vec())
            .ok_or_else(|| CoreError::Internal("resized RGBA buffer mismatch".to_string()))?;
        Ok(DynamicImage::ImageRgba8(out))
    } else {
        let rgb = borrow_or_convert_rgb8(image);
        let src_img = FirImageRef::new(src_w, src_h, rgb.as_raw(), PixelType::U8x3)
            .map_err(|e| CoreError::InvalidImage(format!("resize source buffer error: {e}")))?;
        let mut dst_img = FirImage::new(dst_w, dst_h, PixelType::U8x3);
        resizer
            .resize(&src_img, &mut dst_img, &options)
            .map_err(|e| CoreError::Internal(format!("image resize failed: {e}")))?;
        let out = image::RgbImage::from_raw(dst_w, dst_h, dst_img.into_vec())
            .ok_or_else(|| CoreError::Internal("resized RGB buffer mismatch".to_string()))?;
        Ok(DynamicImage::ImageRgb8(out))
    }
}

fn borrow_or_convert_rgb8(image: &DynamicImage) -> Cow<'_, image::RgbImage> {
    match image.as_rgb8() {
        Some(rgb) => Cow::Borrowed(rgb),
        None => Cow::Owned(image.to_rgb8()),
    }
}

fn borrow_or_convert_rgba8(image: &DynamicImage) -> Cow<'_, image::RgbaImage> {
    match image.as_rgba8() {
        Some(rgba) => Cow::Borrowed(rgba),
        None => Cow::Owned(image.to_rgba8()),
    }
}

/// Encodes an image as JPEG (stripping EXIF/IPTC/COM while optionally preserving ICC profile).
pub fn encode_jpeg(
    image: &DynamicImage,
    quality: u8,
    icc_profile: Option<&[u8]>,
) -> Result<Vec<u8>, CoreError> {
    let q = quality.clamp(1, 100);
    let rgb = borrow_or_convert_rgb8(image);
    let approx_cap = (rgb.width() as usize)
        .saturating_mul(rgb.height() as usize)
        .min(2 * 1024 * 1024);
    let mut out = Vec::with_capacity(approx_cap.max(4096));
    let mut encoder = JpegEncoder::new_with_quality(&mut out, q);
    if let Some(icc) = icc_profile
        && let Err(err) = encoder.set_icc_profile(icc.to_vec())
    {
        tracing::warn!(error = %err, "failed to preserve ICC profile while encoding JPEG");
    }
    encoder
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
        .map_err(|e| CoreError::InvalidImage(format!("JPEG encode failed: {e}")))?;
    Ok(out)
}

/// Encodes an image as PNG (stripping EXIF/text metadata while optionally preserving ICC profile).
pub fn encode_png(image: &DynamicImage, icc_profile: Option<&[u8]>) -> Result<Vec<u8>, CoreError> {
    let approx_cap = (image.width() as usize)
        .saturating_mul(image.height() as usize)
        .saturating_mul(2)
        .min(4 * 1024 * 1024);
    let mut out = Vec::with_capacity(approx_cap.max(4096));
    let mut encoder = PngEncoder::new(&mut out);
    if let Some(icc) = icc_profile
        && let Err(err) = encoder.set_icc_profile(icc.to_vec())
    {
        tracing::warn!(error = %err, "failed to preserve ICC profile while encoding PNG");
    }
    if image.color().has_alpha() {
        let rgba = borrow_or_convert_rgba8(image);
        encoder
            .write_image(
                rgba.as_raw(),
                rgba.width(),
                rgba.height(),
                ExtendedColorType::Rgba8,
            )
            .map_err(|e| CoreError::InvalidImage(format!("PNG encode failed: {e}")))?;
    } else {
        let rgb = borrow_or_convert_rgb8(image);
        encoder
            .write_image(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                ExtendedColorType::Rgb8,
            )
            .map_err(|e| CoreError::InvalidImage(format!("PNG encode failed: {e}")))?;
    }
    Ok(out)
}

/// Encodes an image as lossy WebP via `zenwebp 0.5.0` (optionally preserving ICC profile).
pub fn encode_webp_lossy(
    image: &DynamicImage,
    quality: u8,
    icc_profile: Option<&[u8]>,
    limits: &MediaLimits,
) -> Result<Vec<u8>, CoreError> {
    let q = f32::from(quality.clamp(1, 100));
    let config = LossyConfig::new()
        .with_quality(q)
        .with_method(4)
        .with_limits(to_zenwebp_limits(limits));

    if image.color().has_alpha() {
        let rgba = borrow_or_convert_rgba8(image);
        let mut req = EncodeRequest::lossy(
            &config,
            rgba.as_raw(),
            PixelLayout::Rgba8,
            rgba.width(),
            rgba.height(),
        );
        if let Some(icc) = icc_profile {
            req = req.with_icc_profile(icc);
        }
        req.encode()
            .map_err(|e| CoreError::InvalidImage(format!("WebP lossy encode failed: {e}")))
    } else {
        let rgb = borrow_or_convert_rgb8(image);
        let mut req = EncodeRequest::lossy(
            &config,
            rgb.as_raw(),
            PixelLayout::Rgb8,
            rgb.width(),
            rgb.height(),
        );
        if let Some(icc) = icc_profile {
            req = req.with_icc_profile(icc);
        }
        req.encode()
            .map_err(|e| CoreError::InvalidImage(format!("WebP lossy encode failed: {e}")))
    }
}

/// Encodes an image as lossless WebP via `zenwebp 0.5.0` (optionally preserving ICC profile).
pub fn encode_webp_lossless(
    image: &DynamicImage,
    icc_profile: Option<&[u8]>,
    limits: &MediaLimits,
) -> Result<Vec<u8>, CoreError> {
    let config = LosslessConfig::new()
        .with_quality(75.0)
        .with_method(4)
        .with_limits(to_zenwebp_limits(limits));

    if image.color().has_alpha() {
        let rgba = borrow_or_convert_rgba8(image);
        let mut req = EncodeRequest::lossless(
            &config,
            rgba.as_raw(),
            PixelLayout::Rgba8,
            rgba.width(),
            rgba.height(),
        );
        if let Some(icc) = icc_profile {
            req = req.with_icc_profile(icc);
        }
        req.encode()
            .map_err(|e| CoreError::InvalidImage(format!("WebP lossless encode failed: {e}")))
    } else {
        let rgb = borrow_or_convert_rgb8(image);
        let mut req = EncodeRequest::lossless(
            &config,
            rgb.as_raw(),
            PixelLayout::Rgb8,
            rgb.width(),
            rgb.height(),
        );
        if let Some(icc) = icc_profile {
            req = req.with_icc_profile(icc);
        }
        req.encode()
            .map_err(|e| CoreError::InvalidImage(format!("WebP lossless encode failed: {e}")))
    }
}

fn map_image_error(err: ImageError) -> CoreError {
    match err {
        ImageError::Limits(limit_err) => {
            CoreError::ImageLimitExceeded(format!("image limit exceeded: {limit_err}"))
        }
        other => CoreError::InvalidImage(format!("invalid image: {other}")),
    }
}
