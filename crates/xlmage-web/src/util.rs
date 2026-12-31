//! Shared formatting, URL, and copy helper utilities.

use std::collections::{BTreeSet, HashSet};

use leptos::prelude::*;
use xlmage_shared::{ImageState, ImageSummaryDto, ImageVisibility, JobState, ShortId};

use crate::js;
use crate::state::{AppState, ToastKind};

/// Registers an Escape key listener (cleaned up on unmount) that runs only when CommandPalette is closed.
pub fn bind_escape_close(state: AppState, mut on_escape: impl FnMut() + 'static) {
    let guard: StoredValue<Option<js::ListenerGuard>, LocalStorage> = StoredValue::new_local(Some(
        js::ListenerGuard::window_keydown(move |ev| {
            if ev.key() == "Escape" && !state.cmdk_open.try_get_untracked().unwrap_or(false) {
                on_escape();
            }
        }),
    ));
    on_cleanup(move || {
        let _ = guard.try_update_value(|g| {
            let _ = g.take();
        });
    });
}

pub fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GiB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}

/// Computes a safe `[0.0, 100.0]` percentage width for Swiss horizontal rule bars.
pub fn bar_width_pct(value: u64, max: u64) -> f64 {
    if max == 0 || value == 0 {
        return 0.0;
    }
    ((value as f64 / max as f64) * 100.0).clamp(0.0, 100.0)
}

/// Formats a percentage in `[0.0, 100.0]` with one decimal place, clamping non-finite inputs to `0.0%`.
pub fn format_pct(pct: f64) -> String {
    if !pct.is_finite() {
        return "0.0%".to_string();
    }
    format!("{:.1}%", pct.clamp(0.0, 100.0))
}

pub fn short_time(rfc3339: &str) -> String {
    if rfc3339.len() >= 19
        && rfc3339.is_char_boundary(10)
        && rfc3339.is_char_boundary(11)
        && rfc3339.is_char_boundary(19)
    {
        let d = &rfc3339[0..10];
        let t = &rfc3339[11..19];
        format!("{d} {t}")
    } else {
        rfc3339.to_string()
    }
}

pub fn short_opt_time(opt: Option<&str>) -> String {
    opt.map(short_time).unwrap_or_else(|| "—".to_string())
}

pub fn visibility_badge_class(vis: ImageVisibility) -> &'static str {
    match vis {
        ImageVisibility::Public => "badge badge-success",
        ImageVisibility::Private => "badge badge-warning",
        ImageVisibility::Unlisted => "badge",
    }
}

pub fn image_state_badge_class(st: ImageState) -> &'static str {
    match st {
        ImageState::Active => "badge badge-primary",
        ImageState::PendingUpload => "badge badge-warning",
        ImageState::Quarantined => "badge badge-warning",
        ImageState::Deleting | ImageState::Deleted => "badge badge-danger",
        ImageState::Expired => "badge",
    }
}

pub fn job_state_badge_class(st: JobState) -> &'static str {
    match st {
        JobState::Queued => "badge",
        JobState::Running => "badge badge-primary",
        JobState::Done => "badge badge-success",
        JobState::Failed => "badge badge-danger",
    }
}

pub fn copy_with_toast(state: AppState, text: String, ok_msg: &'static str, fail_msg: &'static str) {
    leptos::task::spawn_local(async move {
        if js::copy_text(&text).await {
            state.toast(ToastKind::Success, ok_msg);
        } else {
            state.toast(ToastKind::Error, fail_msg);
        }
    });
}

pub fn opt_nonempty(s: String) -> Option<String> {
    let t = s.trim();
    if t.is_empty() {
        None
    } else {
        Some(t.to_string())
    }
}

pub fn typora_cli_snippet(base_url: &str) -> String {
    let base = if base_url.trim().is_empty() {
        js::origin()
    } else {
        base_url.trim().trim_end_matches('/').to_string()
    };
    format!("XLMAGE_SERVER_URL=\"{base}\" XLMAGE_TOKEN=\"<YOUR_API_TOKEN>\" xlmage upload")
}

pub fn parse_positive_u64(raw: &str) -> Option<u64> {
    let t = raw.trim();
    if t.is_empty() {
        return None;
    }
    t.parse::<u64>().ok().filter(|&v| v > 0)
}

pub fn parse_i64(raw: &str) -> Option<i64> {
    raw.trim().parse::<i64>().ok()
}

pub fn format_dimensions(w: Option<u32>, h: Option<u32>) -> String {
    match (w, h) {
        (Some(width), Some(height)) => format!("{width}×{height}"),
        _ => "—".to_string(),
    }
}

/// Validates basic `key_template` client-side by reusing `xlmage-shared`.
pub fn validate_template_str(raw: &str) -> Result<xlmage_shared::KeyTemplate, String> {
    xlmage_shared::KeyTemplate::parse(raw.trim()).map_err(|e| e.to_string())
}

pub fn safe_json_pretty(val: &serde_json::Value) -> String {
    serde_json::to_string_pretty(val).unwrap_or_else(|_| val.to_string())
}

pub fn mime_short_label(mime: &str) -> &'static str {
    match mime.trim().to_ascii_lowercase().as_str() {
        "image/jpeg" | "image/jpg" => "JPEG",
        "image/png" => "PNG",
        "image/webp" => "WEBP",
        "image/gif" => "GIF",
        "image/avif" => "AVIF",
        "image/svg+xml" => "SVG",
        "image/bmp" => "BMP",
        "image/tiff" => "TIFF",
        _ => "IMG",
    }
}

