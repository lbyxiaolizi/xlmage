//! Embedded root-path SPA host powered by `rust-embed 8.14.0`.
//!
//! Caching, fallback, and security rules (`docs/design.md` 8.2):
//! - `index.html` and SPA fallback routes (`/`, `/explore`, `/history`, `/login`,
//!   `/register`, `/api-docs`, `/admin`, `/admin/*`) return `Cache-Control: no-cache`,
//!   `ADMIN_CSP`, and a content `ETag` (304 on match) computed over the HTML **after**
//!   escaping and injecting `site_name` (`<title>`) and `site_description` (`<meta name="description">`).
//! - `snippets/*` (wasm-bindgen hashes folder by crate/file/index, NOT content) and
//!   `hasher/*` (stable unhashed filenames) return `Cache-Control: no-cache` + `ETag` (304 on match)
//!   so upgrades never brick browsers via stale `immutable` SRI mismatches.
//! - Content-hashed root assets (`boot-*.js`, `styles-*.css`, `xlmage-web-*.js`,
//!   `xlmage-web-*_bg.wasm`) return `Cache-Control: public, max-age=31536000, immutable`.
//! - Missing paths with a file extension (e.g. `/missing.wasm`, `/admin/missing.wasm`)
//!   and unknown reserved prefixes (`/api/*`, `/i/*`, `/s/*`, `/r/*`) **MUST** return
//!   `404 Not Found`, never `200 index.html`.
//! - Strictly omits `COOP` / `COEP` headers so external CDN/OSS previews never break.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::Response;
use rust_embed::Embed;
use xlmage_core::security::sha256_hex;

use crate::state::AppState;
use crate::urls::escape_html_attr;

/// Embedded frontend static assets built from `crates/xlmage-web/dist`.
#[derive(Embed)]
#[folder = "../xlmage-web/dist"]
pub struct AdminAssets;

const ADMIN_CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' http: https: data: blob:; connect-src 'self'; worker-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'self'";
const DEFAULT_SITE_DESCRIPTION: &str = "基于 Rust 构建的轻量、安全、单二进制自托管图床。";

pub async fn serve_spa_index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    serve_index_html(&state, &headers, false).await
}

pub async fn serve_admin_index(State(state): State<AppState>, headers: HeaderMap) -> Response {
    serve_index_html(&state, &headers, false).await
}

pub async fn serve_admin_asset(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(raw_path): Path<String>,
) -> Response {
    serve_asset_path(&state, &headers, &raw_path, false, false).await
}

/// Root `.fallback(...)` serving content-hashed root assets, `/snippets/*`, `/hasher/*`,
/// and strictly returning `404` for reserved server prefixes, path traversal, non-GET/HEAD
/// methods, and missing extensioned asset requests.
pub async fn serve_spa_asset(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return not_found_response();
    }
    let head_only = method == Method::HEAD;
    serve_asset_path(&state, &headers, uri.path(), true, head_only).await
}

fn is_reserved_prefix(path: &str) -> bool {
    matches!(path, "api" | "i" | "s" | "r")
        || path.starts_with("api/")
        || path.starts_with("i/")
        || path.starts_with("s/")
        || path.starts_with("r/")
}

fn has_unsafe_path_pattern(raw_path: &str, trimmed: &str) -> bool {
    let raw_lower = raw_path.to_ascii_lowercase();
    trimmed.contains("..")
        || trimmed.contains('\\')
        || trimmed.chars().any(char::is_control)
        || raw_lower.contains("%2e%2e")
        || raw_lower.contains("%5c")
        || raw_lower.contains("%00")
}

