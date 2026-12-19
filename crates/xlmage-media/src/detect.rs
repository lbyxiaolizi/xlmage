//! Magic-byte MIME sniffing, SVG payload detection, and animation container scanning.
//!
//! Never trusts client-supplied `Content-Type` headers or filename extensions.

use xlmage_core::{CoreError, DetectedMedia};
use xlmage_shared::mime_to_extension;

/// UTF-8 byte order mark.
const UTF8_BOM: [u8; 3] = [0xEF, 0xBB, 0xBF];

/// 8-byte PNG signature.
pub(crate) const PNG_SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Detects MIME type, canonical lowercase extension, and animation flag from leading bytes.
///
/// Checks for SVG payloads before returning `infer`'s XML classification so that
/// `<?xml ...?><svg ...>` is reliably reported as `image/svg+xml` even when renamed to `.txt`
/// or `.jpg`.
pub fn detect_media(bytes: &[u8]) -> Result<DetectedMedia, CoreError> {
    if bytes.is_empty() {
        return Err(CoreError::InvalidImage("empty media payload".to_string()));
    }

    if is_svg_payload(bytes) {
        return Ok(DetectedMedia {
            mime: "image/svg+xml".to_string(),
            ext: "svg".to_string(),
            is_animated: false,
        });
    }

    let Some(kind) = infer::get(bytes) else {
        return Err(CoreError::MimeNotAllowed(
            "unrecognized media magic bytes".to_string(),
        ));
    };

    let mime = kind.mime_type().to_string();
    let ext = mime_to_extension(&mime)
        .unwrap_or_else(|| kind.extension())
        .to_string();
    let is_animated = detect_animation(&mime, bytes);

    Ok(DetectedMedia {
        mime,
        ext,
        is_animated,
    })
}

/// Returns `true` if `bytes` begins with an SVG document signature.
///
/// Strips an optional UTF-8 BOM, ASCII whitespace, leading XML declarations (`<?xml ... ?>` /
/// processing instructions), XML comments (`<!-- ... -->`), and `<!DOCTYPE ...>` prologs before
/// matching a case-insensitive `<svg` root tag boundary (`>`, `/`, or ASCII whitespace).
pub fn is_svg_payload(bytes: &[u8]) -> bool {
    let mut rest = bytes.strip_prefix(&UTF8_BOM).unwrap_or(bytes);

    loop {
        rest = trim_leading_ascii_whitespace(rest);
        if rest.is_empty() {
            return false;
        }

        if starts_with_ignore_ascii_case(rest, b"<svg") {
            let after = rest.get(4).copied();
            return matches!(
                after,
                Some(b'>' | b'/' | b' ' | b'\t' | b'\r' | b'\n' | 0x0C)
            );
        }

        if rest.starts_with(b"<?") {
            let Some(end) = find_subsequence(&rest[2..], b"?>") else {
                return false;
            };
            rest = &rest[2 + end + 2..];
            continue;
        }

        if rest.starts_with(b"<!--") {
            let Some(end) = find_subsequence(&rest[4..], b"-->") else {
                return false;
            };
            rest = &rest[4 + end + 3..];
            continue;
        }

        if starts_with_ignore_ascii_case(rest, b"<!doctype")
            && matches!(rest.get(9).copied(), Some(b' ' | b'\t' | b'\r' | b'\n'))
        {
            let Some(end) = rest.iter().position(|&b| b == b'>') else {
                return false;
            };
            let decl = &rest[..=end];
            if contains_ignore_ascii_case(decl, b"svg") {
                rest = &rest[end + 1..];
                continue;
            }
            return false;
        }

        // Reject anything else (including non-SVG `<?xml` documents).
        return false;
    }
}

/// Scans a container with a known detected MIME type for multi-frame animation markers.
pub fn detect_animation(mime: &str, bytes: &[u8]) -> bool {
    match mime {
        "image/gif" => is_animated_gif(bytes),
        "image/png" => is_animated_png(bytes),
        "image/webp" => is_animated_webp(bytes),
        _ => false,
    }
}

