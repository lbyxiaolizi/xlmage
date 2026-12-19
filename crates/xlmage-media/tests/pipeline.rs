use std::io::Cursor;
use std::time::Instant;

use bytes::Bytes;
use image::codecs::gif::GifEncoder;
use image::codecs::jpeg::JpegEncoder;
use image::codecs::png::PngEncoder;
use image::{
    Delay, DynamicImage, ExtendedColorType, Frame, ImageEncoder, Rgb, RgbImage, Rgba, RgbaImage,
};
use xlmage_core::{
    CoreError, MediaLimits, MediaProcessor, ProcessImageOptions,
};
use xlmage_media::{
    DefaultMediaProcessor, apply_orientation, compute_blake3_hex, compute_sha256_hex,
    detect_media, encode_webp_lossless, encode_webp_lossy, fit_within, is_animated_gif,
    is_animated_png, is_animated_webp, read_orientation, strip_jpeg_metadata, strip_png_metadata,
    strip_webp_metadata,
};
use xlmage_shared::{SaveFormat, VariantKey};

// ---------------------------------------------------------------------------
// Synthetic fixture builders
// ---------------------------------------------------------------------------

fn png_crc32(chunk_type: &[u8; 4], data: &[u8]) -> u32 {
    let mut crc: u32 = 0xFFFF_FFFF;
    for &b in chunk_type.iter().chain(data.iter()) {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    !crc
}

fn push_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    out.extend_from_slice(&png_crc32(chunk_type, data).to_be_bytes());
}

fn make_png(image: &DynamicImage) -> Vec<u8> {
    let mut out = Vec::new();
    let encoder = PngEncoder::new(&mut out);
    if image.color().has_alpha() {
        let rgba = image.to_rgba8();
        encoder
            .write_image(
                rgba.as_raw(),
                rgba.width(),
                rgba.height(),
                ExtendedColorType::Rgba8,
            )
            .expect("encode png rgba");
    } else {
        let rgb = image.to_rgb8();
        encoder
            .write_image(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                ExtendedColorType::Rgb8,
            )
            .expect("encode png rgb");
    }
    out
}

fn insert_png_chunks_before_idat(png: &[u8], chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
    let sig = &png[..8];
    let mut out = Vec::with_capacity(png.len() + 256);
    out.extend_from_slice(sig);
    let mut pos = 8usize;
    let mut inserted = false;
    while pos + 8 <= png.len() {
        let len = u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
        let ty = &png[pos + 4..pos + 8];
        let end = pos + 8 + len + 4;
        if !inserted && ty == b"IDAT" {
            for (ct, data) in chunks {
                push_png_chunk(&mut out, ct, data);
            }
            inserted = true;
        }
        out.extend_from_slice(&png[pos..end]);
        pos = end;
    }
    out
}

fn list_png_chunk_types(png: &[u8]) -> Vec<[u8; 4]> {
    let mut types = Vec::new();
    let mut pos = 8usize;
    while pos + 8 <= png.len() {
        let len = u32::from_be_bytes([png[pos], png[pos + 1], png[pos + 2], png[pos + 3]]) as usize;
        let ty: [u8; 4] = png[pos + 4..pos + 8].try_into().unwrap();
        types.push(ty);
        pos += 8 + len + 4;
        if &ty == b"IEND" {
            break;
        }
    }
    types
}

fn make_corner_image(width: u32, height: u32) -> DynamicImage {
    let mut img = RgbImage::new(width, height);
    let mid_x = width / 2;
    let mid_y = height / 2;
    for y in 0..height {
        for x in 0..width {
            let color = match (x < mid_x, y < mid_y) {
                (true, true) => Rgb([255, 0, 0]),     // top-left: red
                (false, true) => Rgb([0, 255, 0]),    // top-right: green
                (true, false) => Rgb([0, 0, 255]),    // bottom-left: blue
                (false, false) => Rgb([255, 255, 0]), // bottom-right: yellow
            };
            img.put_pixel(x, y, color);
        }
    }
    DynamicImage::ImageRgb8(img)
}

fn make_jpeg(image: &DynamicImage, quality: u8) -> Vec<u8> {
    let rgb = image.to_rgb8();
    let mut out = Vec::new();
    JpegEncoder::new_with_quality(&mut out, quality)
        .encode(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            ExtendedColorType::Rgb8,
        )
        .expect("encode jpeg");
    out
}

