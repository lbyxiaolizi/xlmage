//! Shared shell layout, navigation sidebar, topbar, command palette (Ctrl/⌘+K), and toast stack.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;
use leptos_router::hooks::{use_location, use_navigate};
use xlmage_shared::{AlbumDto, ChangePasswordRequest, ImageSummaryDto, UserRole};

use crate::api::{self, ImageListParams};
use crate::i18n::{self, Locale, pick, pick_untracked, t, use_i18n};
use crate::js;
use crate::routes;
use crate::state::{AuthState, ThemeMode, ToastKind, use_app_state};
use crate::util::bind_escape_close;

#[component]
pub fn ToastStack() -> impl IntoView {
    let state = use_app_state();
    view! {
        <div class="toast-stack" aria-live="polite">
            <For
                each=move || state.toasts.get()
                key=|item| item.id
                children=move |item| {
                    let id = item.id;
                    view! {
                        <div class=item.kind.class()>
                            <span>{item.message}</span>
                            <button
                                type="button"
                                class="btn btn-ghost btn-sm"
                                on:click=move |_| state.dismiss_toast(id)
                            >
                                "×"
                            </button>
                        </div>
                    }
                }
            />
        </div>
    }
}

#[component]
pub fn ThemeLangControls() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();
    view! {
        <div class="topbar-controls">
            <button
                type="button"
                class="btn btn-sm"
                on:click=move |_| i18n::toggle_locale()
            >
                {move || match i18n.get_locale() {
                    Locale::zh => "EN",
                    Locale::en => "中文",
                }}
            </button>
            <button
                type="button"
                class="btn btn-sm"
                on:click=move |_| state.toggle_theme()
            >
                {move || match state.theme.get() {
                    ThemeMode::Dark => t!(i18n, theme_light).into_any(),
                    ThemeMode::Light => t!(i18n, theme_dark).into_any(),
                }}
            </button>
        </div>
    }
}

#[derive(Clone)]
struct NavEntry {
    href: &'static str,
    index: &'static str,
    label_zh: &'static str,
    label_en: &'static str,
    admin_only: bool,
}

const WORKSPACE_NAV: &[NavEntry] = &[
    NavEntry { href: routes::ADMIN_ROOT, index: "01", label_zh: "概览", label_en: "Overview", admin_only: false },
    NavEntry { href: routes::ADMIN_UPLOAD, index: "02", label_zh: "批量上传", label_en: "Upload", admin_only: false },
    NavEntry { href: routes::ADMIN_IMAGES, index: "03", label_zh: "图库", label_en: "Images", admin_only: false },
    NavEntry { href: routes::ADMIN_ALBUMS, index: "04", label_zh: "相册", label_en: "Albums", admin_only: false },
    NavEntry { href: routes::ADMIN_SHARES, index: "05", label_zh: "分享链接", label_en: "Shares", admin_only: false },
    NavEntry { href: routes::ADMIN_TOKENS, index: "06", label_zh: "Token 与导出", label_en: "Tokens & Exports", admin_only: false },
];

const ADMIN_NAV: &[NavEntry] = &[
    NavEntry { href: routes::ADMIN_STRATEGIES, index: "07", label_zh: "存储策略", label_en: "Strategies", admin_only: true },
    NavEntry { href: routes::ADMIN_GROUPS, index: "08", label_zh: "角色组", label_en: "Role Groups", admin_only: true },
    NavEntry { href: routes::ADMIN_USERS, index: "09", label_zh: "用户管理", label_en: "Users", admin_only: true },
    NavEntry { href: routes::ADMIN_JOBS, index: "10", label_zh: "异步任务", label_en: "Jobs", admin_only: true },
    NavEntry { href: routes::ADMIN_AUDIT, index: "11", label_zh: "审计日志", label_en: "Audit Logs", admin_only: true },
    NavEntry { href: routes::ADMIN_SETTINGS, index: "12", label_zh: "系统设置", label_en: "Settings", admin_only: true },
];

