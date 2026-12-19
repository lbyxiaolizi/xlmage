//! `/admin/jobs` — Persistent async jobs monitor and failed job retry.

use std::str::FromStr;

use leptos::prelude::*;
use leptos::task::spawn_local;
use xlmage_shared::{JobDto, JobState, JobType, PageResponse};

use crate::api;
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::layout::AdminGuard;
use crate::state::{ToastKind, use_app_state};
use crate::util::{job_state_badge_class, safe_json_pretty, short_time};

#[component]
pub fn AdminJobsPage() -> impl IntoView {
    view! {
        <AdminGuard>
            <AdminJobsInner />
        </AdminGuard>
    }
}

#[component]
fn AdminJobsInner() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let page_num = RwSignal::new(1u32);
    let state_filter = RwSignal::new(String::new());
    let type_filter = RwSignal::new(String::new());
    let data = RwSignal::new(Option::<PageResponse<JobDto>>::None);
    let reload_tick = RwSignal::new(0u32);

    Effect::new(move |_| {
        let _t = reload_tick.get();
        let p = page_num.get();
        let st = JobState::from_str(&state_filter.get()).ok();
        let jt = JobType::from_str(&type_filter.get()).ok();
        spawn_local(async move {
            match api::admin_list_jobs(p, 24, st, jt).await {
                Ok(res) => {
                    let _ = data.try_set(Some(res));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    });

    let on_retry = move |id: i64| {
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        spawn_local(async move {
            match api::admin_retry_job(id, &csrf).await {
                Ok(_) => {
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("任务已重新入队", "Job re-queued"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    view! {
        <div class="page-header">
            <div class="page-header-left">
                <div class="section-label">
                    <span class="section-num">"10"</span>
                    <span class="section-dash" />
                    <span>{move || pick("后台队列", "JOBS")}</span>
                </div>
                <h1 class="page-title">{move || t!(i18n, nav_jobs)}</h1>
                <p class="page-subtitle">{move || pick("查看缩略图生成与对象回收任务状态，一键重试失败任务", "Inspect variant generation & object cleanup jobs and retry failed items")}</p>
            </div>
            <button type="button" class="btn btn-sm" on:click=move |_| reload_tick.update(|v| *v = v.wrapping_add(1))>{move || t!(i18n, refresh)}</button>
        </div>

        <div class="toolbar">
            <select class="select" prop:value=move || state_filter.get() on:change=move |ev| { state_filter.set(event_target_value(&ev)); page_num.set(1); }>
                <option value="">{move || pick("全部状态", "All states")}</option>
                <option value="queued">"queued"</option>
                <option value="running">"running"</option>
                <option value="done">"done"</option>
                <option value="failed">"failed"</option>
            </select>
            <select class="select" prop:value=move || type_filter.get() on:change=move |ev| { type_filter.set(event_target_value(&ev)); page_num.set(1); }>
                <option value="">{move || pick("全部类型", "All types")}</option>
                <option value="generate_variants">"generate_variants"</option>
                <option value="delete_object">"delete_object"</option>
            </select>
        </div>

        {move || {
            let Some(page) = data.get() else {
                return view! { <div class="loading-center">{move || t!(i18n, loading)}</div> }.into_any();
            };
            if page.items.is_empty() {
                return view! { <div class="empty-state">{move || t!(i18n, empty)}</div> }.into_any();
            }
            let cur_page = page.page;
            let total_pages = page.total_pages.max(1);
            view! {
                <div>
                    <div class="table-wrap">
                        <table>
                            <thead>
                                <tr>
                                    <th>"ID"</th>
                                    <th>"Type"</th>
                                    <th>{move || t!(i18n, status)}</th>
                                    <th>"Attempts"</th>
                                    <th>"Payload"</th>
                                    <th>"Last error"</th>
                                    <th>"Updated"</th>
                                    <th>{move || t!(i18n, actions)}</th>
                                </tr>
                            </thead>
                            <tbody>
                                {page.items.into_iter().map(|j| {
                                    let id = j.id;
                                    let is_failed = j.state == JobState::Failed;
                                    let st_cls = job_state_badge_class(j.state);
                                    let payload_str = safe_json_pretty(&j.payload);
                                    let payload_title = payload_str.clone();
                                    let err_title = j.last_error.clone().unwrap_or_default();
                                    let err_text = j.last_error.unwrap_or_else(|| "—".into());
                                    view! {
                                        <tr>
                                            <td class="mono">{id.to_string()}</td>
                                            <td class="mono">{j.job_type.as_str()}</td>
                                            <td><span class=st_cls>{j.state.as_str()}</span></td>
                                            <td class="mono">{format!("{}/{}", j.attempts, j.max_attempts)}</td>
                                            <td class="cell-ellipsis mono" title=payload_title>{payload_str}</td>
                                            <td class="cell-ellipsis text-danger" title=err_title>{err_text}</td>
                                            <td class="mono">{short_time(&j.updated_at)}</td>
                                            <td>
                                                {is_failed.then(|| view! {
                                                    <button type="button" class="btn btn-sm btn-primary" on:click=move |_| on_retry(id)>{move || t!(i18n, retry)}</button>
                                                })}
                                            </td>
                                        </tr>
                                    }
                                }).collect_view()}
                            </tbody>
                        </table>
                    </div>
                    <div class="pagination">
                        <button type="button" class="btn btn-sm" disabled={cur_page <= 1} on:click=move |_| page_num.update(|p| *p = p.saturating_sub(1).max(1))>{move || t!(i18n, prev_page)}</button>
                        <span>{format!("{cur_page} / {total_pages}")}</span>
                        <button type="button" class="btn btn-sm" disabled={cur_page >= total_pages} on:click=move |_| page_num.update(|p| *p = (*p + 1).min(total_pages))>{move || t!(i18n, next_page)}</button>
                    </div>
                </div>
            }.into_any()
        }}
    }
}
