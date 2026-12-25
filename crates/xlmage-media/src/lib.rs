//! Pure-Rust media sniffing, animation detection, bomb protection, EXIF orientation + lossless
//! stripping, Lanczos3 resizing (`fast_image_resize 6.2.0`), and WebP encoding (`zenwebp 0.5.0`).

pub mod codec;
pub mod detect;
pub mod exif;
pub mod processor;
pub mod strip;

pub use codec::{
    DecodedImage, decode_webp_with_limits, decode_with_limits, encode_jpeg, encode_png,
    encode_webp_lossless, encode_webp_lossy, fit_within, mime_to_image_format,
    probe_dimensions_with_mime, resize_image, resize_image_ref, to_image_limits, to_zenwebp_limits,
    validate_dimensions,
};
pub use detect::{
    detect_animation, detect_media, is_animated_gif, is_animated_png, is_animated_webp,
    is_svg_payload,
};
pub use exif::{apply_orientation, read_orientation};
pub use processor::{
    DEFAULT_DECODE_CONCURRENCY, DefaultMediaProcessor, compute_blake3_hex, compute_sha256_hex,
};
pub use strip::{strip_jpeg_metadata, strip_png_metadata, strip_webp_metadata};
pub use xlmage_core;
pub use xlmage_shared;

/// Pipeline identifier for diagnostics and telemetry.
pub const PIPELINE_NAME: &str = "pure-rust-default";