/// Builds a minimal valid big-endian TIFF EXIF payload with `Orientation` and `Make`.
fn build_exif_app1_payload(orientation: u16, make: &str) -> Vec<u8> {
    let mut tiff = Vec::new();
    // TIFF header (big-endian "MM", magic 42, IFD0 offset 8).
    tiff.extend_from_slice(b"MM");
    tiff.extend_from_slice(&42u16.to_be_bytes());
    tiff.extend_from_slice(&8u32.to_be_bytes());

    // IFD0: 2 entries (Make 0x010F, Orientation 0x0112).
    tiff.extend_from_slice(&2u16.to_be_bytes());

    let mut make_bytes = make.as_bytes().to_vec();
    make_bytes.push(0); // NUL-terminated ASCII
    let make_offset = 8u32 + 2 + 2 * 12 + 4;

    // Entry 1: Make (0x010F), ASCII (2), count = make_bytes.len().
    tiff.extend_from_slice(&0x010Fu16.to_be_bytes());
    tiff.extend_from_slice(&2u16.to_be_bytes());
    tiff.extend_from_slice(&(make_bytes.len() as u32).to_be_bytes());
    if make_bytes.len() <= 4 {
        let mut inline = [0u8; 4];
        inline[..make_bytes.len()].copy_from_slice(&make_bytes);
        tiff.extend_from_slice(&inline);
    } else {
        tiff.extend_from_slice(&make_offset.to_be_bytes());
    }

    // Entry 2: Orientation (0x0112), SHORT (3), count = 1, value in first 2 bytes.
    tiff.extend_from_slice(&0x0112u16.to_be_bytes());
    tiff.extend_from_slice(&3u16.to_be_bytes());
    tiff.extend_from_slice(&1u32.to_be_bytes());
    tiff.extend_from_slice(&orientation.to_be_bytes());
    tiff.extend_from_slice(&0u16.to_be_bytes());

    // Next IFD offset = 0.
    tiff.extend_from_slice(&0u32.to_be_bytes());

    if make_bytes.len() > 4 {
        tiff.extend_from_slice(&make_bytes);
    }

    let mut payload = Vec::with_capacity(6 + tiff.len());
    payload.extend_from_slice(b"Exif\0\0");
    payload.extend_from_slice(&tiff);
    payload
}

/// Inserts marker segments right after JPEG SOI (or after APP0 if present).
fn insert_jpeg_segments(jpeg: &[u8], segments: &[(u8, &[u8])]) -> Vec<u8> {
    assert!(jpeg.starts_with(&[0xFF, 0xD8]));
    let mut insert_at = 2usize;
    if jpeg.len() >= 6 && jpeg[2] == 0xFF && jpeg[3] == 0xE0 {
        let app0_len = u16::from_be_bytes([jpeg[4], jpeg[5]]) as usize;
        insert_at = 4 + app0_len;
    }

    let mut out = Vec::with_capacity(jpeg.len() + 256);
    out.extend_from_slice(&jpeg[..insert_at]);
    for &(marker, payload) in segments {
        out.push(0xFF);
        out.push(marker);
        let seg_len = (payload.len() + 2) as u16;
        out.extend_from_slice(&seg_len.to_be_bytes());
        out.extend_from_slice(payload);
    }
    out.extend_from_slice(&jpeg[insert_at..]);
    out
}

fn list_jpeg_markers(jpeg: &[u8]) -> Vec<u8> {
    let mut markers = Vec::new();
    let mut pos = 2usize;
    while pos + 1 < jpeg.len() && jpeg[pos] == 0xFF {
        while pos < jpeg.len() && jpeg[pos] == 0xFF {
            pos += 1;
        }
        if pos >= jpeg.len() {
            break;
        }
        let m = jpeg[pos];
        pos += 1;
        markers.push(m);
        if m == 0xDA || m == 0xD9 {
            break;
        }
        if matches!(m, 0x01 | 0xD0..=0xD8) {
            continue;
        }
        if pos + 2 > jpeg.len() {
            break;
        }
        let len = u16::from_be_bytes([jpeg[pos], jpeg[pos + 1]]) as usize;
        pos += len;
    }
    markers
}

fn make_gif(frames: usize, width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new(&mut out);
        for i in 0..frames {
            let color = if i % 2 == 0 {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([0, 0, 255, 255])
            };
            let buf = RgbaImage::from_pixel(width, height, color);
            let frame = Frame::from_parts(buf, 0, 0, Delay::from_numer_denom_ms(100, 1));
            encoder.encode_frame(frame).expect("encode gif frame");
        }
    }
    out
}

fn make_animated_webp(with_exif_and_xmp: bool) -> Vec<u8> {
    let cfg = zenwebp::mux::AnimationConfig::default();
    let mut enc = zenwebp::mux::AnimationEncoder::new(16, 16, cfg).expect("anim encoder");
    let frame1 = [255u8, 0, 0, 255].repeat(16 * 16);
    let frame2 = [0u8, 255, 0, 255].repeat(16 * 16);
    let frame_cfg = zenwebp::EncoderConfig::new_lossy().with_quality(80.0);
    enc.add_frame(&frame1, zenwebp::PixelLayout::Rgba8, 0, &frame_cfg)
        .expect("add frame 1");
    enc.add_frame(&frame2, zenwebp::PixelLayout::Rgba8, 100, &frame_cfg)
        .expect("add frame 2");
    if with_exif_and_xmp {
        let app1 = build_exif_app1_payload(1, "SecretWebPCamera");
        enc.exif(app1[6..].to_vec());
        enc.xmp(b"<x:xmpmeta>secret</x:xmpmeta>".to_vec());
    }
    enc.finalize(100).expect("finalize animated webp")
}