async fn serve_asset_path(
    state: &AppState,
    headers: &HeaderMap,
    raw_path: &str,
    enforce_reserved_prefixes: bool,
    head_only: bool,
) -> Response {
    let path = raw_path.trim_start_matches('/');
    if has_unsafe_path_pattern(raw_path, path) {
        return not_found_response();
    }
    if path.is_empty() {
        return serve_index_html(state, headers, head_only).await;
    }
    if enforce_reserved_prefixes && is_reserved_prefix(path) {
        return not_found_response();
    }

    if let Some(asset) = AdminAssets::get(path) {
        let mime = guess_mime(path);
        if mime.starts_with("text/html") {
            let raw_html = String::from_utf8_lossy(&asset.data);
            return render_injected_html(state, headers, &raw_html, head_only).await;
        }
        let is_unhashed = path.starts_with("snippets/") || path.starts_with("hasher/");
        let cache_control = if is_unhashed {
            "no-cache"
        } else {
            "public, max-age=31536000, immutable"
        };
        let bytes = asset.data.into_owned();
        return build_cached_response(headers, bytes, mime, cache_control, false, head_only);
    }

    // Security/correctness invariant: missing extensioned assets MUST return 404!
    let last_segment = path.rsplit('/').next().unwrap_or(path);
    if last_segment.contains('.') {
        return not_found_response();
    }

    serve_index_html(state, headers, head_only).await
}

async fn serve_index_html(state: &AppState, headers: &HeaderMap, head_only: bool) -> Response {
    let Some(index) = AdminAssets::get("index.html") else {
        return not_found_response();
    };
    let raw_html = String::from_utf8_lossy(&index.data);
    render_injected_html(state, headers, &raw_html, head_only).await
}

async fn render_injected_html(
    state: &AppState,
    headers: &HeaderMap,
    raw_html: &str,
    head_only: bool,
) -> Response {
    let settings = state.system_settings().await.unwrap_or_default();
    let injected = inject_site_meta(
        raw_html,
        &settings.site_name,
        settings.site_description.as_deref(),
    );
    build_cached_response(
        headers,
        injected.into_bytes(),
        "text/html; charset=utf-8",
        "no-cache",
        true,
        head_only,
    )
}

fn build_cached_response(
    headers: &HeaderMap,
    bytes: Vec<u8>,
    mime: &'static str,
    cache_control: &'static str,
    include_csp: bool,
    head_only: bool,
) -> Response {
    let etag = format!("\"{}\"", &sha256_hex(&bytes)[..32]);
    if let Some(if_none_match) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        && if_none_match
            .split(',')
            .map(str::trim)
            .any(|cand| cand == "*" || cand == etag)
    {
        let mut resp = Response::new(axum::body::Body::empty());
        *resp.status_mut() = StatusCode::NOT_MODIFIED;
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(cache_control),
        );
        if let Ok(val) = HeaderValue::from_str(&etag) {
            resp.headers_mut().insert(header::ETAG, val);
        }
        return resp;
    }

    let body = if head_only {
        axum::body::Body::empty()
    } else {
        axum::body::Body::from(bytes)
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    if let Ok(val) = HeaderValue::from_str(&etag) {
        resp.headers_mut().insert(header::ETAG, val);
    }
    if include_csp {
        resp.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(ADMIN_CSP),
        );
    }
    resp
}

/// Safely escapes and injects `<title>` and `<meta name="description">` into the SPA shell HTML.
/// Zero inline `<script>` tags are emitted.
fn inject_site_meta(html: &str, site_name: &str, site_description: Option<&str>) -> String {
    let safe_title = escape_html_attr(site_name);
    let desc_raw = site_description
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(DEFAULT_SITE_DESCRIPTION);
    let safe_desc = escape_html_attr(desc_raw);
    let title_tag = format!("<title>{safe_title}</title>");
    let meta_tag = format!("<meta name=\"description\" content=\"{safe_desc}\" />");

    let lower = html.to_ascii_lowercase();
    let mut out = if let Some((start, end)) = find_title_span(&lower) {
        let mut s = String::with_capacity(html.len() + title_tag.len() + meta_tag.len());
        s.push_str(&html[..start]);
        s.push_str(&title_tag);
        s.push_str(&html[end..]);
        s
    } else {
        html.to_string()
    };

    let out_lower = out.to_ascii_lowercase();
    if let Some((start, end)) = find_meta_description_span(&out_lower) {
        let mut replaced = String::with_capacity(out.len() + meta_tag.len());
        replaced.push_str(&out[..start]);
        replaced.push_str(&meta_tag);
        replaced.push_str(&out[end..]);
        return replaced;
    }

    if let Some(title_end) = out_lower.find("</title>").map(|p| p + "</title>".len()) {
        out.insert_str(title_end, &format!("\n    {meta_tag}"));
    } else if let Some(head_end) = out_lower.find("</head>") {
        out.insert_str(head_end, &format!("    {title_tag}\n    {meta_tag}\n  "));
    }
    out
}

