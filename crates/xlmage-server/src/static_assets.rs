//! Embedded root-path SPA host powered by `rust-embed 8.14.0` with zero-copy startup
//! asset precomputation, deterministic `.gz` sidecar negotiation, and cached HTML injection.
//!
//! Caching, fallback, and security rules (`docs/design.md` 8.2):
//! - `index.html` and SPA fallback routes (`/`, `/explore`, `/history`, `/login`,
//!   `/register`, `/api-docs`, `/admin`, `/admin/*`) return `Cache-Control: no-cache`,
//!   `ADMIN_CSP`, `Vary: Accept-Encoding`, and a content `ETag` (304 on match) computed
//!   over the HTML **after** escaping and injecting `site_name` (`<title>`) and
//!   `site_description` (`<meta name="description">`).
//! - `snippets/*` (wasm-bindgen hashes folder by crate/file/index, NOT content) and
//!   `hasher/*` (stable unhashed filenames) return `Cache-Control: no-cache` + `ETag` (304 on match)
//!   so upgrades never brick browsers via stale `immutable` SRI mismatches.
//! - Content-hashed root assets (`boot-*.js`, `styles-*.css`, `xlmage-web-*.js`,
//!   `xlmage-web-*_bg.wasm`) return `Cache-Control: public, max-age=31536000, immutable`.
//! - Direct requests to `/*.gz` sidecars, missing paths with a file extension
//!   (e.g. `/missing.wasm`, `/admin/missing.wasm`), and unknown reserved prefixes
//!   (`/api/*`, `/i/*`, `/s/*`, `/r/*`) **MUST** return `404 Not Found`, never `200 index.html`.
//! - Strictly omits `COOP` / `COEP` headers so external CDN/OSS previews never break.

use std::borrow::Cow;
use std::collections::HashMap;
use std::io::Write as _;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::Response;
use bytes::Bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use rust_embed::Embed;
use xlmage_core::security::sha256_hex;

use crate::state::{AppState, CachedIndexHtml};
use crate::urls::escape_html_attr;

/// Embedded frontend static assets built from `crates/xlmage-web/dist`.
#[derive(Embed)]
#[folder = "../xlmage-web/dist"]
pub struct AdminAssets;

const ADMIN_CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' http: https: data: blob:; connect-src 'self'; worker-src 'self'; object-src 'none'; frame-ancestors 'none'; base-uri 'self'";
const DEFAULT_SITE_DESCRIPTION: &str = "基于 Rust 构建的轻量、安全、单二进制自托管图床。";
const RENDERED_INDEX_TTL: Duration = Duration::from_secs(300);

#[derive(Clone, Debug)]
struct PrecomputedAsset {
    raw: Bytes,
    gzip: Option<Bytes>,
    etag_raw: HeaderValue,
    etag_raw_str: String,
    etag_gz: Option<(HeaderValue, String)>,
    mime: &'static str,
    cache_control: &'static str,
}

static ASSET_CACHE: OnceLock<HashMap<String, PrecomputedAsset>> = OnceLock::new();

fn asset_cache() -> &'static HashMap<String, PrecomputedAsset> {
    ASSET_CACHE.get_or_init(build_asset_cache)
}

fn make_etag_pair(bytes: &[u8], suffix: &str) -> (HeaderValue, String) {
    let etag_str = format!("\"{}{suffix}\"", &sha256_hex(bytes)[..32]);
    let header_val = HeaderValue::from_str(&etag_str)
        .unwrap_or_else(|_| HeaderValue::from_static("\"invalid\""));
    (header_val, etag_str)
}

fn embedded_bytes(data: Cow<'static, [u8]>) -> Bytes {
    match data {
        Cow::Borrowed(bytes) => Bytes::from_static(bytes),
        Cow::Owned(bytes) => Bytes::from(bytes),
    }
}

