//! Shared formatting, URL, and copy helper utilities.

use leptos::prelude::*;
use xlmage_shared::{ImageState, ImageVisibility, JobState};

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