fn find_title_span(lower: &str) -> Option<(usize, usize)> {
    let open = lower.find("<title")?;
    let rest = &lower[open..];
    let after_open = rest.find('>')?;
    let close_rel = rest[after_open + 1..].find("</title>")?;
    Some((open, open + after_open + 1 + close_rel + "</title>".len()))
}

fn is_meta_description_tag(tag: &str) -> bool {
    if tag.contains("name=\"description\"") || tag.contains("name='description'") {
        return true;
    }
    let needle = "name=description";
    let mut off = 0;
    while let Some(rel) = tag[off..].find(needle) {
        let pos = off + rel;
        let prev = tag[..pos].chars().next_back();
        let next = tag[pos + needle.len()..].chars().next();
        if prev.is_some_and(char::is_whitespace)
            && next.is_some_and(|c| c.is_whitespace() || c == '>' || c == '/')
        {
            return true;
        }
        off = pos + needle.len();
    }
    false
}

fn find_meta_description_span(lower: &str) -> Option<(usize, usize)> {
    let mut offset = 0;
    while let Some(rel) = lower[offset..].find("<meta") {
        let start = offset + rel;
        let end_rel = lower[start..].find('>')?;
        let end = start + end_rel + 1;
        if is_meta_description_tag(&lower[start..end]) {
            return Some((start, end));
        }
        offset = end;
    }
    None
}

fn not_found_response() -> Response {
    let mut resp = Response::new(axum::body::Body::from("Not Found"));
    *resp.status_mut() = StatusCode::NOT_FOUND;
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/plain; charset=utf-8"),
    );
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store"),
    );
    resp
}

fn guess_mime(path: &str) -> &'static str {
    let ext = path
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "wasm" => "application/wasm",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "map" => "application/json; charset=utf-8",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::inject_site_meta;

    #[test]
    fn inject_site_meta_replaces_title_and_existing_description_with_escaping() {
        let html = r#"<!doctype html><html><head><title>Old</title><meta name="description" content="old"></head><body></body></html>"#;
        let out = inject_site_meta(html, "My <Site>", Some("Desc \"quoted\" & <tag>"));
        assert!(out.contains("<title>My &lt;Site&gt;</title>"));
        assert!(out.contains(r#"<meta name="description" content="Desc &quot;quoted&quot; &amp; &lt;tag&gt;" />"#));
        assert!(!out.contains("content=\"old\""));
        assert_eq!(out.matches("<meta name=\"description\"").count(), 1);
    }

    #[test]
    fn inject_site_meta_works_on_minified_html_without_meta() {
        let html = r#"<!doctype html><html lang=zh-CN><meta charset=utf-8><title>xlmage Admin</title><script type="module" src="/boot-123.js"></script></head><body></body></html>"#;
        let out = inject_site_meta(html, "xlmage", None);
        assert!(out.contains("<title>xlmage</title>"));
        assert!(out.contains(r#"<meta name="description" content="基于 Rust 构建的轻量、安全、单二进制自托管图床。" />"#));
        assert!(out.contains(r#"src="/boot-123.js""#));
    }
}