fn build_asset_cache() -> HashMap<String, PrecomputedAsset> {
    let mut map = HashMap::new();
    for raw_path in AdminAssets::iter() {
        let path = raw_path.as_ref();
        if path == "index.html" || path.ends_with(".gz") {
            continue;
        }
        let Some(asset) = AdminAssets::get(path) else {
            continue;
        };
        let raw = embedded_bytes(asset.data);
        let (etag_raw, etag_raw_str) = make_etag_pair(&raw, "");

        let gz_path = format!("{path}.gz");
        let (gzip, etag_gz) = match AdminAssets::get(&gz_path) {
            Some(gz_asset) => {
                let gz_bytes = embedded_bytes(gz_asset.data);
                let pair = make_etag_pair(&gz_bytes, "-gz");
                (Some(gz_bytes), Some(pair))
            }
            None => (None, None),
        };

        let is_unhashed = path.starts_with("snippets/") || path.starts_with("hasher/");
        let cache_control = if is_unhashed {
            "no-cache"
        } else {
            "public, max-age=31536000, immutable"
        };

        map.insert(
            path.to_string(),
            PrecomputedAsset {
                raw,
                gzip,
                etag_raw,
                etag_raw_str,
                etag_gz,
                mime: guess_mime(path),
                cache_control,
            },
        );
    }
    map
}

pub async fn serve_spa_index(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    serve_index_html(&state, &headers, method == Method::HEAD).await
}

pub async fn serve_admin_index(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    serve_index_html(&state, &headers, method == Method::HEAD).await
}

pub async fn serve_admin_asset(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    Path(raw_path): Path<String>,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return not_found_response();
    }
    serve_asset_path(&state, &headers, &raw_path, false, method == Method::HEAD).await
}

/// Root `.fallback(...)` serving content-hashed root assets, `/snippets/*`, `/hasher/*`,
/// and strictly returning `404` for reserved server prefixes, path traversal, `.gz` sidecars,
/// non-GET/HEAD methods, and missing extensioned asset requests.
pub async fn serve_spa_asset(
    State(state): State<AppState>,
    method: Method,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return not_found_response();
    }
    serve_asset_path(&state, &headers, uri.path(), true, method == Method::HEAD).await
}

fn is_reserved_prefix(path: &str) -> bool {
    matches!(path, "api" | "compat" | "i" | "s" | "r" | "metrics")
        || path.starts_with("api/")
        || path.starts_with("compat/")
        || path.starts_with("i/")
        || path.starts_with("s/")
        || path.starts_with("r/")
        || path.starts_with("metrics/")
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
    if path.is_empty() || path == "index.html" {
        return serve_index_html(state, headers, head_only).await;
    }
    if path.ends_with(".gz") {
        return not_found_response();
    }
    if enforce_reserved_prefixes && is_reserved_prefix(path) {
        return not_found_response();
    }

    if let Some(asset) = asset_cache().get(path) {
        return build_negotiated_response(
            headers,
            &asset.raw,
            asset.gzip.as_ref(),
            &asset.etag_raw,
            &asset.etag_raw_str,
            asset.etag_gz.as_ref(),
            asset.mime,
            asset.cache_control,
            false,
            head_only,
        );
    }

    // Security/correctness invariant: missing extensioned assets MUST return 404!
    let last_segment = path.rsplit('/').next().unwrap_or(path);
    if last_segment.contains('.') {
        return not_found_response();
    }

    serve_index_html(state, headers, head_only).await
}

async fn serve_index_html(state: &AppState, headers: &HeaderMap, head_only: bool) -> Response {
    if let Some(cached) = load_fresh_rendered_index(state).await {
        return respond_with_cached_index(headers, &cached, head_only);
    }

    let Some(index) = AdminAssets::get("index.html") else {
        return not_found_response();
    };
    let raw_html = String::from_utf8_lossy(&index.data);
    let settings = state.system_settings().await.unwrap_or_default();
    let injected = inject_site_meta(
        &raw_html,
        &settings.site_name,
        settings.site_description.as_deref(),
    );
    let compiled = compile_cached_index_html(Bytes::from(injected.into_bytes()));
    let resp = respond_with_cached_index(headers, &compiled, head_only);
    *state.caches.rendered_index.write().await = Some(compiled);
    resp
}

async fn load_fresh_rendered_index(state: &AppState) -> Option<CachedIndexHtml> {
    let guard = state.caches.rendered_index.read().await;
    guard
        .as_ref()
        .filter(|entry| entry.cached_at.elapsed() < RENDERED_INDEX_TTL)
        .cloned()
}

