//! `xlmage healthcheck` — dependency-free HTTP readiness probe for minimal/scratch images.

use std::time::Duration;

use reqwest::redirect::Policy;

pub async fn run_healthcheck(url: &str, timeout_secs: u64) -> Result<(), String> {
    let trimmed = url.trim();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err("healthcheck URL must start with http:// or https://".to_string());
    }

    let timeout = Duration::from_secs(timeout_secs.max(1));
    let client = reqwest::Client::builder()
        .timeout(timeout)
        .redirect(Policy::none())
        .build()
        .map_err(|e| format!("failed to initialize HTTP client: {e}"))?;

    let resp = client
        .get(trimmed)
        .send()
        .await
        .map_err(|e| format!("healthcheck request failed: {e}"))?;

    let status = resp.status();
    if status.is_success() {
        Ok(())
    } else {
        Err(format!("healthcheck failed with HTTP status {status}"))
    }
}