/// Detects whether a GIF stream contains at least two image frames.
///
/// Parses the GIF logical screen descriptor, optional global/local color tables, extension
/// sub-blocks (including Graphic Control Extensions), and image descriptors so that a single-frame
/// static GIF (even with a GCE block) is never misclassified as animated.
pub fn is_animated_gif(bytes: &[u8]) -> bool {
    if bytes.len() < 13 || (&bytes[0..6] != b"GIF87a" && &bytes[0..6] != b"GIF89a") {
        return false;
    }

    let packed = bytes[10];
    let mut pos = 13usize;

    if (packed & 0x80) != 0 {
        let gct_entries = 1usize << ((packed & 0x07) + 1);
        let Some(next) = pos.checked_add(gct_entries * 3) else {
            return false;
        };
        pos = next;
    }

    let mut frame_count = 0u32;

    while pos < bytes.len() {
        let introducer = bytes[pos];
        pos += 1;

        match introducer {
            // Trailer: end of GIF stream.
            0x3B => break,
            // Extension block (GCE 0xF9, NETSCAPE app ext 0xFF, comment 0xFE, plain text 0x01).
            0x21 => {
                // Skip extension label byte.
                let Some(sub_start) = pos.checked_add(1) else {
                    break;
                };
                if sub_start > bytes.len() {
                    break;
                }
                let Some(next) = skip_gif_sub_blocks(bytes, sub_start) else {
                    break;
                };
                pos = next;
            }
            // Image descriptor.
            0x2C => {
                let Some(desc_end) = pos.checked_add(9) else {
                    break;
                };
                if desc_end > bytes.len() {
                    break;
                }
                frame_count += 1;
                if frame_count >= 2 {
                    return true;
                }

                let img_packed = bytes[pos + 8];
                pos = desc_end;

                if (img_packed & 0x80) != 0 {
                    let lct_entries = 1usize << ((img_packed & 0x07) + 1);
                    let Some(next) = pos.checked_add(lct_entries * 3) else {
                        break;
                    };
                    pos = next;
                }

                // Skip LZW minimum code size byte, then image data sub-blocks.
                let Some(sub_start) = pos.checked_add(1) else {
                    break;
                };
                if sub_start > bytes.len() {
                    break;
                }
                let Some(next) = skip_gif_sub_blocks(bytes, sub_start) else {
                    break;
                };
                pos = next;
            }
            // Unknown block byte or corrupted stream; stop scanning safely.
            _ => break,
        }
    }

    false
}

/// Scans PNG chunks for an `acTL` (APNG Animation Control) chunk before `IDAT`/`IEND`.
pub fn is_animated_png(bytes: &[u8]) -> bool {
    if bytes.len() < PNG_SIGNATURE.len() || bytes[..8] != PNG_SIGNATURE {
        return false;
    }

    let mut pos = PNG_SIGNATURE.len();
    while let Some(header_end) = pos.checked_add(8) {
        if header_end > bytes.len() {
            break;
        }
        let len = u32::from_be_bytes([
            bytes[pos],
            bytes[pos + 1],
            bytes[pos + 2],
            bytes[pos + 3],
        ]) as usize;
        let chunk_type = &bytes[pos + 4..pos + 8];

        if chunk_type == b"acTL" {
            return true;
        }
        if chunk_type == b"IDAT" || chunk_type == b"IEND" {
            return false;
        }

        let Some(next) = header_end.checked_add(len).and_then(|v| v.checked_add(4)) else {
            break;
        };
        if next > bytes.len() {
            break;
        }
        pos = next;
    }

    false
}

/// Scans RIFF/WEBP chunks for either the `VP8X` animation flag (`0x02`) or an `ANIM` chunk.
pub fn is_animated_webp(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return false;
    }

    let mut pos = 12usize;
    while let Some(header_end) = pos.checked_add(8) {
        if header_end > bytes.len() {
            break;
        }
        let fourcc = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes([
            bytes[pos + 4],
            bytes[pos + 5],
            bytes[pos + 6],
            bytes[pos + 7],
        ]) as usize;
        let padded = size.checked_add(size & 1);

        if fourcc == b"VP8X" {
            if header_end < bytes.len() && (bytes[header_end] & 0x02) != 0 {
                return true;
            }
        } else if fourcc == b"ANIM" {
            return true;
        }

        let Some(next) = padded.and_then(|p| header_end.checked_add(p)) else {
            break;
        };
        if next > bytes.len() {
            break;
        }
        pos = next;
    }

    false
}

fn skip_gif_sub_blocks(bytes: &[u8], mut pos: usize) -> Option<usize> {
    loop {
        if pos >= bytes.len() {
            return None;
        }
        let block_len = bytes[pos] as usize;
        pos = pos.checked_add(1)?;
        if block_len == 0 {
            return Some(pos);
        }
        pos = pos.checked_add(block_len)?;
        if pos > bytes.len() {
            return None;
        }
    }
}

fn trim_leading_ascii_whitespace(mut bytes: &[u8]) -> &[u8] {
    while let Some((&b, rest)) = bytes.split_first() {
        if b.is_ascii_whitespace() {
            bytes = rest;
        } else {
            break;
        }
    }
    bytes
}

fn starts_with_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    haystack
        .get(..needle.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(needle))
}

fn contains_ignore_ascii_case(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() {
        return true;
    }
    haystack
        .windows(needle.len())
        .any(|window| window.eq_ignore_ascii_case(needle))
}

fn find_subsequence(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}
