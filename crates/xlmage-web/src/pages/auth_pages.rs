//! `/admin/setup`, `/login` (`/admin/login`), and `/register` authentication pages.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;
use leptos_router::hooks::{use_navigate, use_query_map};
use xlmage_shared::{LoginRequest, RegisterRequest, SetupInitializeRequest};

use crate::api;
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::layout::ThemeLangControls;
use crate::routes;
use crate::state::{AuthState, ToastKind, use_app_state};
use crate::util::opt_nonempty;

#[component]
pub fn SetupPage() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();
    let navigate = use_navigate();
    let query = use_query_map();

    let setup_token = RwSignal::new(query.get_untracked().get("token").unwrap_or_default());
    let admin_username = RwSignal::new("admin".to_string());
    let admin_email = RwSignal::new(String::new());
    let admin_password = RwSignal::new(String::new());
    let local_storage_root = RwSignal::new("/data/uploads".to_string());
    let public_base_url = RwSignal::new(String::new());
    let error = RwSignal::new(Option::<String>::None);
    let busy = RwSignal::new(false);
    let already_init = RwSignal::new(false);

    // Auto-detect setup status and prefill public_base_url.
    let nav_effect = navigate.clone();
    Effect::new(move |_| {
        let nav = nav_effect.clone();
        spawn_local(async move {
            if let Ok(status) = api::setup_status().await {
                if status.initialized {
                    let _ = already_init.try_set(true);
                    let _ = state.auth.try_set(AuthState::Unauthenticated);
                    nav(routes::PUBLIC_LOGIN, routes::nav_opts_replace());
                    return;
                }
                if public_base_url.try_get_untracked().is_some_and(|s| s.is_empty()) {
                    let _ = public_base_url.try_set(status.public_base_url.clone());
                }
                let _ = state.auth.try_set(AuthState::NeedsSetup(status));
            }
        });
    });

    let on_submit = {
        let navigate = navigate.clone();
        move |ev: leptos::ev::SubmitEvent| {
            ev.prevent_default();
            if busy.get_untracked() {
                return;
            }
            error.set(None);
            busy.set(true);
            let req = SetupInitializeRequest {
                setup_token: setup_token.get_untracked().trim().to_string(),
                admin_username: admin_username.get_untracked().trim().to_string(),
                admin_email: admin_email.get_untracked().trim().to_string(),
                admin_password: admin_password.get_untracked(),
                local_storage_root: local_storage_root.get_untracked().trim().to_string(),
                public_base_url: opt_nonempty(public_base_url.get_untracked()),
            };
            let nav = navigate.clone();
            spawn_local(async move {
                let res = api::setup_init(&req).await;
                let _ = busy.try_set(false);
                match res {
                    Ok(_) => {
                        state.toast(
                            ToastKind::Success,
                            pick_untracked(
                                "初始化完成，请登录管理员账号",
                                "Initialization complete. Please sign in.",
                            ),
                        );
                        let _ = state.auth.try_set(AuthState::Unauthenticated);
                        state.reload_public_settings();
                        nav(routes::PUBLIC_LOGIN, routes::nav_opts_replace());
                    }
                    Err(err) => {
                        let _ = error.try_set(Some(err.display_message()));
                    }
                }
            });
        }
    };

    view! {
        <div class="auth-screen">
            <section class="auth-poster">
                <div>
                    <div class="section-label">
                        <span class="section-num-ink">"00"</span>
                        <span class="section-dash" />
                        <span>{move || pick("首次启动", "BOOTSTRAP")}</span>
                    </div>
                    <h1 class="auth-poster-wordmark">"xlmage"</h1>
                </div>
                <div class="auth-poster-meta">
                    <div>{move || pick("初始化控制台", "SYSTEM INITIALIZATION")}</div>
                    <p class="auth-poster-desc">
                        {move || pick("创建首个管理员账号并绑定默认存储目录，完成实例启动。", "Create the first administrator account and bind the default storage root.")}
                    </p>
                </div>
            </section>

            <section class="auth-form-col">
                <div class="auth-topbar">
                    <div class="section-label mb-2">
                        <span class="section-num">"01"</span>
                        <span class="section-dash" />
                        <span>{move || pick("初始化", "SETUP")}</span>
                    </div>
                    <ThemeLangControls />
                </div>

                <div class="auth-form-wrap">
                    <h2 class="auth-heading">{move || t!(i18n, setup_title)}</h2>
                    <p class="page-subtitle mb-4">{move || t!(i18n, setup_subtitle)}</p>

                    <Show when=move || already_init.get()>
                        <div class="alert alert-info">{move || pick("实例已初始化，正在跳转登录页…", "Instance is already initialized. Redirecting…")}</div>
                    </Show>

                    <Show when=move || error.get().is_some()>
                        <div class="alert alert-error">{move || error.get().unwrap_or_default()}</div>
                    </Show>

                    <form on:submit=on_submit>
                        <div class="field">
                            <label>{move || t!(i18n, setup_token)}</label>
                            <input
                                type="password"
                                class="input mono"
                                required=true
                                autocomplete="one-time-code"
                                prop:value=move || setup_token.get()
                                on:input=move |ev| setup_token.set(event_target_value(&ev))
                            />
                            <div class="hint">{move || pick("可从服务启动日志中获取，或通过 /admin/setup?token=... 自动填入。", "Found in server startup logs, or auto-filled via /admin/setup?token=...")}</div>
                        </div>

                        <div class="grid-2">
                            <div class="field">
                                <label>{move || t!(i18n, username)}</label>
                                <input
                                    type="text"
                                    class="input"
                                    required=true
                                    minlength="2"
                                    maxlength="64"
                                    prop:value=move || admin_username.get()
                                    on:input=move |ev| admin_username.set(event_target_value(&ev))
                                />
                            </div>
                            <div class="field">
                                <label>{move || t!(i18n, email)}</label>
                                <input
                                    type="email"
                                    class="input"
                                    required=true
                                    prop:value=move || admin_email.get()
                                    on:input=move |ev| admin_email.set(event_target_value(&ev))
                                />
                            </div>
                        </div>

                        <div class="field">
                            <label>{move || t!(i18n, password)}</label>
                            <input
                                type="password"
                                class="input"
                                required=true
                                minlength="8"
                                autocomplete="new-password"
                                prop:value=move || admin_password.get()
                                on:input=move |ev| admin_password.set(event_target_value(&ev))
                            />
                        </div>

                        <div class="field">
                            <label>{move || t!(i18n, local_storage_root)}</label>
                            <input
                                type="text"
                                class="input mono"
                                required=true
                                prop:value=move || local_storage_root.get()
                                on:input=move |ev| local_storage_root.set(event_target_value(&ev))
                            />
                        </div>

                        <div class="field">
                            <label>{move || t!(i18n, public_base_url)}</label>
                            <input
                                type="url"
                                class="input mono"
                                placeholder="https://img.example.com"
                                prop:value=move || public_base_url.get()
                                on:input=move |ev| public_base_url.set(event_target_value(&ev))
                            />
                        </div>

                        <div class="mt-4">
                            <button type="submit" class="btn btn-primary btn-block" disabled=move || busy.get()>
                                {move || t!(i18n, init_btn)}
                            </button>
                        </div>
                    </form>
                </div>
            </section>
        </div>
    }
}

