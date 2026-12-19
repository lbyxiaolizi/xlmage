//! Pure-Rust lossless metadata strippers for JPEG, PNG/APNG, and WebP containers.
//!
//! These functions preserve pixel streams and rendering metadata (e.g. ICC profiles, JFIF APP0,
//! Adobe APP14, PNG `sRGB`/`gAMA`/`tRNS`, APNG `acTL`/`fcTL`/`fdAT`, WebP `ANIM`/`ANMF`/`ICCP`)
//! without re-encoding image data.

use xlmage_core::CoreError;

use crate::detect::PNG_SIGNATURE;

/// WebP `VP8X` extended header flag bits (RFC 9649).
const VP8X_FLAG_XMP: u8 = 1 << 2;
const VP8X_FLAG_EXIF: u8 = 1 << 3;

/// Strips `APP1` (`0xFFE1`, EXIF/XMP), `APP13` (`0xFFED`, IPTC/Photoshop), and `COM` (`0xFFFE`)
/// segments from a JPEG stream **without re-encoding DCT scan data**.
///
/// Preserves `APP0` (JFIF), `APP2` (ICC profiles), `APP14` (Adobe color transform), quantization
/// and Huffman tables, `SOF*`, and everything from `SOS` (`0xFFDA`) through `EOI` (`0xFFD9`).
///
/// **Caller invariant**: only invoke this when EXIF `Orientation == 1` (or absent). If a JPEG
/// carries `Orientation != 1`, decode, apply orientation, and re-encode instead so visual
/// rotation is not lost.
///
/// Returns `(bytes, changed)`.
pub fn strip_jpeg_metadata(input: &[u8]) -> Result<(Vec<u8>, bool), CoreError> {
    if input.len() < 4 || input[0] != 0xFF || input[1] != 0xD8 {
        return Err(CoreError::InvalidImage(
            "invalid JPEG header: missing SOI marker".to_string(),
        ));
    }

    let mut out = Vec::with_capacity(input.len());
    out.extend_from_slice(&input[0..2]);

    let mut pos = 2usize;
    let mut changed = false;

    while pos < input.len() {
        // Consume any fill bytes preceding the marker.
        if input[pos] != 0xFF {
            return Err(CoreError::InvalidImage(
                "invalid JPEG structure: expected marker prefix 0xFF".to_string(),
            ));
        }
        let marker_start = pos;
        while pos < input.len() && input[pos] == 0xFF {
            pos += 1;
        }
        if pos >= input.len() {
            return Err(CoreError::InvalidImage(
                "truncated JPEG marker at end of stream".to_string(),
            ));
        }

        let marker = input[pos];
        pos += 1;

        match marker {
            // Stuffed zero byte outside entropy-coded data is invalid.
            0x00 => {
                return Err(CoreError::InvalidImage(
                    "invalid JPEG marker 0xFF00 before SOS".to_string(),
                ));
            }
            // Start of Scan: copy SOS marker and the entire remaining entropy-coded stream verbatim.
            0xDA => {
                out.extend_from_slice(&input[marker_start..]);
                return Ok((out, changed));
            }
            // End of Image (no scan encountered).
            0xD9 => {
                out.extend_from_slice(&input[marker_start..pos]);
                if pos < input.len() {
                    out.extend_from_slice(&input[pos..]);
                }
                return Ok((out, changed));
            }
            // Standalone markers without length field (TEM, SOI, RST0..RST7).
            0x01 | 0xD0..=0xD8 => {
                out.extend_from_slice(&input[marker_start..pos]);
            }
            // Variable-length segment.
            _ => {
                let Some(len_end) = pos.checked_add(2) else {
                    return Err(CoreError::InvalidImage(
                        "JPEG segment offset overflow".to_string(),
                    ));
                };
                if len_end > input.len() {
                    return Err(CoreError::InvalidImage(
                        "truncated JPEG segment length".to_string(),
                    ));
                }
                let seg_len = u16::from_be_bytes([input[pos], input[pos + 1]]) as usize;
                if seg_len < 2 {
                    return Err(CoreError::InvalidImage(
                        "invalid JPEG segment length (< 2)".to_string(),
                    ));
                }
                let Some(seg_end) = pos.checked_add(seg_len) else {
                    return Err(CoreError::InvalidImage(
                        "JPEG segment end overflow".to_string(),
                    ));
                };
                if seg_end > input.len() {
                    return Err(CoreError::InvalidImage(
                        "truncated JPEG segment payload".to_string(),
                    ));
                }

                // Drop APP1 (EXIF/XMP), APP13 (IPTC/Photoshop), and COM (comments).
                // Keep APP0 (JFIF), APP2 (ICC), APP14 (Adobe), tables, and frame headers.
                if matches!(marker, 0xE1 | 0xED | 0xFE) {
                    changed = true;
                } else {
                    out.extend_from_slice(&input[marker_start..seg_end]);
                }
                pos = seg_end;
            }
        }
    }

    Err(CoreError::InvalidImage(
        "truncated JPEG stream: missing SOS/EOI marker".to_string(),
    ))
}

