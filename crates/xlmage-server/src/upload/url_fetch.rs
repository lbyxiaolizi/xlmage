//! SSRF-hardened remote URL fetch upload pipeline (`POST /api/v1/upload/from-url`).
//!
//! Security invariants:
//! - Authenticated + CSRF (if session) + `Permission::Upload` + `group.can_upload` (never guest).
//! - Requires BOTH `state.config.security.allow_url_fetch` AND runtime `settings.allow_url_fetch`.
//! - Every hop (initial URL + up to 5 manual redirects) is validated through
//!   [`xlmage_core::security::ssrf::check_safe_outbound_url`], DNS resolution is validated with
//!   [`validate_resolved_addrs`], and the resolved safe addresses are pinned into `reqwest`
//!   (`resolve_to_addrs`) with `Policy::none()` and `.no_proxy()`.
//! - Body bytes stream straight into [`StagedWriter`] under `min(global_max_body_bytes, group.max_file_bytes)`
//!   even when `Content-Length` is missing or spoofed, then flow through the exact same
//!   magic-sniff / SVG / bomb-limit / EXIF / transcode / dedup / audit pipeline as direct uploads.

use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::time::Duration;

use async_trait::async_trait;
use axum::http::HeaderMap;
use bytes::Bytes;
use futures_core::Stream;
use reqwest::header::LOCATION;
use reqwest::redirect::Policy;
use url::{Host, Url};
use xlmage_core::security::ssrf::{
    OutboundUrlPolicy, check_safe_outbound_url, validate_resolved_addrs,
};
use xlmage_core::CoreError;
use xlmage_shared::{
    ImageVisibility, Permission, UploadDataDto, UploadFromUrlRequest, sanitize_display_filename,
};

use crate::auth::require_auth_mut;
use crate::error::AppError;
use crate::state::AppState;

use super::MAX_EXPIRES_IN_SECONDS;
use super::service::{
    complete_staged_upload, effective_max_file_bytes, enforce_upload_quota_and_permit,
    resolve_group_strategy, validate_target_album,
};
use super::staging::{StagedUpload, StagedWriter};

const MAX_REDIRECTS: usize = 5;
const DNS_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const READ_TIMEOUT: Duration = Duration::from_secs(30);
const TOTAL_TIMEOUT: Duration = Duration::from_secs(60);

/// Boxed chunk stream returned by a single HTTP fetch hop.
pub type HopByteStream = Pin<Box<dyn Stream<Item = Result<Bytes, CoreError>> + Send>>;

/// Single HTTP hop response consumed by the manual redirect loop.
pub struct HopResponse {
    pub status: u16,
    pub location: Option<String>,
    pub content_length: Option<u64>,
    pub body: HopByteStream,
}

/// Transport abstraction for a single SSRF-checked outbound HTTP GET hop.
///
/// The production handler always uses [`PinnedReqwestFetcher`], which resolves DNS,
/// enforces [`validate_resolved_addrs`], pins the safe socket addresses, and disables
/// automatic redirects and proxies. Tests can inject a mock fetcher to verify redirect
/// SSRF blocking, hop limits, streaming size caps, and authorized end-to-end ingestion
/// without weakening production SSRF rules.
#[async_trait]
pub trait UrlHopFetcher: Send + Sync {
    async fn fetch_hop(&self, validated_url: &Url) -> Result<HopResponse, CoreError>;
}

/// Production [`UrlHopFetcher`] with DNS resolution checking, IP pinning, no proxy, and no auto-redirect.
pub struct PinnedReqwestFetcher;

