//! `/api-docs` — Public API documentation, zero-login client export center
//! (`ShareX` / `PicGo` / `uPic` placeholders), `curl` & `Typora CLI` examples,
//! and RFC 9457 error code quick reference.

use leptos::prelude::*;
use leptos::task::spawn_local;
use xlmage_shared::ExportResponse;

use crate::api;
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::js;
use crate::state::{ToastKind, use_app_state};
use crate::util::{copy_with_toast, typora_cli_snippet};

const ERROR_CODES: &[(&str, &str, &str, &str)] = &[
    ("400", "invalid_request", "请求参数或字段校验失败", "Invalid query, header, or body"),
    ("400", "invalid_strategy", "存储策略配置无效", "Invalid storage strategy configuration"),
    ("401", "unauthorized", "未登录或 Token 无效/已吊销", "Missing or invalid credentials / token"),
    ("403", "forbidden", "权限不足或功能开关已关闭", "Insufficient permission or feature disabled"),
    ("403", "guest_upload_disabled", "游客上传当前已关闭", "Guest upload is disabled"),
    ("403", "csrf_invalid", "CSRF Token 缺失或不匹配", "Missing or invalid X-CSRF-Token"),
    ("404", "not_found", "资源或删除凭证不存在", "Resource or deletion token not found"),
    ("409", "conflict", "资源冲突（如用户名或邮箱已存在）", "Resource conflict (duplicate user/email)"),
    ("410", "expired", "图片或分享链接已过期", "Image or share link expired"),
    ("413", "file_too_large", "文件体积超出限额", "Payload exceeds configured size limit"),
    ("415", "mime_not_allowed", "MIME 类型不在允许列表中", "MIME type disallowed by policy"),
    ("422", "invalid_image", "图片内容损坏或格式不合法", "Malformed or unsupported image content"),
    ("422", "image_limit_exceeded", "图片像素尺寸或帧数超限", "Image dimensions or frame limit exceeded"),
    ("403", "ssrf_blocked", "目标地址被 SSRF 防护拦截", "Remote target blocked by SSRF guard"),
    ("429", "rate_limited", "请求过于频繁，请稍后重试", "Rate limit exceeded"),
    ("500", "internal_error", "服务端内部错误（附 trace_id）", "Internal server error (check trace_id)"),
    ("502", "storage_error", "后端存储驱动读写失败", "Storage backend I/O error"),
    ("503", "service_unavailable", "服务暂不可用", "Service temporarily unavailable"),
];