/// Strips `eXIf`, `tEXt`, `iTXt`, and `zTXt` metadata chunks from a PNG or APNG stream without
/// decompressing or modifying `IDAT`, `IHDR`, `PLTE`, `iCCP`, `sRGB`, `gAMA`, `tRNS`, `acTL`,
/// `fcTL`, `fdAT`, or `IEND`.
///
/// **Caller invariant**: for static PNGs with EXIF `Orientation != 1`, decode, orient pixels,
/// and re-encode instead of calling this directly.
///
/// Returns `(bytes, changed)`.
pub fn strip_png_metadata(input: &[u8]) -> Result<(Vec<u8>, bool), CoreError> {
    if input.len() < PNG_SIGNATURE.len() || input[..8] != PNG_SIGNATURE {
        return Err(CoreError::InvalidImage(
            "invalid PNG header signature".to_string(),
        ));
    }

    let mut out = Vec::with_capacity(input.len());
    out.extend_from_slice(&PNG_SIGNATURE);

    let mut pos = PNG_SIGNATURE.len();
    let mut changed = false;
    let mut saw_iend = false;

    while pos < input.len() {
        let Some(header_end) = pos.checked_add(8) else {
            return Err(CoreError::InvalidImage(
                "PNG chunk offset overflow".to_string(),
            ));
        };
        if header_end > input.len() {
            return Err(CoreError::InvalidImage(
                "truncated PNG chunk header".to_string(),
            ));
        }

        let len = u32::from_be_bytes([
            input[pos],
            input[pos + 1],
            input[pos + 2],
            input[pos + 3],
        ]) as usize;
        let chunk_type = &input[pos + 4..pos + 8];
        let Some(chunk_end) = header_end.checked_add(len).and_then(|v| v.checked_add(4)) else {
            return Err(CoreError::InvalidImage(
                "PNG chunk length overflow".to_string(),
            ));
        };
        if chunk_end > input.len() {
            return Err(CoreError::InvalidImage(
                "truncated PNG chunk payload".to_string(),
            ));
        }

        if matches!(chunk_type, b"eXIf" | b"tEXt" | b"iTXt" | b"zTXt") {
            changed = true;
        } else {
            out.extend_from_slice(&input[pos..chunk_end]);
        }

        pos = chunk_end;
        if chunk_type == b"IEND" {
            saw_iend = true;
            break;
        }
    }

    if !saw_iend {
        return Err(CoreError::InvalidImage(
            "truncated PNG stream: missing IEND chunk".to_string(),
        ));
    }

    Ok((out, changed))
}