#[component]
pub fn CommandPalette() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();
    let nav_store = StoredValue::new_local(use_navigate());
    let query = RwSignal::new(String::new());
    let images = RwSignal::new(Vec::<ImageSummaryDto>::new());
    let albums = RwSignal::new(Vec::<AlbumDto>::new());
    let searching = RwSignal::new(false);
    let search_seq = RwSignal::new(0u32);

    Effect::new(move |_| {
        if state.cmdk_open.get() {
            query.set(String::new());
            images.set(Vec::new());
            albums.set(Vec::new());
            js::set_timeout_once(20, || js::focus_id("cmdk-search-input"));
        }
    });

    Effect::new(move |_| {
        if !state.cmdk_open.get() {
            return;
        }
        let q = query.get().trim().to_string();
        if q.is_empty() {
            images.set(Vec::new());
            albums.set(Vec::new());
            return;
        }
        let next_seq = search_seq.get_untracked().wrapping_add(1);
        search_seq.set(next_seq);
        searching.set(true);
        spawn_local(async move {
            let params = ImageListParams {
                page: 1,
                page_size: 6,
                query: Some(q.clone()),
                ..Default::default()
            };
            let img_res = api::list_images(&params).await;
            let alb_res = api::list_albums(1, 30).await;
            if search_seq.try_get_untracked() != Some(next_seq) {
                return;
            }
            let _ = searching.try_set(false);
            if let Ok(page) = img_res {
                let _ = images.try_set(page.items);
            }
            if let Ok(page) = alb_res {
                let ql = q.to_lowercase();
                let _ = albums.try_set(
                    page.items
                        .into_iter()
                        .filter(|a| a.name.to_lowercase().contains(&ql) || a.id.as_str().to_lowercase().contains(&ql))
                        .take(5)
                        .collect(),
                );
            }
        });
    });

    let nav_matches = move || {
        let q = query.get().trim().to_lowercase();
        let is_admin = state.is_admin();
        WORKSPACE_NAV
            .iter()
            .chain(ADMIN_NAV.iter())
            .filter(|e| !e.admin_only || is_admin)
            .filter(|e| {
                q.is_empty()
                    || e.label_zh.to_lowercase().contains(&q)
                    || e.label_en.to_lowercase().contains(&q)
                    || e.href.to_lowercase().contains(&q)
            })
            .cloned()
            .collect::<Vec<_>>()
    };

    view! {
        <Show when=move || state.cmdk_open.get()>
            <div
                class="overlay overlay-cmdk"
                on:click=move |_| state.cmdk_open.set(false)
            >
                <div
                    class="cmdk-box"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || pick("命令面板", "Command palette")
                    on:click=move |ev| ev.stop_propagation()
                >
                    <input
                        id="cmdk-search-input"
                        type="text"
                        class="cmdk-input"
                        placeholder=move || pick("搜索页面、图片或相册…", "Jump to page or search images/albums…")
                        prop:value=move || query.get()
                        on:input=move |ev| query.set(event_target_value(&ev))
                    />
                    <div class="cmdk-list">
                        <div class="cmdk-group-label">{move || pick("页面导航", "Pages")}</div>
                        {move || {
                            nav_matches()
                                .into_iter()
                                .map(|entry| {
                                    let href = entry.href;
                                    view! {
                                        <button
                                            type="button"
                                            class="cmdk-item"
                                            on:click=move |_| {
                                                state.cmdk_open.set(false);
                                                nav_store.with_value(|nav| nav(href, routes::nav_opts()));
                                            }
                                        >
                                            <span>
                                                <span class="cmdk-index">{entry.index}</span>
                                                {move || pick(entry.label_zh, entry.label_en)}
                                            </span>
                                            <span class="hint mono">{href}</span>
                                        </button>
                                    }
                                })
                                .collect_view()
                        }}

                        <Show when=move || searching.get()>
                            <div class="hint" style="padding: 8px 10px;">{move || t!(i18n, loading)}</div>
                        </Show>

                        <Show when=move || !images.get().is_empty()>
                            <div class="cmdk-group-label">{move || t!(i18n, nav_images)}</div>
                            {move || {
                                images
                                    .get()
                                    .into_iter()
                                    .map(|img| {
                                        let target = routes::images_search_href(&img.filename);
                                        view! {
                                            <button
                                                type="button"
                                                class="cmdk-item"
                                                on:click=move |_| {
                                                    state.cmdk_open.set(false);
                                                    nav_store.with_value(|nav| nav(&target, routes::nav_opts()));
                                                }
                                            >
                                                <span class="cell-ellipsis">{img.filename}</span>
                                                <span class="badge mono">{img.id.to_string()}</span>
                                            </button>
                                        }
                                    })
                                    .collect_view()
                            }}
                        </Show>

                        <Show when=move || !albums.get().is_empty()>
                            <div class="cmdk-group-label">{move || t!(i18n, nav_albums)}</div>
                            {move || {
                                albums
                                    .get()
                                    .into_iter()
                                    .map(|alb| {
                                        let target = routes::images_album_href(alb.id.as_str());
                                        view! {
                                            <button
                                                type="button"
                                                class="cmdk-item"
                                                on:click=move |_| {
                                                    state.cmdk_open.set(false);
                                                    nav_store.with_value(|nav| nav(&target, routes::nav_opts()));
                                                }
                                            >
                                                <span class="cell-ellipsis">{alb.name}</span>
                                                <span class="badge">{format!("{} imgs", alb.image_count)}</span>
                                            </button>
                                        }
                                    })
                                    .collect_view()
                            }}
                        </Show>
                    </div>
                </div>
            </div>
        </Show>
    }
}