fn make_fake_png_with_dimensions(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]);
    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // RGB
    push_png_chunk(&mut out, b"IHDR", &ihdr);
    push_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn make_fake_jpeg_with_dimensions(width: u16, height: u16) -> Vec<u8> {
    let mut jpeg = make_jpeg(&make_corner_image(8, 8), 80);
    // Patch SOF0 (0xFF 0xC0) height/width fields in-place so the container stays structurally valid.
    let mut pos = 2usize;
    while pos + 4 < jpeg.len() && jpeg[pos] == 0xFF {
        let m = jpeg[pos + 1];
        if m == 0xDA || m == 0xD9 {
            break;
        }
        if matches!(m, 0x01 | 0xD0..=0xD8) {
            pos += 2;
            continue;
        }
        let len = u16::from_be_bytes([jpeg[pos + 2], jpeg[pos + 3]]) as usize;
        if m == 0xC0 && pos + 9 < jpeg.len() {
            jpeg[pos + 5..pos + 7].copy_from_slice(&height.to_be_bytes());
            jpeg[pos + 7..pos + 9].copy_from_slice(&width.to_be_bytes());
            break;
        }
        pos += 2 + len;
    }
    jpeg
}

fn make_fake_webp_with_dimensions(width: u32, height: u32) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&22u32.to_le_bytes()); // "WEBP" (4) + "VP8X" header (8) + payload (10)
    out.extend_from_slice(b"WEBP");
    out.extend_from_slice(b"VP8X");
    out.extend_from_slice(&10u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    let wm1 = width.saturating_sub(1).to_le_bytes();
    let hm1 = height.saturating_sub(1).to_le_bytes();
    out.extend_from_slice(&wm1[..3]);
    out.extend_from_slice(&hm1[..3]);
    out
}

fn make_synthetic_photo(width: u32, height: u32) -> DynamicImage {
    let mut img = RgbImage::new(width, height);
    for y in 0..height {
        for x in 0..width {
            let fx = x as f32 / width as f32;
            let fy = y as f32 / height as f32;
            let wave = ((x as f32 * 0.08).sin() * (y as f32 * 0.06).cos() * 28.0) as i32;
            let checker = if ((x / 16) + (y / 16)) % 2 == 0 { 12 } else { -12 };
            let r = (fx * 220.0 + (1.0 - fy) * 35.0) as i32 + wave + checker;
            let g = (fy * 210.0 + (1.0 - fx) * 40.0) as i32 - wave / 2 + checker;
            let b = ((1.0 - fx) * 180.0 + fy * 70.0) as i32 + wave / 3 - checker;
            img.put_pixel(
                x,
                y,
                Rgb([
                    r.clamp(0, 255) as u8,
                    g.clamp(0, 255) as u8,
                    b.clamp(0, 255) as u8,
                ]),
            );
        }
    }
    DynamicImage::ImageRgb8(img)
}

fn dominant_channel(rgb: [u8; 3]) -> char {
    let [r, g, b] = rgb;
    if r > 180 && g > 180 && b < 80 {
        'Y'
    } else if r > 180 && g < 80 && b < 80 {
        'R'
    } else if g > 180 && r < 80 && b < 80 {
        'G'
    } else if b > 180 && r < 80 && g < 80 {
        'B'
    } else {
        '?'
    }
}

// ---------------------------------------------------------------------------
// 1. Magic-byte MIME detection & SVG isolation
// ---------------------------------------------------------------------------

#[test]
fn magic_mime_detects_real_types_and_isolates_svg() {
    // Fake `.jpg` that is actually PNG bytes.
    let png = make_png(&make_corner_image(8, 8));
    let detected = detect_media(&png).expect("detect png");
    assert_eq!(detected.mime, "image/png");
    assert_eq!(detected.ext, "png");
    assert!(!detected.is_animated);

    // SVG variants (e.g., spoofed `.txt` or `.jpg` upload).
    for svg in [
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"><circle r=\"5\"/></svg>".as_slice(),
        b"\xEF\xBB\xBF  \r\n<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<svg width=\"1\" height=\"1\"/>".as_slice(),
        b"<!-- comment --><!DOCTYPE svg PUBLIC \"-//W3C//DTD SVG 1.1//EN\" \"...\"><SVG></SVG>".as_slice(),
    ] {
        let d = detect_media(svg).expect("detect svg");
        assert_eq!(d.mime, "image/svg+xml");
        assert_eq!(d.ext, "svg");
        assert!(!d.is_animated);
    }

    // Non-SVG XML must NOT be misclassified as SVG.
    let xml = b"<?xml version=\"1.0\"?><root><item/></root>";
    let d_xml = detect_media(xml).expect("xml detected by infer");
    assert_ne!(d_xml.mime, "image/svg+xml");

    // Prefix lookalike `<svgfoo>` must NOT match SVG.
    assert!(matches!(
        detect_media(b"<svgfoo></svgfoo>"),
        Err(CoreError::MimeNotAllowed(_))
    ));

    // Random garbage bytes rejected with MimeNotAllowed (HTTP 415).
    assert!(matches!(
        detect_media(b"\xDE\xAD\xBE\xEFnot an image at all"),
        Err(CoreError::MimeNotAllowed(_))
    ));

    // Empty payload rejected with InvalidImage.
    assert!(matches!(
        detect_media(b""),
        Err(CoreError::InvalidImage(_))
    ));
}

