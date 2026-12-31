//! `/admin/` overview dashboard summarizing live workspace counts, storage & dedup analytics, and quick actions.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;
use xlmage_shared::{MimeStatsDto, StorageStatsOverviewDto, StrategyStatsDto};

use crate::api::{self, ImageListParams};
use crate::i18n::{pick, t, use_i18n};
use crate::routes;
use crate::state::{AuthState, use_app_state};
use crate::util::{bar_width_pct, format_bytes, format_pct, mime_short_label};

const MAX_STRATEGY_ROWS: usize = 8;
const MAX_MIME_ROWS: usize = 8;

fn top_strategies(mut rows: Vec<StrategyStatsDto>) -> (Vec<StrategyStatsDto>, u64) {
    rows.sort_by(|a, b| b.logical_bytes.cmp(&a.logical_bytes).then_with(|| b.image_count.cmp(&a.image_count)));
    let max_bytes = rows.first().map(|r| r.logical_bytes).unwrap_or(0);
    rows.truncate(MAX_STRATEGY_ROWS);
    (rows, max_bytes)
}

fn top_mimes(mut rows: Vec<MimeStatsDto>) -> Vec<MimeStatsDto> {
    rows.sort_by(|a, b| b.logical_bytes.cmp(&a.logical_bytes).then_with(|| b.image_count.cmp(&a.image_count)));
    rows.truncate(MAX_MIME_ROWS);
    rows
}