fn validate_password_change(current: &str, new_pw: &str, confirm_pw: &str) -> Option<(&'static str, &'static str)> {
    if current.is_empty() {
        return Some(("请输入当前密码", "Enter your current password"));
    }
    if !(8..=256).contains(&new_pw.len()) {
        return Some(("新密码长度须为 8–256 字节", "New password must be 8–256 bytes"));
    }
    if new_pw != confirm_pw {
        return Some(("两次输入的新密码不一致", "New passwords do not match"));
    }
    if new_pw == current {
        return Some(("新密码不能与当前密码相同", "New password must differ from current password"));
    }
    None
}

#[component]
fn ChangePasswordModal(open: RwSignal<bool>) -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let current_password = RwSignal::new(String::new());
    let new_password = RwSignal::new(String::new());
    let confirm_password = RwSignal::new(String::new());
    let error_msg = RwSignal::new(Option::<String>::None);
    let busy = RwSignal::new(false);

    bind_escape_close(state, move || {
        if open.try_get_untracked().unwrap_or(false) && !busy.try_get_untracked().unwrap_or(false) {
            let _ = open.try_set(false);
        }
    });

    Effect::new(move |_| {
        let is_open = open.get();
        current_password.set(String::new());
        new_password.set(String::new());
        confirm_password.set(String::new());
        error_msg.set(None);
        busy.set(false);
        if is_open {
            js::set_timeout_once(20, || js::focus_id("pw-current-input"));
        }
    });

    let close_modal = move || {
        if !busy.get_untracked() {
            open.set(false);
        }
    };

    let on_submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() {
            return;
        }
        let current = current_password.get_untracked();
        let new_pw = new_password.get_untracked();
        let confirm_pw = confirm_password.get_untracked();
        if let Some((zh, en)) = validate_password_change(&current, &new_pw, &confirm_pw) {
            error_msg.set(Some(pick_untracked(zh, en).to_string()));
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            state.clear_auth();
            return;
        };
        busy.set(true);
        error_msg.set(None);
        let req = ChangePasswordRequest {
            current_password: current,
            new_password: new_pw,
        };
        spawn_local(async move {
            let res = api::change_password(&req, &csrf).await;
            let _ = busy.try_set(false);
            match res {
                Ok(new_me) => {
                    state.set_authenticated(new_me);
                    let _ = current_password.try_set(String::new());
                    let _ = new_password.try_set(String::new());
                    let _ = confirm_password.try_set(String::new());
                    let _ = error_msg.try_set(None);
                    let _ = open.try_set(false);
                    state.toast(
                        ToastKind::Success,
                        pick_untracked(
                            "密码已更新，其他会话已注销（现有 API Token 保持有效）",
                            "Password updated; other sessions revoked (existing API tokens remain active)",
                        ),
                    );
                }
                Err(err) => {
                    let is_wrong_current = err.status == 401
                        && err.detail.to_ascii_lowercase().contains("current password");
                    if is_wrong_current {
                        let _ = error_msg.try_set(Some(
                            pick_untracked("当前密码不正确", "Current password is incorrect")
                                .to_string(),
                        ));
                    } else {
                        if err.is_unauthorized() {
                            state.clear_auth();
                        }
                        let _ = error_msg.try_set(Some(err.display_message()));
                    }
                }
            }
        });
    };

    view! {
        <Show when=move || open.get()>
            <div class="overlay" on:click=move |_| close_modal()>
                <div
                    class="modal"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || pick("修改密码", "Change Password")
                    on:click=move |ev| ev.stop_propagation()
                >
                    <div class="modal-header">
                        <h2 class="modal-title">{move || pick("修改密码", "Change Password")}</h2>
                        <button
                            type="button"
                            class="btn btn-sm btn-ghost"
                            disabled=move || busy.get()
                            on:click=move |_| close_modal()
                        >
                            "×"
                        </button>
                    </div>

                    <div class="alert alert-info">
                        {move || pick(
                            "更新密码后，其他设备的登录会话将被立即注销；现有 API Token 保持有效。",
                            "Other signed-in sessions will be revoked immediately; existing API tokens remain active.",
                        )}
                    </div>

                    {move || error_msg.get().map(|msg| view! {
                        <div class="alert alert-error" role="alert">{msg}</div>
                    })}

                    <form on:submit=on_submit>
                        <div class="field">
                            <label for="pw-current-input">{move || pick("当前密码", "Current password")}</label>
                            <input
                                id="pw-current-input"
                                type="password"
                                class="input"
                                autocomplete="current-password"
                                required=true
                                disabled=move || busy.get()
                                prop:value=move || current_password.get()
                                on:input=move |ev| {
                                    current_password.set(event_target_value(&ev));
                                    if error_msg.get_untracked().is_some() {
                                        error_msg.set(None);
                                    }
                                }
                            />
                        </div>
                        <div class="field">
                            <label for="pw-new-input">{move || pick("新密码 (8–256)", "New password (8–256)")}</label>
                            <input
                                id="pw-new-input"
                                type="password"
                                class="input"
                                autocomplete="new-password"
                                minlength="8"
                                maxlength="256"
                                required=true
                                disabled=move || busy.get()
                                prop:value=move || new_password.get()
                                on:input=move |ev| {
                                    new_password.set(event_target_value(&ev));
                                    if error_msg.get_untracked().is_some() {
                                        error_msg.set(None);
                                    }
                                }
                            />
                        </div>
                        <div class="field">
                            <label for="pw-confirm-input">{move || pick("确认新密码", "Confirm new password")}</label>
                            <input
                                id="pw-confirm-input"
                                type="password"
                                class="input"
                                autocomplete="new-password"
                                minlength="8"
                                maxlength="256"
                                required=true
                                disabled=move || busy.get()
                                prop:value=move || confirm_password.get()
                                on:input=move |ev| {
                                    confirm_password.set(event_target_value(&ev));
                                    if error_msg.get_untracked().is_some() {
                                        error_msg.set(None);
                                    }
                                }
                            />
                        </div>

                        <div class="modal-footer">
                            <button
                                type="submit"
                                class="btn btn-primary"
                                disabled=move || busy.get()
                            >
                                {move || if busy.get() { pick("更新中…", "Updating…") } else { pick("更新密码", "Update password") }}
                            </button>
                            <button
                                type="button"
                                class="btn"
                                disabled=move || busy.get()
                                on:click=move |_| close_modal()
                            >
                                {move || t!(i18n, cancel)}
                            </button>
                        </div>
                    </form>
                </div>
            </div>
        </Show>
    }
}

