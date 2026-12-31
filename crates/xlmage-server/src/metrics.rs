//! Lock-free Prometheus text exposition (`0.0.4`) metrics registry and isolated HTTP listener.
//!
//! Uses only `std::sync::atomic` primitives (zero locks, zero new dependencies, zero heap
//! allocation on the recording hot path) with strictly bounded low-cardinality labels.

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use tokio::task::JoinHandle;
use xlmage_core::CoreError;
use xlmage_shared::JobType;

use crate::state::CancellationToken;

/// Prometheus text exposition format version `0.0.4` content type.
pub const PROMETHEUS_CONTENT_TYPE: &str = "text/plain; version=0.0.4; charset=utf-8";

/// Histogram upper bounds (seconds) tailored for web and media-gateway latencies.
pub const HTTP_DURATION_BUCKETS: [f64; 12] = [
    0.001, 0.005, 0.01, 0.025, 0.05, 0.1, 0.25, 0.5, 1.0, 2.5, 5.0, 10.0,
];

const HTTP_DURATION_BUCKET_LABELS: [&str; 12] = [
    "0.001", "0.005", "0.01", "0.025", "0.05", "0.1", "0.25", "0.5", "1", "2.5", "5", "10",
];

const METHOD_LABELS: [&str; 7] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE", "OTHER"];
const STATUS_CLASS_LABELS: [&str; 4] = ["2xx", "3xx", "4xx", "5xx"];
const CACHE_LABELS: [&str; 3] = ["public_meta", "variant_meta", "media_bytes"];
const CACHE_RESULT_LABELS: [&str; 2] = ["hit", "miss"];
const JOB_TYPE_LABELS: [&str; 2] = ["generate_variants", "delete_object"];
const JOB_RESULT_LABELS: [&str; 2] = ["succeeded", "failed"];

const INF_BUCKET_INDEX: usize = HTTP_DURATION_BUCKETS.len();

static GLOBAL_METRICS: LazyLock<Arc<MetricsRegistry>> =
    LazyLock::new(|| Arc::new(MetricsRegistry::new()));

/// Returns the process-wide lock-free [`MetricsRegistry`] singleton.
pub fn global() -> &'static Arc<MetricsRegistry> {
    &GLOBAL_METRICS
}

/// Bounded cache identifier label values for `xlmage_cache_requests_total`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheMetric {
    PublicMeta = 0,
    VariantMeta = 1,
    MediaBytes = 2,
}

/// Lock-free Prometheus metrics registry with fixed, low-cardinality label dimensions.
pub struct MetricsRegistry {
    http_requests: [[AtomicU64; STATUS_CLASS_LABELS.len()]; METHOD_LABELS.len()],
    http_duration_buckets: [AtomicU64; HTTP_DURATION_BUCKETS.len() + 1],
    http_duration_sum_nanos: AtomicU64,
    rate_limit_rejections: AtomicU64,
    cache_requests: [[AtomicU64; CACHE_RESULT_LABELS.len()]; CACHE_LABELS.len()],
    worker_jobs: [[AtomicU64; JOB_RESULT_LABELS.len()]; JOB_TYPE_LABELS.len()],
    build_version: &'static str,
}

impl Default for MetricsRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl MetricsRegistry {
    /// Creates a zeroed registry stamped with `CARGO_PKG_VERSION`.
    pub fn new() -> Self {
        Self::with_version(env!("CARGO_PKG_VERSION"))
    }

    /// Creates a zeroed registry with an explicit build version label.
    pub fn with_version(build_version: &'static str) -> Self {
        Self {
            http_requests: std::array::from_fn(|_| std::array::from_fn(|_| AtomicU64::new(0))),
            http_duration_buckets: std::array::from_fn(|_| AtomicU64::new(0)),
            http_duration_sum_nanos: AtomicU64::new(0),
            rate_limit_rejections: AtomicU64::new(0),
            cache_requests: std::array::from_fn(|_| std::array::from_fn(|_| AtomicU64::new(0))),
            worker_jobs: std::array::from_fn(|_| std::array::from_fn(|_| AtomicU64::new(0))),
            build_version,
        }
    }

    /// Resets all counters and histogram buckets to zero (preserving `build_version`).
    pub fn reset(&self) {
        for row in &self.http_requests {
            for cell in row {
                cell.store(0, Ordering::Relaxed);
            }
        }
        for bucket in &self.http_duration_buckets {
            bucket.store(0, Ordering::Relaxed);
        }
        self.http_duration_sum_nanos.store(0, Ordering::Relaxed);
        self.rate_limit_rejections.store(0, Ordering::Relaxed);
        for row in &self.cache_requests {
            for cell in row {
                cell.store(0, Ordering::Relaxed);
            }
        }
        for row in &self.worker_jobs {
            for cell in row {
                cell.store(0, Ordering::Relaxed);
            }
        }
    }