#[component]
pub fn DashboardPage() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let image_total = RwSignal::new(Option::<u64>::None);
    let album_total = RwSignal::new(Option::<u64>::None);
    let share_total = RwSignal::new(Option::<u64>::None);
    let token_total = RwSignal::new(Option::<usize>::None);

    let stats_scope = RwSignal::new("global");
    let stats = RwSignal::new(Option::<StorageStatsOverviewDto>::None);
    let stats_loading = RwSignal::new(false);
    let stats_error = RwSignal::new(Option::<String>::None);
    let stats_seq = RwSignal::new(0u32);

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

    Effect::new(move |_| {
        if !matches!(state.auth.get(), AuthState::Authenticated(_)) {
            return;
        }
        let requested_scope = if state.is_admin() {
            Some(stats_scope.get())
        } else {
            Some("me")
        };
        let next_seq = stats_seq.get_untracked().wrapping_add(1);
        stats_seq.set(next_seq);
        stats_loading.set(true);
        stats_error.set(None);
        spawn_local(async move {
            let res = api::stats_overview(requested_scope).await;
            if stats_seq.try_get_untracked() != Some(next_seq) {
                return;
            }
            let _ = stats_loading.try_set(false);
            match res {
                Ok(data) => {
                    let _ = stats.try_set(Some(data));
                }
                Err(err) => {
                    if err.is_unauthorized() {
                        state.clear_auth();
                    }
                    let _ = stats_error.try_set(Some(err.display_message()));
                }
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
                <p class="page-subtitle">{move || pick("当前账号实时数据概览、存储去重统计与快捷入口", "Live workspace summary, storage dedup analytics, and quick actions")}</p>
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

        <div class="stats-header-row">
            <div class="section-label" style="margin-bottom: 0;">
                <span class="section-num">"02"</span>
                <span class="section-dash" />
                <span>{move || pick("存储与去重分析", "STORAGE & DEDUPLICATION")}</span>
            </div>
            <Show when=move || state.is_admin()>
                <div class="scope-toggle" role="group" aria-label=move || pick("统计范围", "Analytics scope")>
                    <button
                        type="button"
                        class=move || if stats_scope.get() == "global" { "scope-btn active" } else { "scope-btn" }
                        aria-pressed=move || if stats_scope.get() == "global" { "true" } else { "false" }
                        on:click=move |_| stats_scope.set("global")
                    >
                        {move || pick("全部", "All")}
                    </button>
                    <button
                        type="button"
                        class=move || if stats_scope.get() == "me" { "scope-btn active" } else { "scope-btn" }
                        aria-pressed=move || if stats_scope.get() == "me" { "true" } else { "false" }
                        on:click=move |_| stats_scope.set("me")
                    >
                        {move || pick("我的", "Mine")}
                    </button>
                </div>
            </Show>
        </div>

        {move || stats_error.get().map(|msg| view! {
            <div class="alert alert-error mb-3">{msg}</div>
        })}

        <div class="stats-grid stats-grid-analytics">
            <div class="stat-card">
                <div class="stat-label">{move || pick("逻辑容量", "LOGICAL BYTES")}</div>
                <div class="stat-value stat-value-sm">
                    {move || stats.get().map(|s| format_bytes(s.logical_bytes)).unwrap_or_else(|| "—".into())}
                </div>
                <div class="stat-sub mono">
                    {move || stats.get().map(|s| {
                        let unit = pick("张有效图片", "active images");
                        format!("{} {unit}", s.active_images)
                    }).unwrap_or_default()}
                </div>
            </div>
            <div class="stat-card">
                <div class="stat-label">{move || pick("物理占用", "PHYSICAL BYTES")}</div>
                <div class="stat-value stat-value-sm">
                    {move || stats.get().map(|s| format_bytes(s.physical_bytes)).unwrap_or_else(|| "—".into())}
                </div>
                <div class="stat-sub mono">
                    {move || stats.get().map(|s| {
                        let unit = pick("个唯一对象", "unique objects");
                        format!("{} {unit}", s.unique_objects)
                    }).unwrap_or_default()}
                </div>
            </div>
            <div class="stat-card stat-card-primary">
                <div class="stat-label">{move || pick("去重节省", "DEDUP SAVINGS")}</div>
                <div class="stat-value stat-value-sm">
                    {move || stats.get().map(|s| format_bytes(s.dedup_savings_bytes)).unwrap_or_else(|| "—".into())}
                </div>
                <div class="stat-sub mono">
                    {move || stats.get().map(|s| {
                        let lbl = pick("去重率", "Ratio");
                        format!("{lbl} {}", format_pct(s.dedup_ratio_pct))
                    }).unwrap_or_default()}
                </div>
            </div>
            <div class="stat-card">
                <div class="stat-label">{move || pick("回收站 / 已删除", "TRASH / DELETED")}</div>
                <div class="stat-value stat-value-sm">
                    {move || stats.get().map(|s| s.deleted_images.to_string()).unwrap_or_else(|| "—".into())}
                </div>
                <div class="stat-sub mono">
                    {move || stats.get().map(|s| {
                        let lbl = pick("已过期", "expired");
                        format!("{} {lbl}", s.expired_images)
                    }).unwrap_or_default()}
                </div>
            </div>
        </div>

        <div class="grid-2 mb-4">
            <section class="card-compact">
                <div class="section-label">
                    <span class="section-num">"05"</span>
                    <span class="section-dash" />
                    <span>{move || pick("存储策略与去重", "STRATEGY USAGE & DEDUP")}</span>
                </div>
                {move || {
                    if stats_loading.get() && stats.get().is_none() {
                        return view! { <div class="hint">{move || t!(i18n, loading)}</div> }.into_any();
                    }
                    let Some(s) = stats.get() else {
                        return view! { <div class="hint">"—"</div> }.into_any();
                    };
                    let (rows, max_bytes) = top_strategies(s.by_strategy);
                    if rows.is_empty() {
                        return view! { <div class="empty-state">{move || t!(i18n, empty)}</div> }.into_any();
                    }
                    view! {
                        <div class="chart-list">
                            {rows.into_iter().map(|row| {
                                let width = bar_width_pct(row.logical_bytes, max_bytes);
                                let saved = row.logical_bytes.saturating_sub(row.physical_bytes);
                                let ratio = bar_width_pct(saved, row.logical_bytes);
                                let pct_str = format_pct(width);
                                view! {
                                    <div class="chart-row">
                                        <div class="chart-row-head">
                                            <div class="chart-row-label">
                                                <span class="chart-row-name">{row.strategy_name}</span>
                                                <span class="badge mono">{row.driver.as_str()}</span>
                                            </div>
                                            <div class="chart-row-meta mono">
                                                <span>{format!("{} img · {} obj", row.image_count, row.unique_objects)}</span>
                                                <span>{format!("{} / {}", format_bytes(row.physical_bytes), format_bytes(row.logical_bytes))}</span>
                                            </div>
                                        </div>
                                        <div
                                            class="swiss-progress swiss-progress--chart"
                                            role="progressbar"
                                            aria-valuemin="0"
                                            aria-valuemax="100"
                                            aria-valuenow=format!("{width:.0}")
                                        >
                                            <div
                                                class="swiss-progress__bar"
                                                style=format!("width: {width:.2}%")
                                            ></div>
                                        </div>
                                        <div class="chart-row-foot mono">
                                            <span>{pct_str}</span>
                                            {(saved > 0).then(|| view! {
                                                <span>{format!("-{} ({})", format_bytes(saved), format_pct(ratio))}</span>
                                            })}
                                        </div>
                                    </div>
                                }
                            }).collect_view()}
                        </div>
                    }.into_any()
                }}
            </section>

            <section class="card-compact">
                <div class="section-label">
                    <span class="section-num">"06"</span>
                    <span class="section-dash" />
                    <span>{move || pick("MIME 类型分布", "MIME BREAKDOWN")}</span>
                </div>
                {move || {
                    if stats_loading.get() && stats.get().is_none() {
                        return view! { <div class="hint">{move || t!(i18n, loading)}</div> }.into_any();
                    }
                    let Some(s) = stats.get() else {
                        return view! { <div class="hint">"—"</div> }.into_any();
                    };
                    let total_logical = s.logical_bytes;
                    let rows = top_mimes(s.by_mime);
                    if rows.is_empty() {
                        return view! { <div class="empty-state">{move || t!(i18n, empty)}</div> }.into_any();
                    }
                    view! {
                        <div class="chart-list">
                            {rows.into_iter().map(|row| {
                                let width = bar_width_pct(row.logical_bytes, total_logical);
                                let short_lbl = mime_short_label(&row.mime);
                                view! {
                                    <div class="chart-row">
                                        <div class="chart-row-head">
                                            <div class="chart-row-label">
                                                <span class="badge mono">{short_lbl}</span>
                                                <span class="chart-row-name mono">{row.mime}</span>
                                            </div>
                                            <div class="chart-row-meta mono">
                                                <span>{format!("{} img", row.image_count)}</span>
                                                <span>{format_bytes(row.logical_bytes)}</span>
                                            </div>
                                        </div>
                                        <div
                                            class="swiss-progress swiss-progress--chart swiss-progress--accent"
                                            role="progressbar"
                                            aria-valuemin="0"
                                            aria-valuemax="100"
                                            aria-valuenow=format!("{width:.0}")
                                        >
                                            <div
                                                class="swiss-progress__bar"
                                                style=format!("width: {width:.2}%")
                                            ></div>
                                        </div>
                                        <div class="chart-row-foot mono">
                                            <span>{format_pct(width)}</span>
                                            <span>{format!("phys {}", format_bytes(row.physical_bytes))}</span>
                                        </div>
                                    </div>
                                }
                            }).collect_view()}
                        </div>
                    }.into_any()
                }}
            </section>
        </div>

        <div class="grid-2">
            <div>
                <div class="section-label">
                    <span class="section-num">"03"</span>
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
                    <span class="section-num">"04"</span>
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
                    <span class="section-num">"07"</span>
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
