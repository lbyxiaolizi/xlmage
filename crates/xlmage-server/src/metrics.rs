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
    http_in_flight: AtomicU64,
    rate_limit_rejections: AtomicU64,
    load_shed_rejections: AtomicU64,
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
            http_in_flight: AtomicU64::new(0),
            rate_limit_rejections: AtomicU64::new(0),
            load_shed_rejections: AtomicU64::new(0),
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
        self.http_in_flight.store(0, Ordering::Relaxed);
        self.rate_limit_rejections.store(0, Ordering::Relaxed);
        self.load_shed_rejections.store(0, Ordering::Relaxed);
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

    /// Increments the in-flight HTTP request gauge.
    pub fn inc_http_in_flight(&self) {
        self.http_in_flight.fetch_add(1, Ordering::Relaxed);
    }

    /// Decrements the in-flight HTTP request gauge without wrapping below zero.
    pub fn dec_http_in_flight(&self) {
        let mut current = self.http_in_flight.load(Ordering::Relaxed);
        while current > 0 {
            match self.http_in_flight.compare_exchange_weak(
                current,
                current - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break,
                Err(next) => current = next,
            }
        }
    }

    /// Increments the HTTP `429 Too Many Requests` rate-limit rejection counter.
    pub fn record_rate_limit_rejection(&self) {
        self.rate_limit_rejections.fetch_add(1, Ordering::Relaxed);
    }

    /// Increments the HTTP `503 Service Unavailable` load-shedding rejection counter.
    pub fn record_load_shed_rejection(&self) {
        self.load_shed_rejections.fetch_add(1, Ordering::Relaxed);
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
            "# HELP xlmage_http_in_flight_requests Current number of in-flight HTTP requests being handled.\n",
        );
        out.push_str("# TYPE xlmage_http_in_flight_requests gauge\n");
        let _ = writeln!(
            out,
            "xlmage_http_in_flight_requests {}",
            self.http_in_flight.load(Ordering::Relaxed)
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
            "# HELP xlmage_load_shed_rejections_total Total number of HTTP 503 load-shedding rejections.\n",
        );
        out.push_str("# TYPE xlmage_load_shed_rejections_total counter\n");
        let _ = writeln!(
            out,
            "xlmage_load_shed_rejections_total {}",
            self.load_shed_rejections.load(Ordering::Relaxed)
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

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    #[test]
    fn registry_renders_all_families_and_low_cardinality_labels() {
        let reg = MetricsRegistry::with_version("1.2.3-test\"quoted\\line\nbreak");
        reg.record_http_request(&Method::GET, StatusCode::OK, Duration::from_micros(500));
        reg.record_http_request(
            &Method::POST,
            StatusCode::CREATED,
            Duration::from_millis(12),
        );
        reg.record_http_request(
            &Method::DELETE,
            StatusCode::NOT_FOUND,
            Duration::from_millis(150),
        );
        reg.record_http_request(
            &Method::from_bytes(b"PROPFIND").expect("custom method"),
            StatusCode::INTERNAL_SERVER_ERROR,
            Duration::from_secs(12),
        );
        reg.record_http_request(
            &Method::GET,
            StatusCode::TOO_MANY_REQUESTS,
            Duration::from_millis(2),
        );
        reg.inc_http_in_flight();
        reg.inc_http_in_flight();
        reg.dec_http_in_flight();
        reg.record_rate_limit_rejection();
        reg.record_load_shed_rejection();
        reg.record_load_shed_rejection();
        reg.record_cache_lookup(CacheMetric::PublicMeta, true);
        reg.record_cache_lookup(CacheMetric::PublicMeta, false);
        reg.record_cache_lookup(CacheMetric::VariantMeta, true);
        reg.record_cache_lookup(CacheMetric::MediaBytes, false);
        reg.record_cache_lookup(CacheMetric::MediaBytes, false);
        reg.record_worker_job(JobType::GenerateVariants, true);
        reg.record_worker_job(JobType::GenerateVariants, false);
        reg.record_worker_job(JobType::DeleteObject, true);

        let text = reg.render_prometheus();
        assert!(text.ends_with('\n'));
        assert!(text.contains("# HELP xlmage_http_requests_total "));
        assert!(text.contains("# TYPE xlmage_http_requests_total counter\n"));
        assert!(text.contains("# TYPE xlmage_http_request_duration_seconds histogram\n"));
        assert!(text.contains("# TYPE xlmage_http_in_flight_requests gauge\n"));
        assert!(text.contains("# TYPE xlmage_rate_limit_rejections_total counter\n"));
        assert!(text.contains("# TYPE xlmage_load_shed_rejections_total counter\n"));
        assert!(text.contains("# TYPE xlmage_cache_requests_total counter\n"));
        assert!(text.contains("# TYPE xlmage_worker_jobs_total counter\n"));
        assert!(text.contains("# TYPE xlmage_build_info gauge\n"));

        assert!(text.contains("xlmage_http_requests_total{method=\"GET\",status_class=\"2xx\"} 1\n"));
        assert!(text.contains("xlmage_http_requests_total{method=\"GET\",status_class=\"4xx\"} 1\n"));
        assert!(text.contains("xlmage_http_requests_total{method=\"POST\",status_class=\"2xx\"} 1\n"));
        assert!(text.contains("xlmage_http_requests_total{method=\"DELETE\",status_class=\"4xx\"} 1\n"));
        assert!(text.contains("xlmage_http_requests_total{method=\"OTHER\",status_class=\"5xx\"} 1\n"));
        assert!(!text.contains("PROPFIND"));

        // 500us <= 0.001, 2ms <= 0.005, 12ms <= 0.025, 150ms <= 0.25, 12s -> +Inf
        assert!(text.contains("xlmage_http_request_duration_seconds_bucket{le=\"0.001\"} 1\n"));
        assert!(text.contains("xlmage_http_request_duration_seconds_bucket{le=\"0.005\"} 2\n"));
        assert!(text.contains("xlmage_http_request_duration_seconds_bucket{le=\"0.025\"} 3\n"));
        assert!(text.contains("xlmage_http_request_duration_seconds_bucket{le=\"0.25\"} 4\n"));
        assert!(text.contains("xlmage_http_request_duration_seconds_bucket{le=\"10\"} 4\n"));
        assert!(text.contains("xlmage_http_request_duration_seconds_bucket{le=\"+Inf\"} 5\n"));
        assert!(text.contains("xlmage_http_request_duration_seconds_sum 12.1645\n"));
        assert!(text.contains("xlmage_http_request_duration_seconds_count 5\n"));

        assert!(text.contains("xlmage_http_in_flight_requests 1\n"));
        assert!(text.contains("xlmage_rate_limit_rejections_total 1\n"));
        assert!(text.contains("xlmage_load_shed_rejections_total 2\n"));
        assert!(text.contains("xlmage_cache_requests_total{cache=\"public_meta\",result=\"hit\"} 1\n"));
        assert!(text.contains("xlmage_cache_requests_total{cache=\"public_meta\",result=\"miss\"} 1\n"));
        assert!(text.contains("xlmage_cache_requests_total{cache=\"variant_meta\",result=\"hit\"} 1\n"));
        assert!(text.contains("xlmage_cache_requests_total{cache=\"variant_meta\",result=\"miss\"} 0\n"));
        assert!(text.contains("xlmage_cache_requests_total{cache=\"media_bytes\",result=\"hit\"} 0\n"));
        assert!(text.contains("xlmage_cache_requests_total{cache=\"media_bytes\",result=\"miss\"} 2\n"));
        assert!(text.contains("xlmage_worker_jobs_total{job_type=\"generate_variants\",result=\"succeeded\"} 1\n"));
        assert!(text.contains("xlmage_worker_jobs_total{job_type=\"generate_variants\",result=\"failed\"} 1\n"));
        assert!(text.contains("xlmage_worker_jobs_total{job_type=\"delete_object\",result=\"succeeded\"} 1\n"));
        assert!(text.contains("xlmage_worker_jobs_total{job_type=\"delete_object\",result=\"failed\"} 0\n"));
        assert!(text.contains(
            "xlmage_build_info{version=\"1.2.3-test\\\"quoted\\\\line\\nbreak\"} 1\n"
        ));
    }

    #[test]
    fn registry_reset_clears_counters_and_preserves_version() {
        let reg = MetricsRegistry::with_version("9.9.9");
        reg.record_http_request(&Method::GET, StatusCode::OK, Duration::from_secs(1));
        reg.inc_http_in_flight();
        reg.record_rate_limit_rejection();
        reg.record_load_shed_rejection();
        reg.record_cache_lookup(CacheMetric::MediaBytes, true);
        reg.record_worker_job(JobType::DeleteObject, false);

        reg.reset();
        let text = reg.render_prometheus();
        assert!(text.contains("xlmage_http_requests_total{method=\"GET\",status_class=\"2xx\"} 0\n"));
        assert!(text.contains("xlmage_http_request_duration_seconds_sum 0\n"));
        assert!(text.contains("xlmage_http_request_duration_seconds_count 0\n"));
        assert!(text.contains("xlmage_http_in_flight_requests 0\n"));
        assert!(text.contains("xlmage_rate_limit_rejections_total 0\n"));
        assert!(text.contains("xlmage_load_shed_rejections_total 0\n"));
        assert!(text.contains("xlmage_cache_requests_total{cache=\"media_bytes\",result=\"hit\"} 0\n"));
        assert!(text.contains("xlmage_worker_jobs_total{job_type=\"delete_object\",result=\"failed\"} 0\n"));
        assert!(text.contains("xlmage_build_info{version=\"9.9.9\"} 1\n"));
    }

    #[test]
    fn format_nanos_avoids_scientific_notation() {
        assert_eq!(format_nanos_as_seconds(0), "0");
        assert_eq!(format_nanos_as_seconds(1), "0.000000001");
        assert_eq!(format_nanos_as_seconds(1_500_000), "0.0015");
        assert_eq!(format_nanos_as_seconds(2_000_000_000), "2");
        assert_eq!(format_nanos_as_seconds(12_164_500_000), "12.1645");
    }

    #[test]
    fn informational_status_skips_status_class_but_records_duration() {
        let reg = MetricsRegistry::new();
        reg.record_http_request(
            &Method::GET,
            StatusCode::SWITCHING_PROTOCOLS,
            Duration::from_millis(5),
        );
        let text = reg.render_prometheus();
        assert!(text.contains("xlmage_http_requests_total{method=\"GET\",status_class=\"2xx\"} 0\n"));
        assert!(text.contains("xlmage_http_request_duration_seconds_bucket{le=\"0.005\"} 1\n"));
        assert!(text.contains("xlmage_http_request_duration_seconds_count 1\n"));
    }

    #[tokio::test]
    async fn metrics_router_exposes_only_metrics_with_prometheus_headers() {
        let reg = Arc::new(MetricsRegistry::with_version("0.1.0"));
        let router = build_metrics_router(reg);

        let ok = router
            .clone()
            .oneshot(
                Request::builder()
                    .uri("/metrics")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(ok.status(), StatusCode::OK);
        assert_eq!(
            ok.headers()
                .get(header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok()),
            Some(PROMETHEUS_CONTENT_TYPE)
        );
        assert_eq!(
            ok.headers()
                .get(header::CACHE_CONTROL)
                .and_then(|v| v.to_str().ok()),
            Some("no-store")
        );

        let missing = router
            .oneshot(
                Request::builder()
                    .uri("/api/v1/health")
                    .body(Body::empty())
                    .expect("request"),
            )
            .await
            .expect("response");
        assert_eq!(missing.status(), StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn spawn_metrics_server_rejects_invalid_bind_address() {
        let reg = Arc::new(MetricsRegistry::new());
        let shutdown = CancellationToken::new();
        let err = spawn_metrics_server("invalid-addr", reg, shutdown)
            .await
            .expect_err("expected config error");
        assert!(matches!(err, CoreError::Config(_)));
    }
}
