//! `/admin/settings` — Runtime system settings (`GET`/`PUT /api/v1/admin/settings`).

use leptos::prelude::*;
use leptos::task::spawn_local;
use xlmage_shared::SystemSettings;

use crate::api;
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::layout::AdminGuard;
use crate::state::{ToastKind, use_app_state};
use crate::util::opt_nonempty;

#[component]
pub fn AdminSettingsPage() -> impl IntoView {
    view! {
        <AdminGuard>
            <AdminSettingsInner />
        </AdminGuard>
    }
}

#[component]
fn AdminSettingsInner() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let loaded = RwSignal::new(false);
    let busy = RwSignal::new(false);
    let site_name = RwSignal::new("xlmage".to_string());
    let site_desc = RwSignal::new(String::new());
    let allow_registration = RwSignal::new(false);
    let allow_public_gallery = RwSignal::new(true);
    let allow_url_fetch = RwSignal::new(false);
    let allow_svg_upload = RwSignal::new(false);
    let openapi_enabled = RwSignal::new(true);

    Effect::new(move |_| {
        spawn_local(async move {
            match api::admin_get_settings().await {
                Ok(s) => {
                    let _ = site_name.try_set(s.site_name);
                    let _ = site_desc.try_set(s.site_description.unwrap_or_default());
                    let _ = allow_registration.try_set(s.allow_registration);
                    let _ = allow_public_gallery.try_set(s.allow_public_gallery);
                    let _ = allow_url_fetch.try_set(s.allow_url_fetch);
                    let _ = allow_svg_upload.try_set(s.allow_svg_upload);
                    let _ = openapi_enabled.try_set(s.openapi_enabled);
                    let _ = loaded.try_set(true);
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    });

    let on_save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        busy.set(true);
        let req = SystemSettings {
            site_name: site_name.get_untracked().trim().to_string(),
            site_description: opt_nonempty(site_desc.get_untracked()),
            allow_registration: allow_registration.get_untracked(),
            allow_url_fetch: allow_url_fetch.get_untracked(),
            allow_svg_upload: allow_svg_upload.get_untracked(),
            openapi_enabled: openapi_enabled.get_untracked(),
            allow_public_gallery: allow_public_gallery.get_untracked(),
        };
        spawn_local(async move {
            let res = api::admin_update_settings(&req, &csrf).await;
            let _ = busy.try_set(false);
            match res {
                Ok(_) => {
                    state.reload_public_settings();
                    state.toast(
                        ToastKind::Success,
                        pick_untracked("系统设置已保存", "System settings saved"),
                    );
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    view! {
        <div class="page-header">
            <div class="page-header-left">
                <div class="section-label">
                    <span class="section-num">"12"</span>
                    <span class="section-dash" />
                    <span>{move || pick("系统配置", "SYSTEM")}</span>
                </div>
                <h1 class="page-title">{move || t!(i18n, nav_settings)}</h1>
                <p class="page-subtitle">{move || pick("站点基础信息、公开前台与安全策略开关", "Site metadata, public portal, and runtime security toggles")}</p>
            </div>
        </div>

        <Show
            when=move || loaded.get()
            fallback=move || view! { <div class="loading-center">{move || t!(i18n, loading)}</div> }
        >
            <form on:submit=on_save>
                <div class="swiss-grid">
                    <div class="col-span-4">
                        <div class="section-label">
                            <span class="section-num">"01"</span>
                            <span class="section-dash" />
                            <span>{move || pick("基础信息", "SITE METADATA")}</span>
                        </div>
                        <p class="hint">{move || pick("公共门户与管理后台展示的站点标题与说明。", "Title and description shown across the public portal and console.")}</p>
                    </div>
                    <div class="col-span-8">
                        <div class="field">
                            <label>{move || pick("站点名称", "Site name")}</label>
                            <input type="text" class="input" required=true prop:value=move || site_name.get() on:input=move |ev| site_name.set(event_target_value(&ev)) />
                        </div>
                        <div class="field">
                            <label>{move || pick("站点描述 (可选)", "Site description (optional)")}</label>
                            <textarea class="textarea" prop:value=move || site_desc.get() on:input=move |ev| site_desc.set(event_target_value(&ev)) />
                        </div>
                    </div>

                    <hr class="col-span-12 rule-divider" />

                    <div class="col-span-4">
                        <div class="section-label">
                            <span class="section-num">"02"</span>
                            <span class="section-dash" />
                            <span>{move || pick("公开前台", "PUBLIC PORTAL")}</span>
                        </div>
                        <p class="hint">{move || pick("实时控制公共广场浏览与自助注册入口。", "Live toggles for the public gallery and self-registration.")}</p>
                    </div>
                    <div class="col-span-8">
                        <div class="setting-row">
                            <div class="setting-meta">
                                <div class="setting-title">
                                    <span>{move || pick("开放公共广场 (/explore)", "Enable public gallery (/explore)")}</span>
                                </div>
                                <div class="hint">{move || pick("开启后首页精选预览与 /explore 展示所有未过期的公开图片；关闭后接口返回 403。", "Shows unexpired public images on / and /explore; returns 403 when off.")}</div>
                            </div>
                            <label class="setting-toggle">
                                <span class=move || if allow_public_gallery.get() { "setting-state on" } else { "setting-state" }>
                                    {move || if allow_public_gallery.get() { "ON" } else { "OFF" }}
                                </span>
                                <input type="checkbox" prop:checked=move || allow_public_gallery.get() on:change=move |ev| allow_public_gallery.set(event_target_checked(&ev)) />
                            </label>
                        </div>

                        <div class="setting-row">
                            <div class="setting-meta">
                                <div class="setting-title">
                                    <span>{move || pick("允许开放注册 (/register)", "Allow public registration (/register)")}</span>
                                </div>
                                <div class="hint">{move || pick("开启后允许访客通过 /register 自助注册默认用户组账号（受 IP 限流保护）；关闭后返回 403。", "Enables self-registration at /register under IP rate limits; returns 403 when off.")}</div>
                            </div>
                            <label class="setting-toggle">
                                <span class=move || if allow_registration.get() { "setting-state on" } else { "setting-state" }>
                                    {move || if allow_registration.get() { "ON" } else { "OFF" }}
                                </span>
                                <input type="checkbox" prop:checked=move || allow_registration.get() on:change=move |ev| allow_registration.set(event_target_checked(&ev)) />
                            </label>
                        </div>
                    </div>

                    <hr class="col-span-12 rule-divider" />

                    <div class="col-span-4">
                        <div class="section-label">
                            <span class="section-num">"03"</span>
                            <span class="section-dash" />
                            <span>{move || pick("接口与文档", "API & DOCS")}</span>
                        </div>
                        <p class="hint">{move || pick("控制 OpenAPI 规范接口的对外可见性。", "Controls external visibility of the OpenAPI specification endpoint.")}</p>
                    </div>
                    <div class="col-span-8">
                        <div class="setting-row">
                            <div class="setting-meta">
                                <div class="setting-title">{move || pick("开放 OpenAPI 文档 (/api/v1/openapi.json)", "Enable OpenAPI JSON (/api/v1/openapi.json)")}</div>
                                <div class="hint">{move || pick("关闭后 /api-docs 隐藏直链且对外接口返回禁用状态", "Controls availability of /api/v1/openapi.json and /api-docs link")}</div>
                            </div>
                            <label class="setting-toggle">
                                <span class=move || if openapi_enabled.get() { "setting-state on" } else { "setting-state" }>
                                    {move || if openapi_enabled.get() { "ON" } else { "OFF" }}
                                </span>
                                <input type="checkbox" prop:checked=move || openapi_enabled.get() on:change=move |ev| openapi_enabled.set(event_target_checked(&ev)) />
                            </label>
                        </div>
                    </div>

                    <hr class="col-span-12 rule-divider" />

                    <div class="col-span-4">
                        <div class="section-label">
                            <span class="section-num">"04"</span>
                            <span class="section-dash" />
                            <span>{move || pick("上传安全", "UPLOAD SECURITY")}</span>
                        </div>
                        <p class="hint">{move || pick("高风险文件格式上传开关与防护说明。", "Controls for high-risk file format ingestion and isolation.")}</p>
                    </div>
                    <div class="col-span-8">
                        <div class="setting-row">
                            <div class="setting-meta">
                                <div class="setting-title">{move || pick("允许上传 SVG (image/svg+xml)", "Allow SVG upload (image/svg+xml)")}</div>
                                <div class="setting-warning">{move || pick("安全警示：默认禁止以防存储型 XSS；即使开启也强制 attachment + sandbox CSP 响应。", "Security warning: disabled by default against stored XSS; even when enabled, SVG is served as attachment with sandbox CSP.")}</div>
                            </div>
                            <label class="setting-toggle">
                                <span class=move || if allow_svg_upload.get() { "setting-state on" } else { "setting-state" }>
                                    {move || if allow_svg_upload.get() { "ON" } else { "OFF" }}
                                </span>
                                <input type="checkbox" prop:checked=move || allow_svg_upload.get() on:change=move |ev| allow_svg_upload.set(event_target_checked(&ev)) />
                            </label>
                        </div>
                    </div>

                    <hr class="col-span-12 rule-divider" />

                    <div class="col-span-4">
                        <div class="section-label">
                            <span class="section-num">"05"</span>
                            <span class="section-dash" />
                            <span>{move || pick("预留策略", "RESERVED [V1]")}</span>
                        </div>
                        <p class="hint">{move || pick("已持久化的后端预留策略字段。", "Persisted backend flag reserved for V1.")}</p>
                    </div>
                    <div class="col-span-8">
                        <div class="setting-row">
                            <div class="setting-meta">
                                <div class="setting-title">
                                    <span>{move || pick("允许远程 URL 抓取", "Allow remote URL fetch")}</span>
                                    <span class="badge">"[V1]"</span>
                                </div>
                                <div class="hint">{move || pick("持久化后端策略字段（MVP 默认关闭且未挂载 from-url 接口）。", "Persisted policy flag (MVP keeps remote fetch disabled / unmounted).")}</div>
                            </div>
                            <label class="setting-toggle">
                                <span class=move || if allow_url_fetch.get() { "setting-state on" } else { "setting-state" }>
                                    {move || if allow_url_fetch.get() { "ON" } else { "OFF" }}
                                </span>
                                <input type="checkbox" prop:checked=move || allow_url_fetch.get() on:change=move |ev| allow_url_fetch.set(event_target_checked(&ev)) />
                            </label>
                        </div>
                    </div>

                    <hr class="col-span-12 rule-divider-heavy" />

                    <div class="col-span-4" />
                    <div class="col-span-8">
                        <button type="submit" class="btn btn-primary" disabled=move || busy.get()>
                            {move || t!(i18n, save)}
                        </button>
                    </div>
                </div>
            </form>
        </Show>
    }
}
