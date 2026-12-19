//! `/admin/albums` — Album CRUD and album image membership management.

use std::str::FromStr;

use leptos::prelude::*;
use leptos::task::spawn_local;
use xlmage_shared::{
    AlbumDto, AlbumImageModifyRequest, AlbumVisibility, CreateAlbumRequest, ImageSummaryDto,
    PageResponse, ShortId, UpdateAlbumRequest,
};

use crate::api;
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::js;
use crate::state::{ToastKind, use_app_state};
use crate::util::{bind_escape_close, format_bytes, opt_nonempty, short_time};

#[component]
pub fn AlbumsPage() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let page_num = RwSignal::new(1u32);
    let data = RwSignal::new(Option::<PageResponse<AlbumDto>>::None);
    let reload_tick = RwSignal::new(0u32);

    // Create / edit modal
    let modal_open = RwSignal::new(false);
    let editing_id = RwSignal::new(Option::<String>::None);
    let form_name = RwSignal::new(String::new());
    let form_desc = RwSignal::new(String::new());
    let form_vis = RwSignal::new("private".to_string());

    // Album images modal
    let active_album = RwSignal::new(Option::<AlbumDto>::None);
    let album_images = RwSignal::new(Vec::<ImageSummaryDto>::new());
    let add_short_id = RwSignal::new(String::new());

    bind_escape_close(state, move || {
        if active_album.try_get_untracked().is_some_and(|a| a.is_some()) {
            let _ = active_album.try_set(None);
        } else if modal_open.try_get_untracked().unwrap_or(false) {
            let _ = modal_open.try_set(false);
        }
    });

    Effect::new(move |_| {
        let _t = reload_tick.get();
        let p = page_num.get();
        spawn_local(async move {
            match api::list_albums(p, 24).await {
                Ok(res) => {
                    let _ = data.try_set(Some(res));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    });

    let open_create = move |_| {
        editing_id.set(None);
        form_name.set(String::new());
        form_desc.set(String::new());
        form_vis.set("private".to_string());
        modal_open.set(true);
    };

    let open_edit = move |alb: AlbumDto| {
        editing_id.set(Some(alb.id.to_string()));
        form_name.set(alb.name);
        form_desc.set(alb.description.unwrap_or_default());
        form_vis.set(alb.visibility.as_str().to_string());
        modal_open.set(true);
    };

    let on_save = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let name = form_name.get_untracked().trim().to_string();
        if name.is_empty() {
            return;
        }
        let desc = opt_nonempty(form_desc.get_untracked());
        let vis = AlbumVisibility::from_str(&form_vis.get_untracked()).unwrap_or(AlbumVisibility::Private);
        let edit_id = editing_id.get_untracked();
        spawn_local(async move {
            let res = if let Some(id) = edit_id {
                let req = UpdateAlbumRequest {
                    name: Some(name),
                    description: Some(desc),
                    visibility: Some(vis),
                };
                api::update_album(&id, &req, &csrf).await.map(|_| ())
            } else {
                let req = CreateAlbumRequest {
                    name,
                    description: desc,
                    visibility: vis,
                };
                api::create_album(&req, &csrf).await.map(|_| ())
            };
            match res {
                Ok(()) => {
                    let _ = modal_open.try_set(false);
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("已保存相册", "Album saved"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let on_delete = move |id: String| {
        if !js::confirm(pick_untracked("确认删除此相册？关联分享链接将同时撤销（不会删除图片本身）。", "Delete this album? Linked share links will be revoked (images are kept).")) {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        spawn_local(async move {
            match api::delete_album(&id, &csrf).await {
                Ok(_) => {
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("相册已删除", "Album deleted"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let open_images = move |alb: AlbumDto| {
        let id = alb.id.to_string();
        active_album.set(Some(alb));
        album_images.set(Vec::new());
        add_short_id.set(String::new());
        spawn_local(async move {
            match api::list_album_images(&id, 1, 100).await {
                Ok(page) => {
                    let _ = album_images.try_set(page.items);
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let on_add_image = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(alb) = active_album.get_untracked() else {
            return;
        };
        let Ok(sid) = ShortId::parse(add_short_id.get_untracked().trim()) else {
            state.toast(ToastKind::Warning, pick_untracked("请输入有效的图片 short_id", "Enter a valid image short_id"));
            return;
        };
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let alb_id = alb.id.to_string();
        let req = AlbumImageModifyRequest { image_ids: vec![sid] };
        spawn_local(async move {
            match api::add_album_images(&alb_id, &req, &csrf).await {
                Ok(_) => {
                    let _ = add_short_id.try_set(String::new());
                    if let Ok(page) = api::list_album_images(&alb_id, 1, 100).await {
                        let _ = album_images.try_set(page.items);
                    }
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("已加入相册", "Image added"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let remove_img = move |img_id: String| {
        let Some(alb) = active_album.get_untracked() else {
            return;
        };
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let alb_id = alb.id.to_string();
        spawn_local(async move {
            match api::remove_album_image(&alb_id, &img_id, &csrf).await {
                Ok(_) => {
                    let _ = album_images.try_update(|list| list.retain(|i| i.id.as_str() != img_id));
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("已从相册移除", "Removed from album"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    view! {
        <div class="page-header">
            <div class="page-header-left">
                <div class="section-label">
                    <span class="section-num">"04"</span>
                    <span class="section-dash" />
                    <span>{move || pick("相册", "ALBUMS")}</span>
                </div>
                <h1 class="page-title">{move || t!(i18n, nav_albums)}</h1>
                <p class="page-subtitle">{move || pick("管理相册及其中归档的图片", "Organize images into albums")}</p>
            </div>
            <button type="button" class="btn btn-primary btn-sm" on:click=open_create>
                {move || pick("+ 新建相册", "+ New album")}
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
                    <div class="album-grid">
                        {page.items.into_iter().map(|alb| {
                            let alb_edit = alb.clone();
                            let alb_imgs = alb.clone();
                            let id_del = alb.id.to_string();
                            let vis_cls = if alb.visibility == AlbumVisibility::Public { "badge badge-success" } else { "badge badge-warning" };
                            view! {
                                <div class="album-card">
                                    <div style="display:flex;justify-content:space-between;align-items:center;gap:8px;">
                                        <strong class="cell-ellipsis">{alb.name.clone()}</strong>
                                        <span class=vis_cls>{alb.visibility.as_str()}</span>
                                    </div>
                                    <div class="hint" style="margin:0;">{alb.description.clone().unwrap_or_default()}</div>
                                    <div class="hint mono" style="margin:0;">
                                        {format!("{} · {} imgs · {}", alb.id, alb.image_count, short_time(&alb.created_at))}
                                    </div>
                                    <div class="btn-group mt-2">
                                        <button type="button" class="btn btn-sm btn-primary" on:click=move |_| open_images(alb_imgs.clone())>
                                            {move || pick("管理图片", "Images")}
                                        </button>
                                        <button type="button" class="btn btn-sm" on:click=move |_| open_edit(alb_edit.clone())>
                                            {move || t!(i18n, edit)}
                                        </button>
                                        <button type="button" class="btn btn-sm btn-danger" on:click=move |_| on_delete(id_del.clone())>
                                            {move || t!(i18n, delete)}
                                        </button>
                                    </div>
                                </div>
                            }
                        }).collect_view()}
                    </div>
                    <div class="pagination">
                        <button type="button" class="btn btn-sm" disabled={cur_page <= 1} on:click=move |_| page_num.update(|p| *p = p.saturating_sub(1).max(1))>{move || t!(i18n, prev_page)}</button>
                        <span>{format!("{cur_page} / {total_pages}")}</span>
                        <button type="button" class="btn btn-sm" disabled={cur_page >= total_pages} on:click=move |_| page_num.update(|p| *p = (*p + 1).min(total_pages))>{move || t!(i18n, next_page)}</button>
                    </div>
                </div>
            }.into_any()
        }}

        // Create/Edit Modal
        <Show when=move || modal_open.get()>
            <div class="overlay" on:click=move |_| modal_open.set(false)>
                <div
                    class="modal"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || if editing_id.get().is_some() { pick("编辑相册", "Edit Album") } else { pick("新建相册", "New Album") }
                    on:click=move |ev| ev.stop_propagation()
                >
                    <div class="modal-header">
                        <h2 class="modal-title">
                            {move || if editing_id.get().is_some() { pick("编辑相册", "Edit Album") } else { pick("新建相册", "New Album") }}
                        </h2>
                        <button type="button" class="btn btn-sm btn-ghost" on:click=move |_| modal_open.set(false)>"×"</button>
                    </div>
                    <form on:submit=on_save>
                        <div class="field">
                            <label>{move || pick("名称", "Name")}</label>
                            <input type="text" class="input" required=true maxlength="120" prop:value=move || form_name.get() on:input=move |ev| form_name.set(event_target_value(&ev)) />
                        </div>
                        <div class="field">
                            <label>{move || pick("描述 (可选)", "Description (optional)")}</label>
                            <textarea class="textarea" prop:value=move || form_desc.get() on:input=move |ev| form_desc.set(event_target_value(&ev)) />
                        </div>
                        <div class="field">
                            <label>{move || t!(i18n, visibility)}</label>
                            <select class="select" prop:value=move || form_vis.get() on:change=move |ev| form_vis.set(event_target_value(&ev))>
                                <option value="private">{move || t!(i18n, private)}</option>
                                <option value="public">{move || t!(i18n, public)}</option>
                            </select>
                        </div>
                        <div class="modal-footer">
                            <button type="button" class="btn" on:click=move |_| modal_open.set(false)>{move || t!(i18n, cancel)}</button>
                            <button type="submit" class="btn btn-primary">{move || t!(i18n, save)}</button>
                        </div>
                    </form>
                </div>
            </div>
        </Show>

        // Album Images Modal
        <Show when=move || active_album.get().is_some()>
            <div class="overlay" on:click=move |_| active_album.set(None)>
                <div
                    class="modal modal-lg"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || active_album.get().map(|a| a.name).unwrap_or_default()
                    on:click=move |ev| ev.stop_propagation()
                >
                    <div class="modal-header">
                        <h2 class="modal-title">{move || active_album.get().map(|a| a.name).unwrap_or_default()}</h2>
                        <button type="button" class="btn btn-sm btn-ghost" on:click=move |_| active_album.set(None)>"×"</button>
                    </div>
                    <form class="toolbar" on:submit=on_add_image>
                        <input
                            type="text"
                            class="input mono"
                            placeholder=move || pick("输入图片 short_id 添加…", "Image short_id to add…")
                            prop:value=move || add_short_id.get()
                            on:input=move |ev| add_short_id.set(event_target_value(&ev))
                        />
                        <button type="submit" class="btn btn-primary btn-sm">{move || pick("加入相册", "Add image")}</button>
                    </form>
                    {move || {
                        let imgs = album_images.get();
                        if imgs.is_empty() {
                            return view! { <div class="empty-state">{move || t!(i18n, empty)}</div> }.into_any();
                        }
                        view! {
                            <div class="image-grid">
                                {imgs.into_iter().map(|img| {
                                    let id = img.id.to_string();
                                    view! {
                                        <div class="image-card" style="cursor:default;">
                                            <img src=img.thumbnail_url alt=img.filename.clone() class="image-card-thumb" />
                                            <div class="image-card-body">
                                                <div class="image-card-title">{img.filename}</div>
                                                <div class="image-card-meta">
                                                    <span class="mono">{format!("{} · {}", img.id, format_bytes(img.size))}</span>
                                                    <button type="button" class="btn btn-sm btn-danger" on:click=move |_| remove_img(id.clone())>
                                                        {move || pick("移除", "Remove")}
                                                    </button>
                                                </div>
                                            </div>
                                        </div>
                                    }
                                }).collect_view()}
                            </div>
                        }.into_any()
                    }}
                </div>
            </div>
        </Show>
    }
}
