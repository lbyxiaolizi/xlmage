//! `/admin/strategies` — Multi-instance storage strategy CRUD, testing, and default switch.

use leptos::prelude::*;
use leptos::task::spawn_local;
use xlmage_shared::{
    CosStorageConfig, CreateStorageStrategyRequest, LocalStorageConfig, OssStorageConfig,
    R2StorageConfig, S3StorageConfig, StorageDriverConfig, StorageStrategyDto,
    StrategyConfigSummary, StrategyTestResult, UpdateStorageStrategyRequest,
};

use crate::api;
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::js;
use crate::layout::AdminGuard;
use crate::state::{ToastKind, use_app_state};
use crate::util::{bind_escape_close, opt_nonempty, short_time, validate_template_str};

#[component]
pub fn AdminStrategiesPage() -> impl IntoView {
    view! {
        <AdminGuard>
            <AdminStrategiesInner />
        </AdminGuard>
    }
}

fn summarize_cfg(summary: &StrategyConfigSummary) -> String {
    match summary {
        StrategyConfigSummary::Local { root } => format!("root={root}"),
        StrategyConfigSummary::S3 { bucket, region, endpoint, .. } => {
            format!("bucket={bucket}, region={region}{}", endpoint.as_deref().map(|e| format!(", ep={e}")).unwrap_or_default())
        }
        StrategyConfigSummary::R2 { account_id, bucket, .. } => {
            format!("account={account_id}, bucket={bucket}")
        }
        StrategyConfigSummary::Oss { bucket, endpoint, .. } => {
            format!("bucket={bucket}, ep={endpoint}")
        }
        StrategyConfigSummary::Cos { bucket, endpoint, .. } => {
            format!("bucket={bucket}, ep={endpoint}")
        }
    }
}