#[component]
pub fn LoginPage() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();
    let navigate = use_navigate();

    let username = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let error = RwSignal::new(Option::<String>::None);
    let busy = RwSignal::new(false);

    let nav_login_effect = navigate.clone();
    Effect::new(move |_| match state.auth.get() {
        AuthState::NeedsSetup(_) => {
            nav_login_effect(routes::ADMIN_SETUP, routes::nav_opts_replace())
        }
        AuthState::Authenticated(_) => {
            nav_login_effect(routes::ADMIN_IMAGES, routes::nav_opts_replace())
        }
        _ => {}
    });

    let nav_submit = navigate.clone();
    let on_submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() {
            return;
        }
        error.set(None);
        busy.set(true);
        let req = LoginRequest {
            username: username.get_untracked().trim().to_string(),
            password: password.get_untracked(),
        };
        let nav = nav_submit.clone();
        spawn_local(async move {
            let res = api::login(&req).await;
            let _ = busy.try_set(false);
            match res {
                Ok(login_me) => {
                    match api::auth_me().await {
                        Ok(me) => state.set_authenticated(me),
                        Err(_) => state.set_authenticated(login_me),
                    }
                    state.reload_public_settings();
                    nav(routes::ADMIN_IMAGES, routes::nav_opts_replace());
                }
                Err(err) => {
                    let _ = error.try_set(Some(err.display_message()));
                }
            }
        });
    };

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

    view! {
        <div class="auth-screen">
            <section class="auth-poster">
                <div>
                    <div class="section-label">
                        <span class="section-num-ink">"00"</span>
                        <span class="section-dash" />
                        <span>{move || pick("用户与管理控制台", "PORTAL & CONSOLE")}</span>
                    </div>
                    <A href=routes::PUBLIC_HOME attr:class="auth-poster-link">
                        <h1 class="auth-poster-wordmark">{site_name}</h1>
                    </A>
                </div>
                <div class="auth-poster-meta">
                    <div>{move || pick("图床与对象存储管理", "IMAGE HOSTING & STORAGE")}</div>
                    <p class="auth-poster-desc">
                        {move || pick("自托管图片上传、相册归档、外链分享与多策略对象存储控制台。", "Self-hosted image uploads, albums, controlled share links, and multi-strategy storage.")}
                    </p>
                </div>
            </section>

            <section class="auth-form-col">
                <div class="auth-topbar">
                    <div class="section-label mb-2">
                        <span class="section-num">"01"</span>
                        <span class="section-dash" />
                        <span>{move || pick("身份验证", "AUTH")}</span>
                    </div>
                    <ThemeLangControls />
                </div>

                <div class="auth-form-wrap">
                    <h2 class="auth-heading">{move || t!(i18n, login_title)}</h2>
                    <p class="page-subtitle mb-4">{move || t!(i18n, login_subtitle)}</p>

                    <Show when=move || error.get().is_some()>
                        <div class="alert alert-error">{move || error.get().unwrap_or_default()}</div>
                    </Show>

                    <form on:submit=on_submit>
                        <div class="field">
                            <label>{move || t!(i18n, username_or_email)}</label>
                            <input
                                type="text"
                                class="input"
                                required=true
                                autocomplete="username"
                                prop:value=move || username.get()
                                on:input=move |ev| username.set(event_target_value(&ev))
                            />
                        </div>
                        <div class="field">
                            <label>{move || t!(i18n, password)}</label>
                            <input
                                type="password"
                                class="input"
                                required=true
                                autocomplete="current-password"
                                prop:value=move || password.get()
                                on:input=move |ev| password.set(event_target_value(&ev))
                            />
                        </div>
                        <div class="mt-4">
                            <button type="submit" class="btn btn-primary btn-block" disabled=move || busy.get()>
                                {move || t!(i18n, login_btn)}
                            </button>
                        </div>
                    </form>

                    <div class="auth-alt-links mt-4">
                        <A href=routes::PUBLIC_HOME attr:class="btn-inline">
                            {move || pick("← 返回首页", "← Back to home")}
                        </A>
                        <Show when=allow_reg>
                            <A href=routes::PUBLIC_REGISTER attr:class="btn-inline">
                                {move || pick("没有账号？去注册 →", "Create account →")}
                            </A>
                        </Show>
                    </div>
                </div>
            </section>
        </div>
    }
}

