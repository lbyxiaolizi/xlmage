//! Third-party API compatibility adapters (Lsky Pro v1 and SM.MS v2).
//!
//! All adapters strictly reuse the native upload pipeline, stats overview query, and
//! grace-period soft-delete transaction so every security invariant applies identically.

pub mod lsky;
pub mod smms;

use axum::Router;
use axum::routing::{delete, get, post};
use xlmage_core::{CompatConfig, MountAtRoot};
use xlmage_shared::format_timestamp_rfc3339;

use crate::state::AppState;

/// Builds the compatibility router strictly according to `config.compat.*`.
///
/// Note: when `mount_at_root == MountAtRoot::LskyV1 && lsky_enabled`, the 4 colliding
/// `/api/v1/{tokens,upload,images,images/{short_id}}` handlers are replaced inside
/// `api::build_api_router_with_compat(true)` so Axum never panics on duplicate routes;
/// this function mounts `/api/v1/profile` and logs a prominent startup warning.
pub fn build_compat_router(config: &CompatConfig) -> Router<AppState> {
    let mut router = Router::new();

    if config.lsky_enabled {
        router = router
            .route("/compat/lsky/api/v1/tokens", post(lsky::create_token))
            .route("/compat/lsky/api/v1/profile", get(lsky::profile))
            .route("/compat/lsky/api/v1/upload", post(lsky::upload))
            .route("/compat/lsky/api/v1/images", get(lsky::list_images))
            .route(
                "/compat/lsky/api/v1/images/{key}",
                delete(lsky::delete_image),
            );
    }

    if config.smms_enabled {
        router = router
            .route("/compat/smms/api/v2/upload", post(smms::upload_compat))
            .route(
                "/compat/smms/api/v2/upload_history",
                get(smms::upload_history_compat),
            )
            .route(
                "/compat/smms/api/v2/delete/{hash}",
                get(smms::delete_image_compat),
            )
            .route(
                "/compat/smms/api/v2/profile",
                post(smms::profile).get(smms::profile),
            );
    }

    match config.mount_at_root {
        MountAtRoot::None => {}
        MountAtRoot::SmmsV2 => {
            if config.smms_enabled {
                tracing::info!("compat: mounting SM.MS v2 compatibility endpoints at /api/v2/*");
                router = router
                    .route("/api/v2/upload", post(smms::upload_root))
                    .route(
                        "/api/v2/upload_history",
                        get(smms::upload_history_root),
                    )
                    .route("/api/v2/delete/{hash}", get(smms::delete_image_root))
                    .route("/api/v2/profile", post(smms::profile).get(smms::profile));
            } else {
                tracing::warn!(
                    "compat.mount_at_root = 'smms-v2' ignored because compat.smms_enabled is false"
                );
            }
        }
        MountAtRoot::LskyV1 => {
            if config.lsky_enabled {
                tracing::warn!(
                    "compat.mount_at_root = 'lsky-v1' is active: native REST handlers for POST /api/v1/tokens, POST /api/v1/upload, GET /api/v1/images, and DELETE /api/v1/images/{{short_id}} are replaced by Lsky Pro v1 handlers (this breaks the native /admin SPA for those operations). Prefer /compat/lsky/api/v1/* as the PicGo/PicList/ShareX/Obsidian base URL."
                );
                router = router.route("/api/v1/profile", get(lsky::profile));
            } else {
                tracing::warn!(
                    "compat.mount_at_root = 'lsky-v1' ignored because compat.lsky_enabled is false"
                );
            }
        }
    }

    router
}

/// Formats a UTC millisecond timestamp as `"YYYY-MM-DD HH:MM:SS"` for Lsky/SM.MS responses.
pub(crate) fn format_datetime_utc(ts_ms: i64) -> String {
    let rfc = format_timestamp_rfc3339(ts_ms);
    if let Some((date, time_part)) = rfc.split_once('T') {
        let hms = time_part.split('.').next().unwrap_or(time_part);
        format!("{date} {hms}")
    } else {
        rfc
    }
}

/// Formats a byte count into a human-readable string (e.g. `"2.07 MB"`).
pub(crate) fn format_bytes_human(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = KIB * 1024.0;
    const GIB: f64 = MIB * 1024.0;
    let b = bytes as f64;
    if b >= GIB {
        format!("{:.2} GB", b / GIB)
    } else if b >= MIB {
        format!("{:.2} MB", b / MIB)
    } else if b >= KIB {
        format!("{:.2} KB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}
