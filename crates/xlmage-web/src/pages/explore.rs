//! `/explore` — Public image gallery with live search, format filters, sorting,
//! pagination, and centered Swiss lightbox modal.

use std::str::FromStr;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;
use xlmage_shared::{ImageSort, PageResponse, PublicImageDto};

use crate::api::{self, PublicImageListParams};
use crate::components::{LightboxItem, LightboxModal};
use crate::i18n::{pick, t, use_i18n};
use crate::routes;
use crate::state::use_app_state;
use crate::util::{format_bytes, format_dimensions, mime_short_label, opt_nonempty};

const FORMAT_FILTERS: &[(&str, &str, &str)] = &[
    ("", "全部格式", "All"),
    ("png", "PNG", "PNG"),
    ("jpeg", "JPEG", "JPEG"),
    ("webp", "WebP", "WebP"),
    ("gif", "GIF", "GIF"),
    ("avif", "AVIF", "AVIF"),
    ("animated", "动图", "Animated"),
];

#[component]
pub fn ExplorePage() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let page_num = RwSignal::new(1u32);
    let keyword = RwSignal::new(String::new());
    let applied_q = RwSignal::new(String::new());
    let mime_filter = RwSignal::new(String::new());
    let sort_mode = RwSignal::new(ImageSort::Newest);
    let data = RwSignal::new(Option::<PageResponse<PublicImageDto>>::None);
    let loading = RwSignal::new(false);
    let disabled_error = RwSignal::new(false);
    let error_msg = RwSignal::new(Option::<String>::None);
    let reload_tick = RwSignal::new(0u32);
    let lightbox_idx = RwSignal::new(Option::<usize>::None);

    let gallery_allowed = move || {
        state
            .public_settings
            .get()
            .is_none_or(|s| s.allow_public_gallery)
            && !disabled_error.get()
    };

    Effect::new(move |_| {
        let _tick = reload_tick.get();
        if let Some(settings) = state.public_settings.get()
            && !settings.allow_public_gallery
        {
            data.set(None);
            return;
        }
        let params = PublicImageListParams {
            page: page_num.get(),
            page_size: 24,
            q: opt_nonempty(applied_q.get()),
            mime: opt_nonempty(mime_filter.get()),
            sort: sort_mode.get(),
        };
        loading.set(true);
        error_msg.set(None);
        spawn_local(async move {
            let res = api::list_public_images(&params).await;
            let _ = loading.try_set(false);
            match res {
                Ok(page) => {
                    let _ = disabled_error.try_set(false);
                    let _ = data.try_set(Some(page));
                }
                Err(err) if err.status == 403 => {
                    let _ = disabled_error.try_set(true);
                    let _ = data.try_set(None);
                }
                Err(err) => {
                    let _ = error_msg.try_set(Some(err.display_message()));
                }
            }
        });
    });

    let lightbox_items = Signal::derive(move || {
        data.get()
            .map(|p| p.items.into_iter().map(LightboxItem::from).collect())
            .unwrap_or_default()
    });

    let on_search = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        page_num.set(1);
        applied_q.set(keyword.get_untracked());
    };

    view! {
        <div class="public-page">
            <div class="page-header">
                <div class="page-header-left">
                    <div class="section-label">
                        <span class="section-num">"02"</span>
                        <span class="section-dash" />
                        <span>{move || pick("公共广场", "EXPLORE")}</span>
                    </div>
                    <h1 class="page-title">{move || pick("公共图库", "Public Gallery")}</h1>
                    <p class="page-subtitle">
                        {move || data.get()
                            .map(|p| format!("{} {}", p.total, pick("张公开图片", "public images")))
                            .unwrap_or_else(|| pick("浏览所有未过期的公开图片，点击预览与复制外链。", "Browse unexpired public images. Click any thumbnail for preview and links.").to_string())}
                    </p>
                </div>
                <div class="btn-group">
                    <A href=routes::PUBLIC_HOME attr:class="btn btn-sm btn-primary">
                        {move || pick("上传图片", "Upload")}
                    </A>
                    <button
                        type="button"
                        class="btn btn-sm"
                        on:click=move |_| reload_tick.update(|v| *v = v.wrapping_add(1))
                    >
                        {move || t!(i18n, refresh)}
                    </button>
                </div>
            </div>

            <Show
                when=gallery_allowed
                fallback=move || view! {
                    <div class="empty-state">
                        <div class="badge mb-2">"DISABLED"</div>
                        <div class="card-title mb-2">
                            {move || pick("公共广场已关闭", "Public gallery is disabled")}
                        </div>
                        <p class="hint mb-3">
                            {move || pick("管理员当前已关闭公共图片浏览功能。", "The administrator has currently disabled public gallery browsing.")}
                        </p>
                        <div class="btn-group">
                            <A href=routes::PUBLIC_HOME attr:class="btn btn-sm btn-primary">
                                {move || pick("返回上传首页", "Back to home")}
                            </A>
                            <A href=routes::PUBLIC_LOGIN attr:class="btn btn-sm">
                                {move || pick("登录控制台", "Sign in")}
                            </A>
                        </div>
                    </div>
                }
            >
                <form class="toolbar" on:submit=on_search>
                    <input
                        type="text"
                        class="input"
                        style="min-width: 220px;"
                        placeholder=move || pick("按文件名搜索…", "Search filename…")
                        prop:value=move || keyword.get()
                        on:input=move |ev| keyword.set(event_target_value(&ev))
                    />
                    <select
                        class="select"
                        aria-label=move || pick("格式筛选", "Format filter")
                        prop:value=move || mime_filter.get()
                        on:change=move |ev| {
                            mime_filter.set(event_target_value(&ev));
                            page_num.set(1);
                        }
                    >
                        {FORMAT_FILTERS.iter().map(|(val, zh, en)| {
                            view! { <option value=*val>{move || pick(zh, en)}</option> }
                        }).collect_view()}
                    </select>
                    <select
                        class="select"
                        aria-label=move || pick("排序方式", "Sort order")
                        prop:value=move || sort_mode.get().as_str()
                        on:change=move |ev| {
                            let val = event_target_value(&ev);
                            if let Ok(s) = ImageSort::from_str(&val) {
                                sort_mode.set(s);
                                page_num.set(1);
                            }
                        }
                    >
                        <option value="newest">{move || pick("最新上传", "Newest")}</option>
                        <option value="oldest">{move || pick("最早上传", "Oldest")}</option>
                        <option value="size_desc">{move || pick("体积最大", "Largest")}</option>
                        <option value="size_asc">{move || pick("体积最小", "Smallest")}</option>
                    </select>
                    <button type="submit" class="btn btn-primary btn-sm">
                        {move || t!(i18n, search)}
                    </button>
                </form>

                <Show when=move || error_msg.get().is_some()>
                    <div class="alert alert-error">{move || error_msg.get().unwrap_or_default()}</div>
                </Show>

                <Show when=move || loading.get() && data.get().is_none()>
                    <div class="loading-center">{move || t!(i18n, loading)}</div>
                </Show>

                {move || {
                    let Some(page) = data.get() else {
                        return ().into_any();
                    };
                    if page.items.is_empty() {
                        return view! {
                            <div class="empty-state">
                                {move || pick("没有找到符合条件的公开图片。", "No public images match your filters.")}
                            </div>
                        }.into_any();
                    }
                    let cur_page = page.page;
                    let total_pages = page.total_pages.max(1);
                    view! {
                        <div>
                            <div class="explore-grid">
                                {page.items.into_iter().enumerate().map(|(idx, img)| {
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

                            <div class="pagination">
                                <button
                                    type="button"
                                    class="btn btn-sm"
                                    disabled={cur_page <= 1}
                                    on:click=move |_| page_num.update(|p| *p = p.saturating_sub(1).max(1))
                                >
                                    {move || t!(i18n, prev_page)}
                                </button>
                                <span class="mono">{format!("{cur_page} / {total_pages}")}</span>
                                <button
                                    type="button"
                                    class="btn btn-sm"
                                    disabled={cur_page >= total_pages}
                                    on:click=move |_| page_num.update(|p| *p = (*p + 1).min(total_pages))
                                >
                                    {move || t!(i18n, next_page)}
                                </button>
                            </div>
                        </div>
                    }.into_any()
                }}
            </Show>
        </div>

        <LightboxModal items=lightbox_items active_index=lightbox_idx />
    }
}