fn compile_cached_index_html(raw: Bytes) -> CachedIndexHtml {
    let (etag_raw, etag_raw_str) = make_etag_pair(&raw, "");
    let gzip = gzip_compress_bytes(&raw).filter(|gz| gz.len() < raw.len());
    let etag_gz = gzip.as_ref().map(|gz| make_etag_pair(gz, "-gz"));
    CachedIndexHtml {
        raw,
        gzip,
        etag_raw,
        etag_raw_str,
        etag_gz,
        cached_at: Instant::now(),
    }
}

fn gzip_compress_bytes(raw: &[u8]) -> Option<Bytes> {
    let mut enc = GzEncoder::new(Vec::with_capacity(raw.len() / 2), Compression::best());
    enc.write_all(raw).ok()?;
    enc.finish().ok().map(Bytes::from)
}

fn respond_with_cached_index(
    headers: &HeaderMap,
    cached: &CachedIndexHtml,
    head_only: bool,
) -> Response {
    build_negotiated_response(
        headers,
        &cached.raw,
        cached.gzip.as_ref(),
        &cached.etag_raw,
        &cached.etag_raw_str,
        cached.etag_gz.as_ref(),
        "text/html; charset=utf-8",
        "no-cache",
        true,
        head_only,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_negotiated_response(
    headers: &HeaderMap,
    raw: &Bytes,
    gzip: Option<&Bytes>,
    etag_raw: &HeaderValue,
    etag_raw_str: &str,
    etag_gz: Option<&(HeaderValue, String)>,
    mime: &'static str,
    cache_control: &'static str,
    include_csp: bool,
    head_only: bool,
) -> Response {
    let use_gzip = gzip.is_some() && etag_gz.is_some() && accepts_gzip(headers);
    let (payload, etag_header, etag_str) = match (use_gzip, gzip, etag_gz) {
        (true, Some(gz), Some((val, s))) => (gz, val, s.as_str()),
        _ => (raw, etag_raw, etag_raw_str),
    };

    if matches_if_none_match(headers, etag_str) {
        let mut resp = Response::new(Body::empty());
        *resp.status_mut() = StatusCode::NOT_MODIFIED;
        resp.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static(cache_control),
        );
        resp.headers_mut()
            .insert(header::ETAG, etag_header.clone());
        resp.headers_mut()
            .insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
        if include_csp {
            resp.headers_mut().insert(
                header::CONTENT_SECURITY_POLICY,
                HeaderValue::from_static(ADMIN_CSP),
            );
        }
        return resp;
    }

    let body = if head_only {
        Body::empty()
    } else {
        Body::from(payload.clone())
    };
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    resp.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static(cache_control),
    );
    resp.headers_mut()
        .insert(header::ETAG, etag_header.clone());
    resp.headers_mut()
        .insert(header::VARY, HeaderValue::from_static("Accept-Encoding"));
    if let Ok(len_val) = HeaderValue::from_str(&payload.len().to_string()) {
        resp.headers_mut().insert(header::CONTENT_LENGTH, len_val);
    }
    if use_gzip {
        resp.headers_mut()
            .insert(header::CONTENT_ENCODING, HeaderValue::from_static("gzip"));
    }
    if include_csp {
        resp.headers_mut().insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(ADMIN_CSP),
        );
    }
    resp
}

/// Checks whether the client explicitly accepts `gzip` without `q=0`.
fn accepts_gzip(headers: &HeaderMap) -> bool {
    let mut wildcard_allowed = false;
    for raw in headers.get_all(header::ACCEPT_ENCODING) {
        let Ok(val) = raw.to_str() else {
            continue;
        };
        for item in val.split(',') {
            let mut parts = item.split(';');
            let coding = parts.next().map(str::trim).unwrap_or("");
            if coding.is_empty() {
                continue;
            }
            let q_positive = parts.fold(true, |acc, param| {
                let p = param.trim();
                if let Some(q_val) = p.strip_prefix("q=").or_else(|| p.strip_prefix("Q=")) {
                    q_val.trim().parse::<f32>().map(|q| q > 0.0).unwrap_or(acc)
                } else {
                    acc
                }
            });
            if coding.eq_ignore_ascii_case("gzip") {
                return q_positive;
            }
            if coding == "*" && q_positive {
                wildcard_allowed = true;
            }
        }
    }
    wildcard_allowed
}

