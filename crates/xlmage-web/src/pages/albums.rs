//! `/admin/albums` — Album CRUD, batch album editing, and batch album image management.

use std::collections::BTreeSet;
use std::str::FromStr;

use leptos::prelude::*;
use leptos::task::spawn_local;
use xlmage_shared::{
    AlbumDto, AlbumImageModifyRequest, AlbumVisibility, BatchAlbumIdsRequest, BatchImageIdsRequest,
    BatchUpdateAlbumsRequest, BatchUpdateImagesRequest, CreateAlbumRequest, ExpiryUpdate,
    ImageSummaryDto, ImageVisibility, PageResponse, ShortId, UpdateAlbumRequest,
};

use crate::api;
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::js;
use crate::state::{ToastKind, use_app_state};
use crate::util::{
    bind_escape_close, format_bytes, opt_nonempty, parse_short_id_list, short_time,
    visibility_badge_class,
};

fn selected_short_ids(selected: &BTreeSet<String>) -> Vec<ShortId> {
    selected
        .iter()
        .filter_map(|id| ShortId::parse(id).ok())
        .collect()
}

fn format_batch_msg(verb_zh: &str, verb_en: &str, succeeded: usize, skipped: usize) -> String {
    let en = !pick_untracked("", "1").is_empty();
    if en {
        if skipped > 0 {
            format!("{verb_en} {succeeded} (skipped {skipped})")
        } else {
            format!("{verb_en} {succeeded}")
        }
    } else if skipped > 0 {
        format!("{verb_zh} {succeeded} 项（跳过 {skipped}）")
    } else {
        format!("{verb_zh} {succeeded} 项")
    }
}

