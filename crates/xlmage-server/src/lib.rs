//! HTTP server, Askama SSR templates, media gateway, REST API, background workers,
//! and embedded `/admin` SPA host.

pub mod api;
pub mod auth;
pub mod compat;
pub mod error;
pub mod gateway;
pub mod metrics;
pub mod middleware;
pub mod openapi;
pub mod ssr;
pub mod state;
pub mod static_assets;
pub mod storage_http;
pub mod upload;
pub mod urls;
pub mod worker;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::{StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::routing::{get, post};
use tower_http::compression::CompressionLayer;
use tower_http::sensitive_headers::SetSensitiveRequestHeadersLayer;
use tower_http::timeout::TimeoutLayer;
use xlmage_core::{AppConfig, CoreError};

pub use error::{AppError, ErrorTemplate};
pub use openapi::ApiDoc;
pub use ssr::{
    DeleteConfirmTemplate, ShareAlbumTemplate, SharePasswordTemplate, ViewerTemplate,
};
pub use state::{AppState, CancellationToken};
pub use static_assets::AdminAssets;
pub use storage_http::ReqwestHttpTransport;

/// Initializes full application state (config validation, DB connect + migrate, `SecretBox`,
/// storage registry with `reqwest` OpenDAL transport, media processor, caches, setup token).
pub async fn init_state(config: AppConfig) -> Result<AppState, CoreError> {
    AppState::init(config).await
}

/// Builds the complete Axum router with all MVP routes, explicit body limit override,
/// request timeout, sensitive-header redaction, `trace_id`, and NO COOP/COEP headers.
pub fn build_router(state: AppState) -> Router {
    // Allow 1 MiB framing overhead above global_max_body_bytes so multipart uploads exactly equal
    // to max_file_bytes pass Axum's extractor while upload.rs enforces exact file byte caps.
    let body_limit = state
        .config
        .server
        .global_max_body_bytes
        .saturating_add(1024 * 1024)
        .min(usize::MAX as u64) as usize;
    let timeout = Duration::from_secs(state.config.server.request_timeout_secs.max(1));

    let sensitive_headers = [
        header::AUTHORIZATION,
        header::COOKIE,
        header::HeaderName::from_static("x-api-key"),
        header::HeaderName::from_static("x-csrf-token"),
    ];

    let lsky_at_root = state.config.compat.lsky_enabled
        && state.config.compat.mount_at_root == xlmage_core::MountAtRoot::LskyV1;

    Router::new()
        // Probes
        .route("/healthz", get(api::auth_api::healthz))
        .route("/readyz", get(api::auth_api::readyz))
        // Public zero-JS Askama SSR & oEmbed (root `/` is now served by the SPA shell)
        .route("/upload", post(ssr::guest_upload_form))
        .route("/i/{short_id}", get(ssr::viewer_page))
        .route("/s/{code}", get(ssr::share_page))
        .route("/s/{code}/unlock", post(ssr::unlock_share))
        .route("/s/{code}/media/{short_id}", get(ssr::share_media_original))
        .route(
            "/s/{code}/media/{short_id}/{variant}",
            get(ssr::share_media_variant),
        )
        .route("/oembed", get(ssr::oembed_endpoint))
        // Media delivery gateway
        .route("/r/{short_id}", get(gateway::get_original))
        .route("/r/{short_id}/{variant}", get(gateway::get_variant))
        // REST API v1 (+ optional Lsky Pro v1 root replacement) & compat layers
        .merge(api::build_api_router_with_compat(lsky_at_root))
        .merge(compat::build_compat_router(&state.config.compat))
        // Embedded root-path Leptos CSR SPA host
        .route("/", get(static_assets::serve_spa_index))
        .route("/explore", get(static_assets::serve_spa_index))
        .route("/history", get(static_assets::serve_spa_index))
        .route("/login", get(static_assets::serve_spa_index))
        .route("/register", get(static_assets::serve_spa_index))
        .route("/api-docs", get(static_assets::serve_spa_index))
        .route("/admin", get(static_assets::serve_admin_index))
        .route("/admin/", get(static_assets::serve_admin_index))
        .route("/admin/{*path}", get(static_assets::serve_admin_asset))
        .fallback(static_assets::serve_spa_asset)
        .layer(CompressionLayer::new())
        .layer(DefaultBodyLimit::max(body_limit))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            timeout,
        ))
        .layer(SetSensitiveRequestHeadersLayer::new(sensitive_headers))
        .layer(from_fn_with_state(
            state.clone(),
            middleware::request_context_middleware,
        ))
        .with_state(state)
}

/// Initializes state, spawns background workers, serves HTTP with graceful shutdown on SIGTERM/SIGINT,
/// and drains in-flight jobs (up to 15s) before closing the DB pool.
pub async fn serve(config: AppConfig) -> Result<(), CoreError> {
    let bind_addr = config.server.bind.clone();
    let state = init_state(config).await?;
    let router = build_router(state.clone());

    let listener = tokio::net::TcpListener::bind(&bind_addr)
        .await
        .map_err(|e| CoreError::Config(format!("failed to bind listener '{bind_addr}': {e}")))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| CoreError::Internal(format!("failed to read listener addr: {e}")))?;
    tracing::info!(bind = %local_addr, public_base_url = %state.config.server.public_base_url, "xlmage server listening");

    let metrics_handle = if state.config.telemetry.metrics_enabled {
        let (_metrics_addr, handle) = metrics::spawn_metrics_server(
            &state.config.telemetry.metrics_bind,
            Arc::clone(metrics::global()),
            state.shutdown.clone(),
        )
        .await?;
        Some(handle)
    } else {
        None
    };

    let workers = worker::spawn_background_workers(state.clone());
    let shutdown = state.shutdown.clone();

    let server_res = axum::serve(
        listener,
        router.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        wait_for_shutdown_signal().await;
        tracing::info!("shutdown signal received, draining server and background workers");
        shutdown.cancel();
    })
    .await;

    state.shutdown.cancel();
    let drain = tokio::time::timeout(worker::WORKER_DRAIN_TIMEOUT, async move {
        for handle in workers {
            let _ = handle.await;
        }
        if let Some(handle) = metrics_handle {
            let _ = handle.await;
        }
    })
    .await;
    if drain.is_err() {
        tracing::warn!("timed out waiting for background workers to drain");
    }

    state.db.close().await;

    server_res.map_err(|e| CoreError::Internal(format!("HTTP server error: {e}")))
}

async fn wait_for_shutdown_signal() {
    let ctrl_c = async {
        let _ = tokio::signal::ctrl_c().await;
    };

    #[cfg(unix)]
    let terminate = async {
        if let Ok(mut sig) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            sig.recv().await;
        } else {
            std::future::pending::<()>().await;
        }
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