    /// Records a completed HTTP request count (by normalized method and status class) and latency.
    pub fn record_http_request(&self, method: &Method, status: StatusCode, duration: Duration) {
        if let Some(sc_idx) = status_class_index(status) {
            let m_idx = method_index(method);
            self.http_requests[m_idx][sc_idx].fetch_add(1, Ordering::Relaxed);
        }

        let secs = duration.as_secs_f64();
        let bucket_idx = HTTP_DURATION_BUCKETS
            .iter()
            .position(|&upper| secs <= upper)
            .unwrap_or(INF_BUCKET_INDEX);
        self.http_duration_buckets[bucket_idx].fetch_add(1, Ordering::Relaxed);

        let nanos = duration.as_nanos().min(u64::MAX as u128) as u64;
        self.http_duration_sum_nanos
            .fetch_add(nanos, Ordering::Relaxed);
    }

    /// Increments the HTTP `429 Too Many Requests` rate-limit rejection counter.
    pub fn record_rate_limit_rejection(&self) {
        self.rate_limit_rejections.fetch_add(1, Ordering::Relaxed);
    }

    /// Records a gateway cache lookup result (`hit` or `miss`).
    pub fn record_cache_lookup(&self, cache: CacheMetric, hit: bool) {
        let result_idx = usize::from(!hit);
        self.cache_requests[cache as usize][result_idx].fetch_add(1, Ordering::Relaxed);
    }

    /// Records a background worker job execution outcome (`succeeded` or `failed`).
    pub fn record_worker_job(&self, job_type: JobType, succeeded: bool) {
        let type_idx = match job_type {
            JobType::GenerateVariants => 0,
            JobType::DeleteObject => 1,
        };
        let result_idx = usize::from(!succeeded);
        self.worker_jobs[type_idx][result_idx].fetch_add(1, Ordering::Relaxed);
    }

    /// Renders all metrics in Prometheus text exposition format `0.0.4`.
    pub fn render_prometheus(&self) -> String {
        let mut out = String::with_capacity(4096);

        out.push_str("# HELP xlmage_http_requests_total Total number of HTTP requests processed.\n");
        out.push_str("# TYPE xlmage_http_requests_total counter\n");
        for (m_idx, method) in METHOD_LABELS.iter().enumerate() {
            for (sc_idx, status_class) in STATUS_CLASS_LABELS.iter().enumerate() {
                let count = self.http_requests[m_idx][sc_idx].load(Ordering::Relaxed);
                let _ = writeln!(
                    out,
                    "xlmage_http_requests_total{{method=\"{method}\",status_class=\"{status_class}\"}} {count}"
                );
            }
        }

        out.push_str(
            "# HELP xlmage_http_request_duration_seconds HTTP request latency in seconds.\n",
        );
        out.push_str("# TYPE xlmage_http_request_duration_seconds histogram\n");
        let mut cumulative: u64 = 0;
        for (idx, le) in HTTP_DURATION_BUCKET_LABELS.iter().enumerate() {
            cumulative =
                cumulative.saturating_add(self.http_duration_buckets[idx].load(Ordering::Relaxed));
            let _ = writeln!(
                out,
                "xlmage_http_request_duration_seconds_bucket{{le=\"{le}\"}} {cumulative}"
            );
        }
        cumulative = cumulative.saturating_add(
            self.http_duration_buckets[INF_BUCKET_INDEX].load(Ordering::Relaxed),
        );
        let _ = writeln!(
            out,
            "xlmage_http_request_duration_seconds_bucket{{le=\"+Inf\"}} {cumulative}"
        );
        let sum_nanos = self.http_duration_sum_nanos.load(Ordering::Relaxed);
        let _ = writeln!(
            out,
            "xlmage_http_request_duration_seconds_sum {}",
            format_nanos_as_seconds(sum_nanos)
        );
        let _ = writeln!(
            out,
            "xlmage_http_request_duration_seconds_count {cumulative}"
        );

        out.push_str(
            "# HELP xlmage_rate_limit_rejections_total Total number of HTTP 429 rate-limit rejections.\n",
        );
        out.push_str("# TYPE xlmage_rate_limit_rejections_total counter\n");
        let _ = writeln!(
            out,
            "xlmage_rate_limit_rejections_total {}",
            self.rate_limit_rejections.load(Ordering::Relaxed)
        );

        out.push_str(
            "# HELP xlmage_cache_requests_total Total number of gateway cache lookups by cache and result.\n",
        );
        out.push_str("# TYPE xlmage_cache_requests_total counter\n");
        for (c_idx, cache_name) in CACHE_LABELS.iter().enumerate() {
            for (r_idx, result) in CACHE_RESULT_LABELS.iter().enumerate() {
                let count = self.cache_requests[c_idx][r_idx].load(Ordering::Relaxed);
                let _ = writeln!(
                    out,
                    "xlmage_cache_requests_total{{cache=\"{cache_name}\",result=\"{result}\"}} {count}"
                );
            }
        }

        out.push_str(
            "# HELP xlmage_worker_jobs_total Total number of background worker job executions by job type and result.\n",
        );
        out.push_str("# TYPE xlmage_worker_jobs_total counter\n");
        for (t_idx, job_type) in JOB_TYPE_LABELS.iter().enumerate() {
            for (r_idx, result) in JOB_RESULT_LABELS.iter().enumerate() {
                let count = self.worker_jobs[t_idx][r_idx].load(Ordering::Relaxed);
                let _ = writeln!(
                    out,
                    "xlmage_worker_jobs_total{{job_type=\"{job_type}\",result=\"{result}\"}} {count}"
                );
            }
        }

        out.push_str("# HELP xlmage_build_info Build metadata for the running xlmage server.\n");
        out.push_str("# TYPE xlmage_build_info gauge\n");
        let _ = writeln!(
            out,
            "xlmage_build_info{{version=\"{}\"}} 1",
            escape_label_value(self.build_version)
        );

        out
    }
}

