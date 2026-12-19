//! Canonical public portal & `/admin` route constants, double-prefix-safe path helpers, and router options.
//!
//! With root `<Router>` (`base` unset):
//! - Public routes live at `/`, `/explore`, `/history`, `/login`, `/register`, `/api-docs`.
//! - Admin console routes stay under `/admin/...` (`ADMIN_*` constants).
//! - All programmatic navigations & `<Redirect>` still pass `nav_opts()` / `nav_opts_replace()`
//!   (`resolve: false`) so absolute paths are always preserved verbatim.

use leptos_router::NavigateOptions;

use crate::api::encode_uri_component;

pub const PUBLIC_HOME: &str = "/";
pub const PUBLIC_EXPLORE: &str = "/explore";
pub const PUBLIC_HISTORY: &str = "/history";
pub const PUBLIC_LOGIN: &str = "/login";
pub const PUBLIC_REGISTER: &str = "/register";
pub const PUBLIC_API_DOCS: &str = "/api-docs";

pub const ADMIN_BASE: &str = "/admin";

pub const ADMIN_ROOT: &str = "/admin/";
pub const ADMIN_SETUP: &str = "/admin/setup";
pub const ADMIN_LOGIN: &str = "/admin/login";
pub const ADMIN_UPLOAD: &str = "/admin/upload";
pub const ADMIN_IMAGES: &str = "/admin/images";
pub const ADMIN_ALBUMS: &str = "/admin/albums";
pub const ADMIN_SHARES: &str = "/admin/shares";
pub const ADMIN_TOKENS: &str = "/admin/tokens";
pub const ADMIN_STRATEGIES: &str = "/admin/strategies";
pub const ADMIN_GROUPS: &str = "/admin/groups";
pub const ADMIN_USERS: &str = "/admin/users";
pub const ADMIN_JOBS: &str = "/admin/jobs";
pub const ADMIN_AUDIT: &str = "/admin/audit";
pub const ADMIN_SETTINGS: &str = "/admin/settings";

/// Builds a canonical `/admin/...` href without ever duplicating the `/admin` prefix.
#[allow(dead_code)]
pub fn admin_href(subpath: &str) -> String {
    let trimmed = subpath.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return ADMIN_ROOT.to_string();
    }

    let (path_part, suffix) = match trimmed.find(['?', '#']) {
        Some(idx) => (&trimmed[..idx], &trimmed[idx..]),
        None => (trimmed, ""),
    };

    let mut rest = path_part;
    loop {
        rest = rest.trim_start_matches('/');
        if rest == "admin" {
            rest = "";
            break;
        }
        if let Some(after) = rest.strip_prefix("admin/") {
            rest = after;
        } else {
            break;
        }
    }

    let mut normalized = String::new();
    for seg in rest.split('/').filter(|s| !s.is_empty()) {
        if !normalized.is_empty() {
            normalized.push('/');
        }
        normalized.push_str(seg);
    }

    if normalized.is_empty() {
        if suffix.is_empty() {
            ADMIN_ROOT.to_string()
        } else {
            format!("{ADMIN_ROOT}{suffix}")
        }
    } else {
        format!("{ADMIN_BASE}/{normalized}{suffix}")
    }
}

/// Navigation options for canonical absolute paths (`resolve: false`).
pub fn nav_opts() -> NavigateOptions {
    NavigateOptions {
        resolve: false,
        replace: false,
        ..Default::default()
    }
}

/// Navigation options for absolute redirects replacing history (`resolve: false, replace: true`).
pub fn nav_opts_replace() -> NavigateOptions {
    NavigateOptions {
        resolve: false,
        replace: true,
        ..Default::default()
    }
}

pub fn images_search_href(query: &str) -> String {
    format!("{ADMIN_IMAGES}?q={}", encode_uri_component(query))
}

pub fn images_album_href(album_id: &str) -> String {
    format!("{ADMIN_IMAGES}?album={}", encode_uri_component(album_id))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ALL_PUBLIC_ROUTES: &[&str] = &[
        PUBLIC_HOME,
        PUBLIC_EXPLORE,
        PUBLIC_HISTORY,
        PUBLIC_LOGIN,
        PUBLIC_REGISTER,
        PUBLIC_API_DOCS,
    ];

    const ALL_ADMIN_ROUTES: &[&str] = &[
        ADMIN_ROOT,
        ADMIN_SETUP,
        ADMIN_LOGIN,
        ADMIN_UPLOAD,
        ADMIN_IMAGES,
        ADMIN_ALBUMS,
        ADMIN_SHARES,
        ADMIN_TOKENS,
        ADMIN_STRATEGIES,
        ADMIN_GROUPS,
        ADMIN_USERS,
        ADMIN_JOBS,
        ADMIN_AUDIT,
        ADMIN_SETTINGS,
    ];

    #[test]
    fn public_routes_are_root_absolute_and_clean() {
        for route in ALL_PUBLIC_ROUTES {
            assert!(route.starts_with('/'), "public route must start with /: {route}");
            assert!(!route.contains("//"), "public route must not contain //: {route}");
            assert!(!route.starts_with("/admin"), "public route must not live under /admin: {route}");
        }
    }

    #[test]
    fn route_constants_never_duplicate_admin_prefix() {
        for route in ALL_ADMIN_ROUTES {
            assert!(
                route.starts_with("/admin/"),
                "route must start with /admin/: {route}"
            );
            assert!(
                !route.starts_with("/admin/admin"),
                "route must not double-prefix /admin/admin: {route}"
            );
            assert!(
                !route.contains("//"),
                "route must not contain double slashes: {route}"
            );
        }
    }

    #[test]
    fn admin_href_collapses_duplicate_prefixes_and_slashes() {
        assert_eq!(admin_href(""), "/admin/");
        assert_eq!(admin_href("/"), "/admin/");
        assert_eq!(admin_href("/admin"), "/admin/");
        assert_eq!(admin_href("/admin/"), "/admin/");
        assert_eq!(admin_href("/admin/admin/"), "/admin/");
        assert_eq!(admin_href("audit"), "/admin/audit");
        assert_eq!(admin_href("/audit"), "/admin/audit");
        assert_eq!(admin_href("/admin/audit"), "/admin/audit");
        assert_eq!(admin_href("/admin/admin/audit"), "/admin/audit");
        assert_eq!(admin_href("///admin///admin///strategies"), "/admin/strategies");
        assert_eq!(admin_href("/images?q=hello"), "/admin/images?q=hello");
        assert_eq!(admin_href("/admin/images?album=abc#top"), "/admin/images?album=abc#top");
        assert_eq!(admin_href("/admin/?tab=1"), "/admin/?tab=1");
    }

    #[test]
    fn nav_options_disable_base_re_resolution() {
        assert!(!nav_opts().resolve);
        assert!(!nav_opts().replace);
        assert!(!nav_opts_replace().resolve);
        assert!(nav_opts_replace().replace);
    }

    #[test]
    fn image_filter_hrefs_encode_values_under_single_admin_prefix() {
        assert_eq!(images_search_href("a b&c"), "/admin/images?q=a%20b%26c");
        assert_eq!(images_album_href("id/1"), "/admin/images?album=id%2F1");
    }
}