#[component]
pub fn RegisterPage() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();
    let navigate = use_navigate();

    let username = RwSignal::new(String::new());
    let email = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let confirm_password = RwSignal::new(String::new());
    let error = RwSignal::new(Option::<String>::None);
    let busy = RwSignal::new(false);

    let nav_reg_effect = navigate.clone();
    Effect::new(move |_| match state.auth.get() {
        AuthState::NeedsSetup(_) => {
            nav_reg_effect(routes::ADMIN_SETUP, routes::nav_opts_replace())
        }
        AuthState::Authenticated(_) => {
            nav_reg_effect(routes::ADMIN_ROOT, routes::nav_opts_replace())
        }
        _ => {}
    });

    let nav_submit = navigate.clone();
    let on_submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if busy.get_untracked() {
            return;
        }
        error.set(None);
        let uname = username.get_untracked().trim().to_string();
        let mail = email.get_untracked().trim().to_string();
        let pwd = password.get_untracked();
        let confirm = confirm_password.get_untracked();

        if uname.len() < 2 || uname.len() > 64 || uname.contains('@') || uname.chars().any(char::is_whitespace) {
            error.set(Some(
                pick_untracked(
                    "用户名长度须为 2–64 位，且不能包含 @ 或空白字符。",
                    "Username must be 2–64 characters without '@' or whitespace.",
                )
                .to_string(),
            ));
            return;
        }
        if pwd.len() < 8 {
            error.set(Some(
                pick_untracked(
                    "密码长度至少需要 8 个字符。",
                    "Password must be at least 8 characters.",
                )
                .to_string(),
            ));
            return;
        }
        if pwd != confirm {
            error.set(Some(
                pick_untracked("两次输入的密码不一致。", "Passwords do not match.").to_string(),
            ));
            return;
        }

        busy.set(true);
        let req = RegisterRequest {
            username: uname,
            email: mail,
            password: pwd,
        };
        let nav = nav_submit.clone();
        spawn_local(async move {
            let res = api::register(&req).await;
            let _ = busy.try_set(false);
            match res {
                Ok(reg_me) => {
                    match api::auth_me().await {
                        Ok(me) => state.set_authenticated(me),
                        Err(_) => state.set_authenticated(reg_me),
                    }
                    state.reload_public_settings();
                    state.toast(
                        ToastKind::Success,
                        pick_untracked("注册成功，已自动登录", "Account created and signed in"),
                    );
                    nav(routes::ADMIN_ROOT, routes::nav_opts_replace());
                }
                Err(err) => {
                    let _ = error.try_set(Some(err.display_message()));
                }
            }
        });
    };

    let site_name = move || {
        state
            .public_settings
            .get()
            .map(|s| s.site_name)
            .unwrap_or_else(|| "xlmage".to_string())
    };

    view! {
        <div class="auth-screen">
            <section class="auth-poster">
                <div>
                    <div class="section-label">
                        <span class="section-num-ink">"00"</span>
                        <span class="section-dash" />
                        <span>{move || pick("用户注册", "REGISTRATION")}</span>
                    </div>
                    <A href=routes::PUBLIC_HOME attr:class="auth-poster-link">
                        <h1 class="auth-poster-wordmark">{site_name}</h1>
                    </A>
                </div>
                <div class="auth-poster-meta">
                    <div>{move || pick("创建云端图库账号", "CREATE YOUR ACCOUNT")}</div>
                    <p class="auth-poster-desc">
                        {move || pick("注册后即可管理云端图库、相册、受控分享链接与 API Token。", "Sign up to manage cloud libraries, albums, share links, and API tokens.")}
                    </p>
                </div>
            </section>

            <section class="auth-form-col">
                <div class="auth-topbar">
                    <div class="section-label mb-2">
                        <span class="section-num">"01"</span>
                        <span class="section-dash" />
                        <span>{move || pick("自助注册", "SIGN UP")}</span>
                    </div>
                    <ThemeLangControls />
                </div>

                <div class="auth-form-wrap">
                    {move || match state.public_settings.get() {
                        None => view! {
                            <div class="loading-center">{move || t!(i18n, loading)}</div>
                        }.into_any(),
                        Some(settings) if !settings.allow_registration => view! {
                            <div>
                                <div class="badge badge-danger mb-3">"CLOSED"</div>
                                <h2 class="auth-heading">
                                    {move || pick("当前未开放自助注册", "Registration is closed")}
                                </h2>
                                <p class="page-subtitle mb-4">
                                    {move || pick(
                                        "管理员已关闭开放注册，请联系站点管理员创建账号，或返回首页使用游客功能。",
                                        "Self-registration is currently disabled on this instance. Contact the administrator or return home.",
                                    )}
                                </p>
                                <div class="btn-group">
                                    <A href=routes::PUBLIC_LOGIN attr:class="btn btn-primary">
                                        {move || pick("返回登录", "Back to sign in")}
                                    </A>
                                    <A href=routes::PUBLIC_HOME attr:class="btn">
                                        {move || pick("返回首页", "Back to home")}
                                    </A>
                                </div>
                            </div>
                        }.into_any(),
                        Some(_) => view! {
                            <div>
                                <h2 class="auth-heading">{move || pick("注册账号", "Create account")}</h2>
                                <p class="page-subtitle mb-4">
                                    {move || pick("注册后将自动分配默认用户组并登录控制台。", "New accounts receive the default user group and sign in automatically.")}
                                </p>

                                <Show when=move || error.get().is_some()>
                                    <div class="alert alert-error">{move || error.get().unwrap_or_default()}</div>
                                </Show>

                                <form on:submit=on_submit.clone()>
                                    <div class="field">
                                        <label>{move || t!(i18n, username)}</label>
                                        <input
                                            type="text"
                                            class="input"
                                            required=true
                                            minlength="2"
                                            maxlength="64"
                                            autocomplete="username"
                                            placeholder=move || pick("2–64 位，不含 @ 或空格", "2–64 chars, no @ or spaces")
                                            prop:value=move || username.get()
                                            on:input=move |ev| username.set(event_target_value(&ev))
                                        />
                                    </div>
                                    <div class="field">
                                        <label>{move || t!(i18n, email)}</label>
                                        <input
                                            type="email"
                                            class="input"
                                            required=true
                                            maxlength="254"
                                            autocomplete="email"
                                            prop:value=move || email.get()
                                            on:input=move |ev| email.set(event_target_value(&ev))
                                        />
                                    </div>
                                    <div class="field">
                                        <label>{move || t!(i18n, password)}</label>
                                        <input
                                            type="password"
                                            class="input"
                                            required=true
                                            minlength="8"
                                            maxlength="256"
                                            autocomplete="new-password"
                                            prop:value=move || password.get()
                                            on:input=move |ev| password.set(event_target_value(&ev))
                                        />
                                    </div>
                                    <div class="field">
                                        <label>{move || pick("确认密码", "Confirm password")}</label>
                                        <input
                                            type="password"
                                            class="input"
                                            required=true
                                            minlength="8"
                                            maxlength="256"
                                            autocomplete="new-password"
                                            prop:value=move || confirm_password.get()
                                            on:input=move |ev| confirm_password.set(event_target_value(&ev))
                                        />
                                    </div>
                                    <div class="mt-4">
                                        <button type="submit" class="btn btn-primary btn-block" disabled=move || busy.get()>
                                            {move || pick("注册并登录", "Create account")}
                                        </button>
                                    </div>
                                </form>

                                <div class="auth-alt-links mt-4">
                                    <A href=routes::PUBLIC_LOGIN attr:class="btn-inline">
                                        {move || pick("已有账号？去登录", "Already have an account? Sign in")}
                                    </A>
                                    <A href=routes::PUBLIC_HOME attr:class="btn-inline">
                                        {move || pick("← 返回首页", "← Back to home")}
                                    </A>
                                </div>
                            </div>
                        }.into_any(),
                    }}
                </div>
            </section>
        </div>
    }
}