#[component]
pub fn AppShell(children: ChildrenFn) -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();
    let location = use_location();
    let navigate = use_navigate();
    let pw_modal_open = RwSignal::new(false);

    // Redirect unauthenticated or uninitialized users cleanly.
    Effect::new(move |_| {
        let path = location.pathname.get();
        match state.auth.get() {
            AuthState::NeedsSetup(_) if path != routes::ADMIN_SETUP => {
                pw_modal_open.set(false);
                navigate(routes::ADMIN_SETUP, routes::nav_opts_replace());
            }
            AuthState::Unauthenticated if path != routes::ADMIN_LOGIN && path != routes::ADMIN_SETUP => {
                pw_modal_open.set(false);
                navigate(routes::ADMIN_LOGIN, routes::nav_opts_replace());
            }
            _ => {}
        }
    });

    // Site name from public settings.
    let site_name = move || {
        state
            .public_settings
            .get()
            .map(|s| s.site_name)
            .unwrap_or_else(|| "xlmage".to_string())
    };

    view! {
        {move || match state.auth.get() {
            AuthState::Loading => view! {
                <div class="auth-loading">
                    <span class="swiss-spinner" role="status" aria-label="Loading"></span>
                    <span>{move || t!(i18n, loading)}</span>
                </div>
            }.into_any(),
            AuthState::Authenticated(me) => {
                let is_admin = me.user.role == UserRole::Admin;
                let username = me.user.username.clone();
                let role_label = me.user.role.as_str().to_string();
                let sidebar_class = move || {
                    if state.mobile_nav_open.get() {
                        "sidebar open"
                    } else {
                        "sidebar"
                    }
                };
                view! {
                    <div class="app-shell">
                        <Show when=move || state.mobile_nav_open.get()>
                            <div
                                class="sidebar-backdrop"
                                on:click=move |_| state.mobile_nav_open.set(false)
                            />
                        </Show>
                        <aside class=sidebar_class>
                            <A href=routes::ADMIN_ROOT attr:class="brand" on:click=move |_| state.mobile_nav_open.set(false)>
                                <span class="brand-mark">"X"</span>
                                <span>{site_name}</span>
                            </A>

                            <div class="nav-section">
                                <span class="nav-section-dash" />
                                <span>{move || t!(i18n, nav_workspace)}</span>
                            </div>
                            {WORKSPACE_NAV
                                .iter()
                                .cloned()
                                .map(|entry| {
                                    let is_exact = entry.href == routes::ADMIN_ROOT;
                                    view! {
                                        <A
                                            href=entry.href
                                            exact=is_exact
                                            attr:class="nav-link"
                                            on:click=move |_| state.mobile_nav_open.set(false)
                                        >
                                            <span class="nav-icon">{entry.index}</span>
                                            <span>{move || pick(entry.label_zh, entry.label_en)}</span>
                                        </A>
                                    }
                                })
                                .collect_view()}

                            <Show when=move || is_admin>
                                <div class="nav-section">
                                    <span class="nav-section-dash" />
                                    <span>{move || t!(i18n, nav_admin)}</span>
                                </div>
                                {ADMIN_NAV
                                    .iter()
                                    .cloned()
                                    .map(|entry| {
                                        view! {
                                            <A
                                                href=entry.href
                                                attr:class="nav-link"
                                                on:click=move |_| state.mobile_nav_open.set(false)
                                            >
                                                <span class="nav-icon">{entry.index}</span>
                                                <span>{move || pick(entry.label_zh, entry.label_en)}</span>
                                            </A>
                                        }
                                    })
                                    .collect_view()}
                            </Show>

                            <div class="sidebar-footer">
                                <div>
                                    <A href=routes::PUBLIC_HOME attr:class="sidebar-portal-link">
                                        {move || pick("↗ 返回前台首页", "↗ Public portal")}
                                    </A>
                                </div>
                                <button
                                    type="button"
                                    class="btn btn-sm mobile-pw-btn"
                                    on:click=move |_| {
                                        state.mobile_nav_open.set(false);
                                        pw_modal_open.set(true);
                                    }
                                >
                                    {move || pick("修改密码", "Password")}
                                </button>
                                <div class="mt-2">
                                    {move || {
                                        let ver = state
                                            .public_settings
                                            .get()
                                            .map(|s| s.version)
                                            .unwrap_or_else(|| "0.1.0".to_string());
                                        format!("xlmage v{ver}")
                                    }}
                                </div>
                                <div class="hint">"Ctrl/⌘ + K"</div>
                            </div>
                        </aside>

                        <div class="main-col">
                            <header class="topbar">
                                <button
                                    type="button"
                                    class="btn btn-sm mobile-menu-btn"
                                    aria-label="Menu"
                                    on:click=move |_| state.mobile_nav_open.update(|v| *v = !*v)
                                >
                                    "☰"
                                </button>
                                <button
                                    type="button"
                                    class="cmd-trigger"
                                    aria-label="Search or jump"
                                    on:click=move |_| state.cmdk_open.set(true)
                                >
                                    <span>"⌕"</span>
                                    <span class="cmd-trigger-text">{move || t!(i18n, cmdk_trigger)}</span>
                                    <span class="kbd">"⌘K"</span>
                                </button>
                                <div class="topbar-spacer" />
                                <ThemeLangControls />
                                <div class="user-pill">
                                    <span>{username.clone()}</span>
                                    <span class="badge badge-primary user-role-badge">{role_label.clone()}</span>
                                </div>
                                <button
                                    type="button"
                                    class="btn btn-sm topbar-pw-btn"
                                    on:click=move |_| pw_modal_open.set(true)
                                >
                                    {move || pick("修改密码", "Password")}
                                </button>
                                <button
                                    type="button"
                                    class="btn btn-sm"
                                    on:click=move |_| state.logout()
                                >
                                    {move || t!(i18n, logout)}
                                </button>
                            </header>
                            <main class="page-content">
                                {children()}
                            </main>
                        </div>
                        <CommandPalette />
                        <ChangePasswordModal open=pw_modal_open />
                    </div>
                }.into_any()
            }
            _ => view! { <div class="auth-loading"><span class="swiss-spinner" role="status" aria-label="Loading"></span></div> }.into_any(),
        }}
    }
}

