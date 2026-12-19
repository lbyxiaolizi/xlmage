//! `/admin/tokens` — API Token CRUD (one-time plaintext reveal + in-memory export fill)
//! and Client Export Center (ShareX / PicGo / uPic / Typora CLI).

use leptos::prelude::*;
use leptos::task::spawn_local;
use xlmage_shared::{
    ApiTokenDto, CreateApiTokenRequest, CreatedApiTokenResponse, ExportRequest, ExportResponse,
    Permission, PermissionSet, StorageStrategyDto,
};

use crate::api;
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::js;
use crate::state::{AuthState, ToastKind, use_app_state};
use crate::util::{
    bind_escape_close, copy_with_toast, opt_nonempty, parse_i64, parse_positive_u64,
    short_opt_time, short_time, typora_cli_snippet,
};

#[component]
pub fn TokensPage() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let tokens = RwSignal::new(Vec::<ApiTokenDto>::new());
    let loading = RwSignal::new(false);
    let reload_tick = RwSignal::new(0u32);

    // Create token modal
    let create_open = RwSignal::new(false);
    let tok_name = RwSignal::new(String::new());
    let tok_ttl = RwSignal::new(String::new());
    let selected_scopes = RwSignal::new(PermissionSet::export_default());

    // One-time revealed token modal (strictly in memory — never localStorage!)
    let revealed = RwSignal::new(Option::<CreatedApiTokenResponse>::None);

    // Export center
    let strategies = RwSignal::new(Vec::<StorageStrategyDto>::new());
    let export_strategy_id = RwSignal::new(String::new());
    let export_token_name = RwSignal::new(String::new());
    let export_preview = RwSignal::new(Option::<ExportResponse>::None);

    // Intentionally only close the create modal on Escape; never auto-dismiss the one-time token modal.
    bind_escape_close(state, move || {
        if create_open.try_get_untracked().unwrap_or(false) {
            let _ = create_open.try_set(false);
        }
    });

    Effect::new(move |_| {
        let _t = reload_tick.get();
        loading.set(true);
        spawn_local(async move {
            let res = api::list_tokens().await;
            let _ = loading.try_set(false);
            match res {
                Ok(list) => {
                    let _ = tokens.try_set(list);
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    });

    Effect::new(move |_| {
        if !matches!(state.auth.get(), AuthState::Authenticated(_)) {
            return;
        }
        if state.is_admin_untracked() {
            spawn_local(async move {
                if let Ok(list) = api::admin_list_strategies().await {
                    let _ = strategies.try_set(list.into_iter().filter(|s| s.is_enabled).collect());
                }
            });
        }
    });

    let toggle_scope = move |perm: Permission, checked: bool| {
        selected_scopes.update(|s| {
            if checked {
                s.insert(perm);
            } else {
                s.remove(perm);
            }
        });
    };

    let on_create = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let scopes = selected_scopes.get_untracked();
        if scopes.is_empty() {
            state.toast(ToastKind::Warning, pick_untracked("请至少选择一个权限作用域", "Select at least one scope"));
            return;
        }
        let req = CreateApiTokenRequest {
            name: tok_name.get_untracked().trim().to_string(),
            scopes,
            expires_in_seconds: parse_positive_u64(&tok_ttl.get_untracked()),
        };
        spawn_local(async move {
            match api::create_token(&req, &csrf).await {
                Ok(created) => {
                    let _ = create_open.try_set(false);
                    let _ = tok_name.try_set(String::new());
                    let _ = tok_ttl.try_set(String::new());
                    let _ = revealed.try_set(Some(created));
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let on_revoke = move |id: i64| {
        if !js::confirm(pick_untracked("确认吊销此 API Token？吊销后立即失效。", "Revoke this API token immediately?")) {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        spawn_local(async move {
            match api::revoke_token(id, &csrf).await {
                Ok(_) => {
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("Token 已吊销", "Token revoked"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let download_placeholder = move |target: &'static str| {
        spawn_local(async move {
            match api::get_export(target).await {
                Ok(resp) => {
                    js::download_text_file(&resp.filename, &resp.content_type, &resp.content);
                    let _ = export_preview.try_set(Some(resp));
                    state.toast(ToastKind::Success, pick_untracked("已下载占位符配置", "Placeholder config downloaded"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let mint_and_download = move |target: &'static str| {
        if !js::confirm(pick_untracked(
            "将当场签发一枚最小权限 Token (upload, read, delete) 并一次性写入下载文件，继续？",
            "Mint a fresh least-privilege token (upload, read, delete) and embed it once into the downloaded config?",
        )) {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let req = ExportRequest {
            mint_token: true,
            strategy_id: parse_i64(&export_strategy_id.get_untracked()),
            token_name: opt_nonempty(export_token_name.get_untracked()),
        };
        spawn_local(async move {
            match api::post_export(target, &req, &csrf).await {
                Ok(resp) => {
                    js::download_text_file(&resp.filename, &resp.content_type, &resp.content);
                    let _ = export_preview.try_set(Some(resp));
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("已签发最小权限 Token 并下载配置", "Minted least-privilege token & downloaded"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let fill_from_revealed = move |target: &'static str| {
        let Some(rev) = revealed.get_untracked() else {
            return;
        };
        let plaintext = rev.plaintext_token;
        spawn_local(async move {
            match api::get_export(target).await {
                Ok(resp) => {
                    // Pure in-memory substitution of `<YOUR_API_TOKEN>` with freshly minted plaintext token.
                    let filled = resp.content.replace("<YOUR_API_TOKEN>", &plaintext);
                    js::download_text_file(&resp.filename, &resp.content_type, &filled);
                    state.toast(ToastKind::Success, pick_untracked("已就地填值并下载配置", "Downloaded config filled with new token"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let base_url = move || {
        state
            .public_settings
            .get()
            .map(|s| s.public_base_url)
            .unwrap_or_else(js::origin)
    };

    view! {
        <div class="page-header">
            <div class="page-header-left">
                <div class="section-label">
                    <span class="section-num">"06"</span>
                    <span class="section-dash" />
                    <span>{move || pick("凭据与导出", "TOKENS & EXPORTS")}</span>
                </div>
                <h1 class="page-title">{move || t!(i18n, nav_tokens)}</h1>
                <p class="page-subtitle">{move || pick("API Token 生命周期管理与 ShareX / PicGo / uPic / Typora 导出中心", "API Token lifecycle and client config export center")}</p>
            </div>
            <button type="button" class="btn btn-primary btn-sm" on:click=move |_| {
                selected_scopes.set(PermissionSet::export_default());
                create_open.set(true);
            }>
                {move || pick("+ 新建 Token", "+ New token")}
            </button>
        </div>

        <div class="card mb-4">
            <div class="card-header">
                <h2 class="card-title">{move || pick("API Tokens", "API Tokens")}</h2>
            </div>
            <Show when=move || loading.get() && tokens.get().is_empty()>
                <div class="loading-center">{move || t!(i18n, loading)}</div>
            </Show>
            {move || {
                let list = tokens.get();
                if list.is_empty() && !loading.get() {
                    return view! { <div class="empty-state">{move || t!(i18n, empty)}</div> }.into_any();
                }
                view! {
                    <div class="table-wrap">
                        <table>
                            <thead>
                                <tr>
                                    <th>{move || pick("名称", "Name")}</th>
                                    <th>{move || pick("前缀", "Prefix")}</th>
                                    <th>"Scopes"</th>
                                    <th>{move || pick("最近使用", "Last used")}</th>
                                    <th>{move || pick("过期", "Expires")}</th>
                                    <th>{move || t!(i18n, status)}</th>
                                    <th>{move || t!(i18n, actions)}</th>
                                </tr>
                            </thead>
                            <tbody>
                                {list.into_iter().map(|tok| {
                                    let revoked = tok.revoked_at.is_some();
                                    let id = tok.id;
                                    let scopes_str = tok.scopes.to_scope_strings().join(", ");
                                    view! {
                                        <tr>
                                            <td>{tok.name}</td>
                                            <td class="mono">{format!("{}…", tok.token_prefix)}</td>
                                            <td class="mono">{scopes_str}</td>
                                            <td class="mono">{short_opt_time(tok.last_used_at.as_deref())}</td>
                                            <td class="mono">{short_opt_time(tok.expires_at.as_deref())}</td>
                                            <td>
                                                <span class=if revoked { "badge badge-danger" } else { "badge badge-success" }>
                                                    {if revoked { pick("已吊销", "Revoked") } else { pick("有效", "Active") }}
                                                </span>
                                            </td>
                                            <td>
                                                {(!revoked).then(|| view! {
                                                    <button type="button" class="btn btn-sm btn-danger" on:click=move |_| on_revoke(id)>
                                                        {move || t!(i18n, revoke)}
                                                    </button>
                                                })}
                                            </td>
                                        </tr>
                                    }
                                }).collect_view()}
                            </tbody>
                        </table>
                    </div>
                }.into_any()
            }}
        </div>

        <div class="card mb-4">
            <div class="card-header">
                <h2 class="card-title">{move || pick("客户端配置导出中心", "Client Export Center")}</h2>
            </div>
            <p class="hint mb-3">
                {move || pick(
                    "GET 模板仅含 <YOUR_API_TOKEN> 占位符；一键签发导出通过 POST 签发仅含 upload/read/delete 最小权限的新 Token 并一次性嵌入配置。",
                    "Placeholder downloads contain <YOUR_API_TOKEN> only; one-click mint uses POST to issue a least-privilege token (upload/read/delete) once.",
                )}
            </p>
            <div class="toolbar">
                <input
                    type="text"
                    class="input"
                    placeholder=move || pick("导出 Token 名称 (可选)", "Minted token name (optional)")
                    prop:value=move || export_token_name.get()
                    on:input=move |ev| export_token_name.set(event_target_value(&ev))
                />
                <Show when=move || !strategies.get().is_empty()>
                    <select
                        class="select"
                        prop:value=move || export_strategy_id.get()
                        on:change=move |ev| export_strategy_id.set(event_target_value(&ev))
                    >
                        <option value="">{move || pick("默认策略", "Default strategy")}</option>
                        <For
                            each=move || strategies.get()
                            key=|s| s.id
                            children=move |s| {
                                view! { <option value=s.id.to_string()>{format!("{} ({})", s.name, s.driver.as_str())}</option> }
                            }
                        />
                    </select>
                </Show>
            </div>

            <div class="grid-3 grid-rule-3">
                <div>
                    <div class="section-label">
                        <span class="section-num">"01"</span>
                        <span class="section-dash" />
                        <span>"WINDOWS"</span>
                    </div>
                    <div class="card-title mb-2">"ShareX (.sxcu)"</div>
                    <p class="hint mb-3">{move || pick("Windows 截图上传，含 DeletionURL（浏览器打开走安全确认页）", "Windows uploader with DeletionURL (safe confirm page on GET)")}</p>
                    <div class="btn-group">
                        <button type="button" class="btn btn-sm" on:click=move |_| download_placeholder("sharex")>{move || pick("占位符下载", "Placeholder")}</button>
                        <button type="button" class="btn btn-sm btn-primary" on:click=move |_| mint_and_download("sharex")>{move || pick("签发并下载", "Mint & download")}</button>
                    </div>
                </div>
                <div>
                    <div class="section-label">
                        <span class="section-num">"02"</span>
                        <span class="section-dash" />
                        <span>"CROSS-PLATFORM"</span>
                    </div>
                    <div class="card-title mb-2">"PicGo (web-uploader)"</div>
                    <p class="hint mb-3">{move || pick("跨平台图床客户端 JSON 模板", "Cross-platform JSON uploader template")}</p>
                    <div class="btn-group">
                        <button type="button" class="btn btn-sm" on:click=move |_| download_placeholder("picgo")>{move || pick("占位符下载", "Placeholder")}</button>
                        <button type="button" class="btn btn-sm btn-primary" on:click=move |_| mint_and_download("picgo")>{move || pick("签发并下载", "Mint & download")}</button>
                    </div>
                </div>
                <div>
                    <div class="section-label">
                        <span class="section-num">"03"</span>
                        <span class="section-dash" />
                        <span>"MACOS"</span>
                    </div>
                    <div class="card-title mb-2">"uPic (Custom)"</div>
                    <p class="hint mb-3">{move || pick("macOS 原生自定义图床 JSON 配置", "macOS custom host JSON configuration")}</p>
                    <div class="btn-group">
                        <button type="button" class="btn btn-sm" on:click=move |_| download_placeholder("upic")>{move || pick("占位符下载", "Placeholder")}</button>
                        <button type="button" class="btn btn-sm btn-primary" on:click=move |_| mint_and_download("upic")>{move || pick("签发并下载", "Mint & download")}</button>
                    </div>
                </div>
            </div>

            {move || export_preview.get().map(|exp| {
                let copy_content = exp.content.clone();
                view! {
                    <div class="mt-4">
                        <div class="card-header">
                            <span class="mono" style="font-size:12px;">{exp.filename}</span>
                            <button type="button" class="btn btn-sm" on:click=move |_| copy_with_toast(state, copy_content.clone(), pick_untracked("已复制配置内容", "Copied config"), pick_untracked("复制失败", "Copy failed"))>
                                {move || t!(i18n, copy)}
                            </button>
                        </div>
                        {exp.warning.map(|w| view! { <div class="alert alert-warning">{w}</div> })}
                        <pre class="code-block">{exp.content}</pre>
                    </div>
                }
            })}
        </div>

        <div class="card">
            <div class="card-header">
                <h2 class="card-title">"Typora CLI"</h2>
                <button
                    type="button"
                    class="btn btn-sm"
                    on:click=move |_| {
                        copy_with_toast(
                            state,
                            typora_cli_snippet(&base_url()),
                            pick_untracked("已复制 CLI 命令", "Copied CLI command"),
                            pick_untracked("复制失败", "Copy failed"),
                        );
                    }
                >
                    {move || t!(i18n, copy)}
                </button>
            </div>
            <pre class="code-block">{move || typora_cli_snippet(&base_url())}</pre>
            <p class="hint">{move || pick("在 Typora「图像 → 自定义命令」中填入上述命令，并将 <YOUR_API_TOKEN> 替换为新签发的 Token。", "Paste into Typora Image Uploader custom command and replace <YOUR_API_TOKEN>.")}</p>
        </div>

        // Create token modal
        <Show when=move || create_open.get()>
            <div class="overlay" on:click=move |_| create_open.set(false)>
                <div
                    class="modal"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || pick("新建 API Token", "Create API Token")
                    on:click=move |ev| ev.stop_propagation()
                >
                    <div class="modal-header">
                        <h2 class="modal-title">{move || pick("新建 API Token", "Create API Token")}</h2>
                        <button type="button" class="btn btn-sm btn-ghost" on:click=move |_| create_open.set(false)>"×"</button>
                    </div>
                    <form on:submit=on_create>
                        <div class="field">
                            <label>{move || pick("名称", "Name")}</label>
                            <input type="text" class="input" required=true maxlength="100" prop:value=move || tok_name.get() on:input=move |ev| tok_name.set(event_target_value(&ev)) />
                        </div>
                        <div class="field">
                            <label>{move || pick("权限作用域", "Scopes")}</label>
                            <div class="scopes-wrap">
                                {Permission::ALL
                                    .into_iter()
                                    .filter(|p| *p != Permission::Admin || state.is_admin())
                                    .map(|perm| {
                                        view! {
                                            <label class="checkbox-row">
                                                <input
                                                    type="checkbox"
                                                    prop:checked=move || selected_scopes.get().contains(perm)
                                                    on:change=move |ev| toggle_scope(perm, event_target_checked(&ev))
                                                />
                                                <span class="mono">{perm.as_str()}</span>
                                            </label>
                                        }
                                    })
                                    .collect_view()}
                            </div>
                        </div>
                        <div class="field">
                            <label>{move || pick("有效期 (秒, 留空永久)", "TTL seconds (optional)")}</label>
                            <input type="number" class="input" min="1" prop:value=move || tok_ttl.get() on:input=move |ev| tok_ttl.set(event_target_value(&ev)) />
                        </div>
                        <div class="modal-footer">
                            <button type="button" class="btn" on:click=move |_| create_open.set(false)>{move || t!(i18n, cancel)}</button>
                            <button type="submit" class="btn btn-primary">{move || t!(i18n, create)}</button>
                        </div>
                    </form>
                </div>
            </div>
        </Show>

        // One-time revealed plaintext token modal
        <Show when=move || revealed.get().is_some()>
            <div class="overlay">
                <div
                    class="modal modal-lg"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || pick("请立即保存你的新 API Token", "Save your new API Token now")
                >
                    <div class="modal-header">
                        <h2 class="modal-title">{move || pick("请立即保存你的新 API Token", "Save your new API Token now")}</h2>
                    </div>
                    {move || revealed.get().map(|rev| {
                        let plain = rev.plaintext_token.clone();
                        let plain_copy = plain.clone();
                        let typora_cmd = typora_cli_snippet(&base_url()).replace("<YOUR_API_TOKEN>", &plain);
                        view! {
                            <div>
                                <div class="alert alert-warning">
                                    {move || pick("出于安全原因，此明文 Token 仅展示一次，关闭窗口后将无法再次查看。", "For security, this plaintext token is shown exactly once and cannot be retrieved again.")}
                                </div>
                                <div class="copy-row">
                                    <span class="copy-row-label">"Token"</span>
                                    <input type="text" class="input mono" readonly=true prop:value=plain />
                                    <button type="button" class="btn btn-primary btn-sm" on:click=move |_| copy_with_toast(state, plain_copy.clone(), pick_untracked("已复制 Token", "Copied token"), pick_untracked("复制失败", "Copy failed"))>
                                        {move || t!(i18n, copy)}
                                    </button>
                                </div>

                                <div class="hint mb-2 mt-3">{move || pick("就地填入内存并立即下载客户端配置（不额外签发新 Token）：", "Fill this token in memory and download client config (no extra token minted):")}</div>
                                <div class="btn-group mb-3">
                                    <button type="button" class="btn btn-sm" on:click=move |_| fill_from_revealed("sharex")>"ShareX .sxcu"</button>
                                    <button type="button" class="btn btn-sm" on:click=move |_| fill_from_revealed("picgo")>"PicGo JSON"</button>
                                    <button type="button" class="btn btn-sm" on:click=move |_| fill_from_revealed("upic")>"uPic JSON"</button>
                                    <button type="button" class="btn btn-sm" on:click=move |_| copy_with_toast(state, typora_cmd.clone(), pick_untracked("已复制 Typora 命令", "Copied Typora CLI"), pick_untracked("复制失败", "Copy failed"))>
                                        {move || pick("复制 Typora 命令", "Copy Typora CLI")}
                                    </button>
                                </div>
                                <div class="hint mono">{format!("{} · {}", rev.token.name, short_time(&rev.token.created_at))}</div>
                            </div>
                        }
                    })}
                    <div class="modal-footer">
                        <button type="button" class="btn btn-primary" on:click=move |_| revealed.set(None)>
                            {move || pick("我已安全保存，关闭", "I have saved it, close")}
                        </button>
                    </div>
                </div>
            </div>
        </Show>
    }
}