#[async_trait]
impl UrlHopFetcher for PinnedReqwestFetcher {
    async fn fetch_hop(&self, validated_url: &Url) -> Result<HopResponse, CoreError> {
        let port = validated_url
            .port_or_known_default()
            .ok_or_else(|| CoreError::SsrfBlocked("URL has no known port".to_string()))?;

        let mut builder = reqwest::Client::builder()
            .no_proxy()
            .redirect(Policy::none())
            .connect_timeout(CONNECT_TIMEOUT)
            .read_timeout(READ_TIMEOUT)
            .timeout(TOTAL_TIMEOUT);

        match validated_url.host() {
            Some(Host::Domain(domain)) => {
                let lookup_fut = tokio::net::lookup_host((domain, port));
                let addrs: Vec<SocketAddr> = tokio::time::timeout(DNS_TIMEOUT, lookup_fut)
                    .await
                    .map_err(|_| {
                        CoreError::InvalidRequest("remote host DNS lookup timed out".to_string())
                    })?
                    .map_err(|e| {
                        CoreError::InvalidRequest(format!("failed to resolve remote host: {e}"))
                    })?
                    .collect();
                validate_resolved_addrs(&addrs)?;
                builder = builder.resolve_to_addrs(domain, &addrs);
            }
            Some(Host::Ipv4(v4)) => {
                validate_resolved_addrs(&[SocketAddr::new(IpAddr::V4(v4), port)])?;
            }
            Some(Host::Ipv6(v6)) => {
                validate_resolved_addrs(&[SocketAddr::new(IpAddr::V6(v6), port)])?;
            }
            None => {
                return Err(CoreError::SsrfBlocked("URL has no host".to_string()));
            }
        }

        let client = builder.build().map_err(|e| {
            CoreError::Internal(format!("failed to build URL fetch HTTP client: {e}"))
        })?;

        let resp = client
            .get(validated_url.as_str())
            .header(reqwest::header::USER_AGENT, "xlmage-url-fetch/1.0")
            .header(reqwest::header::ACCEPT, "image/*,*/*;q=0.8")
            .send()
            .await
            .map_err(map_fetch_error)?;

        let status = resp.status().as_u16();
        let location = resp
            .headers()
            .get(LOCATION)
            .map(|v| {
                v.to_str()
                    .map(ToString::to_string)
                    .map_err(|_| CoreError::SsrfBlocked("invalid redirect Location header".to_string()))
            })
            .transpose()?;
        let content_length = resp.content_length();
        let stream = reqwest_bytes_stream(resp);

        Ok(HopResponse {
            status,
            location,
            content_length,
            body: stream,
        })
    }
}

fn reqwest_bytes_stream(resp: reqwest::Response) -> HopByteStream {
    use std::task::{Context, Poll};

    struct RespStream(Pin<Box<dyn Stream<Item = reqwest::Result<Bytes>> + Send>>);

    impl Stream for RespStream {
        type Item = Result<Bytes, CoreError>;

        fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
            match self.0.as_mut().poll_next(cx) {
                Poll::Ready(Some(Ok(chunk))) => Poll::Ready(Some(Ok(chunk))),
                Poll::Ready(Some(Err(err))) => Poll::Ready(Some(Err(map_fetch_error(err)))),
                Poll::Ready(None) => Poll::Ready(None),
                Poll::Pending => Poll::Pending,
            }
        }
    }

    Box::pin(RespStream(Box::pin(resp.bytes_stream())))
}

fn map_fetch_error(err: reqwest::Error) -> CoreError {
    let clean = err.without_url();
    if clean.is_timeout() {
        CoreError::InvalidRequest("remote URL fetch timed out".to_string())
    } else if clean.is_connect() {
        CoreError::InvalidRequest("failed to connect to remote host".to_string())
    } else {
        CoreError::InvalidRequest("remote URL fetch failed".to_string())
    }
}

/// Executes `POST /api/v1/upload/from-url` using the production [`PinnedReqwestFetcher`].
pub(super) async fn execute_upload_from_url(
    state: &AppState,
    headers: &HeaderMap,
    client_ip: &str,
    req: UploadFromUrlRequest,
    instance: &str,
    trace_id: &str,
) -> Result<UploadDataDto, AppError> {
    execute_upload_from_url_with_fetcher(
        state,
        headers,
        client_ip,
        req,
        instance,
        trace_id,
        &PinnedReqwestFetcher,
    )
    .await
}

