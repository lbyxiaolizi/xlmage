//! REST API route assembly under `/api/v1/*`.

pub mod admin;
pub mod albums;
pub mod auth_api;
pub mod exports;
pub mod images;
pub mod public;
pub mod shares;
pub mod stats;

use axum::Router;
use axum::routing::{delete, get, post, put};

use crate::openapi::openapi_json;
use crate::ssr::delete_confirm_page;
use crate::state::AppState;
use crate::upload::{
    presign_upload, presign_upload_complete, upload_from_url, upload_image, upload_instant,
    upload_precheck,
};

pub fn build_api_router() -> Router<AppState> {
    build_api_router_with_compat(false)
}

/// Builds the `/api/v1/*` router. When `lsky_at_root` is `true` (`compat.lsky_enabled &&
/// compat.mount_at_root == LskyV1`), the 4 colliding method handlers are replaced in-place
/// with Lsky Pro v1 handlers so Axum never panics on duplicate routes.
pub fn build_api_router_with_compat(lsky_at_root: bool) -> Router<AppState> {
    let tokens_route = if lsky_at_root {
        get(auth_api::list_tokens).post(crate::compat::lsky::create_token)
    } else {
        get(auth_api::list_tokens).post(auth_api::create_token)
    };
    let upload_route = if lsky_at_root {
        post(crate::compat::lsky::upload_root)
    } else {
        post(upload_image)
    };
    let images_list_route = if lsky_at_root {
        get(crate::compat::lsky::list_images_root)
    } else {
        get(images::list_images)
    };
    let image_item_route = if lsky_at_root {
        get(images::get_image)
            .patch(images::update_image)
            .delete(crate::compat::lsky::delete_image)
    } else {
        get(images::get_image)
            .patch(images::update_image)
            .delete(images::delete_image)
    };

    Router::new()
        // OpenAPI 3.x spec
        .route("/api/v1/openapi.json", get(openapi_json))
        // Setup wizard
        .route("/api/v1/setup/status", get(auth_api::setup_status))
        .route("/api/v1/setup/init", post(auth_api::setup_init))
        // Auth & public settings
        .route("/api/v1/auth/login", post(auth_api::login))
        .route("/api/v1/auth/register", post(auth_api::register))
        .route("/api/v1/auth/logout", post(auth_api::logout))
        .route("/api/v1/auth/password", post(auth_api::change_password))
        .route("/api/v1/auth/me", get(auth_api::auth_me))
        .route("/api/v1/settings/public", get(auth_api::public_settings))
        // Public gallery & placeholder client config exports
        .route("/api/v1/public/images", get(public::list_public_images))
        .route(
            "/api/v1/public/exports/{target}",
            get(exports::get_public_export),
        )
        // API tokens
        .route("/api/v1/tokens", tokens_route)
        .route("/api/v1/tokens/{id}", delete(auth_api::revoke_token))
        // Upload & precheck
        .route("/api/v1/upload", upload_route)
        .route("/api/v1/upload/precheck", post(upload_precheck))
        .route("/api/v1/upload/instant", post(upload_instant))
        .route("/api/v1/upload/from-url", post(upload_from_url))
        .route("/api/v1/upload/presign", post(presign_upload))
        .route(
            "/api/v1/upload/presign/complete",
            post(presign_upload_complete),
        )
        // Images (static `/by-token/` routes take precedence over `/{short_id}`)
        .route(
            "/api/v1/images/by-token/{token}",
            get(delete_confirm_page).delete(images::delete_image_by_token),
        )
        .route(
            "/api/v1/images/by-token/{token}/confirm",
            post(images::confirm_delete_image_by_token),
        )
        .route("/api/v1/images", images_list_route)
        .route(
            "/api/v1/images/batch-update",
            post(images::batch_update_images),
        )
        .route(
            "/api/v1/images/batch-delete",
            post(images::batch_delete_images),
        )
        .route(
            "/api/v1/images/batch-restore",
            post(images::batch_restore_images),
        )
        .route(
            "/api/v1/images/{short_id}/restore",
            post(images::restore_image),
        )
        .route("/api/v1/images/{short_id}", image_item_route)
        // Albums
        .route(
            "/api/v1/albums",
            get(albums::list_albums).post(albums::create_album),
        )
        .route(
            "/api/v1/albums/batch-update",
            post(albums::batch_update_albums),
        )
        .route(
            "/api/v1/albums/batch-delete",
            post(albums::batch_delete_albums),
        )
        .route(
            "/api/v1/albums/{short_id}",
            get(albums::get_album)
                .patch(albums::update_album)
                .delete(albums::delete_album),
        )
        .route(
            "/api/v1/albums/{short_id}/images",
            get(albums::list_album_images).post(albums::add_album_images),
        )
        .route(
            "/api/v1/albums/{short_id}/images/remove",
            post(albums::remove_album_images),
        )
        .route(
            "/api/v1/albums/{short_id}/images/{image_short_id}",
            delete(albums::remove_album_image),
        )
        // Shares
        .route(
            "/api/v1/shares",
            get(shares::list_shares).post(shares::create_share),
        )
        .route("/api/v1/shares/{code}", delete(shares::revoke_share))
        // Analytics overview
        .route("/api/v1/stats/overview", get(stats::stats_overview))
        // Client config exports
        .route(
            "/api/v1/exports/{target}",
            get(exports::get_export).post(exports::post_export),
        )
        // Admin endpoints
        .route(
            "/api/v1/admin/users",
            get(admin::list_users).post(admin::create_user),
        )
        .route("/api/v1/admin/users/{id}", axum::routing::patch(admin::update_user))
        .route(
            "/api/v1/admin/users/{id}/password",
            post(admin::reset_user_password),
        )
        .route(
            "/api/v1/admin/groups",
            get(admin::list_groups).post(admin::create_group),
        )
        .route(
            "/api/v1/admin/groups/{id}",
            axum::routing::patch(admin::update_group).delete(admin::delete_group),
        )
        .route(
            "/api/v1/admin/groups/{id}/strategies",
            put(admin::set_group_strategies),
        )
        .route(
            "/api/v1/admin/strategies",
            get(admin::list_strategies).post(admin::create_strategy),
        )
        .route(
            "/api/v1/admin/strategies/test",
            post(admin::test_strategy_config),
        )
        .route(
            "/api/v1/admin/strategies/{id}",
            axum::routing::patch(admin::update_strategy).delete(admin::delete_strategy),
        )
        .route(
            "/api/v1/admin/strategies/{id}/test",
            post(admin::test_existing_strategy),
        )
        .route("/api/v1/admin/jobs", get(admin::list_jobs))
        .route("/api/v1/admin/jobs/{id}/retry", post(admin::retry_job))
        .route("/api/v1/admin/audit-logs", get(admin::list_audit_logs))
        .route(
            "/api/v1/admin/settings",
            get(admin::get_settings).put(admin::update_settings),
        )
}
