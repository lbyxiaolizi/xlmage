//! `/admin/` overview dashboard summarizing live workspace counts & quick actions.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;

use crate::api::{self, ImageListParams};
use crate::i18n::{pick, t, use_i18n};
use crate::routes;
use crate::state::{AuthState, use_app_state};
use crate::util::format_bytes;

#[component]
pub fn DashboardPage() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let image_total = RwSignal::new(Option::<u64>::None);
    let album_total = RwSignal::new(Option::<u64>::None);
    let share_total = RwSignal::new(Option::<u64>::None);
    let token_total = RwSignal::new(Option::<usize>::None);

    Effect::new(move |_| {
        if !matches!(state.auth.get(), AuthState::Authenticated(_)) {
            return;
        }
        spawn_local(async move {
            let p = ImageListParams { page: 1, page_size: 1, ..Default::default() };
            if let Ok(r) = api::list_images(&p).await {
                let _ = image_total.try_set(Some(r.total));
            }
            if let Ok(r) = api::list_albums(1, 1).await {
                let _ = album_total.try_set(Some(r.total));
            }
            if let Ok(r) = api::list_shares(1, 1).await {
                let _ = share_total.try_set(Some(r.total));
            }
            if let Ok(r) = api::list_tokens().await {
                let _ = token_total.try_set(Some(r.len()));
            }
        });
    });

    let group_limits = move || match state.auth.get() {
        AuthState::Authenticated(me) => Some(me.group),
        _ => None,
    };

    view! {
        <div class="page-header">
            <div class="page-header-left">
                <div class="section-label">
                    <span class="section-num">"01"</span>
                    <span class="section-dash" />
                    <span>{move || pick("工作台概览", "WORKSPACE")}</span>
                </div>
                <h1 class="page-title">{move || t!(i18n, nav_dashboard)}</h1>
                <p class="page-subtitle">{move || pick("当前账号实时数据概览与快捷入口", "Live workspace summary and quick actions")}</p>
            </div>
            <div class="btn-group">
                <A href=routes::ADMIN_UPLOAD attr:class="btn btn-primary">{move || t!(i18n, nav_upload)}</A>
                <A href=routes::ADMIN_IMAGES attr:class="btn-inline">{move || t!(i18n, nav_images)}</A>
            </div>
        </div>

        <div class="stats-grid">
            <div class="stat-card stat-card-primary">
                <div class="stat-label"><span>"01 — "</span>{move || t!(i18n, nav_images)}</div>
                <div class="stat-value">{move || image_total.get().map(|v| v.to_string()).unwrap_or_else(|| "—".into())}</div>
            </div>
            <div class="stat-card">
                <div class="stat-label"><span>"02 — "</span>{move || t!(i18n, nav_albums)}</div>
                <div class="stat-value">{move || album_total.get().map(|v| v.to_string()).unwrap_or_else(|| "—".into())}</div>
            </div>
            <div class="stat-card">
                <div class="stat-label"><span>"03 — "</span>{move || t!(i18n, nav_shares)}</div>
                <div class="stat-value">{move || share_total.get().map(|v| v.to_string()).unwrap_or_else(|| "—".into())}</div>
            </div>
            <div class="stat-card">
                <div class="stat-label">{move || pick("04 — API TOKEN", "04 — API TOKENS")}</div>
                <div class="stat-value">{move || token_total.get().map(|v| v.to_string()).unwrap_or_else(|| "—".into())}</div>
            </div>
        </div>

        <div class="grid-2">
            <div>
                <div class="section-label">
                    <span class="section-num">"02"</span>
                    <span class="section-dash" />
                    <span>{move || pick("快捷入口", "QUICK INDEX")}</span>
                </div>
                <div class="struct-list">
                    <A href=routes::ADMIN_UPLOAD attr:class="struct-row">
                        <span class="struct-row-num">"01"</span>
                        <div class="struct-row-body">
                            <span class="struct-row-title">{move || t!(i18n, nav_upload)}</span>
                            <span class="struct-row-desc">{move || pick("拖拽、粘贴与并发队列上传", "Drag & drop, paste, and queued upload")}</span>
                        </div>
                        <span class="struct-row-arrow">"→"</span>
                    </A>
                    <A href=routes::ADMIN_IMAGES attr:class="struct-row">
                        <span class="struct-row-num">"02"</span>
                        <div class="struct-row-body">
                            <span class="struct-row-title">{move || t!(i18n, nav_images)}</span>
                            <span class="struct-row-desc">{move || pick("筛选、复制外链与元信息编辑", "Filter gallery, copy links, edit metadata")}</span>
                        </div>
                        <span class="struct-row-arrow">"→"</span>
                    </A>
                    <A href=routes::ADMIN_ALBUMS attr:class="struct-row">
                        <span class="struct-row-num">"03"</span>
                        <div class="struct-row-body">
                            <span class="struct-row-title">{move || t!(i18n, nav_albums)}</span>
                            <span class="struct-row-desc">{move || pick("归档图片与管理可见性", "Organize images and visibility")}</span>
                        </div>
                        <span class="struct-row-arrow">"→"</span>
                    </A>
                    <A href=routes::ADMIN_TOKENS attr:class="struct-row">
                        <span class="struct-row-num">"04"</span>
                        <div class="struct-row-body">
                            <span class="struct-row-title">{move || t!(i18n, nav_tokens)}</span>
                            <span class="struct-row-desc">{move || pick("ShareX / PicGo / uPic / Typora 配置导出", "Export ShareX / PicGo / uPic / Typora")}</span>
                        </div>
                        <span class="struct-row-arrow">"→"</span>
                    </A>
                </div>
            </div>

            <div>
                <div class="section-label">
                    <span class="section-num">"03"</span>
                    <span class="section-dash" />
                    <span>{move || pick("当前角色组策略", "ACTIVE ROLE GROUP POLICY")}</span>
                </div>
                <div class="card-compact mb-4">
                    {move || match group_limits() {
                        Some(g) => view! {
                            <div>
                                <div class="kv-row kv-row-wrap">
                                    <span class="kv-key">{pick("允许上传", "Can upload")}</span>
                                    <span class="badge">{if g.can_upload { pick("是", "Yes") } else { pick("否", "No") }}</span>
                                </div>
                                <div class="kv-row kv-row-wrap">
                                    <span class="kv-key">{pick("单文件上限", "Max file size")}</span>
                                    <span class="mono kv-val-nowrap">{format_bytes(g.max_file_bytes.max(0) as u64)}</span>
                                </div>
                                <div class="kv-row kv-row-wrap">
                                    <span class="kv-key">{pick("并发上限", "Max concurrency")}</span>
                                    <span class="mono kv-val-nowrap">{g.max_concurrency.to_string()}</span>
                                </div>
                                <div class="kv-row kv-row-wrap">
                                    <span class="kv-key">{pick("速率限制 (分/时/日)", "Rate limit (m/h/d)")}</span>
                                    <span class="mono kv-val-nowrap">{format!("{}/{}/{}", g.rate_per_minute, g.rate_per_hour, g.rate_per_day)}</span>
                                </div>
                                <div class="kv-row kv-row-wrap">
                                    <span class="kv-key">{pick("EXIF 剥离 / 保存格式", "Strip EXIF / Format")}</span>
                                    <span class="mono kv-val-nowrap">{format!("{} / {}", if g.strip_exif { "on" } else { "off" }, g.save_format.as_str())}</span>
                                </div>
                            </div>
                        }.into_any(),
                        None => view! { <div class="hint">"—"</div> }.into_any(),
                    }}
                </div>

                <div class="section-label">
                    <span class="section-num">"04"</span>
                    <span class="section-dash" />
                    <span>{move || pick("客户端与能力状态", "CAPABILITIES")}</span>
                </div>
                <div class="card-compact">
                    {move || match state.public_settings.get() {
                        Some(ps) => view! {
                            <div>
                                <div class="kv-row">
                                    <span class="kv-key">{pick("公网基址", "Public base URL")}</span>
                                    <span class="kv-val mono">{ps.public_base_url}</span>
                                </div>
                                <div class="kv-row">
                                    <span class="kv-key">{pick("开放注册", "Registration")}</span>
                                    <span class="badge">{if ps.allow_registration { "on" } else { "off" }}</span>
                                </div>
                                <div class="kv-row">
                                    <span class="kv-key">{pick("允许 SVG 上传", "SVG upload")}</span>
                                    <span class="badge">{if ps.allow_svg_upload { "on" } else { "off" }}</span>
                                </div>
                                <div class="kv-row">
                                    <span class="kv-key">{pick("客户端导出", "Client exports")}</span>
                                    <A href=routes::ADMIN_TOKENS attr:class="btn-inline">{pick("打开导出中心 →", "Open exports →")}</A>
                                </div>
                            </div>
                        }.into_any(),
                        None => view! { <div class="hint">"—"</div> }.into_any(),
                    }}
                </div>
            </div>
        </div>
    }
}
