//! `/` — Dynamic Swiss poster home page with live interactive upload workbench,
//! featured public gallery preview + lightbox, and zero-plugin client ecosystem strip.

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;
use xlmage_shared::{ImageSort, PublicImageDto};

use crate::api::{self, PublicImageListParams};
use crate::components::{LightboxItem, LightboxModal};
use crate::i18n::{pick, use_i18n};
use crate::routes;
use crate::state::{AuthState, use_app_state};
use crate::upload_engine::UploadWorkbench;
use crate::util::{format_allowed_mimes, format_bytes, format_dimensions, mime_short_label};

#[component]
pub fn PublicHomePage() -> impl IntoView {
    let state = use_app_state();
    let _i18n = use_i18n();

    let featured = RwSignal::new(Vec::<PublicImageDto>::new());
    let featured_loading = RwSignal::new(false);
    let gallery_tick = RwSignal::new(0u32);
    let lightbox_idx = RwSignal::new(Option::<usize>::None);

    let site_name = move || {
        state
            .public_settings
            .get()
            .map(|s| s.site_name)
            .unwrap_or_else(|| "xlmage".to_string())
    };
    let site_desc = move || {
        state
            .public_settings
            .get()
            .and_then(|s| s.site_description)
            .filter(|s| !s.trim().is_empty())
    };
    let gallery_enabled = move || {
        state
            .public_settings
            .get()
            .is_none_or(|s| s.allow_public_gallery)
    };
    let reg_enabled = move || {
        state
            .public_settings
            .get()
            .is_some_and(|s| s.allow_registration)
    };
    let guest_enabled = move || {
        state
            .public_settings
            .get()
            .is_some_and(|s| s.guest_upload_enabled)
    };
    let can_upload = move || {
        matches!(state.auth.get(), AuthState::Authenticated(_)) || guest_enabled()
    };

    // Load featured 8 public images whenever gallery is enabled or a new upload completes.
    Effect::new(move |_| {
        let _tick = gallery_tick.get();
        let Some(settings) = state.public_settings.get() else {
            return;
        };
        if !settings.allow_public_gallery {
            featured.set(Vec::new());
            return;
        }
        featured_loading.set(true);
        spawn_local(async move {
            let params = PublicImageListParams {
                page: 1,
                page_size: 8,
                sort: ImageSort::Newest,
                ..Default::default()
            };
            let res = api::list_public_images(&params).await;
            let _ = featured_loading.try_set(false);
            if let Ok(page) = res {
                let _ = featured.try_set(page.items);
            }
        });
    });

    let lightbox_items = Signal::derive(move || {
        featured
            .get()
            .into_iter()
            .map(LightboxItem::from)
            .collect::<Vec<_>>()
    });

    let on_uploaded = Callback::new(move |()| {
        let _ = gallery_tick.try_update(|v| *v = v.wrapping_add(1));
    });

    view! {
        // Above-the-fold Swiss Poster Hero + Immediate Upload Workbench
        <section class="public-hero">
            <div class="public-hero-poster">
                <div>
                    <div class="public-hero-top">
                        <div class="section-label" style="margin-bottom: 0;">
                            <span class="section-num-ink">"00"</span>
                            <span class="section-dash" />
                            <span>{move || pick("自托管图床", "IMAGE HOSTING")}</span>
                        </div>
                        // Minimal geometric Swiss emblem (inline SVG, pure ink, zero gradient)
                        <svg
                            class="hero-emblem"
                            width="56"
                            height="56"
                            viewBox="0 0 56 56"
                            fill="none"
                            aria-hidden="true"
                        >
                            <rect x="0" y="0" width="56" height="56" stroke="#000000" stroke-width="3" />
                            <rect x="6" y="6" width="18" height="18" fill="#000000" />
                            <line x1="28" y1="6" x2="50" y2="6" stroke="#000000" stroke-width="3" />
                            <line x1="28" y1="15" x2="50" y2="15" stroke="#000000" stroke-width="3" />
                            <line x1="6" y1="32" x2="50" y2="32" stroke="#000000" stroke-width="2" />
                            <rect x="34" y="38" width="16" height="12" fill="#ff0000" />
                            <line x1="6" y1="44" x2="28" y2="44" stroke="#000000" stroke-width="3" />
                        </svg>
                    </div>

                    <h1 class="public-hero-title">{site_name}</h1>
                    <p class="public-hero-desc">
                        {move || site_desc().unwrap_or_else(|| {
                            pick(
                                "拖拽、粘贴即传即用。直链、Markdown、HTML 与删除凭证当场生成。",
                                "Drop or paste images right here. Instant direct URLs, Markdown, HTML, and deletion tokens.",
                            ).to_string()
                        })}
                    </p>
                </div>

                <div class="public-hero-status">
                    <div class="status-strip">
                        <span class="status-chip">
                            {move || pick("游客上传", "Guest upload")}
                            " "
                            <strong>{move || if guest_enabled() { "ON" } else { "OFF" }}</strong>
                        </span>
                        <span class="status-chip">
                            {move || pick("公共广场", "Explore")}
                            " "
                            <strong>{move || if gallery_enabled() { "ON" } else { "OFF" }}</strong>
                        </span>
                        <span class="status-chip">
                            {move || pick("开放注册", "Register")}
                            " "
                            <strong>{move || if reg_enabled() { "ON" } else { "OFF" }}</strong>
                        </span>
                    </div>
                </div>
            </div>

            <div class="public-hero-workbench">
                <div class="workbench-header">
                    <div class="section-label" style="margin-bottom: 0;">
                        <span class="section-num">"01"</span>
                        <span class="section-dash" />
                        <span>{move || pick("即时上传工作台", "INSTANT UPLOADER")}</span>
                    </div>
                    <A href=routes::PUBLIC_HISTORY attr:class="btn-inline">
                        {move || pick("本地历史 →", "History →")}
                    </A>
                </div>

                {move || {
                    if state.public_settings.get().is_none() && matches!(state.auth.get(), AuthState::Loading) {
                        return view! {
                            <div class="loading-center">{move || pick("正在加载站点配置…", "Loading site capabilities…")}</div>
                        }.into_any();
                    }
                    if can_upload() {
                        return view! {
                            <div>
                                <div class="limits-bar">
                                    {move || match state.auth.get() {
                                        AuthState::Authenticated(me) => {
                                            let max_bytes = format_bytes(me.group.max_file_bytes.max(0) as u64);
                                            let mimes = format_allowed_mimes(&me.group.allowed_mimes);
                                            view! {
                                                <div class="limits-row">
                                                    <span class="badge badge-primary">{me.user.username}</span>
                                                    <span class="mono">{format!("MAX {max_bytes}")}</span>
                                                    <span class="limits-mimes mono">{mimes.join(" · ")}</span>
                                                </div>
                                            }.into_any()
                                        }
                                        _ => {
                                            let settings = state.public_settings.get();
                                            let max_bytes = settings
                                                .as_ref()
                                                .map(|s| format_bytes(s.guest_max_file_bytes))
                                                .unwrap_or_else(|| "—".to_string());
                                            let mimes = settings
                                                .as_ref()
                                                .map(|s| format_allowed_mimes(&s.guest_allowed_mimes))
                                                .unwrap_or_default();
                                            view! {
                                                <div class="limits-row">
                                                    <span class="badge">{move || pick("游客模式", "GUEST")}</span>
                                                    <span class="mono">{format!("MAX {max_bytes}")}</span>
                                                    <span class="limits-mimes mono">{mimes.join(" · ")}</span>
                                                </div>
                                            }.into_any()
                                        }
                                    }}
                                </div>
                                <UploadWorkbench
                                    allow_auth_options=true
                                    record_history=true
                                    compact=true
                                    on_uploaded=on_uploaded
                                />
                            </div>
                        }.into_any();
                    }
                    view! {
                        <div class="closed-upload-panel">
                            <span class="badge badge-danger">"CLOSED"</span>
                            <h2 class="closed-upload-title">
                                {move || pick("游客上传已关闭", "Guest uploads are currently closed")}
                            </h2>
                            <p class="page-subtitle" style="max-width: 520px;">
                                {move || pick(
                                    "当前站点仅限已登录用户上传图片。请登录账号开始上传，或浏览公共广场与本地上传历史。",
                                    "Uploads are restricted to signed-in users on this instance. Sign in to upload, or browse the gallery and local history.",
                                )}
                            </p>
                            <div class="btn-group mt-4">
                                <A href=routes::PUBLIC_LOGIN attr:class="btn btn-primary">
                                    {move || pick("登录上传", "Sign in to upload")}
                                </A>
                                <Show when=reg_enabled>
                                    <A href=routes::PUBLIC_REGISTER attr:class="btn">
                                        {move || pick("注册账号", "Create account")}
                                    </A>
                                </Show>
                                <Show when=gallery_enabled>
                                    <A href=routes::PUBLIC_EXPLORE attr:class="btn">
                                        {move || pick("浏览公共广场", "Browse gallery")}
                                    </A>
                                </Show>
                            </div>
                        </div>
                    }.into_any()
                }}
            </div>
        </section>

        // Section 02: Featured Public Gallery Preview
        <Show when=gallery_enabled>
            <section class="public-section">
                <div class="public-section-header">
                    <div>
                        <div class="section-label">
                            <span class="section-num">"02"</span>
                            <span class="section-dash" />
                            <span>{move || pick("公共精选", "FEATURED GALLERY")}</span>
                        </div>
                        <h2 class="public-section-title">
                            {move || pick("最新公开上传", "Latest public images")}
                        </h2>
                    </div>
                    <A href=routes::PUBLIC_EXPLORE attr:class="btn-inline">
                        {move || pick("进入公共广场 →", "View all in Explore →")}
                    </A>
                </div>

                <Show
                    when=move || !(featured_loading.get() && featured.get().is_empty())
                    fallback=move || view! {
                        <div class="loading-center">{move || pick("加载精选图片…", "Loading gallery…")}</div>
                    }
                >
                    {move || {
                        let list = featured.get();
                        if list.is_empty() {
                            return view! {
                                <div class="empty-grid-placeholder">
                                    <div class="empty-state" style="grid-column: 1 / -1;">
                                        {move || pick(
                                            "暂无公开图片。使用上方工作台上传首张图片后将在此处实时展示。",
                                            "No public images yet. Upload your first image above to see it featured here.",
                                        )}
                                    </div>
                                    <div class="ghost-cell" />
                                    <div class="ghost-cell" />
                                    <div class="ghost-cell" />
                                    <div class="ghost-cell" />
                                </div>
                            }.into_any();
                        }
                        view! {
                            <div class="featured-grid">
                                {list.into_iter().enumerate().map(|(idx, img)| {
                                    let thumb = img.thumbnail_url.clone();
                                    let fname = img.filename.clone();
                                    let mime_lbl = mime_short_label(&img.mime);
                                    let is_anim = img.is_animated;
                                    view! {
                                        <button
                                            type="button"
                                            class="image-card image-card-btn"
                                            on:click=move |_| lightbox_idx.set(Some(idx))
                                        >
                                            <div class="image-card-badges">
                                                <span class="badge badge-primary">{mime_lbl}</span>
                                                {is_anim.then(|| view! { <span class="badge badge-warning">"ANIM"</span> })}
                                            </div>
                                            <img
                                                src=thumb
                                                alt=fname.clone()
                                                loading="lazy"
                                                class="image-card-thumb"
                                            />
                                            <div class="image-card-body">
                                                <div class="image-card-title">{fname}</div>
                                                <div class="image-card-meta">
                                                    <span>{format_dimensions(img.width, img.height)}</span>
                                                    <span>{format_bytes(img.size)}</span>
                                                </div>
                                            </div>
                                        </button>
                                    }
                                }).collect_view()}
                            </div>
                        }.into_any()
                    }}
                </Show>
            </section>
        </Show>

        // Section 03: Zero-Plugin Ecosystem Strip
        <section class="public-section">
            <div class="public-section-header">
                <div>
                    <div class="section-label">
                        <span class="section-num">"03"</span>
                        <span class="section-dash" />
                        <span>{move || pick("客户端生态", "ZERO-PLUGIN ECOSYSTEM")}</span>
                    </div>
                    <h2 class="public-section-title">
                        {move || pick("免插件直连主流工具", "Direct integrations")}
                    </h2>
                </div>
                <A href=routes::PUBLIC_API_DOCS attr:class="btn-inline">
                    {move || pick("配置导出与接口 →", "Open API docs →")}
                </A>
            </div>

            <div class="eco-strip">
                <A href=routes::PUBLIC_API_DOCS attr:class="eco-item">
                    <span class="struct-row-num">"01"</span>
                    <div class="eco-name">"ShareX"</div>
                    <div class="eco-desc">{move || pick("Windows .sxcu 一键导出", "Windows .sxcu config export")}</div>
                </A>
                <A href=routes::PUBLIC_API_DOCS attr:class="eco-item">
                    <span class="struct-row-num">"02"</span>
                    <div class="eco-name">"PicGo"</div>
                    <div class="eco-desc">{move || pick("跨平台 web-uploader 模板", "Cross-platform JSON uploader")}</div>
                </A>
                <A href=routes::PUBLIC_API_DOCS attr:class="eco-item">
                    <span class="struct-row-num">"03"</span>
                    <div class="eco-name">"uPic"</div>
                    <div class="eco-desc">{move || pick("macOS 原生自定义图床", "macOS native custom host")}</div>
                </A>
                <A href=routes::PUBLIC_API_DOCS attr:class="eco-item">
                    <span class="struct-row-num">"04"</span>
                    <div class="eco-name">"Typora CLI"</div>
                    <div class="eco-desc">{move || pick("命令行直传与 Markdown 回填", "CLI upload & Markdown return")}</div>
                </A>
            </div>
        </section>

        <LightboxModal items=lightbox_items active_index=lightbox_idx />
    }
}