#[component]
pub fn AlbumsPage() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let page_num = RwSignal::new(1u32);
    let data = RwSignal::new(Option::<PageResponse<AlbumDto>>::None);
    let all_albums = RwSignal::new(Vec::<AlbumDto>::new());
    let reload_tick = RwSignal::new(0u32);

    // Album grid batch state
    let batch_mode = RwSignal::new(false);
    let selected_album_ids = RwSignal::new(BTreeSet::<String>::new());
    let batch_busy = RwSignal::new(false);
    let batch_album_vis = RwSignal::new(String::new());

    // Create / edit modal
    let modal_open = RwSignal::new(false);
    let editing_id = RwSignal::new(Option::<String>::None);
    let form_name = RwSignal::new(String::new());
    let form_desc = RwSignal::new(String::new());
    let form_vis = RwSignal::new("private".to_string());

    // Album images modal & batch state
    let active_album = RwSignal::new(Option::<AlbumDto>::None);
    let album_images = RwSignal::new(Vec::<ImageSummaryDto>::new());
    let add_short_id = RwSignal::new(String::new());
    let modal_selected_ids = RwSignal::new(BTreeSet::<String>::new());
    let modal_batch_busy = RwSignal::new(false);
    let modal_target_album = RwSignal::new(String::new());
    let modal_img_vis = RwSignal::new(String::new());

    bind_escape_close(state, move || {
        if active_album.try_get_untracked().is_some_and(|a| a.is_some()) {
            let _ = active_album.try_set(None);
            let _ = modal_selected_ids.try_set(BTreeSet::new());
        } else if modal_open.try_get_untracked().unwrap_or(false) {
            let _ = modal_open.try_set(false);
        }
    });

    Effect::new(move |_| {
        let _ = page_num.get();
        selected_album_ids.set(BTreeSet::new());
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
        spawn_local(async move {
            if let Ok(res) = api::list_albums(1, 100).await {
                let _ = all_albums.try_set(res.items);
            }
        });
    });

    let toggle_album_select = move |id: String| {
        selected_album_ids.update(|set| {
            if !set.remove(&id) {
                set.insert(id);
            }
        });
    };

    let select_all_albums = move |_| {
        if let Some(page) = data.get_untracked() {
            let all: BTreeSet<String> = page.items.into_iter().map(|a| a.id.to_string()).collect();
            selected_album_ids.set(all);
        }
    };

    let apply_batch_album_vis = move |_| {
        if batch_busy.get_untracked() {
            return;
        }
        let ids = selected_short_ids(&selected_album_ids.get_untracked());
        let Ok(vis) = AlbumVisibility::from_str(&batch_album_vis.get_untracked()) else {
            state.toast(
                ToastKind::Warning,
                pick_untracked("请先选择目标可见性", "Select target visibility"),
            );
            return;
        };
        if ids.is_empty() {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        batch_busy.set(true);
        let req = BatchUpdateAlbumsRequest {
            album_ids: ids,
            visibility: Some(vis),
        };
        spawn_local(async move {
            let res = api::batch_update_albums(&req, &csrf).await;
            let _ = batch_busy.try_set(false);
            match res {
                Ok(out) => {
                    let msg = format_batch_msg("已更新相册", "Updated albums", out.succeeded, out.skipped);
                    let _ = selected_album_ids.try_set(BTreeSet::new());
                    let _ = batch_album_vis.try_set(String::new());
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, msg);
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let apply_batch_album_delete = move |_| {
        if batch_busy.get_untracked() {
            return;
        }
        let ids = selected_short_ids(&selected_album_ids.get_untracked());
        if ids.is_empty() {
            return;
        }
        let prompt = if !pick_untracked("", "1").is_empty() {
            format!("Delete {} selected albums? Linked share links will be revoked (images are kept).", ids.len())
        } else {
            format!("确认删除选中的 {} 个相册？关联分享链接将同时撤销（不会删除图片本身）。", ids.len())
        };
        if !js::confirm(&prompt) {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        batch_busy.set(true);
        let req = BatchAlbumIdsRequest { album_ids: ids };
        spawn_local(async move {
            let res = api::batch_delete_albums(&req, &csrf).await;
            let _ = batch_busy.try_set(false);
            match res {
                Ok(out) => {
                    let msg = format_batch_msg("已删除相册", "Deleted albums", out.succeeded, out.skipped);
                    let _ = selected_album_ids.try_set(BTreeSet::new());
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, msg);
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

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
        modal_selected_ids.set(BTreeSet::new());
        modal_target_album.set(String::new());
        modal_img_vis.set(String::new());
        spawn_local(async move {
            match api::list_album_images(&id, 1, 100).await {
                Ok(page) => {
                    let _ = album_images.try_set(page.items);
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let close_images_modal = move || {
        active_album.set(None);
        modal_selected_ids.set(BTreeSet::new());
    };

    let on_add_image = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(alb) = active_album.get_untracked() else {
            return;
        };
        let ids = match parse_short_id_list(&add_short_id.get_untracked()) {
            Ok(v) => v,
            Err(err) => {
                state.toast(ToastKind::Warning, err);
                return;
            }
        };
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let alb_id = alb.id.to_string();
        let req = AlbumImageModifyRequest { image_ids: ids };
        spawn_local(async move {
            match api::add_album_images(&alb_id, &req, &csrf).await {
                Ok(val) => {
                    let added = val.get("added").and_then(|v| v.as_u64()).unwrap_or(0);
                    let _ = add_short_id.try_set(String::new());
                    if let Ok(page) = api::list_album_images(&alb_id, 1, 100).await {
                        let _ = album_images.try_set(page.items);
                    }
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    let msg = if !pick_untracked("", "1").is_empty() {
                        format!("Added to album ({added} new)")
                    } else {
                        format!("已加入相册（新增 {added} 张）")
                    };
                    state.toast(ToastKind::Success, msg);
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
                    let _ = modal_selected_ids.try_update(|set| {
                        set.remove(&img_id);
                    });
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("已从相册移除", "Removed from album"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let toggle_modal_select = move |id: String| {
        modal_selected_ids.update(|set| {
            if !set.remove(&id) {
                set.insert(id);
            }
        });
    };

    let modal_select_all = move |_| {
        let all: BTreeSet<String> = album_images
            .get_untracked()
            .into_iter()
            .map(|i| i.id.to_string())
            .collect();
        modal_selected_ids.set(all);
    };

    let modal_batch_remove = move |_| {
        if modal_batch_busy.get_untracked() {
            return;
        }
        let Some(alb) = active_album.get_untracked() else {
            return;
        };
        let ids = selected_short_ids(&modal_selected_ids.get_untracked());
        if ids.is_empty() {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let alb_id = alb.id.to_string();
        modal_batch_busy.set(true);
        let req = AlbumImageModifyRequest { image_ids: ids };
        spawn_local(async move {
            let res = api::remove_album_images(&alb_id, &req, &csrf).await;
            let _ = modal_batch_busy.try_set(false);
            match res {
                Ok(out) => {
                    let removed_set: BTreeSet<String> =
                        out.succeeded_ids.iter().map(|s| s.to_string()).collect();
                    let _ = album_images.try_update(|list| {
                        list.retain(|i| !removed_set.contains(i.id.as_str()));
                    });
                    let _ = modal_selected_ids.try_set(BTreeSet::new());
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    let msg = format_batch_msg("已移出相册", "Removed from album", out.succeeded, out.skipped);
                    state.toast(ToastKind::Success, msg);
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let modal_batch_transfer = move |move_mode: bool| {
        if modal_batch_busy.get_untracked() {
            return;
        }
        let Some(alb) = active_album.get_untracked() else {
            return;
        };
        let Ok(target_id) = ShortId::parse(modal_target_album.get_untracked().trim()) else {
            state.toast(ToastKind::Warning, pick_untracked("请先选择目标相册", "Select a target album"));
            return;
        };
        if target_id == alb.id {
            return;
        }
        let ids = selected_short_ids(&modal_selected_ids.get_untracked());
        if ids.is_empty() {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let src_id = alb.id.to_string();
        let req = AlbumImageModifyRequest { image_ids: ids };
        modal_batch_busy.set(true);
        spawn_local(async move {
            let add_res = api::add_album_images(target_id.as_str(), &req, &csrf).await;
            match add_res {
                Ok(_) if move_mode => {
                    let rem_res = api::remove_album_images(&src_id, &req, &csrf).await;
                    let _ = modal_batch_busy.try_set(false);
                    match rem_res {
                        Ok(out) => {
                            let removed_set: BTreeSet<String> =
                                out.succeeded_ids.iter().map(|s| s.to_string()).collect();
                            let _ = album_images.try_update(|list| {
                                list.retain(|i| !removed_set.contains(i.id.as_str()));
                            });
                            let _ = modal_selected_ids.try_set(BTreeSet::new());
                            let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                            let msg = format_batch_msg("已移动", "Moved", out.succeeded, out.skipped);
                            state.toast(ToastKind::Success, msg);
                        }
                        Err(err) => state.handle_api_error(&err),
                    }
                }
                Ok(val) => {
                    let _ = modal_batch_busy.try_set(false);
                    let added = val.get("added").and_then(|v| v.as_u64()).unwrap_or(0);
                    let _ = modal_selected_ids.try_set(BTreeSet::new());
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    let msg = if !pick_untracked("", "1").is_empty() {
                        format!("Copied to target album ({added} new)")
                    } else {
                        format!("已复制到目标相册（新增 {added} 张）")
                    };
                    state.toast(ToastKind::Success, msg);
                }
                Err(err) => {
                    let _ = modal_batch_busy.try_set(false);
                    state.handle_api_error(&err);
                }
            }
        });
    };

    let modal_batch_img_vis = move |_| {
        if modal_batch_busy.get_untracked() {
            return;
        }
        let Some(alb) = active_album.get_untracked() else {
            return;
        };
        let Ok(vis) = ImageVisibility::from_str(&modal_img_vis.get_untracked()) else {
            state.toast(
                ToastKind::Warning,
                pick_untracked("请先选择图片可见性", "Select image visibility"),
            );
            return;
        };
        let ids = selected_short_ids(&modal_selected_ids.get_untracked());
        if ids.is_empty() {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let alb_id = alb.id.to_string();
        modal_batch_busy.set(true);
        let req = BatchUpdateImagesRequest {
            image_ids: ids,
            visibility: Some(vis),
            expiry: ExpiryUpdate::Unchanged,
        };
        spawn_local(async move {
            let res = api::batch_update_images(&req, &csrf).await;
            let _ = modal_batch_busy.try_set(false);
            match res {
                Ok(out) => {
                    if let Ok(page) = api::list_album_images(&alb_id, 1, 100).await {
                        let _ = album_images.try_set(page.items);
                    }
                    let _ = modal_selected_ids.try_set(BTreeSet::new());
                    let _ = modal_img_vis.try_set(String::new());
                    let msg = format_batch_msg("已更新图片", "Updated images", out.succeeded, out.skipped);
                    state.toast(ToastKind::Success, msg);
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let modal_batch_delete_imgs = move |_| {
        if modal_batch_busy.get_untracked() {
            return;
        }
        let ids = selected_short_ids(&modal_selected_ids.get_untracked());
        if ids.is_empty() {
            return;
        }
        let prompt = if !pick_untracked("", "1").is_empty() {
            format!("Permanently delete {} selected images? Linked share links will be revoked.", ids.len())
        } else {
            format!("确认彻底删除选中的 {} 张图片？关联分享链接将立即撤销。", ids.len())
        };
        if !js::confirm(&prompt) {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        modal_batch_busy.set(true);
        let req = BatchImageIdsRequest { image_ids: ids };
        spawn_local(async move {
            let res = api::batch_delete_images(&req, &csrf).await;
            let _ = modal_batch_busy.try_set(false);
            match res {
                Ok(out) => {
                    let del_set: BTreeSet<String> =
                        out.succeeded_ids.iter().map(|s| s.to_string()).collect();
                    let _ = album_images.try_update(|list| {
                        list.retain(|i| !del_set.contains(i.id.as_str()));
                    });
                    let _ = modal_selected_ids.try_set(BTreeSet::new());
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    let msg = format_batch_msg("已删除图片", "Deleted images", out.succeeded, out.skipped);
                    state.toast(ToastKind::Success, msg);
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
            <div class="btn-group">
                <button
                    type="button"
                    class=move || if batch_mode.get() { "btn btn-sm btn-primary" } else { "btn btn-sm" }
                    on:click=move |_| {
                        let next = !batch_mode.get_untracked();
                        batch_mode.set(next);
                        if !next {
                            selected_album_ids.set(BTreeSet::new());
                        }
                    }
                >
                    {move || if batch_mode.get() { pick("退出批量", "Exit batch") } else { pick("批量管理", "Batch edit") }}
                </button>
                <button type="button" class="btn btn-primary btn-sm" on:click=open_create>
                    {move || pick("+ 新建相册", "+ New album")}
                </button>
            </div>
        </div>

        <Show when=move || batch_mode.get() || !selected_album_ids.get().is_empty()>
            <div class="batch-bar">
                <div class="batch-bar-group">
                    <span class="batch-count">
                        {move || format!("{} {}", pick("已选", "Selected"), selected_album_ids.get().len())}
                    </span>
                    <button type="button" class="btn btn-sm" on:click=select_all_albums>
                        {move || pick("全选本页", "Select page")}
                    </button>
                    <button
                        type="button"
                        class="btn btn-sm"
                        disabled=move || selected_album_ids.get().is_empty()
                        on:click=move |_| selected_album_ids.set(BTreeSet::new())
                    >
                        {move || pick("清空", "Clear")}
                    </button>
                </div>
                <div class="batch-bar-group">
                    <select
                        class="select"
                        prop:value=move || batch_album_vis.get()
                        on:change=move |ev| batch_album_vis.set(event_target_value(&ev))
                    >
                        <option value="">{move || pick("选择可见性…", "Visibility…")}</option>
                        <option value="public">{move || t!(i18n, public)}</option>
                        <option value="private">{move || t!(i18n, private)}</option>
                    </select>
                    <button
                        type="button"
                        class="btn btn-sm btn-primary"
                        disabled=move || batch_busy.get() || selected_album_ids.get().is_empty()
                        on:click=apply_batch_album_vis
                    >
                        {move || pick("批量改可见性", "Set visibility")}
                    </button>
                    <button
                        type="button"
                        class="btn btn-sm btn-danger"
                        disabled=move || batch_busy.get() || selected_album_ids.get().is_empty()
                        on:click=apply_batch_album_delete
                    >
                        {move || pick("批量删除相册", "Delete albums")}
                    </button>
                </div>
            </div>
        </Show>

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
                            let id_sel = id_del.clone();
                            let id_chk = id_del.clone();
                            let id_checked = id_del.clone();
                            let vis_cls = if alb.visibility == AlbumVisibility::Public { "badge badge-success" } else { "badge badge-warning" };
                            view! {
                                <div class=move || if selected_album_ids.get().contains(&id_sel) { "album-card album-card-selected" } else { "album-card" }>
                                    <div style="display:flex;justify-content:space-between;align-items:center;gap:8px;">
                                        <div style="display:flex;align-items:center;gap:8px;min-width:0;">
                                            <label class="album-select-box" on:click=move |ev| ev.stop_propagation()>
                                                <input
                                                    type="checkbox"
                                                    aria-label=alb.name.clone()
                                                    prop:checked=move || selected_album_ids.get().contains(&id_checked)
                                                    on:change=move |_| toggle_album_select(id_chk.clone())
                                                />
                                            </label>
                                            <strong class="cell-ellipsis">{alb.name.clone()}</strong>
                                        </div>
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
            <div class="overlay" on:click=move |_| close_images_modal()>
                <div
                    class="modal modal-lg"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || active_album.get().map(|a| a.name).unwrap_or_default()
                    on:click=move |ev| ev.stop_propagation()
                >
                    <div class="modal-header">
                        <h2 class="modal-title">{move || active_album.get().map(|a| a.name).unwrap_or_default()}</h2>
                        <button type="button" class="btn btn-sm btn-ghost" on:click=move |_| close_images_modal()>"×"</button>
                    </div>
                    <form class="toolbar" on:submit=on_add_image>
                        <input
                            type="text"
                            class="input mono"
                            style="flex: 1; min-width: 240px;"
                            placeholder=move || pick("输入一个或多个图片 short_id（逗号/空格分隔）…", "One or more image short_ids (comma/space separated)…")
                            prop:value=move || add_short_id.get()
                            on:input=move |ev| add_short_id.set(event_target_value(&ev))
                        />
                        <button type="submit" class="btn btn-primary btn-sm">{move || pick("批量加入", "Add images")}</button>
                    </form>

                    <div class="batch-bar">
                        <div class="batch-bar-group">
                            <span class="batch-count">
                                {move || format!("{} {}", pick("已选", "Selected"), modal_selected_ids.get().len())}
                            </span>
                            <button type="button" class="btn btn-sm" on:click=modal_select_all>
                                {move || pick("全选", "Select all")}
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm"
                                disabled=move || modal_selected_ids.get().is_empty()
                                on:click=move |_| modal_selected_ids.set(BTreeSet::new())
                            >
                                {move || pick("清空", "Clear")}
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm"
                                disabled=move || modal_batch_busy.get() || modal_selected_ids.get().is_empty()
                                on:click=modal_batch_remove
                            >
                                {move || pick("批量移出", "Remove selected")}
                            </button>
                        </div>

                        <div class="batch-bar-group">
                            <select
                                class="select"
                                prop:value=move || modal_target_album.get()
                                on:change=move |ev| modal_target_album.set(event_target_value(&ev))
                            >
                                <option value="">{move || pick("目标相册…", "Target album…")}</option>
                                {move || {
                                    let current_id = active_album.get().map(|a| a.id);
                                    all_albums
                                        .get()
                                        .into_iter()
                                        .filter(|a| Some(&a.id) != current_id.as_ref())
                                        .map(|alb| view! { <option value=alb.id.to_string()>{alb.name}</option> })
                                        .collect_view()
                                }}
                            </select>
                            <button
                                type="button"
                                class="btn btn-sm"
                                disabled=move || modal_batch_busy.get() || modal_selected_ids.get().is_empty()
                                on:click=move |_| modal_batch_transfer(true)
                            >
                                {move || pick("移动到", "Move to")}
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm"
                                disabled=move || modal_batch_busy.get() || modal_selected_ids.get().is_empty()
                                on:click=move |_| modal_batch_transfer(false)
                            >
                                {move || pick("复制到", "Copy to")}
                            </button>
                        </div>

                        <div class="batch-bar-group">
                            <select
                                class="select"
                                prop:value=move || modal_img_vis.get()
                                on:change=move |ev| modal_img_vis.set(event_target_value(&ev))
                            >
                                <option value="">{move || pick("图片可见性…", "Image visibility…")}</option>
                                <option value="public">{move || t!(i18n, public)}</option>
                                <option value="private">{move || t!(i18n, private)}</option>
                            </select>
                            <button
                                type="button"
                                class="btn btn-sm btn-primary"
                                disabled=move || modal_batch_busy.get() || modal_selected_ids.get().is_empty()
                                on:click=modal_batch_img_vis
                            >
                                {move || pick("改可见性", "Set visibility")}
                            </button>
                            <button
                                type="button"
                                class="btn btn-sm btn-danger"
                                disabled=move || modal_batch_busy.get() || modal_selected_ids.get().is_empty()
                                on:click=modal_batch_delete_imgs
                            >
                                {move || pick("批量删除图片", "Delete images")}
                            </button>
                        </div>
                    </div>

                    {move || {
                        let imgs = album_images.get();
                        if imgs.is_empty() {
                            return view! { <div class="empty-state">{move || t!(i18n, empty)}</div> }.into_any();
                        }
                        view! {
                            <div class="image-grid">
                                {imgs.into_iter().map(|img| {
                                    let id = img.id.to_string();
                                    let id_sel = id.clone();
                                    let id_chk = id.clone();
                                    let id_checked = id.clone();
                                    let id_card = id.clone();
                                    let vis_cls = visibility_badge_class(img.visibility);
                                    view! {
                                        <div
                                            class=move || if modal_selected_ids.get().contains(&id_sel) { "image-card image-card-selected" } else { "image-card" }
                                            on:click=move |_| toggle_modal_select(id_card.clone())
                                        >
                                            <label class="card-select-box" on:click=move |ev| ev.stop_propagation()>
                                                <input
                                                    type="checkbox"
                                                    aria-label=img.filename.clone()
                                                    prop:checked=move || modal_selected_ids.get().contains(&id_checked)
                                                    on:change=move |_| toggle_modal_select(id_chk.clone())
                                                />
                                            </label>
                                            <div class="image-card-badges">
                                                <span class=vis_cls>{img.visibility.as_str()}</span>
                                            </div>
                                            <img src=img.thumbnail_url alt=img.filename.clone() class="image-card-thumb" />
                                            <div class="image-card-body">
                                                <div class="image-card-title">{img.filename}</div>
                                                <div class="image-card-meta">
                                                    <span class="mono">{format!("{} · {}", img.id, format_bytes(img.size))}</span>
                                                    <button
                                                        type="button"
                                                        class="btn btn-sm btn-danger"
                                                        on:click=move |ev| {
                                                            ev.stop_propagation();
                                                            remove_img(id.clone());
                                                        }
                                                    >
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
