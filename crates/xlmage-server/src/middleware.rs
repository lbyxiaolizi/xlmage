//! Server middleware: `trace_id` correlation, redacted structured logging, client IP resolution,
//! and strict security headers (explicitly omitting `COOP` and `COEP`).

use std::net::{IpAddr, SocketAddr};

use axum::body::Body;
use axum::extract::{ConnectInfo, Request, State};
use axum::http::{HeaderValue, StatusCode, header};
use axum::middleware::Next;
use axum::response::Response;
use tracing::Instrument;
use xlmage_core::generate_trace_id;

use crate::state::AppState;

/// Per-request ULID correlation identifier stored in request extensions and returned in `X-Trace-Id`.
#[derive(Debug, Clone)]
pub struct TraceId(pub String);

/// Resolved client IP address computed strictly through `TrustedProxies`.
#[derive(Debug, Clone, Copy)]
pub struct ClientIp(pub IpAddr);

/// Injects `trace_id`, resolves `ClientIp` via `TrustedProxies`, emits redacted structured logs,
/// and applies global security response headers.
pub async fn request_context_middleware(
    State(state): State<AppState>,
    mut req: Request<Body>,
    next: Next,
) -> Response {
    let trace_id = generate_trace_id();
    let peer_addr = req.extensions().get::<ConnectInfo<SocketAddr>>().map(|c| c.0);
    let peer_ip = peer_addr
        .map(|sa| sa.ip())
        .unwrap_or_else(|| IpAddr::from([127, 0, 0, 1]));

    // Only honor forwarded headers when a real peer SocketAddr is available AND matches
    // the configured TrustedProxies CIDR whitelist.
    let client_ip = if peer_addr.is_some() {
        let xff = req
            .headers()
            .get("x-forwarded-for")
            .and_then(|v| v.to_str().ok());
        let fwd = req
            .headers()
            .get(header::FORWARDED)
            .and_then(|v| v.to_str().ok());
        state.trusted_proxies.resolve_client_ip(peer_ip, xff, fwd)
    } else {
        peer_ip
    };

    req.extensions_mut().insert(TraceId(trace_id.clone()));
    req.extensions_mut().insert(ClientIp(client_ip));

    let method = req.method().clone();
    let safe_path = sanitize_path_for_log(req.uri().path());
    let span = tracing::info_span!(
        "http_request",
        trace_id = %trace_id,
        method = %method,
        path = %safe_path,
        client_ip = %client_ip,
    );

    let start = std::time::Instant::now();
    let mut resp = next.run(req).instrument(span.clone()).await;
    let status = resp.status();
    let elapsed = start.elapsed();
    let elapsed_ms = elapsed.as_millis() as u64;

    let metrics = crate::metrics::global();
    metrics.record_http_request(&method, status, elapsed);
    if status == StatusCode::TOO_MANY_REQUESTS {
        metrics.record_rate_limit_rejection();
    }

    {
        let _enter = span.enter();
        tracing::info!(
            status = status.as_u16(),
            elapsed_ms,
            "request completed"
        );
    }

    let headers = resp.headers_mut();
    if let Ok(val) = HeaderValue::from_str(&trace_id) {
        headers.insert("x-trace-id", val);
    }
    headers
        .entry(header::X_CONTENT_TYPE_OPTIONS)
        .or_insert_with(|| HeaderValue::from_static("nosniff"));
    headers
        .entry(header::REFERRER_POLICY)
        .or_insert_with(|| HeaderValue::from_static("strict-origin-when-cross-origin"));

    // Explicit security invariant (docs/design.md 2.2):
    // NEVER send Cross-Origin-Opener-Policy or Cross-Origin-Embedder-Policy so third-party
    // CDN/OSS image previews inside /admin are never blocked by crossOriginIsolated rules.
    headers.remove("cross-origin-opener-policy");
    headers.remove("cross-origin-embedder-policy");

    resp
}

/// Redacts sensitive path segments (delete tokens) and omits query strings completely from logs.
pub fn sanitize_path_for_log(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("/api/v1/images/by-token/") {
        if rest.ends_with("/confirm") {
            return "/api/v1/images/by-token/[REDACTED]/confirm".to_string();
        }
        return "/api/v1/images/by-token/[REDACTED]".to_string();
    }
    if path.starts_with("/s/") && path.contains("/media/") {
        return "/s/[SHARE]/media/[REDACTED]".to_string();
    }
    path.to_string()
}

/// Applies strict zero-script CSP headers for Askama SSR HTML pages.
pub fn apply_ssr_security_headers(resp: &mut Response) {
    let headers = resp.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_static(
            "default-src 'none'; img-src 'self' https: http:; style-src 'unsafe-inline'; form-action 'self'; frame-ancestors 'none'; base-uri 'none'",
        ),
    );
    headers.insert(
        header::X_FRAME_OPTIONS,
        HeaderValue::from_static("DENY"),
    );
}
