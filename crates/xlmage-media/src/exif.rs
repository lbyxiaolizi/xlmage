//! EXIF orientation reading (`kamadak-exif 0.6.2`) and pixel normalization.
//!
//! Always call [`apply_orientation`] on decoded pixels **before** stripping EXIF metadata so
//! portrait smartphone images are never rotated 90°/180° after metadata removal.

use std::io::Cursor;

use exif::{In, Reader, Tag};
use image::DynamicImage;

/// Reads the primary EXIF `Orientation` tag (1..=8) from a JPEG/PNG/WebP/TIFF/HEIF container.
///
/// Defaults to `1` (upright / normal) when no EXIF block is present, when the tag is missing,
/// or when the metadata block is malformed.
pub fn read_orientation(bytes: &[u8]) -> u16 {
    let mut cursor = Cursor::new(bytes);
    let Ok(exif) = Reader::new().read_from_container(&mut cursor) else {
        return 1;
    };
    let Some(field) = exif.get_field(Tag::Orientation, In::PRIMARY) else {
        return 1;
    };
    match field.value.get_uint(0) {
        Some(v @ 1..=8) => v as u16,
        _ => 1,
    }
}

/// Applies the TIFF/EXIF `Orientation` transform (values 1..=8) to a decoded image.
pub fn apply_orientation(image: DynamicImage, orientation: u16) -> DynamicImage {
    match orientation {
        2 => image.fliph(),
        3 => image.rotate180(),
        4 => image.flipv(),
        // Transpose: row 0 is visual left, col 0 is visual top -> (x, y) => (y, x).
        5 => image.rotate90().fliph(),
        // Rotate 90° CW: row 0 is visual right, col 0 is visual top.
        6 => image.rotate90(),
        // Transverse: row 0 is visual right, col 0 is visual bottom -> (x, y) => (H-1-y, W-1-x).
        7 => image.rotate90().flipv(),
        // Rotate 270° CW (90° CCW): row 0 is visual left, col 0 is visual bottom.
        8 => image.rotate270(),
        _ => image,
    }
}