/// Matches `If-None-Match` against `etag` (supporting `*`, weak `W/` tags, and lists).
pub fn matches_if_none_match(headers: &HeaderMap, etag: &str) -> bool {
    let target_inner = etag.trim().strip_prefix("W/").unwrap_or(etag.trim());
    let target_unquoted = target_inner.trim_matches('"');
    for raw in headers.get_all(header::IF_NONE_MATCH) {
        let Ok(val) = raw.to_str() else {
            continue;
        };
        for cand in val.split(',') {
            let trimmed = cand.trim();
            if trimmed == "*" {
                return true;
            }
            let cand_inner = trimmed.strip_prefix("W/").unwrap_or(trimmed);
            if cand_inner == target_inner || cand_inner.trim_matches('"') == target_unquoted {
                return true;
            }
        }
    }
    false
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
    use super::{
        accepts_gzip, build_negotiated_response, compile_cached_index_html, embedded_bytes,
        inject_site_meta, make_etag_pair, matches_if_none_match,
    };
    use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
    use bytes::Bytes;
    use std::borrow::Cow;

    #[test]
    fn embedded_bytes_reuses_static_slice_without_copy() {
        static RAW: &[u8] = b"xlmage-static-asset";
        let borrowed = embedded_bytes(Cow::Borrowed(RAW));
        assert_eq!(borrowed.as_ptr(), RAW.as_ptr());
        assert_eq!(borrowed.as_ref(), RAW);

        let owned = embedded_bytes(Cow::Owned(RAW.to_vec()));
        assert_eq!(owned.as_ref(), RAW);
    }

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

    #[test]
    fn accepts_gzip_respects_q_zero_and_wildcards() {
        let mut h = HeaderMap::new();
        assert!(!accepts_gzip(&h));

        h.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("br, deflate"));
        assert!(!accepts_gzip(&h));

        h.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("br, gzip, zstd"));
        assert!(accepts_gzip(&h));

        h.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip;q=0, *"));
        assert!(!accepts_gzip(&h));

        h.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("*;q=0.5"));
        assert!(accepts_gzip(&h));
    }

    #[test]
    fn matches_if_none_match_handles_weak_lists_and_wildcard() {
        let mut h = HeaderMap::new();
        h.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_static(r#""other", W/"abc123-gz""#),
        );
        assert!(matches_if_none_match(&h, "\"abc123-gz\""));
        assert!(!matches_if_none_match(&h, "\"abc123\""));

        h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert!(matches_if_none_match(&h, "\"anything\""));
    }

    #[test]
    fn negotiated_response_serves_precompressed_gzip_separate_etag_and_304() {
        let raw = Bytes::from("console.log('hello swiss world');\n".repeat(16));
        let compiled = compile_cached_index_html(raw.clone());
        let gz = compiled.gzip.as_ref().expect("gzip should compress smaller or pass test");
        let (etag_raw, etag_raw_str) = make_etag_pair(&raw, "");
        let etag_gz = make_etag_pair(gz, "-gz");

        let mut h_gz = HeaderMap::new();
        h_gz.insert(header::ACCEPT_ENCODING, HeaderValue::from_static("gzip, br"));
        let resp_gz = build_negotiated_response(
            &h_gz,
            &raw,
            Some(gz),
            &etag_raw,
            &etag_raw_str,
            Some(&etag_gz),
            "text/javascript; charset=utf-8",
            "public, max-age=31536000, immutable",
            false,
            false,
        );
        assert_eq!(resp_gz.status(), StatusCode::OK);
        assert_eq!(resp_gz.headers()[header::CONTENT_ENCODING], "gzip");
        assert_eq!(resp_gz.headers()[header::VARY], "Accept-Encoding");
        assert_eq!(resp_gz.headers()[header::ETAG], etag_gz.0);
        assert_ne!(etag_gz.1, etag_raw_str);

        let mut h_304 = h_gz.clone();
        h_304.insert(header::IF_NONE_MATCH, etag_gz.0.clone());
        let resp_304 = build_negotiated_response(
            &h_304,
            &raw,
            Some(gz),
            &etag_raw,
            &etag_raw_str,
            Some(&etag_gz),
            "text/javascript; charset=utf-8",
            "public, max-age=31536000, immutable",
            false,
            false,
        );
        assert_eq!(resp_304.status(), StatusCode::NOT_MODIFIED);
        assert_eq!(resp_304.headers()[header::ETAG], etag_gz.0);
    }
}
