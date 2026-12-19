//! `xlmage-web` — Root Leptos 0.8 CSR public portal & `/admin` management console.

mod api;
mod components;
mod i18n;
mod js;
mod layout;
mod pages;
mod routes;
mod state;
mod upload_engine;
mod util;

use leptos::prelude::*;
use leptos_meta::{Title, provide_meta_context};
use leptos_router::components::{Redirect, Route, Router, Routes};
use leptos_router::path;
use thaw::ConfigProvider;

use crate::i18n::I18nContextProvider;
use crate::js::ListenerGuard;
use crate::layout::{AppShell, PublicLayout, ToastStack};
use crate::pages::admin_audit::AdminAuditPage;
use crate::pages::admin_groups::AdminGroupsPage;
use crate::pages::admin_jobs::AdminJobsPage;
use crate::pages::admin_settings::AdminSettingsPage;
use crate::pages::admin_strategies::AdminStrategiesPage;
use crate::pages::admin_users::AdminUsersPage;
use crate::pages::albums::AlbumsPage;
use crate::pages::api_docs::ApiDocsPage;
use crate::pages::auth_pages::{LoginPage, RegisterPage, SetupPage};
use crate::pages::dashboard::DashboardPage;
use crate::pages::explore::ExplorePage;
use crate::pages::history::HistoryPage;
use crate::pages::images::ImagesPage;
use crate::pages::public_home::PublicHomePage;
use crate::pages::shares::SharesPage;
use crate::pages::tokens::TokensPage;
use crate::pages::upload::UploadPage;
use crate::state::AppState;

fn main() {
    mount_to_body(App);
}

#[component]
fn App() -> impl IntoView {
    provide_meta_context();
    let state = AppState::new();
    provide_context(state);

    view! {
        <I18nContextProvider>
            <AppInner />
        </I18nContextProvider>
    }
}

#[component]
fn AppInner() -> impl IntoView {
    let state = state::use_app_state();
    i18n::init_locale_from_storage();

    Effect::new(move |_| {
        state.bootstrap();
    });

    // Global Ctrl/⌘ + K command palette & Escape close shortcut (cleaned up on unmount).
    let key_guard: StoredValue<Option<ListenerGuard>, LocalStorage> = StoredValue::new_local(Some(
        ListenerGuard::window_keydown(move |ev| {
            let key = ev.key();
            if (ev.meta_key() || ev.ctrl_key()) && key.eq_ignore_ascii_case("k") {
                ev.prevent_default();
                let _ = state.cmdk_open.try_update(|v| *v = !*v);
            } else if key == "Escape" {
                if state.cmdk_open.try_get_untracked().unwrap_or(false) {
                    let _ = state.cmdk_open.try_set(false);
                } else if state.mobile_nav_open.try_get_untracked().unwrap_or(false) {
                    let _ = state.mobile_nav_open.try_set(false);
                }
            }
        }),
    ));
    on_cleanup(move || {
        let _ = key_guard.try_update_value(|g| {
            let _ = g.take();
        });
    });

    let site_title = move || {
        state
            .public_settings
            .get()
            .map(|s| s.site_name)
            .unwrap_or_else(|| "xlmage".to_string())
    };

    view! {
        <Title text=site_title />
        <ConfigProvider theme=state.thaw_theme>
            <Router>
                <Routes fallback=|| view! { <Redirect path=routes::PUBLIC_HOME options=routes::nav_opts_replace() /> }>
                    // Public Portal routes
                    <Route path=path!("/") view=|| view! { <PublicLayout><PublicHomePage /></PublicLayout> } />
                    <Route path=path!("/explore") view=|| view! { <PublicLayout><ExplorePage /></PublicLayout> } />
                    <Route path=path!("/history") view=|| view! { <PublicLayout><HistoryPage /></PublicLayout> } />
                    <Route path=path!("/api-docs") view=|| view! { <PublicLayout><ApiDocsPage /></PublicLayout> } />
                    <Route path=path!("/login") view=LoginPage />
                    <Route path=path!("/register") view=RegisterPage />

                    // Admin Console routes (preserved under /admin/*)
                    <Route path=path!("/admin/setup") view=SetupPage />
                    <Route path=path!("/admin/login") view=LoginPage />
                    <Route path=path!("/admin") view=|| view! { <AppShell><DashboardPage /></AppShell> } />
                    <Route path=path!("/admin/") view=|| view! { <AppShell><DashboardPage /></AppShell> } />
                    <Route path=path!("/admin/upload") view=|| view! { <AppShell><UploadPage /></AppShell> } />
                    <Route path=path!("/admin/images") view=|| view! { <AppShell><ImagesPage /></AppShell> } />
                    <Route path=path!("/admin/albums") view=|| view! { <AppShell><AlbumsPage /></AppShell> } />
                    <Route path=path!("/admin/shares") view=|| view! { <AppShell><SharesPage /></AppShell> } />
                    <Route path=path!("/admin/tokens") view=|| view! { <AppShell><TokensPage /></AppShell> } />
                    <Route path=path!("/admin/strategies") view=|| view! { <AppShell><AdminStrategiesPage /></AppShell> } />
                    <Route path=path!("/admin/groups") view=|| view! { <AppShell><AdminGroupsPage /></AppShell> } />
                    <Route path=path!("/admin/users") view=|| view! { <AppShell><AdminUsersPage /></AppShell> } />
                    <Route path=path!("/admin/jobs") view=|| view! { <AppShell><AdminJobsPage /></AppShell> } />
                    <Route path=path!("/admin/audit") view=|| view! { <AppShell><AdminAuditPage /></AppShell> } />
                    <Route path=path!("/admin/settings") view=|| view! { <AppShell><AdminSettingsPage /></AppShell> } />
                </Routes>
            </Router>
            <ToastStack />
        </ConfigProvider>
    }
}