pub fn format_allowed_mimes(mimes: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for m in mimes {
        let lbl = match m.trim().to_ascii_lowercase().as_str() {
            "image/jpeg" | "image/jpg" => "JPEG".to_string(),
            "image/png" => "PNG".to_string(),
            "image/webp" => "WEBP".to_string(),
            "image/gif" => "GIF".to_string(),
            "image/avif" => "AVIF".to_string(),
            "image/svg+xml" => "SVG".to_string(),
            other => other.trim_start_matches("image/").to_ascii_uppercase(),
        };
        if !lbl.is_empty() && !out.contains(&lbl) {
            out.push(lbl);
        }
    }
    out
}

#[allow(dead_code)]
pub fn abs_url(path_or_url: &str) -> String {
    if path_or_url.starts_with("http://") || path_or_url.starts_with("https://") {
        path_or_url.to_string()
    } else {
        let origin = js::origin();
        if path_or_url.starts_with('/') {
            format!("{origin}{path_or_url}")
        } else {
            format!("{origin}/{path_or_url}")
        }
    }
}

/// Parses one or more image/album `ShortId`s separated by commas (ASCII/Chinese), whitespace, or newlines,
/// deduplicating while preserving first-seen order.
pub fn parse_short_id_list(input: &str) -> Result<Vec<ShortId>, String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in input.split(|c: char| c == ',' || c == '，' || c.is_whitespace()) {
        let token = raw.trim();
        if token.is_empty() {
            continue;
        }
        let sid = ShortId::parse(token)
            .map_err(|_| format!("Invalid ID: {token}"))?;
        if seen.insert(sid.as_str().to_string()) {
            out.push(sid);
        }
    }
    if out.is_empty() {
        return Err("At least one valid ID is required".to_string());
    }
    Ok(out)
}

/// Formats newline-separated direct URLs or Markdown image links for selected items in page order.
pub fn format_batch_image_links(
    items: &[ImageSummaryDto],
    selected: &BTreeSet<String>,
    markdown: bool,
) -> String {
    items
        .iter()
        .filter(|img| selected.contains(img.id.as_str()))
        .map(|img| {
            if markdown {
                let alt = img.filename.replace(['[', ']', '\r', '\n'], "");
                format!("![{alt}]({})", img.url)
            } else {
                img.url.clone()
            }
        })
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_image(id: &str, filename: &str, url: &str) -> ImageSummaryDto {
        ImageSummaryDto {
            id: ShortId::parse(id).unwrap(),
            filename: filename.to_string(),
            mime: "image/png".to_string(),
            size: 123,
            width: Some(10),
            height: Some(10),
            is_animated: false,
            visibility: ImageVisibility::Public,
            state: ImageState::Active,
            url: url.to_string(),
            viewer_url: format!("https://example.com/i/{id}"),
            thumbnail_url: format!("https://example.com/r/{id}/thumb"),
            medium_url: format!("https://example.com/r/{id}/medium"),
            expires_at: None,
            created_at: "2026-01-01T00:00:00.000Z".to_string(),
        }
    }

    #[test]
    fn parse_short_id_list_splits_and_deduplicates() {
        let parsed =
            parse_short_id_list("a9K2xP7mQ4nR, b8L3yQ6nR5pS，a9K2xP7mQ4nR\n c7M4zR5pS6qT  ").unwrap();
        let strs: Vec<&str> = parsed.iter().map(|s| s.as_str()).collect();
        assert_eq!(strs, vec!["a9K2xP7mQ4nR", "b8L3yQ6nR5pS", "c7M4zR5pS6qT"]);
        assert!(parse_short_id_list(" , \n ").is_err());
        assert!(parse_short_id_list("a9K2xP7mQ4nR bad!").is_err());
    }

    #[test]
    fn format_batch_image_links_preserves_order_and_escapes_alt() {
        let items = vec![
            sample_image("a9K2xP7mQ4nR", "a[1].png", "https://example.com/r/a9K2xP7mQ4nR"),
            sample_image("b8L3yQ6nR5pS", "b.png", "https://example.com/r/b8L3yQ6nR5pS"),
            sample_image("c7M4zR5pS6qT", "c.png", "https://example.com/r/c7M4zR5pS6qT"),
        ];
        let mut selected = BTreeSet::new();
        selected.insert("c7M4zR5pS6qT".to_string());
        selected.insert("a9K2xP7mQ4nR".to_string());

        assert_eq!(
            format_batch_image_links(&items, &selected, false),
            "https://example.com/r/a9K2xP7mQ4nR\nhttps://example.com/r/c7M4zR5pS6qT"
        );
        assert_eq!(
            format_batch_image_links(&items, &selected, true),
            "![a1.png](https://example.com/r/a9K2xP7mQ4nR)\n![c.png](https://example.com/r/c7M4zR5pS6qT)"
        );
    }

    #[test]
    fn bar_width_pct_handles_zero_and_bounds() {
        assert_eq!(bar_width_pct(0, 0), 0.0);
        assert_eq!(bar_width_pct(10, 0), 0.0);
        assert_eq!(bar_width_pct(0, 100), 0.0);
        assert!((bar_width_pct(25, 100) - 25.0).abs() < 1e-9);
        assert_eq!(bar_width_pct(200, 100), 100.0);
    }

    #[test]
    fn format_pct_sanitizes_and_clamps() {
        assert_eq!(format_pct(f64::NAN), "0.0%");
        assert_eq!(format_pct(f64::INFINITY), "0.0%");
        assert_eq!(format_pct(-5.2), "0.0%");
        assert_eq!(format_pct(0.0), "0.0%");
        assert_eq!(format_pct(37.46), "37.5%");
        assert_eq!(format_pct(140.0), "100.0%");
    }
}
