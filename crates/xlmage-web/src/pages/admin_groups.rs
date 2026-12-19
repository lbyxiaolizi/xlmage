//! `/admin/groups` — Role groups (including reserved guest `id=0`, undeletable)
//! and `group_strategies` binding matrix.

use std::collections::HashMap;
use std::str::FromStr;

use leptos::prelude::*;
use leptos::task::spawn_local;
use xlmage_shared::{
    CreateRoleGroupRequest, GUEST_GROUP_ID, GroupStrategyBindingDto, RoleGroupConfig,
    RoleGroupDto, SaveFormat, StorageStrategyDto, UpdateRoleGroupRequest,
};

use crate::api;
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::js;
use crate::layout::AdminGuard;
use crate::state::{ToastKind, use_app_state};
use crate::util::{bind_escape_close, format_bytes};

#[component]
pub fn AdminGroupsPage() -> impl IntoView {
    view! {
        <AdminGuard>
            <AdminGroupsInner />
        </AdminGuard>
    }
}

#[component]
fn AdminGroupsInner() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let groups = RwSignal::new(Vec::<RoleGroupDto>::new());
    let strategies = RwSignal::new(Vec::<StorageStrategyDto>::new());
    let reload_tick = RwSignal::new(0u32);

    // Create/Edit modal
    let modal_open = RwSignal::new(false);
    let editing_id = RwSignal::new(Option::<i64>::None);
    let editing_is_guest = RwSignal::new(false);
    let slug = RwSignal::new(String::new());
    let name = RwSignal::new(String::new());
    let is_default_user = RwSignal::new(false);
    let can_upload = RwSignal::new(true);
    let max_file_bytes = RwSignal::new("20971520".to_string());
    let allowed_mimes = RwSignal::new("image/jpeg,image/png,image/gif,image/webp".to_string());
    let max_concurrency = RwSignal::new("3".to_string());
    let rate_min = RwSignal::new("20".to_string());
    let rate_hour = RwSignal::new("120".to_string());
    let rate_day = RwSignal::new("500".to_string());
    let strip_exif = RwSignal::new(true);
    let save_format = RwSignal::new("original".to_string());
    let save_quality = RwSignal::new("85".to_string());

    // Strategy binding matrix modal
    let binding_group = RwSignal::new(Option::<RoleGroupDto>::None);
    let binding_map = RwSignal::new(HashMap::<i64, i32>::new());

    bind_escape_close(state, move || {
        if binding_group.try_get_untracked().is_some_and(|g| g.is_some()) {
            let _ = binding_group.try_set(None);
        } else if modal_open.try_get_untracked().unwrap_or(false) {
            let _ = modal_open.try_set(false);
        }
    });

    Effect::new(move |_| {
        let _t = reload_tick.get();
        spawn_local(async move {
            match api::admin_list_groups().await {
                Ok(list) => {
                    let _ = groups.try_set(list);
                }
                Err(err) => state.handle_api_error(&err),
            }
            if let Ok(st) = api::admin_list_strategies().await {
                let _ = strategies.try_set(st);
            }
        });
    });

    let open_create = move |_| {
        let seed = RoleGroupConfig::default_user_seed();
        editing_id.set(None);
        editing_is_guest.set(false);
        slug.set(String::new());
        name.set(String::new());
        is_default_user.set(false);
        can_upload.set(seed.can_upload);
        max_file_bytes.set(seed.max_file_bytes.to_string());
        allowed_mimes.set(seed.allowed_mimes.join(","));
        max_concurrency.set(seed.max_concurrency.to_string());
        rate_min.set(seed.rate_per_minute.to_string());
        rate_hour.set(seed.rate_per_hour.to_string());
        rate_day.set(seed.rate_per_day.to_string());
        strip_exif.set(seed.strip_exif);
        save_format.set(seed.save_format.as_str().to_string());
        save_quality.set(seed.save_quality.to_string());
        modal_open.set(true);
    };

    let open_edit = move |g: RoleGroupDto| {
        editing_id.set(Some(g.id));
        editing_is_guest.set(g.is_guest || g.id == GUEST_GROUP_ID);
        slug.set(g.slug);
        name.set(g.name);
        is_default_user.set(g.is_default_user);
        can_upload.set(g.config.can_upload);
        max_file_bytes.set(g.config.max_file_bytes.to_string());
        allowed_mimes.set(g.config.allowed_mimes.join(","));
        max_concurrency.set(g.config.max_concurrency.to_string());
        rate_min.set(g.config.rate_per_minute.to_string());
        rate_hour.set(g.config.rate_per_hour.to_string());
        rate_day.set(g.config.rate_per_day.to_string());
        strip_exif.set(g.config.strip_exif);
        save_format.set(g.config.save_format.as_str().to_string());
        save_quality.set(g.config.save_quality.to_string());
        modal_open.set(true);
    };

    let on_save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let mimes: Vec<String> = allowed_mimes
            .get_untracked()
            .split(',')
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        let cfg = RoleGroupConfig {
            can_upload: can_upload.get_untracked(),
            max_file_bytes: max_file_bytes.get_untracked().trim().parse().unwrap_or(0),
            allowed_mimes: mimes,
            max_concurrency: max_concurrency.get_untracked().trim().parse().unwrap_or(1),
            rate_per_minute: rate_min.get_untracked().trim().parse().unwrap_or(0),
            rate_per_hour: rate_hour.get_untracked().trim().parse().unwrap_or(0),
            rate_per_day: rate_day.get_untracked().trim().parse().unwrap_or(0),
            strip_exif: strip_exif.get_untracked(),
            save_format: SaveFormat::from_str(&save_format.get_untracked()).unwrap_or(SaveFormat::Original),
            save_quality: save_quality.get_untracked().trim().parse().unwrap_or(85),
        };
        let edit_id = editing_id.get_untracked();
        let slug_v = slug.get_untracked().trim().to_string();
        let name_v = name.get_untracked().trim().to_string();
        let default_v = is_default_user.get_untracked();
        spawn_local(async move {
            let res = if let Some(id) = edit_id {
                let req = UpdateRoleGroupRequest {
                    slug: Some(slug_v),
                    name: Some(name_v),
                    is_default_user: Some(default_v),
                    config: Some(cfg),
                    strategies: None,
                };
                api::admin_update_group(id, &req, &csrf).await.map(|_| ())
            } else {
                let req = CreateRoleGroupRequest {
                    slug: slug_v,
                    name: name_v,
                    is_default_user: default_v,
                    config: cfg,
                    strategies: Vec::new(),
                };
                api::admin_create_group(&req, &csrf).await.map(|_| ())
            };
            match res {
                Ok(()) => {
                    let _ = modal_open.try_set(false);
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("角色组已保存", "Role group saved"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let on_delete = move |id: i64| {
        if id == GUEST_GROUP_ID {
            return;
        }
        if !js::confirm(pick_untracked("确认删除此角色组？", "Delete this role group?")) {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        spawn_local(async move {
            match api::admin_delete_group(id, &csrf).await {
                Ok(_) => {
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("角色组已删除", "Role group deleted"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let open_bindings = move |g: RoleGroupDto| {
        let map: HashMap<i64, i32> = g.strategies.iter().map(|b| (b.strategy_id, b.priority)).collect();
        binding_map.set(map);
        binding_group.set(Some(g));
    };

    let on_save_bindings = move |_| {
        let Some(g) = binding_group.get_untracked() else {
            return;
        };
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let mut bindings: Vec<GroupStrategyBindingDto> = binding_map
            .get_untracked()
            .into_iter()
            .map(|(strategy_id, priority)| GroupStrategyBindingDto { strategy_id, priority })
            .collect();
        bindings.sort_by_key(|b| (b.priority, b.strategy_id));
        spawn_local(async move {
            match api::admin_set_group_strategies(g.id, &bindings, &csrf).await {
                Ok(_) => {
                    let _ = binding_group.try_set(None);
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("策略绑定已更新", "Strategy bindings updated"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    view! {
        <div class="page-header">
            <div class="page-header-left">
                <div class="section-label">
                    <span class="section-num">"08"</span>
                    <span class="section-dash" />
                    <span>{move || pick("权限策略", "ROLE GROUPS")}</span>
                </div>
                <h1 class="page-title">{move || t!(i18n, nav_groups)}</h1>
                <p class="page-subtitle">{move || pick("角色组配额、转换策略与 group_strategies 绑定矩阵（游客组 id=0 可编辑不可删）", "Role group quotas, transforms, and strategy bindings (guest id=0 is editable, not deletable)")}</p>
            </div>
            <button type="button" class="btn btn-primary btn-sm" on:click=open_create>
                {move || pick("+ 新建角色组", "+ New group")}
            </button>
        </div>

        <div class="table-wrap">
            <table>
                <thead>
                    <tr>
                        <th>"ID"</th>
                        <th>"Slug / Name"</th>
                        <th>{move || pick("上传", "Upload")}</th>
                        <th>{move || pick("单文件上限", "Max size")}</th>
                        <th>{move || pick("限流 (m/h/d)", "Rate (m/h/d)")}</th>
                        <th>{move || pick("绑定策略", "Strategies")}</th>
                        <th>{move || t!(i18n, actions)}</th>
                    </tr>
                </thead>
                <tbody>
                    <For
                        each=move || groups.get()
                        key=|g| g.id
                        children=move |g| {
                            let is_guest = g.is_guest || g.id == GUEST_GROUP_ID;
                            let g_edit = g.clone();
                            let g_bind = g.clone();
                            let id = g.id;
                            let bound_label = if g.strategies.is_empty() {
                                "—".to_string()
                            } else {
                                g.strategies.iter().map(|b| format!("#{}({})", b.strategy_id, b.priority)).collect::<Vec<_>>().join(", ")
                            };
                            view! {
                                <tr>
                                    <td class="mono">{id.to_string()}</td>
                                    <td>
                                        <div>
                                            <strong>{g.name}</strong>
                                            {is_guest.then(|| view! { <span class="badge badge-warning" style="margin-left:6px;">"guest"</span> })}
                                            {g.is_default_user.then(|| view! { <span class="badge badge-primary" style="margin-left:6px;">"default"</span> })}
                                        </div>
                                        <div class="hint mono" style="margin:0;">{g.slug}</div>
                                    </td>
                                    <td>
                                        <span class=if g.config.can_upload { "badge badge-success" } else { "badge badge-danger" }>
                                            {if g.config.can_upload { "allow" } else { "deny" }}
                                        </span>
                                    </td>
                                    <td class="mono">{format_bytes(g.config.max_file_bytes.max(0) as u64)}</td>
                                    <td class="mono">{format!("{}/{}/{}", g.config.rate_per_minute, g.config.rate_per_hour, g.config.rate_per_day)}</td>
                                    <td class="mono">{bound_label}</td>
                                    <td>
                                        <div class="btn-group">
                                            <button type="button" class="btn btn-sm" on:click=move |_| open_bindings(g_bind.clone())>{move || pick("绑定策略", "Strategies")}</button>
                                            <button type="button" class="btn btn-sm" on:click=move |_| open_edit(g_edit.clone())>{move || t!(i18n, edit)}</button>
                                            {(!is_guest).then(|| view! {
                                                <button type="button" class="btn btn-sm btn-danger" on:click=move |_| on_delete(id)>{move || t!(i18n, delete)}</button>
                                            })}
                                        </div>
                                    </td>
                                </tr>
                            }
                        }
                    />
                </tbody>
            </table>
        </div>

        // Edit/Create Group Modal
        <Show when=move || modal_open.get()>
            <div class="overlay" on:click=move |_| modal_open.set(false)>
                <div
                    class="modal modal-lg"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || if editing_id.get().is_some() { pick("编辑角色组", "Edit Role Group") } else { pick("新建角色组", "New Role Group") }
                    on:click=move |ev| ev.stop_propagation()
                >
                    <div class="modal-header">
                        <h2 class="modal-title">{move || if editing_id.get().is_some() { pick("编辑角色组", "Edit Role Group") } else { pick("新建角色组", "New Role Group") }}</h2>
                        <button type="button" class="btn btn-sm btn-ghost" on:click=move |_| modal_open.set(false)>"×"</button>
                    </div>
                    <form on:submit=on_save>
                        <div class="grid-2">
                            <div class="field"><label>"Slug"</label><input type="text" class="input mono" required=true prop:value=move || slug.get() on:input=move |ev| slug.set(event_target_value(&ev)) /></div>
                            <div class="field"><label>{move || pick("名称", "Name")}</label><input type="text" class="input" required=true prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev)) /></div>
                            <div class="field"><label>{move || pick("单文件上限 (bytes)", "Max file bytes")}</label><input type="number" class="input mono" required=true min="1" prop:value=move || max_file_bytes.get() on:input=move |ev| max_file_bytes.set(event_target_value(&ev)) /></div>
                            <div class="field"><label>{move || pick("并发上限", "Max concurrency")}</label><input type="number" class="input mono" required=true min="1" prop:value=move || max_concurrency.get() on:input=move |ev| max_concurrency.set(event_target_value(&ev)) /></div>
                        </div>
                        <div class="grid-3">
                            <div class="field"><label>{move || pick("每分钟", "Per minute")}</label><input type="number" class="input mono" min="0" prop:value=move || rate_min.get() on:input=move |ev| rate_min.set(event_target_value(&ev)) /></div>
                            <div class="field"><label>{move || pick("每小时", "Per hour")}</label><input type="number" class="input mono" min="0" prop:value=move || rate_hour.get() on:input=move |ev| rate_hour.set(event_target_value(&ev)) /></div>
                            <div class="field"><label>{move || pick("每天", "Per day")}</label><input type="number" class="input mono" min="0" prop:value=move || rate_day.get() on:input=move |ev| rate_day.set(event_target_value(&ev)) /></div>
                        </div>
                        <div class="field">
                            <label>{move || pick("允许 MIME 类型 (逗号分隔)", "Allowed MIME types (comma-separated)")}</label>
                            <input type="text" class="input mono" required=true prop:value=move || allowed_mimes.get() on:input=move |ev| allowed_mimes.set(event_target_value(&ev)) />
                        </div>
                        <div class="grid-2">
                            <div class="field">
                                <label>{move || pick("保存格式", "Save format")}</label>
                                <select class="select" prop:value=move || save_format.get() on:change=move |ev| save_format.set(event_target_value(&ev))>
                                    <option value="original">"original"</option>
                                    <option value="webp">"webp"</option>
                                </select>
                            </div>
                            <div class="field">
                                <label>{move || pick("保存质量 (1-100)", "Save quality (1-100)")}</label>
                                <input type="number" class="input mono" min="1" max="100" prop:value=move || save_quality.get() on:input=move |ev| save_quality.set(event_target_value(&ev)) />
                            </div>
                        </div>
                        <div class="btn-group mt-2">
                            <label class="checkbox-row"><input type="checkbox" prop:checked=move || can_upload.get() on:change=move |ev| can_upload.set(event_target_checked(&ev)) /><span>{move || pick("允许上传", "Can upload")}</span></label>
                            <label class="checkbox-row"><input type="checkbox" prop:checked=move || strip_exif.get() on:change=move |ev| strip_exif.set(event_target_checked(&ev)) /><span>{move || pick("剥离隐私 EXIF", "Strip EXIF")}</span></label>
                            <Show when=move || !editing_is_guest.get()>
                                <label class="checkbox-row"><input type="checkbox" prop:checked=move || is_default_user.get() on:change=move |ev| is_default_user.set(event_target_checked(&ev)) /><span>{move || pick("默认注册用户组", "Default user group")}</span></label>
                            </Show>
                        </div>
                        <div class="modal-footer">
                            <button type="button" class="btn" on:click=move |_| modal_open.set(false)>{move || t!(i18n, cancel)}</button>
                            <button type="submit" class="btn btn-primary">{move || t!(i18n, save)}</button>
                        </div>
                    </form>
                </div>
            </div>
        </Show>

        // Strategy binding matrix modal
        <Show when=move || binding_group.get().is_some()>
            <div class="overlay" on:click=move |_| binding_group.set(None)>
                <div
                    class="modal"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || pick("绑定存储策略", "Bind Strategies")
                    on:click=move |ev| ev.stop_propagation()
                >
                    <div class="modal-header">
                        <h2 class="modal-title">
                            {move || format!("{} — {}", pick("绑定存储策略", "Bind Strategies"), binding_group.get().map(|g| g.name).unwrap_or_default())}
                        </h2>
                        <button type="button" class="btn btn-sm btn-ghost" on:click=move |_| binding_group.set(None)>"×"</button>
                    </div>
                    <p class="hint mb-3">{move || pick("勾选允许该角色组使用的存储策略，priority 数字越小优先级越高。", "Check strategies allowed for this group; lower priority number is preferred.")}</p>
                    <div class="table-wrap">
                        <table>
                            <thead>
                                <tr>
                                    <th>{move || pick("允许", "Allow")}</th>
                                    <th>{move || pick("策略", "Strategy")}</th>
                                    <th>"Priority"</th>
                                </tr>
                            </thead>
                            <tbody>
                                <For
                                    each=move || strategies.get()
                                    key=|s| s.id
                                    children=move |s| {
                                        let sid = s.id;
                                        view! {
                                            <tr>
                                                <td>
                                                    <input
                                                        type="checkbox"
                                                        prop:checked=move || binding_map.get().contains_key(&sid)
                                                        on:change=move |ev| {
                                                            let chk = event_target_checked(&ev);
                                                            binding_map.update(|m| {
                                                                if chk {
                                                                    m.entry(sid).or_insert(0);
                                                                } else {
                                                                    m.remove(&sid);
                                                                }
                                                            });
                                                        }
                                                    />
                                                </td>
                                                <td>{format!("#{} {} ({})", sid, s.name, s.driver.as_str())}</td>
                                                <td>
                                                    <input
                                                        type="number"
                                                        class="input mono"
                                                        style="width: 80px;"
                                                        disabled=move || !binding_map.get().contains_key(&sid)
                                                        prop:value=move || binding_map.get().get(&sid).copied().unwrap_or(0).to_string()
                                                        on:input=move |ev| {
                                                            if let Ok(p) = event_target_value(&ev).parse::<i32>() {
                                                                binding_map.update(|m| {
                                                                    if m.contains_key(&sid) {
                                                                        m.insert(sid, p);
                                                                    }
                                                                });
                                                            }
                                                        }
                                                    />
                                                </td>
                                            </tr>
                                        }
                                    }
                                />
                            </tbody>
                        </table>
                    </div>
                    <div class="modal-footer">
                        <button type="button" class="btn" on:click=move |_| binding_group.set(None)>{move || t!(i18n, cancel)}</button>
                        <button type="button" class="btn btn-primary" on:click=on_save_bindings>{move || t!(i18n, save)}</button>
                    </div>
                </div>
            </div>
        </Show>
    }
}