#[component]
pub fn ApiDocsPage() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let preview = RwSignal::new(Option::<ExportResponse>::None);
    let loading_target = RwSignal::new(Option::<&'static str>::None);

    let base_url = move || {
        state
            .public_settings
            .get()
            .map(|s| s.public_base_url)
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(js::origin)
    };
    let openapi_on = move || {
        state
            .public_settings
            .get()
            .is_some_and(|s| s.openapi_enabled)
    };

    let curl_snippet = move || {
        let base = base_url().trim_end_matches('/').to_string();
        format!(
            "curl -X POST \"{base}/api/v1/upload\" \\\n  -H \"Authorization: Bearer <YOUR_API_TOKEN>\" \\\n  -F \"file=@./photo.png\" \\\n  -F \"expires_in_seconds=86400\""
        )
    };

    let fetch_export = move |target: &'static str, download: bool| {
        loading_target.set(Some(target));
        spawn_local(async move {
            let res = api::get_public_export(target).await;
            let _ = loading_target.try_set(None);
            match res {
                Ok(exp) => {
                    if download {
                        js::download_text_file(&exp.filename, &exp.content_type, &exp.content);
                        state.toast(
                            ToastKind::Success,
                            pick_untracked("已下载占位符配置", "Placeholder config downloaded"),
                        );
                    }
                    let _ = preview.try_set(Some(exp));
                }
                Err(err) => state.toast(ToastKind::Error, err.display_message()),
            }
        });
    };

    view! {
        <div class="public-page">
            <div class="page-header">
                <div class="page-header-left">
                    <div class="section-label">
                        <span class="section-num">"04"</span>
                        <span class="section-dash" />
                        <span>{move || pick("接口与导出", "API & EXPORTS")}</span>
                    </div>
                    <h1 class="page-title">{move || pick("公开接口与客户端配置", "API & Client Exports")}</h1>
                    <p class="page-subtitle">
                        {move || pick(
                            "免登录获取 ShareX / PicGo / uPic 占位符模板、curl 示例、Typora CLI 与 RFC 9457 错误码参考。",
                            "Download placeholder configs for ShareX / PicGo / uPic, curl & Typora CLI snippets, and RFC 9457 error reference.",
                        )}
                    </p>
                </div>
                <Show when=openapi_on>
                    <a
                        href="/api/v1/openapi.json"
                        target="_blank"
                        rel="noopener noreferrer"
                        class="btn btn-sm btn-primary"
                    >
                        {move || pick("打开 OpenAPI JSON ↗", "OpenAPI JSON ↗")}
                    </a>
                </Show>
            </div>

            // 1. curl Upload Example (inverted black block)
            <section class="card">
                <div class="card-header">
                    <div>
                        <div class="section-label" style="margin-bottom: 4px;">
                            <span class="section-num">"01"</span>
                            <span class="section-dash" />
                            <span>"CURL"</span>
                        </div>
                        <h2 class="card-title">{move || pick("HTTP 上传示例", "Upload via curl")}</h2>
                    </div>
                    <button
                        type="button"
                        class="btn btn-sm"
                        on:click=move |_| {
                            copy_with_toast(
                                state,
                                curl_snippet(),
                                pick_untracked("已复制 curl 命令", "Copied curl command"),
                                pick_untracked("复制失败", "Copy failed"),
                            );
                        }
                    >
                        {move || t!(i18n, copy)}
                    </button>
                </div>
                <pre class="code-block-inverted">{curl_snippet}</pre>
                <p class="hint mt-2">
                    {move || pick(
                        "游客上传开启时可省略 Authorization 头；匿名上传强制公开且支持 expires_in_seconds。",
                        "Omit Authorization when guest upload is enabled; anonymous uploads are always public and support expires_in_seconds.",
                    )}
                </p>
            </section>

            // 2. Zero-Login Placeholder Exports
            <section class="card">
                <div class="card-header">
                    <div>
                        <div class="section-label" style="margin-bottom: 4px;">
                            <span class="section-num">"02"</span>
                            <span class="section-dash" />
                            <span>{move || pick("零插件配置导出", "EXPORTS")}</span>
                        </div>
                        <h2 class="card-title">{move || pick("免登录占位符模板下载", "Placeholder Client Configs")}</h2>
                    </div>
                </div>
                <p class="hint mb-3">
                    {move || pick(
                        "以下模板来自 GET /api/v1/public/exports/{target}，仅含 <YOUR_API_TOKEN> 占位符；登录后可在控制台「Token 与导出」签发并自动嵌入。",
                        "Fetched from GET /api/v1/public/exports/{target} with <YOUR_API_TOKEN> placeholder only. Sign in to mint least-privilege tokens in the console.",
                    )}
                </p>
                <div class="grid-3 grid-rule-3">
                    <div>
                        <div class="card-title mb-2">"ShareX (.sxcu)"</div>
                        <p class="hint mb-3">{move || pick("Windows 截图上传，附带安全确认式 DeletionURL。", "Windows uploader with safe confirmation DeletionURL.")}</p>
                        <div class="btn-group">
                            <button
                                type="button"
                                class="btn btn-sm btn-primary"
                                disabled=move || loading_target.get() == Some("sharex")
                                on:click=move |_| fetch_export("sharex", true)
                            >
                                {move || t!(i18n, download)}
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm"
                                disabled=move || loading_target.get() == Some("sharex")
                                on:click=move |_| fetch_export("sharex", false)
                            >
                                {move || pick("预览", "Preview")}
                            </button>
                        </div>
                    </div>
                    <div>
                        <div class="card-title mb-2">"PicGo"</div>
                        <p class="hint mb-3">{move || pick("跨平台 web-uploader JSON 模板。", "Cross-platform web-uploader JSON template.")}</p>
                        <div class="btn-group">
                            <button
                                type="button"
                                class="btn btn-sm btn-primary"
                                disabled=move || loading_target.get() == Some("picgo")
                                on:click=move |_| fetch_export("picgo", true)
                            >
                                {move || t!(i18n, download)}
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm"
                                disabled=move || loading_target.get() == Some("picgo")
                                on:click=move |_| fetch_export("picgo", false)
                            >
                                {move || pick("预览", "Preview")}
                            </button>
                        </div>
                    </div>
                    <div>
                        <div class="card-title mb-2">"uPic"</div>
                        <p class="hint mb-3">{move || pick("macOS 原生自定义图床 JSON。", "macOS native custom host JSON.")}</p>
                        <div class="btn-group">
                            <button
                                type="button"
                                class="btn btn-sm btn-primary"
                                disabled=move || loading_target.get() == Some("upic")
                                on:click=move |_| fetch_export("upic", true)
                            >
                                {move || t!(i18n, download)}
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm"
                                disabled=move || loading_target.get() == Some("upic")
                                on:click=move |_| fetch_export("upic", false)
                            >
                                {move || pick("预览", "Preview")}
                            </button>
                        </div>
                    </div>
                </div>

                {move || preview.get().map(|exp| {
                    let content_copy = exp.content.clone();
                    view! {
                        <div class="mt-4">
                            <div class="card-header">
                                <span class="mono">{exp.filename}</span>
                                <button
                                    type="button"
                                    class="btn btn-sm"
                                    on:click=move |_| {
                                        copy_with_toast(
                                            state,
                                            content_copy.clone(),
                                            pick_untracked("已复制配置内容", "Copied config"),
                                            pick_untracked("复制失败", "Copy failed"),
                                        );
                                    }
                                >
                                    {move || t!(i18n, copy)}
                                </button>
                            </div>
                            <pre class="code-block">{exp.content}</pre>
                        </div>
                    }
                })}
            </section>

            // 3. Typora CLI
            <section class="card">
                <div class="card-header">
                    <div>
                        <div class="section-label" style="margin-bottom: 4px;">
                            <span class="section-num">"03"</span>
                            <span class="section-dash" />
                            <span>"CLI"</span>
                        </div>
                        <h2 class="card-title">"Typora CLI"</h2>
                    </div>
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
                <pre class="code-block-inverted">{move || typora_cli_snippet(&base_url())}</pre>
                <p class="hint mt-2">
                    {move || pick(
                        "在 Typora「图像 → 自定义命令」中填入上述命令，并将 <YOUR_API_TOKEN> 替换为有效 Token。",
                        "Configure under Typora Image Uploader custom command and replace <YOUR_API_TOKEN>.",
                    )}
                </p>
            </section>

            // 4. Core Public Endpoints
            <section class="card">
                <div class="section-label">
                    <span class="section-num">"04"</span>
                    <span class="section-dash" />
                    <span>{move || pick("核心端点", "ENDPOINTS")}</span>
                </div>
                <div class="table-wrap">
                    <table>
                        <thead>
                            <tr>
                                <th>"Method"</th>
                                <th>"Path"</th>
                                <th>{move || pick("说明", "Description")}</th>
                            </tr>
                        </thead>
                        <tbody>
                            <tr>
                                <td><span class="badge badge-primary">"POST"</span></td>
                                <td class="mono">"/api/v1/upload"</td>
                                <td>{move || pick("multipart 图片上传（字段 file / expires_in_seconds）", "Multipart upload (file / expires_in_seconds)")}</td>
                            </tr>
                            <tr>
                                <td><span class="badge">"GET"</span></td>
                                <td class="mono">"/api/v1/public/images"</td>
                                <td>{move || pick("公共图库分页、搜索、格式筛选与排序", "Public gallery search, filter, sort, pagination")}</td>
                            </tr>
                            <tr>
                                <td><span class="badge badge-danger">"DELETE"</span></td>
                                <td class="mono">"/api/v1/images/by-token/{token}"</td>
                                <td>{move || pick("使用上传返回的 delete_hash 删除图片", "Delete image via upload deletion token")}</td>
                            </tr>
                            <tr>
                                <td><span class="badge">"GET"</span></td>
                                <td class="mono">"/api/v1/public/exports/{target}"</td>
                                <td>{move || pick("免登录占位符配置导出（sharex / picgo / upic）", "Placeholder client export (sharex / picgo / upic)")}</td>
                            </tr>
                            <tr>
                                <td><span class="badge">"GET"</span></td>
                                <td class="mono">"/api/v1/settings/public"</td>
                                <td>{move || pick("站点能力与游客配额公开参数", "Public capabilities and guest limits")}</td>
                            </tr>
                            <tr>
                                <td><span class="badge badge-primary">"POST"</span></td>
                                <td class="mono">"/api/v1/auth/register"</td>
                                <td>{move || pick("开放注册（受 allow_registration 开关控制）", "Self-registration when allow_registration is on")}</td>
                            </tr>
                        </tbody>
                    </table>
                </div>
            </section>

            // 5. RFC 9457 Error Reference
            <section class="card">
                <div class="section-label">
                    <span class="section-num">"05"</span>
                    <span class="section-dash" />
                    <span>{move || pick("错误码速查", "RFC 9457 ERRORS")}</span>
                </div>
                <Show when=move || !openapi_on()>
                    <div class="alert alert-warning mb-3">
                        {move || pick("OpenAPI JSON 端点 (/api/v1/openapi.json) 当前已由管理员关闭。", "OpenAPI JSON endpoint (/api/v1/openapi.json) is currently disabled by administrator.")}
                    </div>
                </Show>
                <div class="table-wrap">
                    <table>
                        <thead>
                            <tr>
                                <th>"HTTP"</th>
                                <th>"code"</th>
                                <th>{move || pick("说明", "Meaning")}</th>
                            </tr>
                        </thead>
                        <tbody>
                            {ERROR_CODES.iter().map(|(status, code, zh, en)| {
                                view! {
                                    <tr>
                                        <td class="mono">{*status}</td>
                                        <td class="mono">{*code}</td>
                                        <td>{move || pick(zh, en)}</td>
                                    </tr>
                                }
                            }).collect_view()}
                        </tbody>
                    </table>
                </div>
            </section>
        </div>
    }
}