#[component]
fn AdminStrategiesInner() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let items = RwSignal::new(Vec::<StorageStrategyDto>::new());
    let reload_tick = RwSignal::new(0u32);
    let test_result = RwSignal::new(Option::<StrategyTestResult>::None);

    let modal_open = RwSignal::new(false);
    let editing_id = RwSignal::new(Option::<i64>::None);
    let replace_config = RwSignal::new(true);

    let name = RwSignal::new(String::new());
    let driver = RwSignal::new("local".to_string());
    let key_template = RwSignal::new("{year}/{month}/{day}/{uuid}.{ext}".to_string());
    let public_url_base = RwSignal::new(String::new());
    let url_query_suffix = RwSignal::new(String::new());
    let is_enabled = RwSignal::new(true);
    let is_default = RwSignal::new(false);

    // Driver fields
    let local_root = RwSignal::new("/data/uploads".to_string());
    let bucket = RwSignal::new(String::new());
    let region = RwSignal::new("auto".to_string());
    let endpoint = RwSignal::new(String::new());
    let root_prefix = RwSignal::new(String::new());
    let account_id = RwSignal::new(String::new());
    let jurisdiction = RwSignal::new(String::new());
    let access_key = RwSignal::new(String::new());
    let secret_key = RwSignal::new(String::new());
    let session_token = RwSignal::new(String::new());
    let path_style = RwSignal::new(false);

    let modal_test_msg = RwSignal::new(Option::<(bool, String)>::None);

    bind_escape_close(state, move || {
        if modal_open.try_get_untracked().unwrap_or(false) {
            let _ = modal_open.try_set(false);
        }
    });

    Effect::new(move |_| {
        let _t = reload_tick.get();
        spawn_local(async move {
            match api::admin_list_strategies().await {
                Ok(list) => {
                    let _ = items.try_set(list);
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    });

    let build_driver_config = move || -> StorageDriverConfig {
        match driver.get_untracked().as_str() {
            "s3" => StorageDriverConfig::S3(S3StorageConfig {
                bucket: bucket.get_untracked().trim().to_string(),
                region: region.get_untracked().trim().to_string(),
                endpoint: opt_nonempty(endpoint.get_untracked()),
                root: opt_nonempty(root_prefix.get_untracked()),
                access_key_id: access_key.get_untracked().trim().to_string(),
                secret_access_key: secret_key.get_untracked(),
                session_token: opt_nonempty(session_token.get_untracked()),
                path_style: path_style.get_untracked(),
            }),
            "r2" => StorageDriverConfig::R2(R2StorageConfig {
                account_id: account_id.get_untracked().trim().to_string(),
                bucket: bucket.get_untracked().trim().to_string(),
                jurisdiction: opt_nonempty(jurisdiction.get_untracked()),
                root: opt_nonempty(root_prefix.get_untracked()),
                access_key_id: access_key.get_untracked().trim().to_string(),
                secret_access_key: secret_key.get_untracked(),
            }),
            "oss" => StorageDriverConfig::Oss(OssStorageConfig {
                bucket: bucket.get_untracked().trim().to_string(),
                endpoint: endpoint.get_untracked().trim().to_string(),
                root: opt_nonempty(root_prefix.get_untracked()),
                access_key_id: access_key.get_untracked().trim().to_string(),
                access_key_secret: secret_key.get_untracked(),
            }),
            "cos" => StorageDriverConfig::Cos(CosStorageConfig {
                bucket: bucket.get_untracked().trim().to_string(),
                endpoint: endpoint.get_untracked().trim().to_string(),
                root: opt_nonempty(root_prefix.get_untracked()),
                secret_id: access_key.get_untracked().trim().to_string(),
                secret_key: secret_key.get_untracked(),
            }),
            _ => StorageDriverConfig::Local(LocalStorageConfig {
                root: local_root.get_untracked().trim().to_string(),
            }),
        }
    };

    let open_create = move |_| {
        editing_id.set(None);
        replace_config.set(true);
        name.set(String::new());
        driver.set("local".to_string());
        key_template.set("{year}/{month}/{day}/{uuid}.{ext}".to_string());
        public_url_base.set(String::new());
        url_query_suffix.set(String::new());
        is_enabled.set(true);
        is_default.set(false);
        local_root.set("/data/uploads".to_string());
        bucket.set(String::new());
        region.set("auto".to_string());
        endpoint.set(String::new());
        root_prefix.set(String::new());
        account_id.set(String::new());
        jurisdiction.set(String::new());
        access_key.set(String::new());
        secret_key.set(String::new());
        session_token.set(String::new());
        path_style.set(false);
        modal_test_msg.set(None);
        modal_open.set(true);
    };

    let open_edit = move |s: StorageStrategyDto| {
        editing_id.set(Some(s.id));
        replace_config.set(false);
        name.set(s.name);
        driver.set(s.driver.as_str().to_string());
        key_template.set(s.key_template.to_string());
        public_url_base.set(s.public_url_base.unwrap_or_default());
        url_query_suffix.set(s.url_query_suffix.unwrap_or_default());
        is_enabled.set(s.is_enabled);
        is_default.set(s.is_default);
        access_key.set(String::new());
        secret_key.set(String::new());
        session_token.set(String::new());
        match s.config {
            StrategyConfigSummary::Local { root } => local_root.set(root),
            StrategyConfigSummary::S3 { bucket: b, region: r, endpoint: ep, root, path_style: ps, .. } => {
                bucket.set(b);
                region.set(r);
                endpoint.set(ep.unwrap_or_default());
                root_prefix.set(root.unwrap_or_default());
                path_style.set(ps);
            }
            StrategyConfigSummary::R2 { account_id: acc, bucket: b, jurisdiction: j, root, .. } => {
                account_id.set(acc);
                bucket.set(b);
                jurisdiction.set(j.unwrap_or_default());
                root_prefix.set(root.unwrap_or_default());
            }
            StrategyConfigSummary::Oss { bucket: b, endpoint: ep, root, .. } => {
                bucket.set(b);
                endpoint.set(ep);
                root_prefix.set(root.unwrap_or_default());
            }
            StrategyConfigSummary::Cos { bucket: b, endpoint: ep, root, .. } => {
                bucket.set(b);
                endpoint.set(ep);
                root_prefix.set(root.unwrap_or_default());
            }
        }
        modal_test_msg.set(None);
        modal_open.set(true);
    };

    let on_test_config = move |_| {
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let cfg = build_driver_config();
        modal_test_msg.set(None);
        spawn_local(async move {
            match api::admin_test_strategy_config(&cfg, &csrf).await {
                Ok(res) => {
                    let _ = modal_test_msg.try_set(Some((res.ok, res.message)));
                }
                Err(err) => {
                    let _ = modal_test_msg.try_set(Some((false, err.display_message())));
                }
            }
        });
    };

    let on_save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let tpl = match validate_template_str(&key_template.get_untracked()) {
            Ok(t) => t,
            Err(err) => {
                state.toast(ToastKind::Error, err);
                return;
            }
        };
        let edit_id = editing_id.get_untracked();
        let pub_base = opt_nonempty(public_url_base.get_untracked());
        let suffix = opt_nonempty(url_query_suffix.get_untracked());
        let nm = name.get_untracked().trim().to_string();
        let enabled = is_enabled.get_untracked();
        let default_flag = is_default.get_untracked();
        let cfg = if edit_id.is_none() || replace_config.get_untracked() {
            Some(build_driver_config())
        } else {
            None
        };
        spawn_local(async move {
            let res = if let Some(id) = edit_id {
                let req = UpdateStorageStrategyRequest {
                    name: Some(nm),
                    config: cfg,
                    public_url_base: Some(pub_base),
                    url_query_suffix: Some(suffix),
                    key_template: Some(tpl),
                    is_enabled: Some(enabled),
                    is_default: Some(default_flag),
                };
                api::admin_update_strategy(id, &req, &csrf).await.map(|_| ())
            } else {
                let Some(config) = cfg else {
                    state.toast(
                        ToastKind::Error,
                        pick_untracked("请填写底层存储驱动配置", "Driver configuration is required"),
                    );
                    return;
                };
                let req = CreateStorageStrategyRequest {
                    name: nm,
                    config,
                    public_url_base: pub_base,
                    url_query_suffix: suffix,
                    key_template: tpl,
                    is_enabled: enabled,
                    is_default: default_flag,
                };
                api::admin_create_strategy(&req, &csrf).await.map(|_| ())
            };
            match res {
                Ok(()) => {
                    let _ = modal_open.try_set(false);
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("存储策略已保存并热重载", "Strategy saved and reloaded"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let on_test_row = move |id: i64| {
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        spawn_local(async move {
            match api::admin_test_existing_strategy(id, &csrf).await {
                Ok(res) => {
                    let kind = if res.ok { ToastKind::Success } else { ToastKind::Error };
                    state.toast(kind, res.message.clone());
                    let _ = test_result.try_set(Some(res));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let on_set_default = move |id: i64| {
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        spawn_local(async move {
            let req = UpdateStorageStrategyRequest {
                is_default: Some(true),
                ..Default::default()
            };
            match api::admin_update_strategy(id, &req, &csrf).await {
                Ok(_) => {
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("已设为默认策略", "Default strategy updated"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let on_delete = move |id: i64| {
        if !js::confirm(pick_untracked("确认删除此存储策略？", "Delete this storage strategy?")) {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        spawn_local(async move {
            match api::admin_delete_strategy(id, &csrf).await {
                Ok(_) => {
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("策略已删除", "Strategy deleted"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    view! {
        <div class="page-header">
            <div class="page-header-left">
                <div class="section-label">
                    <span class="section-num">"07"</span>
                    <span class="section-dash" />
                    <span>{move || pick("存储配置", "STRATEGIES")}</span>
                </div>
                <h1 class="page-title">{move || t!(i18n, nav_strategies)}</h1>
                <p class="page-subtitle">{move || pick("多实例对象存储与本地盘配置（凭据加密入库、热重载）", "Multi-instance storage strategies (encrypted at rest, hot-reloaded)")}</p>
            </div>
            <button type="button" class="btn btn-primary btn-sm" on:click=open_create>
                {move || pick("+ 新建策略", "+ New strategy")}
            </button>
        </div>

        {move || test_result.get().map(|res| view! {
            <div class=if res.ok { "alert alert-success" } else { "alert alert-error" }>
                {format!("[{}] {} (presign_get={}, presign_put={})", res.driver.as_str(), res.message, res.supports_presign_get, res.supports_presign_put)}
            </div>
        })}

        <div class="table-wrap">
            <table>
                <thead>
                    <tr>
                        <th>"ID"</th>
                        <th>{move || pick("名称", "Name")}</th>
                        <th>"Driver"</th>
                        <th>{move || pick("配置摘要", "Summary")}</th>
                        <th>{move || pick("Key 模板", "Key template")}</th>
                        <th>{move || t!(i18n, status)}</th>
                        <th>{move || t!(i18n, created_at)}</th>
                        <th>{move || t!(i18n, actions)}</th>
                    </tr>
                </thead>
                <tbody>
                    <For
                        each=move || items.get()
                        key=|s| s.id
                        children=move |s| {
                            let s_edit = s.clone();
                            let id = s.id;
                            let summary = summarize_cfg(&s.config);
                            let summary_title = summary.clone();
                            let tpl = s.key_template.to_string();
                            view! {
                                <tr>
                                    <td class="mono">{id.to_string()}</td>
                                    <td>{s.name}</td>
                                    <td><span class="badge mono">{s.driver.as_str()}</span></td>
                                    <td class="cell-ellipsis mono" title=summary_title>{summary}</td>
                                    <td class="cell-ellipsis mono">{tpl}</td>
                                    <td>
                                        <div class="btn-group">
                                            <span class=if s.is_enabled { "badge badge-success" } else { "badge" }>
                                                {if s.is_enabled { "on" } else { "off" }}
                                            </span>
                                            {s.is_default.then(|| view! { <span class="badge badge-primary">"default"</span> })}
                                        </div>
                                    </td>
                                    <td class="mono">{short_time(&s.created_at)}</td>
                                    <td>
                                        <div class="btn-group">
                                            <button type="button" class="btn btn-sm" on:click=move |_| on_test_row(id)>{move || pick("测连", "Test")}</button>
                                            {(!s.is_default).then(|| view! {
                                                <button type="button" class="btn btn-sm" on:click=move |_| on_set_default(id)>{move || pick("设默认", "Default")}</button>
                                            })}
                                            <button type="button" class="btn btn-sm" on:click=move |_| open_edit(s_edit.clone())>{move || t!(i18n, edit)}</button>
                                            <button type="button" class="btn btn-sm btn-danger" on:click=move |_| on_delete(id)>{move || t!(i18n, delete)}</button>
                                        </div>
                                    </td>
                                </tr>
                            }
                        }
                    />
                </tbody>
            </table>
        </div>

        <Show when=move || modal_open.get()>
            <div class="overlay" on:click=move |_| modal_open.set(false)>
                <div
                    class="modal modal-lg"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || if editing_id.get().is_some() { pick("编辑存储策略", "Edit Strategy") } else { pick("新建存储策略", "New Strategy") }
                    on:click=move |ev| ev.stop_propagation()
                >
                    <div class="modal-header">
                        <h2 class="modal-title">{move || if editing_id.get().is_some() { pick("编辑存储策略", "Edit Strategy") } else { pick("新建存储策略", "New Strategy") }}</h2>
                        <button type="button" class="btn btn-sm btn-ghost" on:click=move |_| modal_open.set(false)>"×"</button>
                    </div>
                    <form on:submit=on_save>
                        <div class="grid-2">
                            <div class="field">
                                <label>{move || pick("名称", "Name")}</label>
                                <input type="text" class="input" required=true prop:value=move || name.get() on:input=move |ev| name.set(event_target_value(&ev)) />
                            </div>
                            <div class="field">
                                <label>"Driver"</label>
                                <select class="select" prop:value=move || driver.get() on:change=move |ev| driver.set(event_target_value(&ev))>
                                    <option value="local">"local"</option>
                                    <option value="s3">"s3"</option>
                                    <option value="r2">"r2"</option>
                                    <option value="oss">"oss"</option>
                                    <option value="cos">"cos"</option>
                                </select>
                            </div>
                        </div>

                        <Show when=move || editing_id.get().is_some()>
                            <label class="checkbox-row mb-3">
                                <input type="checkbox" prop:checked=move || replace_config.get() on:change=move |ev| replace_config.set(event_target_checked(&ev)) />
                                <span>{move || pick("替换底层驱动配置与密钥（不勾选则保留现有加密凭据）", "Replace driver config & credentials (leave unchecked to preserve stored secrets)")}</span>
                            </label>
                        </Show>

                        <Show when=move || editing_id.get().is_none() || replace_config.get()>
                            {move || match driver.get().as_str() {
                                "local" => view! {
                                    <div class="field">
                                        <label>{move || t!(i18n, local_storage_root)}</label>
                                        <input type="text" class="input mono" required=true prop:value=move || local_root.get() on:input=move |ev| local_root.set(event_target_value(&ev)) />
                                    </div>
                                }.into_any(),
                                "s3" => view! {
                                    <div>
                                        <div class="grid-2">
                                            <div class="field"><label>"Bucket"</label><input type="text" class="input mono" required=true prop:value=move || bucket.get() on:input=move |ev| bucket.set(event_target_value(&ev)) /></div>
                                            <div class="field"><label>"Region"</label><input type="text" class="input mono" required=true prop:value=move || region.get() on:input=move |ev| region.set(event_target_value(&ev)) /></div>
                                            <div class="field"><label>"Endpoint (optional)"</label><input type="text" class="input mono" prop:value=move || endpoint.get() on:input=move |ev| endpoint.set(event_target_value(&ev)) /></div>
                                            <div class="field"><label>"Root prefix (optional)"</label><input type="text" class="input mono" prop:value=move || root_prefix.get() on:input=move |ev| root_prefix.set(event_target_value(&ev)) /></div>
                                            <div class="field"><label>"Access Key ID"</label><input type="text" class="input mono" required=true prop:value=move || access_key.get() on:input=move |ev| access_key.set(event_target_value(&ev)) /></div>
                                            <div class="field"><label>"Secret Access Key"</label><input type="password" class="input mono" required=true prop:value=move || secret_key.get() on:input=move |ev| secret_key.set(event_target_value(&ev)) /></div>
                                            <div class="field"><label>"Session Token (optional)"</label><input type="password" class="input mono" prop:value=move || session_token.get() on:input=move |ev| session_token.set(event_target_value(&ev)) /></div>
                                            <div class="field" style="justify-content:flex-end;"><label class="checkbox-row"><input type="checkbox" prop:checked=move || path_style.get() on:change=move |ev| path_style.set(event_target_checked(&ev)) /><span>"Path-style addressing"</span></label></div>
                                        </div>
                                    </div>
                                }.into_any(),
                                "r2" => view! {
                                    <div class="grid-2">
                                        <div class="field"><label>"Account ID"</label><input type="text" class="input mono" required=true prop:value=move || account_id.get() on:input=move |ev| account_id.set(event_target_value(&ev)) /></div>
                                        <div class="field"><label>"Bucket"</label><input type="text" class="input mono" required=true prop:value=move || bucket.get() on:input=move |ev| bucket.set(event_target_value(&ev)) /></div>
                                        <div class="field"><label>"Jurisdiction (optional)"</label><input type="text" class="input mono" placeholder="eu / fedramp" prop:value=move || jurisdiction.get() on:input=move |ev| jurisdiction.set(event_target_value(&ev)) /></div>
                                        <div class="field"><label>"Root prefix (optional)"</label><input type="text" class="input mono" prop:value=move || root_prefix.get() on:input=move |ev| root_prefix.set(event_target_value(&ev)) /></div>
                                        <div class="field"><label>"Access Key ID"</label><input type="text" class="input mono" required=true prop:value=move || access_key.get() on:input=move |ev| access_key.set(event_target_value(&ev)) /></div>
                                        <div class="field"><label>"Secret Access Key"</label><input type="password" class="input mono" required=true prop:value=move || secret_key.get() on:input=move |ev| secret_key.set(event_target_value(&ev)) /></div>
                                    </div>
                                }.into_any(),
                                "oss" => view! {
                                    <div class="grid-2">
                                        <div class="field"><label>"Bucket"</label><input type="text" class="input mono" required=true prop:value=move || bucket.get() on:input=move |ev| bucket.set(event_target_value(&ev)) /></div>
                                        <div class="field"><label>"Endpoint"</label><input type="text" class="input mono" required=true placeholder="https://oss-cn-hangzhou.aliyuncs.com" prop:value=move || endpoint.get() on:input=move |ev| endpoint.set(event_target_value(&ev)) /></div>
                                        <div class="field"><label>"Root prefix (optional)"</label><input type="text" class="input mono" prop:value=move || root_prefix.get() on:input=move |ev| root_prefix.set(event_target_value(&ev)) /></div>
                                        <div class="field"><label>"Access Key ID"</label><input type="text" class="input mono" required=true prop:value=move || access_key.get() on:input=move |ev| access_key.set(event_target_value(&ev)) /></div>
                                        <div class="field"><label>"Access Key Secret"</label><input type="password" class="input mono" required=true prop:value=move || secret_key.get() on:input=move |ev| secret_key.set(event_target_value(&ev)) /></div>
                                    </div>
                                }.into_any(),
                                "cos" => view! {
                                    <div class="grid-2">
                                        <div class="field"><label>"Bucket"</label><input type="text" class="input mono" required=true prop:value=move || bucket.get() on:input=move |ev| bucket.set(event_target_value(&ev)) /></div>
                                        <div class="field"><label>"Endpoint"</label><input type="text" class="input mono" required=true placeholder="https://cos.ap-guangzhou.myqcloud.com" prop:value=move || endpoint.get() on:input=move |ev| endpoint.set(event_target_value(&ev)) /></div>
                                        <div class="field"><label>"Root prefix (optional)"</label><input type="text" class="input mono" prop:value=move || root_prefix.get() on:input=move |ev| root_prefix.set(event_target_value(&ev)) /></div>
                                        <div class="field"><label>"SecretId"</label><input type="text" class="input mono" required=true prop:value=move || access_key.get() on:input=move |ev| access_key.set(event_target_value(&ev)) /></div>
                                        <div class="field"><label>"SecretKey"</label><input type="password" class="input mono" required=true prop:value=move || secret_key.get() on:input=move |ev| secret_key.set(event_target_value(&ev)) /></div>
                                    </div>
                                }.into_any(),
                                _ => ().into_any(),
                            }}
                        </Show>

                        <div class="field">
                            <label>{move || pick("Key 模板（必须含 {uuid}，禁 {original_filename}）", "Key template (must include {uuid}; {original_filename} forbidden)")}</label>
                            <input type="text" class="input mono" required=true prop:value=move || key_template.get() on:input=move |ev| key_template.set(event_target_value(&ev)) />
                            <div class="hint">{move || pick("允许占位符：{year} {month} {day} {uuid} {ext} {blake3_prefix}", "Allowed: {year} {month} {day} {uuid} {ext} {blake3_prefix}")}</div>
                        </div>

                        <div class="grid-2">
                            <div class="field">
                                <label>{move || pick("公开 CDN 基址 (可选)", "Public CDN URL base (optional)")}</label>
                                <input type="url" class="input mono" prop:value=move || public_url_base.get() on:input=move |ev| public_url_base.set(event_target_value(&ev)) />
                            </div>
                            <div class="field">
                                <label>{move || pick("URL 查询后缀 (可选)", "URL query suffix (optional)")}</label>
                                <input type="text" class="input mono" prop:value=move || url_query_suffix.get() on:input=move |ev| url_query_suffix.set(event_target_value(&ev)) />
                            </div>
                        </div>

                        <div class="btn-group mt-2">
                            <label class="checkbox-row"><input type="checkbox" prop:checked=move || is_enabled.get() on:change=move |ev| is_enabled.set(event_target_checked(&ev)) /><span>{move || pick("启用", "Enabled")}</span></label>
                            <label class="checkbox-row"><input type="checkbox" prop:checked=move || is_default.get() on:change=move |ev| is_default.set(event_target_checked(&ev)) /><span>{move || pick("设为默认策略", "Default strategy")}</span></label>
                        </div>

                        {move || modal_test_msg.get().map(|(ok, msg)| view! {
                            <div class=if ok { "alert alert-success mt-3" } else { "alert alert-error mt-3" }>{msg}</div>
                        })}

                        <div class="modal-footer">
                            <Show when=move || editing_id.get().is_none() || replace_config.get()>
                                <button type="button" class="btn" on:click=on_test_config>{move || pick("测试连通性", "Test connection")}</button>
                            </Show>
                            <button type="button" class="btn" on:click=move |_| modal_open.set(false)>{move || t!(i18n, cancel)}</button>
                            <button type="submit" class="btn btn-primary">{move || t!(i18n, save)}</button>
                        </div>
                    </form>
                </div>
            </div>
        </Show>
    }
}