/// Executes the full URL-fetch upload pipeline with a caller-supplied [`UrlHopFetcher`].
///
/// Every security check (auth, CSRF, scope, `can_upload`, dual `allow_url_fetch` gate,
/// rate limit, concurrency permit, policy/album validation, per-hop SSRF validation,
/// redirect limit, streaming byte cap, magic-byte sniffing, EXIF/transcode, dedup,
/// and audit logging) is unconditionally enforced.
pub async fn execute_upload_from_url_with_fetcher(
    state: &AppState,
    headers: &HeaderMap,
    client_ip: &str,
    req: UploadFromUrlRequest,
    instance: &str,
    trace_id: &str,
    fetcher: &dyn UrlHopFetcher,
) -> Result<UploadDataDto, AppError> {
    // Strictly authenticated + CSRF checked + Upload scope required (guests can never fetch URLs).
    let auth = require_auth_mut(state, headers, Permission::Upload, instance, trace_id).await?;
    if !auth.group.can_upload {
        return Err(AppError::from_core(
            CoreError::Forbidden("upload is disabled for your role group".to_string()),
            instance,
            trace_id,
        ));
    }

    // Defense-in-depth dual gate: static config master switch AND runtime admin setting.
    let settings = state
        .system_settings()
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;
    if !state.config.security.allow_url_fetch || !settings.allow_url_fetch {
        return Err(AppError::from_core(
            CoreError::Forbidden("remote URL fetch is disabled".to_string()),
            instance,
            trace_id,
        ));
    }

    let rl_key = format!("upload:user:{}", auth.user.id);
    let _concurrency_permit =
        enforce_upload_quota_and_permit(state, &auth.group, &rl_key, instance, trace_id)?;

    let visibility = req.visibility.unwrap_or(ImageVisibility::Public);
    if !visibility.is_mvp_db_supported() {
        return Err(AppError::from_core(
            CoreError::InvalidRequest("visibility 'unlisted' is not supported in MVP".to_string()),
            instance,
            trace_id,
        ));
    }

    if let Some(secs) = req.expires_in_seconds
        && (secs == 0 || secs > MAX_EXPIRES_IN_SECONDS)
    {
        return Err(AppError::from_core(
            CoreError::InvalidRequest(
                "expires_in_seconds must be a positive integer (max 10 years)".to_string(),
            ),
            instance,
            trace_id,
        ));
    }

    let strategy = resolve_group_strategy(state, auth.group.id, req.strategy_id)
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;
    let target_album = validate_target_album(state, Some(&auth), req.album_id.as_ref())
        .await
        .map_err(|err| AppError::from_core(err, instance, trace_id))?;

    let max_bytes = effective_max_file_bytes(state, &auth.group);
    let policy = OutboundUrlPolicy::default();
    let (staged, _final_url) = fetch_url_to_staged(
        &req.url,
        req.filename.as_deref(),
        &policy,
        &state.config.media.temp_dir,
        max_bytes,
        fetcher,
    )
    .await
    .map_err(|err| AppError::from_core(err, instance, trace_id))?;

    complete_staged_upload(
        state,
        staged,
        Some(&auth),
        &auth.group,
        &strategy,
        visibility,
        req.expires_in_seconds,
        target_album.as_ref().map(|a| a.id),
        client_ip,
        Some("url_fetch"),
    )
    .await
    .map_err(|err| AppError::from_core(err, instance, trace_id))
}

async fn fetch_url_to_staged(
    raw_url: &str,
    override_filename: Option<&str>,
    policy: &OutboundUrlPolicy,
    temp_dir: &std::path::Path,
    max_bytes: u64,
    fetcher: &dyn UrlHopFetcher,
) -> Result<(StagedUpload, Url), CoreError> {
    let mut current_raw = raw_url.trim().to_string();
    let mut redirects_followed = 0_usize;

    let (final_url, mut hop) = loop {
        let validated = check_safe_outbound_url(&current_raw, policy)?;
        let resp = fetcher.fetch_hop(&validated).await?;

        if matches!(resp.status, 301 | 302 | 303 | 307 | 308) {
            if redirects_followed >= MAX_REDIRECTS {
                return Err(CoreError::InvalidRequest(format!(
                    "too many redirects (max {MAX_REDIRECTS})"
                )));
            }
            let location = resp.location.ok_or_else(|| {
                CoreError::InvalidRequest("redirect response missing Location header".to_string())
            })?;
            let next_url = validated.join(location.trim()).map_err(|e| {
                CoreError::SsrfBlocked(format!("invalid redirect target URL: {e}"))
            })?;
            // Next loop iteration re-validates `next_url` via `check_safe_outbound_url` before connecting.
            current_raw = next_url.to_string();
            redirects_followed += 1;
            continue;
        }

        if !(200..300).contains(&resp.status) {
            return Err(CoreError::InvalidRequest(format!(
                "remote server returned HTTP {}",
                resp.status
            )));
        }

        break (validated, resp);
    };

    if let Some(declared) = hop.content_length
        && declared > max_bytes
    {
        return Err(CoreError::FileTooLarge {
            actual: declared,
            limit: max_bytes,
        });
    }

    let safe_filename = resolve_fetch_filename(override_filename, &final_url);
    let mut writer = StagedWriter::new(temp_dir, max_bytes);

    while let Some(item) = std::future::poll_fn(|cx| hop.body.as_mut().poll_next(cx)).await {
        match item {
            Ok(chunk) => {
                writer.push_chunk(&chunk).await?;
            }
            Err(err) => {
                writer.cleanup().await;
                return Err(err);
            }
        }
    }

    let staged = writer.finish(safe_filename).await?;
    Ok((staged, final_url))
}

fn resolve_fetch_filename(override_filename: Option<&str>, final_url: &Url) -> String {
    if let Some(name) = override_filename.map(str::trim).filter(|s| !s.is_empty()) {
        return sanitize_display_filename(name);
    }
    let from_url = final_url
        .path_segments()
        .and_then(|mut segs| segs.next_back())
        .filter(|s| !s.is_empty())
        .unwrap_or("image");
    sanitize_display_filename(from_url)
}