/// Losslessly strips `EXIF` and `XMP ` chunks from a RIFF/WEBP container (static or animated),
/// clearing the corresponding `VP8X` flag bits and updating the RIFF payload length header.
///
/// Preserves `ICCP`, `ANIM`, `ANMF`, `ALPH`, `VP8 `, `VP8L`, and any other container chunks
/// verbatim without decoding frames.
///
/// Returns `(bytes, changed)`.
pub fn strip_webp_metadata(input: &[u8]) -> Result<(Vec<u8>, bool), CoreError> {
    if input.len() < 12 || &input[0..4] != b"RIFF" || &input[8..12] != b"WEBP" {
        return Err(CoreError::InvalidImage(
            "invalid WebP RIFF/WEBP header".to_string(),
        ));
    }

    let mut out = Vec::with_capacity(input.len());
    // Placeholder RIFF header; byte 4..8 is updated once all kept chunks are written.
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(b"WEBP");

    let mut pos = 12usize;
    let mut changed = false;
    let mut vp8x_flags_offset: Option<usize> = None;
    let mut saw_exif = false;
    let mut saw_xmp = false;
    let mut saw_image_chunk = false;

    while pos < input.len() {
        let Some(header_end) = pos.checked_add(8) else {
            return Err(CoreError::InvalidImage(
                "WebP chunk offset overflow".to_string(),
            ));
        };
        if header_end > input.len() {
            return Err(CoreError::InvalidImage(
                "truncated WebP chunk header".to_string(),
            ));
        }

        let fourcc = &input[pos..pos + 4];
        let payload_len = u32::from_le_bytes([
            input[pos + 4],
            input[pos + 5],
            input[pos + 6],
            input[pos + 7],
        ]) as usize;
        let pad = payload_len & 1;
        let Some(payload_end) = header_end.checked_add(payload_len) else {
            return Err(CoreError::InvalidImage(
                "WebP chunk length overflow".to_string(),
            ));
        };
        let Some(chunk_end) = payload_end.checked_add(pad) else {
            return Err(CoreError::InvalidImage(
                "WebP chunk padding overflow".to_string(),
            ));
        };
        if chunk_end > input.len() {
            return Err(CoreError::InvalidImage(
                "truncated WebP chunk payload".to_string(),
            ));
        }

        match fourcc {
            b"EXIF" => {
                saw_exif = true;
                changed = true;
            }
            b"XMP " => {
                saw_xmp = true;
                changed = true;
            }
            b"VP8X" => {
                if payload_len < 10 {
                    return Err(CoreError::InvalidImage(
                        "invalid WebP VP8X chunk: payload shorter than 10 bytes".to_string(),
                    ));
                }
                saw_image_chunk = true;
                vp8x_flags_offset = Some(out.len() + 8);
                out.extend_from_slice(&input[pos..chunk_end]);
            }
            b"VP8 " | b"VP8L" => {
                saw_image_chunk = true;
                out.extend_from_slice(&input[pos..chunk_end]);
            }
            _ => {
                out.extend_from_slice(&input[pos..chunk_end]);
            }
        }

        pos = chunk_end;
    }

    if !saw_image_chunk {
        return Err(CoreError::InvalidImage(
            "invalid WebP container: missing VP8/VP8L/VP8X chunk".to_string(),
        ));
    }

    if let Some(flags_idx) = vp8x_flags_offset {
        let old_flags = out[flags_idx];
        let mut new_flags = old_flags;
        if saw_exif || (old_flags & VP8X_FLAG_EXIF) != 0 {
            new_flags &= !VP8X_FLAG_EXIF;
        }
        if saw_xmp || (old_flags & VP8X_FLAG_XMP) != 0 {
            new_flags &= !VP8X_FLAG_XMP;
        }
        if new_flags != old_flags {
            out[flags_idx] = new_flags;
            changed = true;
        }
    }

    let riff_size = u32::try_from(out.len().saturating_sub(8))
        .map_err(|_| CoreError::InvalidImage("WebP RIFF size exceeds u32".to_string()))?;
    out[4..8].copy_from_slice(&riff_size.to_le_bytes());

    Ok((out, changed))
}
