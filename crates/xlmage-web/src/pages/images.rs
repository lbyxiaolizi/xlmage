//! `/admin/images` — Image gallery with filters, pagination, batch editing, and detail drawer.

use std::collections::BTreeSet;
use std::str::FromStr;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::hooks::use_query_map;
use xlmage_shared::{
    AlbumDto, AlbumImageModifyRequest, BatchImageIdsRequest, BatchUpdateImagesRequest,
    CreateShareLinkRequest, ExpiryUpdate, ImageDetailDto, ImageState, ImageSummaryDto,
    ImageVisibility, PageResponse, ShareTargetType, ShortId, UpdateImageRequest,
};

use crate::api::{self, ImageListParams};
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::js;
use crate::state::{ToastKind, use_app_state};
use crate::util::{
    bind_escape_close, copy_with_toast, format_batch_image_links, format_bytes, format_dimensions,
    image_state_badge_class, opt_nonempty, parse_positive_u64, short_opt_time, short_time,
    visibility_badge_class,
};

fn selected_short_ids(selected: &BTreeSet<String>) -> Vec<ShortId> {
    selected
        .iter()
        .filter_map(|id| ShortId::parse(id).ok())
        .collect()
}

fn format_batch_toast(verb_zh: &str, verb_en: &str, succeeded: usize, skipped: usize) -> String {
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
pub fn ImagesPage() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();
    let qmap = use_query_map();

    let page_num = RwSignal::new(1u32);
    let vis_filter = RwSignal::new(String::new());
    let state_filter = RwSignal::new(String::new());
    let album_filter = RwSignal::new(qmap.get_untracked().get("album").unwrap_or_default());
    let keyword = RwSignal::new(qmap.get_untracked().get("q").unwrap_or_default());
    let applied_keyword = RwSignal::new(qmap.get_untracked().get("q").unwrap_or_default());

    let data = RwSignal::new(Option::<PageResponse<ImageSummaryDto>>::None);
    let albums = RwSignal::new(Vec::<AlbumDto>::new());
    let loading = RwSignal::new(false);
    let reload_tick = RwSignal::new(0u32);

    // Batch edit state.
    let batch_mode = RwSignal::new(false);
    let selected_ids = RwSignal::new(BTreeSet::<String>::new());
    let batch_busy = RwSignal::new(false);
    let batch_visibility = RwSignal::new(String::new());
    let batch_ttl = RwSignal::new(String::new());
    let batch_album_id = RwSignal::new(String::new());

    // Detail drawer state.
    let selected = RwSignal::new(Option::<ImageDetailDto>::None);
    let drawer_open = RwSignal::new(false);
    let drawer_loading = RwSignal::new(false);
    let drawer_error = RwSignal::new(Option::<String>::None);
    let restore_busy = RwSignal::new(false);
    let edit_filename = RwSignal::new(String::new());
    let edit_visibility = RwSignal::new("public".to_string());
    let edit_ttl = RwSignal::new(String::new());
    let target_album_add = RwSignal::new(String::new());
    let share_password = RwSignal::new(String::new());
    let share_ttl = RwSignal::new(String::new());
    let created_share_url = RwSignal::new(Option::<String>::None);

    bind_escape_close(state, move || {
        if drawer_open.try_get_untracked().unwrap_or(false) {
            let _ = drawer_open.try_set(false);
        }
    });

    // React to query param changes from CommandPalette.
    Effect::new(move |_| {
        let q = qmap.get();
        if let Some(new_q) = q.get("q") {
            keyword.set(new_q.clone());
            applied_keyword.set(new_q);
            page_num.set(1);
        }
        if let Some(new_alb) = q.get("album") {
            album_filter.set(new_alb);
            page_num.set(1);
        }
    });

    // Clear selection whenever pagination or filters change so off-page items are never modified.
    Effect::new(move |_| {
        let _ = (
            page_num.get(),
            vis_filter.get(),
            state_filter.get(),
            album_filter.get(),
            applied_keyword.get(),
        );
        selected_ids.set(BTreeSet::new());
    });

    Effect::new(move |_| {
        let _tick = reload_tick.get();
        spawn_local(async move {
            if let Ok(page) = api::list_albums(1, 100).await {
                let _ = albums.try_set(page.items);
            }
        });
    });

    Effect::new(move |_| {
        let _tick = reload_tick.get();
        let params = ImageListParams {
            page: page_num.get(),
            page_size: 24,
            visibility: ImageVisibility::from_str(&vis_filter.get()).ok(),
            state: ImageState::from_str(&state_filter.get()).ok(),
            album_id: opt_nonempty(album_filter.get()),
            query: opt_nonempty(applied_keyword.get()),
        };
        loading.set(true);
        spawn_local(async move {
            let res = api::list_images(&params).await;
            let _ = loading.try_set(false);
            match res {
                Ok(page) => {
                    let _ = data.try_set(Some(page));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    });

    let open_detail = move |short_id: String| {
        drawer_open.set(true);
        drawer_loading.set(true);
        drawer_error.set(None);
        restore_busy.set(false);
        selected.set(None);
        created_share_url.set(None);
        share_password.set(String::new());
        share_ttl.set(String::new());
        edit_ttl.set(String::new());
        spawn_local(async move {
            let res = api::get_image(&short_id).await;
            let _ = drawer_loading.try_set(false);
            match res {
                Ok(detail) => {
                    let _ = edit_filename.try_set(detail.filename.clone());
                    let _ = edit_visibility.try_set(detail.visibility.as_str().to_string());
                    let _ = selected.try_set(Some(detail));
                }
                Err(err) => {
                    let _ = drawer_open.try_set(false);
                    state.handle_api_error(&err);
                }
            }
        });
    };

    let toggle_select = move |id: String| {
        selected_ids.update(|set| {
            if !set.remove(&id) {
                set.insert(id);
            }
        });
    };

    let select_all_page = move |_| {
        if let Some(page) = data.get_untracked() {
            let all: BTreeSet<String> = page.items.into_iter().map(|i| i.id.to_string()).collect();
            selected_ids.set(all);
        }
    };

    let clear_selection = move |_| {
        selected_ids.set(BTreeSet::new());
    };

    let apply_batch_edit = move |_| {
        if batch_busy.get_untracked() {
            return;
        }
        let ids = selected_short_ids(&selected_ids.get_untracked());
        if ids.is_empty() {
            return;
        }
        let vis = ImageVisibility::from_str(&batch_visibility.get_untracked()).ok();
        let expiry = match batch_ttl.get_untracked().as_str() {
            "" => ExpiryUpdate::Unchanged,
            "clear" => ExpiryUpdate::Clear,
            raw => match parse_positive_u64(raw) {
                Some(seconds) => ExpiryUpdate::SetSeconds { seconds },
                None => ExpiryUpdate::Unchanged,
            },
        };
        if vis.is_none() && matches!(expiry, ExpiryUpdate::Unchanged) {
            state.toast(
                ToastKind::Warning,
                pick_untracked("请先选择要修改的可见性或过期策略", "Select visibility or TTL change first"),
            );
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        batch_busy.set(true);
        let req = BatchUpdateImagesRequest {
            image_ids: ids,
            visibility: vis,
            expiry,
        };
        spawn_local(async move {
            let res = api::batch_update_images(&req, &csrf).await;
            let _ = batch_busy.try_set(false);
            match res {
                Ok(out) => {
                    let msg = format_batch_toast("已更新", "Updated", out.succeeded, out.skipped);
                    let _ = selected_ids.try_set(BTreeSet::new());
                    let _ = batch_visibility.try_set(String::new());
                    let _ = batch_ttl.try_set(String::new());
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, msg);
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let apply_batch_add_album = move |_| {
        if batch_busy.get_untracked() {
            return;
        }
        let ids = selected_short_ids(&selected_ids.get_untracked());
        let Ok(alb_id) = ShortId::parse(batch_album_id.get_untracked().trim()) else {
            state.toast(ToastKind::Warning, pick_untracked("请先选择目标相册", "Select a target album"));
            return;
        };
        if ids.is_empty() {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        batch_busy.set(true);
        let req = AlbumImageModifyRequest { image_ids: ids };
        spawn_local(async move {
            let res = api::add_album_images(alb_id.as_str(), &req, &csrf).await;
            let _ = batch_busy.try_set(false);
            match res {
                Ok(val) => {
                    let added = val.get("added").and_then(|v| v.as_u64()).unwrap_or(0);
                    let _ = selected_ids.try_set(BTreeSet::new());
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

    let apply_batch_remove_album = move |_| {
        if batch_busy.get_untracked() {
            return;
        }
        let ids = selected_short_ids(&selected_ids.get_untracked());
        let Ok(alb_id) = ShortId::parse(batch_album_id.get_untracked().trim()) else {
            state.toast(ToastKind::Warning, pick_untracked("请先选择目标相册", "Select a target album"));
            return;
        };
        if ids.is_empty() {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        batch_busy.set(true);
        let req = AlbumImageModifyRequest { image_ids: ids };
        spawn_local(async move {
            let res = api::remove_album_images(alb_id.as_str(), &req, &csrf).await;
            let _ = batch_busy.try_set(false);
            match res {
                Ok(out) => {
                    let msg = format_batch_toast("已移出相册", "Removed from album", out.succeeded, out.skipped);
                    let _ = selected_ids.try_set(BTreeSet::new());
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, msg);
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let copy_selected_links = move |markdown: bool| {
        let Some(page) = data.get_untracked() else {
            return;
        };
        let sel = selected_ids.get_untracked();
        let text = format_batch_image_links(&page.items, &sel, markdown);
        if text.is_empty() {
            return;
        }
        copy_with_toast(
            state,
            text,
            if markdown {
                pick_untracked("已复制 Markdown 链接", "Copied Markdown links")
            } else {
                pick_untracked("已复制直链", "Copied URLs")
            },
            pick_untracked("复制失败", "Copy failed"),
        );
    };

    let apply_batch_delete = move |_| {
        if batch_busy.get_untracked() {
            return;
        }
        let ids = selected_short_ids(&selected_ids.get_untracked());
        if ids.is_empty() {
            return;
        }
        let prompt = if !pick_untracked("", "1").is_empty() {
            format!("Delete {} selected images? Linked share links will be revoked.", ids.len())
        } else {
            format!("确认删除选中的 {} 张图片？关联分享链接将立即撤销。", ids.len())
        };
        if !js::confirm(&prompt) {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        batch_busy.set(true);
        let req = BatchImageIdsRequest { image_ids: ids };
        spawn_local(async move {
            let res = api::batch_delete_images(&req, &csrf).await;
            let _ = batch_busy.try_set(false);
            match res {
                Ok(out) => {
                    let msg = format_batch_toast("已删除", "Deleted", out.succeeded, out.skipped);
                    let _ = selected_ids.try_set(BTreeSet::new());
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, msg);
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let apply_batch_restore = move |_| {
        if batch_busy.get_untracked() {
            return;
        }
        let ids = selected_short_ids(&selected_ids.get_untracked());
        if ids.is_empty() {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        batch_busy.set(true);
        let req = BatchImageIdsRequest { image_ids: ids };
        spawn_local(async move {
            let res = api::batch_restore_images(&req, &csrf).await;
            let _ = batch_busy.try_set(false);
            match res {
                Ok(out) => {
                    let msg = format_batch_toast("已恢复", "Restored", out.succeeded, out.skipped);
                    let _ = selected_ids.try_set(BTreeSet::new());
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, msg);
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let save_edit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(detail) = selected.get_untracked() else {
            return;
        };
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let vis = ImageVisibility::from_str(&edit_visibility.get_untracked()).ok();
        let req = UpdateImageRequest {
            visibility: vis,
            original_filename: opt_nonempty(edit_filename.get_untracked()),
            expires_in_seconds: parse_positive_u64(&edit_ttl.get_untracked()).map(Some),
        };
        let id = detail.id.to_string();
        spawn_local(async move {
            match api::update_image(&id, &req, &csrf).await {
                Ok(updated) => {
                    let _ = edit_filename.try_set(updated.filename.clone());
                    let _ = edit_visibility.try_set(updated.visibility.as_str().to_string());
                    let _ = edit_ttl.try_set(String::new());
                    let _ = selected.try_set(Some(updated));
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("已更新图片信息", "Image updated"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let add_to_album = move |_| {
        let Some(detail) = selected.get_untracked() else {
            return;
        };
        let Ok(alb_id) = ShortId::parse(target_album_add.get_untracked().trim()) else {
            return;
        };
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let req = AlbumImageModifyRequest {
            image_ids: vec![detail.id.clone()],
        };
        let img_id = detail.id.to_string();
        spawn_local(async move {
            match api::add_album_images(alb_id.as_str(), &req, &csrf).await {
                Ok(_) => {
                    state.toast(ToastKind::Success, pick_untracked("已加入相册", "Added to album"));
                    if let Ok(refreshed) = api::get_image(&img_id).await {
                        let _ = selected.try_set(Some(refreshed));
                    }
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let create_share_link = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        let Some(detail) = selected.get_untracked() else {
            return;
        };
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let req = CreateShareLinkRequest {
            target_type: ShareTargetType::Image,
            target_id: detail.id.clone(),
            password: opt_nonempty(share_password.get_untracked()),
            expires_in_seconds: parse_positive_u64(&share_ttl.get_untracked()),
        };
        spawn_local(async move {
            match api::create_share(&req, &csrf).await {
                Ok(share) => {
                    let _ = created_share_url.try_set(Some(share.share_url));
                    let _ = share_password.try_set(String::new());
                    state.toast(ToastKind::Success, pick_untracked("已创建分享链接", "Share link created"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let delete_current = move |_| {
        let Some(detail) = selected.get_untracked() else {
            return;
        };
        let msg = pick_untracked("确认删除这张图片？关联分享链接也将立即撤销。", "Delete this image? Related share links will be revoked.");
        if !js::confirm(msg) {
            return;
        }
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        let id = detail.id.to_string();
        spawn_local(async move {
            match api::delete_image(&id, &csrf).await {
                Ok(_) => {
                    let _ = drawer_open.try_set(false);
                    let _ = drawer_error.try_set(None);
                    let _ = selected.try_set(None);
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(ToastKind::Success, pick_untracked("图片已删除", "Image deleted"));
                }
                Err(err) => state.handle_api_error(&err),
            }
        });
    };

    let restore_current = move |_| {
        if restore_busy.get_untracked() {
            return;
        }
        let Some(detail) = selected.get_untracked() else {
            return;
        };
        let Some(csrf) = state.csrf_token() else {
            return;
        };
        restore_busy.set(true);
        drawer_error.set(None);
        let id = detail.id.to_string();
        spawn_local(async move {
            let res = api::restore_image(&id, &csrf).await;
            let _ = restore_busy.try_set(false);
            match res {
                Ok(_) => {
                    let _ = drawer_open.try_set(false);
                    let _ = drawer_error.try_set(None);
                    let _ = selected.try_set(None);
                    let _ = reload_tick.try_update(|v| *v = v.wrapping_add(1));
                    state.toast(
                        ToastKind::Success,
                        pick_untracked(
                            "图片已恢复（关联分享链接需重新创建）",
                            "Image restored (share links remain revoked)",
                        ),
                    );
                }
                Err(err) => {
                    if err.status == 409 {
                        let en = !pick_untracked("", "1").is_empty();
                        let detail_msg = err.display_message();
                        let msg = if en {
                            format!("Cannot restore (409): {detail_msg}")
                        } else {
                            format!("无法恢复（409）：{detail_msg}")
                        };
                        let _ = drawer_error.try_set(Some(msg.clone()));
                        state.toast(ToastKind::Error, msg);
                    } else {
                        let _ = drawer_error.try_set(Some(err.display_message()));
                        state.handle_api_error(&err);
                    }
                }
            }
        });
    };

    let on_search = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        page_num.set(1);
        applied_keyword.set(keyword.get_untracked());
    };

    view! {
        <div class="page-header">
            <div class="page-header-left">
                <div class="section-label">
                    <span class="section-num">"03"</span>
                    <span class="section-dash" />
                    <span>{move || pick("图库", "GALLERY")}</span>
                </div>
                <h1 class="page-title">{move || t!(i18n, nav_images)}</h1>
                <p class="page-subtitle">
                    {move || data.get().map(|p| format!("{} {}", p.total, pick("张图片", "images"))).unwrap_or_default()}
                </p>
            </div>
            <div class="btn-group">
                <button
                    type="button"
                    class=move || if batch_mode.get() { "btn btn-sm btn-primary" } else { "btn btn-sm" }
                    on:click=move |_| {
                        let next = !batch_mode.get_untracked();
                        batch_mode.set(next);
                        if !next {
                            selected_ids.set(BTreeSet::new());
                        }
                    }
                >
                    {move || if batch_mode.get() { pick("退出批量", "Exit batch") } else { pick("批量管理", "Batch edit") }}
                </button>
                <button type="button" class="btn btn-sm" on:click=move |_| reload_tick.update(|v| *v = v.wrapping_add(1))>
                    {move || t!(i18n, refresh)}
                </button>
            </div>
        </div>

        <form class="toolbar" on:submit=on_search>
            <input
                type="text"
                class="input"
                style="min-width: 220px;"
                placeholder=move || pick("按文件名关键词搜索…", "Search filename…")
                prop:value=move || keyword.get()
                on:input=move |ev| keyword.set(event_target_value(&ev))
            />
            <select
                class="select"
                prop:value=move || vis_filter.get()
                on:change=move |ev| {
                    vis_filter.set(event_target_value(&ev));
                    page_num.set(1);
                }
            >
                <option value="">{move || pick("全部可见性", "All visibility")}</option>
                <option value="public">{move || t!(i18n, public)}</option>
                <option value="private">{move || t!(i18n, private)}</option>
            </select>
            <select
                class="select"
                prop:value=move || state_filter.get()
                on:change=move |ev| {
                    state_filter.set(event_target_value(&ev));
                    page_num.set(1);
                }
            >
                <option value="">{move || pick("全部有效状态", "Active (default)")}</option>
                <option value="active">"active"</option>
                <option value="quarantined">"quarantined"</option>
                <option value="expired">"expired"</option>
                <option value="deleted">"deleted"</option>
            </select>
            <select
                class="select"
                prop:value=move || album_filter.get()
                on:change=move |ev| {
                    let next = event_target_value(&ev);
                    album_filter.set(next.clone());
                    batch_album_id.set(next);
                    page_num.set(1);
                }
            >
                <option value="">{move || pick("全部相册", "All albums")}</option>
                <For
                    each=move || albums.get()
                    key=|a| a.id.to_string()
                    children=move |alb| {
                        view! { <option value=alb.id.to_string()>{alb.name}</option> }
                    }
                />
            </select>
            <button type="submit" class="btn btn-primary btn-sm">{move || t!(i18n, search)}</button>
        </form>

        <Show when=move || state_filter.get() == "deleted">
            <div class="alert alert-info mb-3">
                {move || pick(
                    "已删除图片在宽限期内可恢复，关联分享链接需重新创建。",
                    "Deleted images can be restored within the grace window; share links stay revoked.",
                )}
            </div>
        </Show>

        <Show when=move || batch_mode.get() || !selected_ids.get().is_empty()>
            <div class="batch-bar">
                <div class="batch-bar-group">
                    <span class="batch-count">
                        {move || format!("{} {}", pick("已选", "Selected"), selected_ids.get().len())}
                    </span>
                    <button type="button" class="btn btn-sm" on:click=select_all_page>
                        {move || pick("全选本页", "Select page")}
                    </button>
                    <button
                        type="button"
                        class="btn btn-sm"
                        disabled=move || selected_ids.get().is_empty()
                        on:click=clear_selection
                    >
                        {move || pick("清空", "Clear")}
                    </button>
                </div>

                <div class="batch-bar-group">
                    <select
                        class="select"
                        prop:value=move || batch_visibility.get()
                        on:change=move |ev| batch_visibility.set(event_target_value(&ev))
                    >
                        <option value="">{move || pick("可见性不变", "Visibility: keep")}</option>
                        <option value="public">{move || t!(i18n, public)}</option>
                        <option value="private">{move || t!(i18n, private)}</option>
                    </select>
                    <select
                        class="select"
                        prop:value=move || batch_ttl.get()
                        on:change=move |ev| batch_ttl.set(event_target_value(&ev))
                    >
                        <option value="">{move || pick("TTL 不变", "TTL: keep")}</option>
                        <option value="clear">{move || pick("清除过期", "Clear expiry")}</option>
                        <option value="3600">{move || pick("1 小时", "1 hour")}</option>
                        <option value="86400">{move || pick("1 天", "1 day")}</option>
                        <option value="604800">{move || pick("7 天", "7 days")}</option>
                        <option value="2592000">{move || pick("30 天", "30 days")}</option>
                    </select>
                    <button
                        type="button"
                        class="btn btn-sm btn-primary"
                        disabled=move || batch_busy.get() || selected_ids.get().is_empty()
                        on:click=apply_batch_edit
                    >
                        {move || pick("应用编辑", "Apply")}
                    </button>
                </div>

                <div class="batch-bar-group">
                    <select
                        class="select"
                        prop:value=move || batch_album_id.get()
                        on:change=move |ev| batch_album_id.set(event_target_value(&ev))
                    >
                        <option value="">{move || pick("选择相册…", "Select album…")}</option>
                        <For
                            each=move || albums.get()
                            key=|a| a.id.to_string()
                            children=move |alb| {
                                view! { <option value=alb.id.to_string()>{alb.name}</option> }
                            }
                        />
                    </select>
                    <button
                        type="button"
                        class="btn btn-sm"
                        disabled=move || batch_busy.get() || selected_ids.get().is_empty()
                        on:click=apply_batch_add_album
                    >
                        {move || pick("加入相册", "Add to album")}
                    </button>
                    <button
                        type="button"
                        class="btn btn-sm"
                        disabled=move || batch_busy.get() || selected_ids.get().is_empty()
                        on:click=apply_batch_remove_album
                    >
                        {move || pick("移出相册", "Remove from album")}
                    </button>
                </div>

                <div class="batch-bar-group">
                    <button
                        type="button"
                        class="btn btn-sm"
                        disabled=move || selected_ids.get().is_empty()
                        on:click=move |_| copy_selected_links(false)
                    >
                        {move || pick("复制直链", "Copy URLs")}
                    </button>
                    <button
                        type="button"
                        class="btn btn-sm"
                        disabled=move || selected_ids.get().is_empty()
                        on:click=move |_| copy_selected_links(true)
                    >
                        {move || pick("复制 MD", "Copy MD")}
                    </button>
                    <Show
                        when=move || state_filter.get() == "deleted"
                        fallback=move || view! {
                            <button
                                type="button"
                                class="btn btn-sm btn-danger"
                                disabled=move || batch_busy.get() || selected_ids.get().is_empty()
                                on:click=apply_batch_delete
                            >
                                {move || pick("批量删除", "Delete selected")}
                            </button>
                        }
                    >
                        <button
                            type="button"
                            class="btn btn-sm btn-primary"
                            disabled=move || batch_busy.get() || selected_ids.get().is_empty()
                            on:click=apply_batch_restore
                        >
                            {move || pick("批量恢复", "Restore selected")}
                        </button>
                    </Show>
                </div>
            </div>
        </Show>

        <Show when=move || loading.get() && data.get().is_none()>
            <div class="loading-center">{move || t!(i18n, loading)}</div>
        </Show>

        {move || {
            let Some(page) = data.get() else {
                return ().into_any();
            };
            if page.items.is_empty() {
                return view! { <div class="empty-state">{move || t!(i18n, empty)}</div> }.into_any();
            }
            let cur_page = page.page;
            let total_pages = page.total_pages.max(1);
            view! {
                <div>
                    <div class="image-grid">
                        {page.items.into_iter().map(|img| {
                            let id = img.id.to_string();
                            let id_card = id.clone();
                            let id_chk = id.clone();
                            let id_sel = id.clone();
                            let id_checked = id.clone();
                            let thumb = img.thumbnail_url.clone();
                            let fname = img.filename.clone();
                            let vis_cls = visibility_badge_class(img.visibility);
                            let st_cls = image_state_badge_class(img.state);
                            view! {
                                <div
                                    class=move || if selected_ids.get().contains(&id_sel) { "image-card image-card-selected" } else { "image-card" }
                                    on:click=move |_| {
                                        if batch_mode.get_untracked() {
                                            toggle_select(id_card.clone());
                                        } else {
                                            open_detail(id_card.clone());
                                        }
                                    }
                                >
                                    <label class="card-select-box" on:click=move |ev| ev.stop_propagation()>
                                        <input
                                            type="checkbox"
                                            aria-label=fname.clone()
                                            prop:checked=move || selected_ids.get().contains(&id_checked)
                                            on:change=move |_| toggle_select(id_chk.clone())
                                        />
                                    </label>
                                    <div class="image-card-badges">
                                        <span class=vis_cls>{img.visibility.as_str()}</span>
                                        {(img.state != ImageState::Active).then(|| view! {
                                            <span class=st_cls>{img.state.as_str()}</span>
                                        })}
                                    </div>
                                    <img src=thumb alt=fname.clone() loading="lazy" class="image-card-thumb" />
                                    <div class="image-card-body">
                                        <div class="image-card-title">{fname}</div>
                                        <div class="image-card-meta">
                                            <span>{format_dimensions(img.width, img.height)}</span>
                                            <span>{format_bytes(img.size)}</span>
                                        </div>
                                    </div>
                                </div>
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
                        <span>{format!("{cur_page} / {total_pages}")}</span>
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

        // Detail drawer
        <Show when=move || drawer_open.get()>
            <div class="overlay overlay-drawer" on:click=move |_| drawer_open.set(false)>
                <div
                    class="drawer"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || pick("图片详情", "Image Details")
                    on:click=move |ev| ev.stop_propagation()
                >
                    <div class="modal-header">
                        <h2 class="modal-title">{move || pick("图片详情", "Image Details")}</h2>
                        <button type="button" class="btn btn-sm btn-ghost" on:click=move |_| drawer_open.set(false)>"×"</button>
                    </div>

                    <Show when=move || drawer_loading.get()>
                        <div class="loading-center">{move || t!(i18n, loading)}</div>
                    </Show>

                    {move || selected.get().map(|d| {
                        let preview = d.medium_url.clone();
                        let viewer = d.viewer_url.clone();
                        let url = d.url.clone();
                        let md = d.links.markdown.clone();
                        let html = d.links.html.clone();
                        let bb = d.links.bbcode.clone();
                        let fname = d.filename.clone();
                        view! {
                            <div>
                                <img src=preview alt=fname class="drawer-preview" />
                                <div class="btn-group mb-3">
                                    <a href=viewer.clone() target="_blank" rel="noopener noreferrer" class="btn btn-sm btn-primary">
                                        {move || pick("打开看图页", "Open viewer")}
                                    </a>
                                    {(d.state == ImageState::Deleted).then(|| view! {
                                        <button
                                            type="button"
                                            class="btn btn-sm btn-primary"
                                            disabled=move || restore_busy.get()
                                            on:click=restore_current
                                        >
                                            {move || if restore_busy.get() { pick("恢复中…", "Restoring…") } else { pick("恢复", "Restore") }}
                                        </button>
                                    })}
                                    {(d.state != ImageState::Deleted).then(|| view! {
                                        <button type="button" class="btn btn-sm btn-danger" on:click=delete_current>
                                            {move || t!(i18n, delete)}
                                        </button>
                                    })}
                                </div>
                                {move || drawer_error.get().map(|msg| view! {
                                    <div class="alert alert-error mb-3" role="alert">{msg}</div>
                                })}

                                <div class="card-compact mb-3">
                                    <div class="section-label">
                                        <span class="section-num">"01"</span>
                                        <span class="section-dash" />
                                        <span>{move || pick("快捷复制", "QUICK COPY")}</span>
                                    </div>
                                    <CopyRow label="URL" value=url />
                                    <CopyRow label="Markdown" value=md />
                                    <CopyRow label="HTML" value=html />
                                    <CopyRow label="BBCode" value=bb />
                                    <CopyRow label="Viewer" value=viewer />
                                </div>

                                <div class="card-compact mb-3">
                                    <div class="section-label">
                                        <span class="section-num">"02"</span>
                                        <span class="section-dash" />
                                        <span>{move || pick("元数据", "METADATA")}</span>
                                    </div>
                                    <div class="kv-row"><span class="kv-key">"ID"</span><span class="mono">{d.id.to_string()}</span></div>
                                    <div class="kv-row"><span class="kv-key">"MIME"</span><span class="mono">{d.mime}</span></div>
                                    <div class="kv-row"><span class="kv-key">{move || pick("尺寸 / 大小", "Dims / Size")}</span><span class="mono">{format!("{} · {}", format_dimensions(d.width, d.height), format_bytes(d.size))}</span></div>
                                    <div class="kv-row"><span class="kv-key">"BLAKE3"</span><span class="kv-val mono">{d.blake3}</span></div>
                                    <div class="kv-row"><span class="kv-key">"SHA-256"</span><span class="kv-val mono">{d.sha256}</span></div>
                                    <div class="kv-row"><span class="kv-key">{move || pick("过期时间", "Expires")}</span><span class="mono">{short_opt_time(d.expires_at.as_deref())}</span></div>
                                    <div class="kv-row"><span class="kv-key">{move || t!(i18n, created_at)}</span><span class="mono">{short_time(&d.created_at)}</span></div>
                                </div>

                                <form class="card-compact mb-3" on:submit=save_edit>
                                    <div class="section-label">
                                        <span class="section-num">"03"</span>
                                        <span class="section-dash" />
                                        <span>{move || t!(i18n, edit)}</span>
                                    </div>
                                    <div class="field">
                                        <label>{move || pick("显示文件名", "Display filename")}</label>
                                        <input
                                            type="text"
                                            class="input"
                                            prop:value=move || edit_filename.get()
                                            on:input=move |ev| edit_filename.set(event_target_value(&ev))
                                        />
                                    </div>
                                    <div class="grid-2">
                                        <div class="field">
                                            <label>{move || t!(i18n, visibility)}</label>
                                            <select
                                                class="select"
                                                prop:value=move || edit_visibility.get()
                                                on:change=move |ev| edit_visibility.set(event_target_value(&ev))
                                            >
                                                <option value="public">{move || t!(i18n, public)}</option>
                                                <option value="private">{move || t!(i18n, private)}</option>
                                            </select>
                                        </div>
                                        <div class="field">
                                            <label>{move || pick("重设 TTL", "Reset TTL")}</label>
                                            <select
                                                class="select"
                                                prop:value=move || edit_ttl.get()
                                                on:change=move |ev| edit_ttl.set(event_target_value(&ev))
                                            >
                                                <option value="">{move || pick("保持不变", "Keep unchanged")}</option>
                                                <option value="3600">{move || pick("1 小时", "1 hour")}</option>
                                                <option value="86400">{move || pick("1 天", "1 day")}</option>
                                                <option value="604800">{move || pick("7 天", "7 days")}</option>
                                                <option value="2592000">{move || pick("30 天", "30 days")}</option>
                                            </select>
                                        </div>
                                    </div>
                                    <button type="submit" class="btn btn-primary btn-sm">{move || t!(i18n, save)}</button>
                                </form>

                                <div class="card-compact mb-3">
                                    <div class="section-label">
                                        <span class="section-num">"04"</span>
                                        <span class="section-dash" />
                                        <span>{move || pick("加入相册", "ADD TO ALBUM")}</span>
                                    </div>
                                    <div class="btn-group" style="width: 100%;">
                                        <select
                                            class="select"
                                            style="flex: 1;"
                                            prop:value=move || target_album_add.get()
                                            on:change=move |ev| target_album_add.set(event_target_value(&ev))
                                        >
                                            <option value="">{move || pick("选择相册…", "Select album…")}</option>
                                            <For
                                                each=move || albums.get()
                                                key=|a| a.id.to_string()
                                                children=move |alb| {
                                                    view! { <option value=alb.id.to_string()>{alb.name}</option> }
                                                }
                                            />
                                        </select>
                                        <button type="button" class="btn btn-sm" on:click=add_to_album>{move || pick("添加", "Add")}</button>
                                    </div>
                                </div>

                                <form class="card-compact" on:submit=create_share_link>
                                    <div class="section-label">
                                        <span class="section-num">"05"</span>
                                        <span class="section-dash" />
                                        <span>{move || pick("创建分享链接", "CREATE SHARE LINK")}</span>
                                    </div>
                                    <div class="grid-2">
                                        <div class="field">
                                            <label>{move || pick("访问密码 (可选)", "Password (optional)")}</label>
                                            <input
                                                type="password"
                                                class="input"
                                                prop:value=move || share_password.get()
                                                on:input=move |ev| share_password.set(event_target_value(&ev))
                                            />
                                        </div>
                                        <div class="field">
                                            <label>{move || pick("有效期 (秒, 可选)", "TTL secs (optional)")}</label>
                                            <input
                                                type="number"
                                                class="input"
                                                min="1"
                                                placeholder="86400"
                                                prop:value=move || share_ttl.get()
                                                on:input=move |ev| share_ttl.set(event_target_value(&ev))
                                            />
                                        </div>
                                    </div>
                                    <button type="submit" class="btn btn-primary btn-sm">{move || pick("生成分享", "Generate share")}</button>
                                    {move || created_share_url.get().map(|surl| {
                                        let cp = surl.clone();
                                        view! {
                                            <div class="alert alert-success mt-2" style="margin-bottom:0;">
                                                <div class="mono" style="word-break:break-all;">{surl}</div>
                                                <button
                                                    type="button"
                                                    class="btn btn-sm mt-2"
                                                    on:click=move |_| copy_with_toast(state, cp.clone(), pick_untracked("已复制分享链接", "Copied share URL"), pick_untracked("复制失败", "Copy failed"))
                                                >
                                                    {move || t!(i18n, copy)}
                                                </button>
                                            </div>
                                        }
                                    })}
                                </form>
                            </div>
                        }
                    })}
                </div>
            </div>
        </Show>
    }
}

#[component]
fn CopyRow(label: &'static str, value: String) -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();
    let val_copy = value.clone();
    view! {
        <div class="copy-row">
            <span class="copy-row-label">{label}</span>
            <input type="text" class="input mono" readonly=true prop:value=value />
            <button
                type="button"
                class="btn btn-sm"
                on:click=move |_| {
                    copy_with_toast(
                        state,
                        val_copy.clone(),
                        pick_untracked("已复制", "Copied"),
                        pick_untracked("复制失败", "Copy failed"),
                    );
                }
            >
                {move || t!(i18n, copy)}
            </button>
        </div>
    }
}
