//! `/admin/audit` — Security & admin audit log viewer.

use leptos::prelude::*;
use leptos::task::spawn_local;
use xlmage_shared::{AuditLogDto, PageResponse};

use crate::api;
use crate::i18n::{pick, t, use_i18n};
use crate::layout::AdminGuard;
use crate::state::use_app_state;
use crate::util::{safe_json_pretty, short_time};

#[component]
pub fn AdminAuditPage() -> impl IntoView {
    view! {
        <AdminGuard>
            <AdminAuditInner />
        </AdminGuard>
    }
}

#[component]
fn AdminAuditInner() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let page_num = RwSignal::new(1u32);
    let action_filter = RwSignal::new(String::new());
    let target_filter = RwSignal::new(String::new());
    let applied_action = RwSignal::new(String::new());
    let applied_target = RwSignal::new(String::new());
    let data = RwSignal::new(Option::<PageResponse<AuditLogDto>>::None);
    let reload_tick = RwSignal::new(0u32);

    Effect::new(move |_| {
        let _t = reload_tick.get();
        let p = page_num.get();
        let act = applied_action.get();
        let tgt = applied_target.get();
        spawn_local(async move {
            match api::admin_list_audit_logs(p, 30, Some(&act), Some(&tgt)).await {
                Ok(res) => {
                    let _ = data.try_set(Some(res));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    });

    let on_filter = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        page_num.set(1);
        applied_action.set(action_filter.get_untracked());
        applied_target.set(target_filter.get_untracked());
    };

    view! {
        <div class="page-header">
            <div class="page-header-left">
                <div class="section-label">
                    <span class="section-num">"11"</span>
                    <span class="section-dash" />
                    <span>{move || pick("安全审计", "AUDIT LOGS")}</span>
                </div>
                <h1 class="page-title">{move || t!(i18n, nav_audit)}</h1>
                <p class="page-subtitle">{move || pick("关键安全操作与配置变更审计记录", "Audit trail of security and administrative actions")}</p>
            </div>
            <button type="button" class="btn btn-sm" on:click=move |_| reload_tick.update(|v| *v = v.wrapping_add(1))>{move || t!(i18n, refresh)}</button>
        </div>

        <form class="toolbar" on:submit=on_filter>
            <input type="text" class="input mono" placeholder="action (e.g. image.upload)" prop:value=move || action_filter.get() on:input=move |ev| action_filter.set(event_target_value(&ev)) />
            <input type="text" class="input mono" placeholder="target_type (e.g. user)" prop:value=move || target_filter.get() on:input=move |ev| target_filter.set(event_target_value(&ev)) />
            <button type="submit" class="btn btn-primary btn-sm">{move || t!(i18n, search)}</button>
        </form>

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
                                    <th>"Time"</th>
                                    <th>"Actor"</th>
                                    <th>"Action"</th>
                                    <th>"Target"</th>
                                    <th>"Client IP"</th>
                                    <th>"Details"</th>
                                </tr>
                            </thead>
                            <tbody>
                                {page.items.into_iter().map(|entry| {
                                    let target = match (entry.target_type, entry.target_id) {
                                        (Some(t), Some(i)) => format!("{t}:{i}"),
                                        (Some(t), None) => t,
                                        _ => "—".into(),
                                    };
                                    let details = safe_json_pretty(&entry.details);
                                    let details_title = details.clone();
                                    view! {
                                        <tr>
                                            <td class="mono">{short_time(&entry.created_at)}</td>
                                            <td class="mono">{entry.actor_id.map(|id| id.to_string()).unwrap_or_else(|| "anon".into())}</td>
                                            <td class="mono"><span class="badge">{entry.action}</span></td>
                                            <td class="mono">{target}</td>
                                            <td class="mono">{entry.client_ip.unwrap_or_else(|| "—".into())}</td>
                                            <td class="cell-ellipsis mono" title=details_title>{details}</td>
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