/// Builds the isolated Axum router exposing only `GET /metrics` (and `HEAD /metrics`).
pub fn build_metrics_router(registry: Arc<MetricsRegistry>) -> Router {
    Router::new()
        .route("/metrics", get(metrics_handler))
        .with_state(registry)
}

async fn metrics_handler(State(registry): State<Arc<MetricsRegistry>>) -> Response {
    let body = registry.render_prometheus();
    (
        StatusCode::OK,
        [
            (
                header::CONTENT_TYPE,
                HeaderValue::from_static(PROMETHEUS_CONTENT_TYPE),
            ),
            (header::CACHE_CONTROL, HeaderValue::from_static("no-store")),
            (
                header::X_CONTENT_TYPE_OPTIONS,
                HeaderValue::from_static("nosniff"),
            ),
        ],
        body,
    )
        .into_response()
}

/// Binds and spawns the isolated Prometheus metrics server, stopping gracefully when `shutdown`
/// is cancelled. Returns the bound socket address and join handle.
pub async fn spawn_metrics_server(
    bind: &str,
    registry: Arc<MetricsRegistry>,
    shutdown: CancellationToken,
) -> Result<(SocketAddr, JoinHandle<()>), CoreError> {
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .map_err(|e| CoreError::Config(format!("failed to bind metrics listener '{bind}': {e}")))?;
    let local_addr = listener
        .local_addr()
        .map_err(|e| CoreError::Internal(format!("failed to read metrics listener addr: {e}")))?;
    tracing::info!(bind = %local_addr, "metrics server listening");

    let router = build_metrics_router(registry);
    let handle = tokio::spawn(async move {
        let server_res = axum::serve(listener, router)
            .with_graceful_shutdown(async move {
                shutdown.cancelled().await;
                tracing::info!(bind = %local_addr, "metrics server shutting down");
            })
            .await;
        if let Err(err) = server_res {
            tracing::error!(bind = %local_addr, error = %err, "metrics server error");
        }
    });

    Ok((local_addr, handle))
}

fn method_index(method: &Method) -> usize {
    match *method {
        Method::GET => 0,
        Method::HEAD => 1,
        Method::POST => 2,
        Method::PUT => 3,
        Method::PATCH => 4,
        Method::DELETE => 5,
        _ => 6,
    }
}

fn status_class_index(status: StatusCode) -> Option<usize> {
    match status.as_u16() {
        200..=299 => Some(0),
        300..=399 => Some(1),
        400..=499 => Some(2),
        500..=599 => Some(3),
        _ => None,
    }
}

fn format_nanos_as_seconds(nanos: u64) -> String {
    if nanos == 0 {
        return "0".to_string();
    }
    let secs = nanos / 1_000_000_000;
    let rem = nanos % 1_000_000_000;
    if rem == 0 {
        return secs.to_string();
    }
    let frac = format!("{rem:09}");
    format!("{secs}.{}", frac.trim_end_matches('0'))
}

fn escape_label_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            _ => out.push(ch),
        }
    }
    out
}
