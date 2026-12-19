//! `/admin/shares` — Share link creation, password protection, TTL, copy, and revocation.

use leptos::prelude::*;
use leptos::task::spawn_local;
use xlmage_shared::{CreateShareLinkRequest, PageResponse, ShareLinkDto, ShareTargetType, ShortId};

use crate::api;
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::js;
use crate::state::{ToastKind, use_app_state};
use crate::util::{bind_escape_close, copy_with_toast, opt_nonempty, parse_positive_u64, short_opt_time, short_time};

#[component]
pub fn SharesPage() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let page_num = RwSignal::new(1u32);
    let data = RwSignal::new(Option::<PageResponse<ShareLinkDto>>::None);
    let reload_tick = RwSignal::new(0u32);

    let modal_open = RwSignal::new(false);
    let target_type = RwSignal::new("image".to_string());
    let target_id = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let ttl_secs = RwSignal::new(String::new());

    bind_escape_close(state, move || {
        if modal_open.try_get_untracked().unwrap_or(false) {
            let _ = modal_open.try_set(false);
        }
    });

    Effect::new(move |_| {
        let _t = reload_tick.get();
        let p = page_num.get();
        spawn_local(async move {
            match api::list_shares(p, 24).await {
                Ok(res) => {
                    let _ = data.try_set(Some(res));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    });

    let on_create = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Ok(sid) = ShortId::parse(target_id.get_untracked().trim()) else {
            state.toast(ToastKind::Warning, pick_untracked("请输入有效的 target short_id", "Enter a valid target short_id"));
            return;
        };
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let tt = if target_type.get_untracked() == "album" {
            ShareTargetType::Album
        } else {
            ShareTargetType::Image
        };
        let req = CreateShareLinkRequest {
            target_type: tt,
            target_id: sid,
            password: opt_nonempty(password.get_untracked()),
            expires_in_seconds: parse_positive_u64(&ttl_secs.get_untracked()),
        };
        spawn_local(async move {
            match api::create_share(&req, &csrf).await {
                Ok(created) => {
                    let _ = modal_open.try_set(false);
                    let _ = target_id.try_set(String::new());
                    let _ = password.try_set(String::new());
                    let _ = ttl_secs.try_set(String::new());
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    let _ = js::copy_text(&created.share_url).await;
                    state.toast(ToastKind::Success, pick_untracked("已创建并复制分享链接", "Share link created & copied"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let on_revoke = move |code: String| {
        if !js::confirm(pick_untracked("确认撤销此分享链接？", "Revoke this share link?")) {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        spawn_local(async move {
            match api::revoke_share(&code, &csrf).await {
                Ok(_) => {
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("分享已撤销", "Share revoked"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    view! {
        <div class="page-header">
            <div class="page-header-left">
                <div class="section-label">
                    <span class="section-num">"05"</span>
                    <span class="section-dash" />
                    <span>{move || pick("分享外链", "SHARES")}</span>
                </div>
                <h1 class="page-title">{move || t!(i18n, nav_shares)}</h1>
                <p class="page-subtitle">{move || pick("管理单图与相册的受控外链 (/s/:code)", "Manage image and album share links (/s/:code)")}</p>
            </div>
            <button type="button" class="btn btn-primary btn-sm" on:click=move |_| modal_open.set(true)>
                {move || pick("+ 新建分享", "+ New share")}
            </button>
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
                                    <th>"Code"</th>
                                    <th>{move || pick("目标", "Target")}</th>
                                    <th>{move || pick("密码", "Password")}</th>
                                    <th>{move || pick("过期", "Expires")}</th>
                                    <th>{move || t!(i18n, status)}</th>
                                    <th>{move || t!(i18n, created_at)}</th>
                                    <th>{move || t!(i18n, actions)}</th>
                                </tr>
                            </thead>
                            <tbody>
                                {page.items.into_iter().map(|s| {
                                    let code = s.code.to_string();
                                    let share_url = s.share_url.clone();
                                    let share_open = share_url.clone();
                                    let revoked = s.revoked_at.is_some();
                                    view! {
                                        <tr>
                                            <td class="mono">{code.clone()}</td>
                                            <td class="mono">{format!("{}:{}", s.target_type.as_str(), s.target_short_id)}</td>
                                            <td><span class="badge">{if s.has_password { pick("有密码", "Protected") } else { pick("公开", "None") }}</span></td>
                                            <td class="mono">{short_opt_time(s.expires_at.as_deref())}</td>
                                            <td>
                                                <span class=if revoked { "badge badge-danger" } else { "badge badge-success" }>
                                                    {if revoked { pick("已撤销", "Revoked") } else { pick("有效", "Active") }}
                                                </span>
                                            </td>
                                            <td class="mono">{short_time(&s.created_at)}</td>
                                            <td>
                                                <div class="btn-group">
                                                    <button
                                                        type="button"
                                                        class="btn btn-sm"
                                                        on:click=move |_| copy_with_toast(state, share_url.clone(), pick_untracked("已复制", "Copied"), pick_untracked("复制失败", "Copy failed"))
                                                    >
                                                        {move || t!(i18n, copy)}
                                                    </button>
                                                    <a href=share_open target="_blank" rel="noopener noreferrer" class="btn btn-sm">"↗"</a>
                                                    {(!revoked).then(|| view! {
                                                        <button type="button" class="btn btn-sm btn-danger" on:click=move |_| on_revoke(code.clone())>
                                                            {move || t!(i18n, revoke)}
                                                        </button>
                                                    })}
                                                </div>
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

        <Show when=move || modal_open.get()>
            <div class="overlay" on:click=move |_| modal_open.set(false)>
                <div
                    class="modal"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || pick("创建分享链接", "Create Share Link")
                    on:click=move |ev| ev.stop_propagation()
                >
                    <div class="modal-header">
                        <h2 class="modal-title">{move || pick("创建分享链接", "Create Share Link")}</h2>
                        <button type="button" class="btn btn-sm btn-ghost" on:click=move |_| modal_open.set(false)>"×"</button>
                    </div>
                    <form on:submit=on_create>
                        <div class="grid-2">
                            <div class="field">
                                <label>{move || pick("目标类型", "Target type")}</label>
                                <select class="select" prop:value=move || target_type.get() on:change=move |ev| target_type.set(event_target_value(&ev))>
                                    <option value="image">{move || pick("图片", "Image")}</option>
                                    <option value="album">{move || pick("相册", "Album")}</option>
                                </select>
                            </div>
                            <div class="field">
                                <label>{move || pick("目标 short_id", "Target short_id")}</label>
                                <input type="text" class="input mono" required=true prop:value=move || target_id.get() on:input=move |ev| target_id.set(event_target_value(&ev)) />
                            </div>
                        </div>
                        <div class="grid-2">
                            <div class="field">
                                <label>{move || pick("访问密码 (可选)", "Password (optional)")}</label>
                                <input type="password" class="input" prop:value=move || password.get() on:input=move |ev| password.set(event_target_value(&ev)) />
                            </div>
                            <div class="field">
                                <label>{move || pick("有效期 (秒, 可选)", "TTL seconds (optional)")}</label>
                                <input type="number" class="input" min="1" prop:value=move || ttl_secs.get() on:input=move |ev| ttl_secs.set(event_target_value(&ev)) />
                            </div>
                        </div>
                        <div class="modal-footer">
                            <button type="button" class="btn" on:click=move |_| modal_open.set(false)>{move || t!(i18n, cancel)}</button>
                            <button type="submit" class="btn btn-primary">{move || t!(i18n, create)}</button>
                        </div>
                    </form>
                </div>
            </div>
        </Show>
    }
}