// ---------------------------------------------------------------------------
// 2. Animation detection (GIF / APNG / WebP)
// ---------------------------------------------------------------------------

#[test]
fn animation_detection_handles_gif_apng_and_webp() {
    let static_gif = make_gif(1, 8, 8);
    assert!(!is_animated_gif(&static_gif));
    assert!(!detect_media(&static_gif).unwrap().is_animated);

    let anim_gif = make_gif(2, 8, 8);
    assert!(is_animated_gif(&anim_gif));
    let d_gif = detect_media(&anim_gif).unwrap();
    assert_eq!(d_gif.mime, "image/gif");
    assert!(d_gif.is_animated);

    // Static PNG vs synthetic APNG with `acTL` chunk before `IDAT`.
    let static_png = make_png(&make_corner_image(8, 8));
    assert!(!is_animated_png(&static_png));
    let mut actl = [0u8; 8];
    actl[0..4].copy_from_slice(&2u32.to_be_bytes()); // num_frames = 2
    actl[4..8].copy_from_slice(&0u32.to_be_bytes()); // num_plays = infinite
    let apng = insert_png_chunks_before_idat(&static_png, &[(b"acTL", &actl)]);
    assert!(is_animated_png(&apng));
    let d_apng = detect_media(&apng).unwrap();
    assert_eq!(d_apng.mime, "image/png");
    assert!(d_apng.is_animated);

    // Static WebP vs synthetic animated WebP (`VP8X` anim flag + `ANIM` chunk).
    let static_webp = encode_webp_lossy(&make_corner_image(16, 16), 80, None, &MediaLimits::default()).unwrap();
    assert!(!is_animated_webp(&static_webp));
    assert!(!detect_media(&static_webp).unwrap().is_animated);

    let anim_webp = make_animated_webp(true);
    assert!(is_animated_webp(&anim_webp));
    let d_webp = detect_media(&anim_webp).unwrap();
    assert_eq!(d_webp.mime, "image/webp");
    assert!(d_webp.is_animated);

    // Synthetic minimal RIFF/WEBP with `ANIM` chunk alone (without VP8X flag).
    let mut anim_only = Vec::new();
    anim_only.extend_from_slice(b"RIFF");
    anim_only.extend_from_slice(&18u32.to_le_bytes());
    anim_only.extend_from_slice(b"WEBP");
    anim_only.extend_from_slice(b"ANIM");
    anim_only.extend_from_slice(&6u32.to_le_bytes());
    anim_only.extend_from_slice(&[0u8; 6]);
    assert!(is_animated_webp(&anim_only));
}

// ---------------------------------------------------------------------------
// 3. EXIF orientation order (rotate BEFORE strip)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn exif_orientation_6_rotates_before_stripping_jpeg() {
    let base = make_corner_image(40, 24);
    let raw_jpeg = make_jpeg(&base, 95);
    let app1 = build_exif_app1_payload(6, "SecretPhone");
    let exif_jpeg = insert_jpeg_segments(&raw_jpeg, &[(0xE1, &app1)]);

    assert_eq!(read_orientation(&exif_jpeg), 6);

    let processor = DefaultMediaProcessor::new();
    let processed = processor
        .process_upload(
            Bytes::from(exif_jpeg),
            ProcessImageOptions {
                strip_exif: true,
                save_format: SaveFormat::Original,
                save_quality: 95,
                is_animated: false,
                limits: MediaLimits::default(),
            },
        )
        .await
        .expect("process oriented jpeg");

    assert!(processed.modified);
    assert_eq!(processed.mime, "image/jpeg");
    assert_eq!(processed.width, 24);
    assert_eq!(processed.height, 40);
    assert_eq!(processed.blake3, compute_blake3_hex(&processed.bytes));
    assert_eq!(processed.sha256, compute_sha256_hex(&processed.bytes));

    // All EXIF tags must be stripped.
    assert!(
        exif::Reader::new()
            .read_from_container(&mut Cursor::new(&processed.bytes))
            .is_err()
    );
    assert!(
        !processed
            .bytes
            .windows(b"SecretPhone".len())
            .any(|w| w == b"SecretPhone")
    );

    // Verify 90° CW corner mapping:
    // original TL(R) -> TR, TR(G) -> BR, BL(B) -> TL, BR(Y) -> BL.
    let decoded = image::load_from_memory(&processed.bytes).unwrap().to_rgb8();
    assert_eq!(decoded.dimensions(), (24, 40));
    assert_eq!(dominant_channel(decoded.get_pixel(2, 2).0), 'B');
    assert_eq!(dominant_channel(decoded.get_pixel(21, 2).0), 'R');
    assert_eq!(dominant_channel(decoded.get_pixel(2, 37).0), 'Y');
    assert_eq!(dominant_channel(decoded.get_pixel(21, 37).0), 'G');
}

