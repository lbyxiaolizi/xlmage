//! `/admin/users` — Admin user creation, role/group/status edits, and password resets.

use leptos::prelude::*;
use leptos::task::spawn_local;
use xlmage_shared::{
    DEFAULT_USER_GROUP_ID, GUEST_GROUP_ID, PageResponse, RoleGroupDto, UpdateUserRequest, UserDto,
    UserRole, UserStatus,
};

use crate::api::{self, AdminCreateUserReq};
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::layout::AdminGuard;
use crate::state::{ToastKind, use_app_state};
use crate::util::{bind_escape_close, short_time};

#[component]
pub fn AdminUsersPage() -> impl IntoView {
    view! {
        <AdminGuard>
            <AdminUsersInner />
        </AdminGuard>
    }
}

#[component]
fn AdminUsersInner() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let page_num = RwSignal::new(1u32);
    let data = RwSignal::new(Option::<PageResponse<UserDto>>::None);
    let groups = RwSignal::new(Vec::<RoleGroupDto>::new());
    let reload_tick = RwSignal::new(0u32);

    // Create user modal
    let create_open = RwSignal::new(false);
    let username = RwSignal::new(String::new());
    let email = RwSignal::new(String::new());
    let password = RwSignal::new(String::new());
    let role = RwSignal::new("user".to_string());
    let group_id = RwSignal::new(DEFAULT_USER_GROUP_ID.to_string());

    // Reset password modal
    let pw_user = RwSignal::new(Option::<UserDto>::None);
    let new_pw = RwSignal::new(String::new());

    bind_escape_close(state, move || {
        if pw_user.try_get_untracked().is_some_and(|u| u.is_some()) {
            let _ = pw_user.try_set(None);
        } else if create_open.try_get_untracked().unwrap_or(false) {
            let _ = create_open.try_set(false);
        }
    });

    Effect::new(move |_| {
        let _t = reload_tick.get();
        let p = page_num.get();
        spawn_local(async move {
            match api::admin_list_users(p, 24).await {
                Ok(res) => {
                    let _ = data.try_set(Some(res));
                }
                Err(err) => state.handle_api_error(&err),
            }
            if let Ok(gs) = api::admin_list_groups().await {
                let _ = groups.try_set(gs.into_iter().filter(|g| g.id != GUEST_GROUP_ID && !g.is_guest).collect());
            }
        });
    });

    let on_create = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let req = AdminCreateUserReq {
            username: username.get_untracked().trim().to_string(),
            email: email.get_untracked().trim().to_string(),
            password: password.get_untracked(),
            role: if role.get_untracked() == "admin" { UserRole::Admin } else { UserRole::User },
            group_id: group_id.get_untracked().trim().parse().unwrap_or(DEFAULT_USER_GROUP_ID),
        };
        spawn_local(async move {
            match api::admin_create_user(&req, &csrf).await {
                Ok(_) => {
                    let _ = create_open.try_set(false);
                    let _ = username.try_set(String::new());
                    let _ = email.try_set(String::new());
                    let _ = password.try_set(String::new());
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("用户已创建", "User created"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let patch_user = move |id: i64, req: UpdateUserRequest| {
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        spawn_local(async move {
            match api::admin_update_user(id, &req, &csrf).await {
                Ok(_) => {
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("用户已更新", "User updated"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let on_reset_pw = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(u) = pw_user.get_untracked() else {
            return;
        };
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let pw = new_pw.get_untracked();
        spawn_local(async move {
            match api::admin_reset_password(u.id, pw, &csrf).await {
                Ok(_) => {
                    let _ = pw_user.try_set(None);
                    let _ = new_pw.try_set(String::new());
                    state.toast(ToastKind::Success, pick_untracked("密码已重置且旧会话已全部吊销", "Password reset & sessions revoked"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    view! {
        <div class="page-header">
            <div class="page-header-left">
                <div class="section-label">
                    <span class="section-num">"09"</span>
                    <span class="section-dash" />
                    <span>{move || pick("账号目录", "USERS")}</span>
                </div>
                <h1 class="page-title">{move || t!(i18n, nav_users)}</h1>
                <p class="page-subtitle">{move || pick("管理用户账号、角色组与禁用状态（禁用/改密立即吊销旧会话）", "Manage user accounts, role groups, and status (disable/reset immediately revokes sessions)")}</p>
            </div>
            <button type="button" class="btn btn-primary btn-sm" on:click=move |_| create_open.set(true)>
                {move || pick("+ 新建用户", "+ New user")}
            </button>
        </div>

        {move || {
            let Some(page) = data.get() else {
                return view! { <div class="loading-center">{move || t!(i18n, loading)}</div> }.into_any();
            };
            let cur_page = page.page;
            let total_pages = page.total_pages.max(1);
            view! {
                <div>
                    <div class="table-wrap">
                        <table>
                            <thead>
                                <tr>
                                    <th>"ID"</th>
                                    <th>{move || t!(i18n, username)}</th>
                                    <th>{move || t!(i18n, email)}</th>
                                    <th>{move || pick("角色", "Role")}</th>
                                    <th>{move || t!(i18n, nav_groups)}</th>
                                    <th>{move || t!(i18n, status)}</th>
                                    <th>{move || t!(i18n, created_at)}</th>
                                    <th>{move || t!(i18n, actions)}</th>
                                </tr>
                            </thead>
                            <tbody>
                                {page.items.into_iter().map(|u| {
                                    let uid = u.id;
                                    let u_pw = u.clone();
                                    let active = u.status == UserStatus::Active;
                                    let cur_role = u.role.as_str().to_string();
                                    let cur_gid = u.group_id.to_string();
                                    view! {
                                        <tr>
                                            <td class="mono">{uid.to_string()}</td>
                                            <td>{u.username}</td>
                                            <td class="mono">{u.email}</td>
                                            <td>
                                                <select
                                                    class="select"
                                                    style="width: auto; min-width: 96px; padding: 4px 8px;"
                                                    prop:value=cur_role
                                                    on:change=move |ev| {
                                                        let r = if event_target_value(&ev) == "admin" { UserRole::Admin } else { UserRole::User };
                                                        patch_user(uid, UpdateUserRequest { role: Some(r), ..Default::default() });
                                                    }
                                                >
                                                    <option value="user">"user"</option>
                                                    <option value="admin">"admin"</option>
                                                </select>
                                            </td>
                                            <td>
                                                <select
                                                    class="select"
                                                    style="width: auto; min-width: 120px; padding: 4px 8px;"
                                                    prop:value=cur_gid
                                                    on:change=move |ev| {
                                                        if let Ok(gid) = event_target_value(&ev).parse::<i64>() {
                                                            patch_user(uid, UpdateUserRequest { group_id: Some(gid), ..Default::default() });
                                                        }
                                                    }
                                                >
                                                    <For
                                                        each=move || groups.get()
                                                        key=|g| g.id
                                                        children=move |g| view! {
                                                            <option value=g.id.to_string()>{format!("#{} {}", g.id, g.name)}</option>
                                                        }
                                                    />
                                                </select>
                                            </td>
                                            <td>
                                                <span class=if active { "badge badge-success" } else { "badge badge-danger" }>
                                                    {u.status.as_str()}
                                                </span>
                                            </td>
                                            <td class="mono">{short_time(&u.created_at)}</td>
                                            <td>
                                                <div class="btn-group">
                                                    <button type="button" class="btn btn-sm" on:click=move |_| { new_pw.set(String::new()); pw_user.set(Some(u_pw.clone())); }>
                                                        {move || pick("改密", "Reset pw")}
                                                    </button>
                                                    <button
                                                        type="button"
                                                        class=if active { "btn btn-sm btn-danger" } else { "btn btn-sm" }
                                                        on:click=move |_| {
                                                            let next = if active { UserStatus::Disabled } else { UserStatus::Active };
                                                            patch_user(uid, UpdateUserRequest { status: Some(next), ..Default::default() });
                                                        }
                                                    >
                                                        {if active { pick("禁用", "Disable") } else { pick("启用", "Enable") }}
                                                    </button>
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

        // Create User Modal
        <Show when=move || create_open.get()>
            <div class="overlay" on:click=move |_| create_open.set(false)>
                <div
                    class="modal"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || pick("新建用户", "New User")
                    on:click=move |ev| ev.stop_propagation()
                >
                    <div class="modal-header">
                        <h2 class="modal-title">{move || pick("新建用户", "New User")}</h2>
                        <button type="button" class="btn btn-sm btn-ghost" on:click=move |_| create_open.set(false)>"×"</button>
                    </div>
                    <form on:submit=on_create>
                        <div class="grid-2">
                            <div class="field"><label>{move || t!(i18n, username)}</label><input type="text" class="input" required=true minlength="2" maxlength="64" prop:value=move || username.get() on:input=move |ev| username.set(event_target_value(&ev)) /></div>
                            <div class="field"><label>{move || t!(i18n, email)}</label><input type="email" class="input" required=true prop:value=move || email.get() on:input=move |ev| email.set(event_target_value(&ev)) /></div>
                        </div>
                        <div class="field"><label>{move || t!(i18n, password)}</label><input type="password" class="input" required=true minlength="8" prop:value=move || password.get() on:input=move |ev| password.set(event_target_value(&ev)) /></div>
                        <div class="grid-2">
                            <div class="field">
                                <label>{move || pick("角色", "Role")}</label>
                                <select class="select" prop:value=move || role.get() on:change=move |ev| role.set(event_target_value(&ev))>
                                    <option value="user">"user"</option>
                                    <option value="admin">"admin"</option>
                                </select>
                            </div>
                            <div class="field">
                                <label>{move || t!(i18n, nav_groups)}</label>
                                <select class="select" prop:value=move || group_id.get() on:change=move |ev| group_id.set(event_target_value(&ev))>
                                    <For
                                        each=move || groups.get()
                                        key=|g| g.id
                                        children=move |g| view! { <option value=g.id.to_string()>{format!("#{} {}", g.id, g.name)}</option> }
                                    />
                                </select>
                            </div>
                        </div>
                        <div class="modal-footer">
                            <button type="button" class="btn" on:click=move |_| create_open.set(false)>{move || t!(i18n, cancel)}</button>
                            <button type="submit" class="btn btn-primary">{move || t!(i18n, create)}</button>
                        </div>
                    </form>
                </div>
            </div>
        </Show>

        // Reset Password Modal
        <Show when=move || pw_user.get().is_some()>
            <div class="overlay" on:click=move |_| pw_user.set(None)>
                <div
                    class="modal"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || pick("重置密码", "Reset Password")
                    on:click=move |ev| ev.stop_propagation()
                >
                    <div class="modal-header">
                        <h2 class="modal-title">{move || format!("{} — {}", pick("重置密码", "Reset Password"), pw_user.get().map(|u| u.username).unwrap_or_default())}</h2>
                        <button type="button" class="btn btn-sm btn-ghost" on:click=move |_| pw_user.set(None)>"×"</button>
                    </div>
                    <form on:submit=on_reset_pw>
                        <div class="alert alert-warning">{move || pick("重置后该用户的全部登录会话将立即失效。", "All existing sessions for this user will be revoked immediately.")}</div>
                        <div class="field"><label>{move || pick("新密码 (至少 8 位)", "New password (min 8 chars)")}</label><input type="password" class="input" required=true minlength="8" prop:value=move || new_pw.get() on:input=move |ev| new_pw.set(event_target_value(&ev)) /></div>
                        <div class="modal-footer">
                            <button type="button" class="btn" on:click=move |_| pw_user.set(None)>{move || t!(i18n, cancel)}</button>
                            <button type="submit" class="btn btn-primary">{move || t!(i18n, confirm)}</button>
                        </div>
                    </form>
                </div>
            </div>
        </Show>
    }
}