#[component]
pub fn AdminGuard(children: ChildrenFn) -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();
    view! {
        <Show
            when=move || state.is_admin()
            fallback=move || view! {
                <div class="alert alert-error">{move || t!(i18n, admin_only)}</div>
            }
        >
            {children()}
        </Show>
    }
}

struct PublicNavEntry {
    href: &'static str,
    label_zh: &'static str,
    label_en: &'static str,
    exact: bool,
}

const PUBLIC_NAV: &[PublicNavEntry] = &[
    PublicNavEntry { href: routes::PUBLIC_HOME, label_zh: "上传", label_en: "Upload", exact: true },
    PublicNavEntry { href: routes::PUBLIC_EXPLORE, label_zh: "广场", label_en: "Explore", exact: false },
    PublicNavEntry { href: routes::PUBLIC_HISTORY, label_zh: "历史", label_en: "History", exact: false },
    PublicNavEntry { href: routes::PUBLIC_API_DOCS, label_zh: "接口", label_en: "API", exact: false },
];

/// Public portal shell sharing the exact Swiss design language with `/admin`.
/// Mobile (`390px`) keeps the topbar strictly single-line with a slide-down drawer for links.
#[component]
pub fn PublicLayout(children: ChildrenFn) -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();
    let drawer_open = RwSignal::new(false);

    bind_escape_close(state, move || {
        if drawer_open.try_get_untracked().unwrap_or(false) {
            let _ = drawer_open.try_set(false);
        }
    });

    let site_name = move || {
        state
            .public_settings
            .get()
            .map(|s| s.site_name)
            .unwrap_or_else(|| "xlmage".to_string())
    };
    let allow_reg = move || {
        state
            .public_settings
            .get()
            .is_some_and(|s| s.allow_registration)
    };
    let version = move || {
        state
            .public_settings
            .get()
            .map(|s| s.version)
            .unwrap_or_else(|| "0.1.0".to_string())
    };
    let openapi_on = move || {
        state
            .public_settings
            .get()
            .is_some_and(|s| s.openapi_enabled)
    };

    view! {
        <div class="public-shell">
            <header class="public-header">
                <div class="public-header-inner">
                    <A
                        href=routes::PUBLIC_HOME
                        attr:class="public-brand"
                        on:click=move |_| drawer_open.set(false)
                    >
                        <span class="brand-mark">"X"</span>
                        <span class="public-brand-name">{site_name}</span>
                    </A>

                    <nav class="public-nav" aria-label=move || pick("主导航", "Primary navigation")>
                        {PUBLIC_NAV.iter().map(|entry| {
                            view! {
                                <A
                                    href=entry.href
                                    exact=entry.exact
                                    attr:class="public-nav-link"
                                >
                                    {move || pick(entry.label_zh, entry.label_en)}
                                </A>
                            }
                        }).collect_view()}
                    </nav>

                    <div class="public-header-spacer" />

                    <div class="public-header-right">
                        <ThemeLangControls />

                        <div class="public-auth-desktop">
                            {move || match state.auth.get() {
                                AuthState::Authenticated(me) => {
                                    let uname = me.user.username.clone();
                                    view! {
                                        <A href=routes::ADMIN_ROOT attr:class="btn btn-sm btn-primary">
                                            {move || pick("控制台", "Console")}
                                        </A>
                                        <span class="public-user-name mono">{uname}</span>
                                        <button
                                            type="button"
                                            class="btn btn-sm"
                                            on:click=move |_| state.logout()
                                        >
                                            {move || t!(i18n, logout)}
                                        </button>
                                    }.into_any()
                                }
                                _ => view! {
                                    <A href=routes::PUBLIC_LOGIN attr:class="btn btn-sm">
                                        {move || pick("登录", "Sign in")}
                                    </A>
                                    <Show when=allow_reg>
                                        <A href=routes::PUBLIC_REGISTER attr:class="btn btn-sm btn-primary">
                                            {move || pick("注册", "Register")}
                                        </A>
                                    </Show>
                                }.into_any(),
                            }}
                        </div>

                        <button
                            type="button"
                            class="btn btn-sm public-menu-btn"
                            aria-label=move || pick("菜单", "Menu")
                            aria-expanded=move || if drawer_open.get() { "true" } else { "false" }
                            on:click=move |_| drawer_open.update(|v| *v = !*v)
                        >
                            {move || if drawer_open.get() { "×" } else { "☰" }}
                        </button>
                    </div>
                </div>

                <Show when=move || drawer_open.get()>
                    <div class="public-mobile-drawer">
                        <nav class="public-mobile-links" aria-label=move || pick("移动端导航", "Mobile navigation")>
                            {PUBLIC_NAV.iter().map(|entry| {
                                view! {
                                    <A
                                        href=entry.href
                                        exact=entry.exact
                                        attr:class="public-mobile-link"
                                        on:click=move |_| drawer_open.set(false)
                                    >
                                        {move || pick(entry.label_zh, entry.label_en)}
                                    </A>
                                }
                            }).collect_view()}
                        </nav>
                        <div class="public-mobile-auth">
                            {move || match state.auth.get() {
                                AuthState::Authenticated(me) => {
                                    let uname = me.user.username.clone();
                                    view! {
                                        <span class="badge mono">{uname}</span>
                                        <A
                                            href=routes::ADMIN_ROOT
                                            attr:class="btn btn-sm btn-primary"
                                            on:click=move |_| drawer_open.set(false)
                                        >
                                            {move || pick("控制台", "Console")}
                                        </A>
                                        <button
                                            type="button"
                                            class="btn btn-sm"
                                            on:click=move |_| {
                                                drawer_open.set(false);
                                                state.logout();
                                            }
                                        >
                                            {move || t!(i18n, logout)}
                                        </button>
                                    }.into_any()
                                }
                                _ => view! {
                                    <A
                                        href=routes::PUBLIC_LOGIN
                                        attr:class="btn btn-sm"
                                        on:click=move |_| drawer_open.set(false)
                                    >
                                        {move || pick("登录", "Sign in")}
                                    </A>
                                    <Show when=allow_reg>
                                        <A
                                            href=routes::PUBLIC_REGISTER
                                            attr:class="btn btn-sm btn-primary"
                                            on:click=move |_| drawer_open.set(false)
                                        >
                                            {move || pick("注册", "Register")}
                                        </A>
                                    </Show>
                                }.into_any(),
                            }}
                        </div>
                    </div>
                </Show>
            </header>

            <main class="public-main">
                {children()}
            </main>

            <footer class="public-footer">
                <div class="public-footer-inner">
                    <div class="public-footer-meta">
                        <span class="public-footer-brand mono">{move || format!("xlmage v{}", version())}</span>
                        <span class="hint" style="margin:0;">
                            {move || pick("单二进制 Rust 图床 · 零外部 CDN · 原图无滤镜", "Single-binary Rust image host · Zero external CDN · Unfiltered media")}
                        </span>
                    </div>
                    <div class="public-footer-links">
                        <a href="/healthz" target="_blank" rel="noopener noreferrer" class="mono">"healthz"</a>
                        <a href="/readyz" target="_blank" rel="noopener noreferrer" class="mono">"readyz"</a>
                        <A href=routes::PUBLIC_API_DOCS>{move || pick("接口文档", "API Docs")}</A>
                        <Show when=openapi_on>
                            <a href="/api/v1/openapi.json" target="_blank" rel="noopener noreferrer" class="mono">"OpenAPI"</a>
                        </Show>
                        <A href=routes::ADMIN_ROOT>{move || pick("管理后台", "Admin")}</A>
                    </div>
                </div>
            </footer>
        </div>
    }
}