#[test]
fn apply_orientation_covers_all_eight_exif_values() {
    // 2x3 image with unique pixel values (x, y) encoded in RGB.
    let mut base = RgbImage::new(2, 3);
    for y in 0..3u32 {
        for x in 0..2u32 {
            base.put_pixel(x, y, Rgb([x as u8, y as u8, 42]));
        }
    }
    let src = DynamicImage::ImageRgb8(base);

    type OrientationCase = (u16, (u32, u32), fn(u32, u32) -> (u32, u32));
    let cases: &[OrientationCase] = &[
        (1, (2, 3), |x, y| (x, y)),
        (2, (2, 3), |x, y| (1 - x, y)),
        (3, (2, 3), |x, y| (1 - x, 2 - y)),
        (4, (2, 3), |x, y| (x, 2 - y)),
        (5, (3, 2), |x, y| (y, x)),
        (6, (3, 2), |x, y| (2 - y, x)),
        (7, (3, 2), |x, y| (2 - y, 1 - x)),
        (8, (3, 2), |x, y| (y, 1 - x)),
    ];

    for &(orientation, expected_dims, map_xy) in cases {
        let out = apply_orientation(src.clone(), orientation).to_rgb8();
        assert_eq!(out.dimensions(), expected_dims, "orientation {orientation}");
        for y in 0..3u32 {
            for x in 0..2u32 {
                let (nx, ny) = map_xy(x, y);
                assert_eq!(
                    out.get_pixel(nx, ny).0,
                    [x as u8, y as u8, 42],
                    "orientation {orientation} pixel ({x},{y}) -> ({nx},{ny})"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Lossless JPEG / PNG / animated WebP metadata stripping
// ---------------------------------------------------------------------------

#[tokio::test]
async fn lossless_jpeg_strip_removes_app1_app13_com_keeps_app0_icc_and_scan() {
    let base = make_corner_image(32, 24);
    let raw_jpeg = make_jpeg(&base, 90);
    let app1_exif = build_exif_app1_payload(1, "KeepOrientation1Camera");
    let app2_icc = b"ICC_PROFILE\0\x01\x01dummy-icc-bytes";
    let app13_iptc = b"Photoshop 3.0\0secret-iptc";
    let com = b"secret comment";

    let jpeg_with_meta = insert_jpeg_segments(
        &raw_jpeg,
        &[
            (0xE1, &app1_exif),
            (0xE2, app2_icc),
            (0xED, app13_iptc),
            (0xFE, com),
        ],
    );

    let processor = DefaultMediaProcessor::new();
    let processed = processor
        .process_upload(
            Bytes::from(jpeg_with_meta.clone()),
            ProcessImageOptions {
                strip_exif: true,
                save_format: SaveFormat::Original,
                save_quality: 90,
                is_animated: false,
                limits: MediaLimits::default(),
            },
        )
        .await
        .expect("lossless jpeg strip");

    assert!(processed.modified);
    assert_eq!(processed.width, 32);
    assert_eq!(processed.height, 24);

    let markers = list_jpeg_markers(&processed.bytes);
    assert!(!markers.contains(&0xE1), "APP1 must be stripped: {markers:?}");
    assert!(!markers.contains(&0xED), "APP13 must be stripped: {markers:?}");
    assert!(!markers.contains(&0xFE), "COM must be stripped: {markers:?}");
    assert!(markers.contains(&0xE0), "APP0 JFIF must be kept: {markers:?}");
    assert!(markers.contains(&0xE2), "APP2 ICC must be kept: {markers:?}");

    // Verify exact DCT scan data bytes after SOS (0xFF 0xDA) are identical.
    let sos_orig = jpeg_with_meta.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    let sos_out = processed.bytes.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
    assert_eq!(&jpeg_with_meta[sos_orig..], &processed.bytes[sos_out..]);

    // Verify decoded pixels are bit-for-bit identical to the raw JPEG.
    let orig_px = image::load_from_memory(&jpeg_with_meta).unwrap().to_rgb8();
    let stripped_px = image::load_from_memory(&processed.bytes).unwrap().to_rgb8();
    assert_eq!(orig_px.as_raw(), stripped_px.as_raw());

    // Stripping an already clean JPEG reports modified = false.
    let (clean_again, changed) = strip_jpeg_metadata(&processed.bytes).unwrap();
    assert!(!changed);
    assert_eq!(clean_again.as_slice(), processed.bytes.as_ref());
}

#[tokio::test]
async fn lossless_png_strip_removes_metadata_keeps_render_and_apng_chunks() {
    let base = make_corner_image(24, 16);
    let raw_png = make_png(&base);
    let exif_payload = build_exif_app1_payload(1, "PngCamera")[6..].to_vec();
    let srgb_payload = [0u8];
    let gama_payload = 45_455u32.to_be_bytes();
    let png_with_meta = insert_png_chunks_before_idat(
        &raw_png,
        &[
            (b"sRGB", &srgb_payload),
            (b"gAMA", &gama_payload),
            (b"eXIf", &exif_payload),
            (b"tEXt", b"Author\0Alice"),
            (b"iTXt", b"Comment\0\0\0\0\0secret"),
            (b"zTXt", b"Software\0\0x"),
        ],
    );

    let processor = DefaultMediaProcessor::new();
    let processed = processor
        .process_upload(
            Bytes::from(png_with_meta.clone()),
            ProcessImageOptions {
                strip_exif: true,
                save_format: SaveFormat::Original,
                save_quality: 85,
                is_animated: false,
                limits: MediaLimits::default(),
            },
        )
        .await
        .expect("lossless png strip");

    assert!(processed.modified);
    let chunk_types = list_png_chunk_types(&processed.bytes);
    assert!(chunk_types.contains(b"IHDR"));
    assert!(chunk_types.contains(b"sRGB"));
    assert!(chunk_types.contains(b"gAMA"));
    assert!(chunk_types.contains(b"IDAT"));
    assert!(chunk_types.contains(b"IEND"));
    assert!(!chunk_types.contains(b"eXIf"));
    assert!(!chunk_types.contains(b"tEXt"));
    assert!(!chunk_types.contains(b"iTXt"));
    assert!(!chunk_types.contains(b"zTXt"));

    let orig_px = image::load_from_memory(&png_with_meta).unwrap().to_rgba8();
    let stripped_px = image::load_from_memory(&processed.bytes).unwrap().to_rgba8();
    assert_eq!(orig_px.as_raw(), stripped_px.as_raw());

    // APNG preserves `acTL` while stripping `eXIf`/`tEXt` even when `save_format == Webp`.
    let mut actl = [0u8; 8];
    actl[0..4].copy_from_slice(&2u32.to_be_bytes());
    let apng_with_meta = insert_png_chunks_before_idat(
        &raw_png,
        &[
            (b"acTL", &actl),
            (b"eXIf", &exif_payload),
            (b"tEXt", b"Title\0anim"),
        ],
    );
    let apng_out = processor
        .process_upload(
            Bytes::from(apng_with_meta),
            ProcessImageOptions {
                strip_exif: true,
                save_format: SaveFormat::Webp,
                save_quality: 80,
                is_animated: false, // auto-detected!
                limits: MediaLimits::default(),
            },
        )
        .await
        .expect("apng preserved");
    assert_eq!(apng_out.mime, "image/png");
    assert!(is_animated_png(&apng_out.bytes));
    let apng_chunks = list_png_chunk_types(&apng_out.bytes);
    assert!(apng_chunks.contains(b"acTL"));
    assert!(!apng_chunks.contains(b"eXIf"));
    assert!(!apng_chunks.contains(b"tEXt"));

    // Clean PNG returns changed = false.
    let (_, changed) = strip_png_metadata(&processed.bytes).unwrap();
    assert!(!changed);
}

#[tokio::test]
async fn animated_webp_and_gif_preserve_frames_and_strip_webp_metadata() {
    let processor = DefaultMediaProcessor::new();

    // Animated WebP with EXIF + XMP: metadata removed, RIFF size updated, 2 frames intact.
    let anim_webp = make_animated_webp(true);
    let processed = processor
        .process_upload(
            Bytes::from(anim_webp),
            ProcessImageOptions {
                strip_exif: true,
                save_format: SaveFormat::Webp,
                save_quality: 80,
                is_animated: false, // auto-detected!
                limits: MediaLimits::default(),
            },
        )
        .await
        .expect("process animated webp");

    assert!(processed.modified);
    assert_eq!(processed.mime, "image/webp");
    assert!(is_animated_webp(&processed.bytes));
    let riff_size = u32::from_le_bytes(processed.bytes[4..8].try_into().unwrap()) as usize;
    assert_eq!(riff_size + 8, processed.bytes.len());
    let mut dec = zenwebp::WebPDecoder::build(&processed.bytes).unwrap();
    assert!(dec.is_animated());
    assert_eq!(dec.num_frames(), 2);
    assert!(dec.exif_metadata().unwrap().is_none());
    assert!(dec.xmp_metadata().unwrap().is_none());

    // Already clean animated WebP returns changed = false.
    let (_, changed) = strip_webp_metadata(&processed.bytes).unwrap();
    assert!(!changed);

    // Animated GIF passed through verbatim even when SaveFormat::Webp requested.
    let anim_gif = make_gif(2, 16, 16);
    let gif_out = processor
        .process_upload(
            Bytes::from(anim_gif.clone()),
            ProcessImageOptions {
                strip_exif: true,
                save_format: SaveFormat::Webp,
                save_quality: 80,
                is_animated: false,
                limits: MediaLimits::default(),
            },
        )
        .await
        .expect("process animated gif");
    assert!(!gif_out.modified);
    assert_eq!(gif_out.mime, "image/gif");
    assert_eq!(gif_out.bytes.as_ref(), anim_gif.as_slice());

    // Static thumbnail variant generated cleanly from animated WebP & GIF first frames.
    let webp_thumb = processor
        .generate_variant(
            processed.bytes,
            VariantKey::Thumb,
            12,
            80,
            &MediaLimits::default(),
        )
        .await
        .expect("animated webp thumb");
    assert_eq!(webp_thumb.mime, "image/webp");
    assert_eq!((webp_thumb.width, webp_thumb.height), (12, 12));

    let gif_thumb = processor
        .generate_variant(
            gif_out.bytes,
            VariantKey::Thumb,
            12,
            80,
            &MediaLimits::default(),
        )
        .await
        .expect("animated gif thumb");
    assert_eq!(gif_thumb.mime, "image/webp");
    assert_eq!((gif_thumb.width, gif_thumb.height), (12, 12));
}

// ---------------------------------------------------------------------------
// 5. Decompression bomb protection & malformed zenwebp safety
// ---------------------------------------------------------------------------

#[tokio::test]
async fn bomb_images_rejected_immediately_by_header_limits() {
    let processor = DefaultMediaProcessor::new();
    let limits = MediaLimits::default();

    let bomb_png = make_fake_png_with_dimensions(60_000, 60_000);
    assert!(matches!(
        processor.probe_dimensions(&bomb_png, &limits),
        Err(CoreError::ImageLimitExceeded(_))
    ));
    assert!(matches!(
        processor
            .process_upload(
                Bytes::from(bomb_png.clone()),
                ProcessImageOptions {
                    strip_exif: true,
                    save_format: SaveFormat::Original,
                    save_quality: 82,
                    is_animated: false,
                    limits,
                },
            )
            .await,
        Err(CoreError::ImageLimitExceeded(_))
    ));
    assert!(matches!(
        processor
            .generate_variant(Bytes::from(bomb_png), VariantKey::Thumb, 400, 80, &limits)
            .await,
        Err(CoreError::ImageLimitExceeded(_))
    ));

    let bomb_jpeg = make_fake_jpeg_with_dimensions(50_000, 50_000);
    let jpeg_probe = processor.probe_dimensions(&bomb_jpeg, &limits);
    assert!(
        matches!(jpeg_probe, Err(CoreError::ImageLimitExceeded(_))),
        "expected ImageLimitExceeded for bomb jpeg, got: {jpeg_probe:?}"
    );

    // 16384 * 16384 = 268 MP > 50 MP default max_pixels.
    let bomb_webp = make_fake_webp_with_dimensions(16_384, 16_384);
    assert!(matches!(
        processor.probe_dimensions(&bomb_webp, &limits),
        Err(CoreError::ImageLimitExceeded(_))
    ));

    // Custom tight max_pixels rejects a small valid PNG cleanly.
    let small_png = make_png(&make_corner_image(50, 50));
    let tight_limits = MediaLimits {
        max_pixels: 1_000,
        max_dimension: 1_000,
        max_alloc_bytes: 1_024 * 1_024,
    };
    assert!(matches!(
        processor.probe_dimensions(&small_png, &tight_limits),
        Err(CoreError::ImageLimitExceeded(_))
    ));
}

#[tokio::test]
async fn malformed_webp_and_containers_return_errors_without_panic() {
    let processor = DefaultMediaProcessor::new();
    let limits = MediaLimits::default();

    let malformed_webps: &[&[u8]] = &[
        b"RIFF\x04\x00\x00\x00WEBP",
        b"RIFF\x14\x00\x00\x00WEBPVP8 \x08\x00\x00\x00\xDE\xAD\xBE\xEF\x00\x00\x00\x00",
        b"RIFF\x14\x00\x00\x00WEBPVP8L\x08\x00\x00\x00\x2F\xFF\xFF\xFF\xFF\xFF\xFF\xFF",
        b"RIFF\x16\x00\x00\x00WEBPVP8X\x0A\x00\x00\x00\x00\x00\x00\x00\xFF\xFF\xFF\xFF\xFF\xFF",
        b"RIFF\xFF\xFF\xFF\xFFWEBPVP8X\xFF\xFF\xFF\xFF\x00\x00\x00\x00",
    ];

    // Structurally malformed containers must also be rejected cleanly by `strip_webp_metadata`.
    for bad_container in [
        b"RIFF\x04\x00\x00\x00WEBP".as_slice(),
        b"RIFF\xFF\xFF\xFF\xFFWEBPVP8X\xFF\xFF\xFF\xFF\x00\x00\x00\x00".as_slice(),
        b"RIFF\x0E\x00\x00\x00WEBPVP8X\x02\x00\x00\x00\x00\x00".as_slice(),
    ] {
        assert!(
            strip_webp_metadata(bad_container).is_err(),
            "expected strip_webp_metadata to reject malformed container"
        );
    }

    // Corrupt VP8/VP8L/VP8X bitstreams may pass RIFF framing but must fail decoding cleanly.
    for (idx, payload) in malformed_webps.iter().enumerate() {
        let probe = processor.probe_dimensions(payload, &limits);
        assert!(
            matches!(
                probe,
                Err(CoreError::InvalidImage(_) | CoreError::ImageLimitExceeded(_))
            ),
            "malformed webp #{idx} probe returned unexpected result: {probe:?}"
        );
        let proc_res = processor
            .process_upload(
                Bytes::from_static(payload),
                ProcessImageOptions {
                    strip_exif: true,
                    save_format: SaveFormat::Webp,
                    save_quality: 80,
                    is_animated: false,
                    limits,
                },
            )
            .await;
        assert!(
            matches!(
                proc_res,
                Err(CoreError::InvalidImage(_) | CoreError::ImageLimitExceeded(_))
            ),
            "malformed webp #{idx} process_upload returned unexpected result: {proc_res:?}"
        );
    }

    assert!(strip_jpeg_metadata(b"\xFF\xD8\xFF\xE1\x00\x99").is_err());
    assert!(strip_png_metadata(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0DIHDR\x00").is_err());
}

// ---------------------------------------------------------------------------
// 6. Resizing (no upscale, aspect ratio, alpha) & semaphore concurrency
// ---------------------------------------------------------------------------

#[tokio::test]
async fn resize_preserves_aspect_never_upscales_and_respects_concurrency() {
    assert_eq!(fit_within(1200, 600, 400), (400, 200));
    assert_eq!(fit_within(600, 1200, 400), (200, 400));
    assert_eq!(fit_within(120, 80, 400), (120, 80));

    let processor = DefaultMediaProcessor::with_concurrency(1);
    assert_eq!(processor.available_decode_permits(), 1);

    let wide = make_png(&make_corner_image(640, 320));
    let small = make_png(&DynamicImage::ImageRgba8(RgbaImage::from_pixel(
        100,
        60,
        Rgba([10, 200, 50, 128]),
    )));

    let limits = MediaLimits::default();
    let (v1, v2) = tokio::join!(
        processor.generate_variant(
            Bytes::from(wide),
            VariantKey::Thumb,
            320,
            82,
            &limits,
        ),
        processor.generate_variant(
            Bytes::from(small),
            VariantKey::Medium,
            400,
            82,
            &limits,
        ),
    );

    let v1 = v1.expect("wide variant");
    assert_eq!(v1.variant_key, VariantKey::Thumb);
    assert_eq!((v1.width, v1.height), (320, 160));
    assert_eq!(v1.mime, "image/webp");
    assert_eq!(v1.ext, "webp");

    let v2 = v2.expect("small variant");
    assert_eq!(v2.variant_key, VariantKey::Medium);
    assert_eq!((v2.width, v2.height), (100, 60)); // never upscaled!
    let dec = zenwebp::WebPDecoder::build(&v2.bytes).unwrap();
    assert!(dec.has_alpha());
    assert_eq!(processor.available_decode_permits(), 1);
}

// ---------------------------------------------------------------------------
// 7. PoC #2 smoke benchmark (synthetic sample only)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn poc2_zenwebp_resize_and_encode_smoke_benchmark() {
    let synthetic = make_synthetic_photo(1280, 960);
    let png_bytes = make_png(&synthetic);
    let limits = MediaLimits::default();
    let processor = DefaultMediaProcessor::new();

    let t_lossy_82 = Instant::now();
    let webp_82 = encode_webp_lossy(&synthetic, 82, None, &limits).expect("webp lossy q82");
    let d_lossy_82 = t_lossy_82.elapsed();

    let t_lossless = Instant::now();
    let webp_ll = encode_webp_lossless(&synthetic, None, &limits).expect("webp lossless");
    let d_lossless = t_lossless.elapsed();

    let t_thumb = Instant::now();
    let thumb = processor
        .generate_variant(Bytes::from(png_bytes.clone()), VariantKey::Thumb, 400, 82, &limits)
        .await
        .expect("generate thumb");
    let d_thumb = t_thumb.elapsed();

    let t_medium = Instant::now();
    let medium = processor
        .generate_variant(Bytes::from(png_bytes.clone()), VariantKey::Medium, 1280, 85, &limits)
        .await
        .expect("generate medium");
    let d_medium = t_medium.elapsed();

    assert_eq!((thumb.width, thumb.height), (400, 300));
    assert_eq!((medium.width, medium.height), (1280, 960));
    assert!(webp_82.len() < png_bytes.len());
    assert_eq!(
        zenwebp::WebPDecoder::build(&webp_82).unwrap().dimensions(),
        (1280, 960)
    );
    assert_eq!(
        zenwebp::WebPDecoder::build(&webp_ll).unwrap().dimensions(),
        (1280, 960)
    );

    eprintln!(
        "[PoC #2 synthetic 1280x960 gradient+texture sample]\n\
         - PNG input:            {} bytes\n\
         - zenwebp lossy q=82:   {} bytes ({:.1}% of PNG), {:.2} ms\n\
         - zenwebp lossless:     {} bytes ({:.1}% of PNG), {:.2} ms\n\
         - thumb 400x300 q=82:   {} bytes, {:.2} ms (decode+resize+encode)\n\
         - medium 1280x960 q=85: {} bytes, {:.2} ms (decode+encode)",
        png_bytes.len(),
        webp_82.len(),
        (webp_82.len() as f64 / png_bytes.len() as f64) * 100.0,
        d_lossy_82.as_secs_f64() * 1000.0,
        webp_ll.len(),
        (webp_ll.len() as f64 / png_bytes.len() as f64) * 100.0,
        d_lossless.as_secs_f64() * 1000.0,
        thumb.bytes.len(),
        d_thumb.as_secs_f64() * 1000.0,
        medium.bytes.len(),
        d_medium.as_secs_f64() * 1000.0,
    );
}
