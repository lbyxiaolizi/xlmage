//! `/history` — Browser-local guest upload history backed by `localStorage`
//! (stores only user's own uploaded metadata + `delete_hash`; never admin creds/API tokens).

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos_router::components::A;

use crate::api;
use crate::components::{ConfirmModal, LightboxItem, LightboxModal};
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::js::{self, LocalUploadRecord};
use crate::routes;
use crate::state::{AuthState, ToastKind, use_app_state};
use crate::util::{copy_with_toast, format_bytes, format_dimensions, mime_short_label, short_opt_time, short_time};

#[component]
pub fn HistoryPage() -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let records = RwSignal::new(js::load_guest_history());
    let keyword = RwSignal::new(String::new());
    let lightbox_idx = RwSignal::new(Option::<usize>::None);

    // Delete single remote image confirmation modal
    let delete_target = RwSignal::new(Option::<(String, String, String)>::None); // (id, filename, delete_hash)
    let delete_modal_open = RwSignal::new(false);
    let delete_busy = RwSignal::new(false);

    // Clear all local history confirmation modal
    let clear_modal_open = RwSignal::new(false);
    let clear_busy = RwSignal::new(false);

    let filtered = Memo::new(move |_| {
        let q = keyword.get().trim().to_lowercase();
        records
            .get()
            .into_iter()
            .filter(|rec| {
                q.is_empty()
                    || rec.filename.to_lowercase().contains(&q)
                    || rec.id.to_lowercase().contains(&q)
            })
            .collect::<Vec<LocalUploadRecord>>()
    });

    let lightbox_items = Signal::derive(move || {
        filtered
            .get()
            .into_iter()
            .map(LightboxItem::from)
            .collect::<Vec<_>>()
    });

    let on_confirm_delete = Callback::new(move |()| {
        let Some((id, _fname, token)) = delete_target.get_untracked() else {
            return;
        };
        delete_busy.set(true);
        spawn_local(async move {
            let res = api::delete_image_by_token(&token).await;
            let _ = delete_busy.try_set(false);
            match res {
                Ok(_) => {
                    let next = js::remove_guest_history(&id);
                    let _ = records.try_set(next);
                    let _ = delete_modal_open.try_set(false);
                    let _ = delete_target.try_set(None);
                    state.toast(
                        ToastKind::Success,
                        pick_untracked("远端图片已删除并清理本地记录", "Remote image deleted and removed locally"),
                    );
                }
                Err(err) if err.status == 404 => {
                    let next = js::remove_guest_history(&id);
                    let _ = records.try_set(next);
                    let _ = delete_modal_open.try_set(false);
                    let _ = delete_target.try_set(None);
                    state.toast(
                        ToastKind::Warning,
                        pick_untracked("远端图片已不存在，已清理本地记录", "Remote image already gone; local entry removed"),
                    );
                }
                Err(err) => {
                    state.toast(ToastKind::Error, err.display_message());
                }
            }
        });
    });

    let on_confirm_clear = Callback::new(move |()| {
        js::clear_guest_history();
        records.set(Vec::new());
        clear_modal_open.set(false);
        state.toast(
            ToastKind::Success,
            pick_untracked("已清空当前浏览器本地记录", "Local browser history cleared"),
        );
    });

    let delete_title = Signal::derive(move || pick("确认删除远端图片", "Delete remote image").to_string());
    let delete_msg = Signal::derive(move || {
        let fname = delete_target
            .get()
            .map(|(_, f, _)| f)
            .unwrap_or_default();
        if crate::i18n::is_en() {
            format!("Delete \"{fname}\" on the server via its deletion token and remove it from local history? This cannot be undone.")
        } else {
            format!("确认使用删除凭证删除远端图片「{fname}」并移除本地记录？此操作不可撤销。")
        }
    });
    let delete_btn = Signal::derive(move || pick("确认删除", "Delete remotely").to_string());

    let clear_title = Signal::derive(move || pick("清空本地记录", "Clear local history").to_string());
    let clear_msg = Signal::derive(move || {
        pick(
            "仅清除当前浏览器中的本地记录，不会删除已上传到服务端的图片。",
            "This only clears records stored in this browser. Uploaded images on the server are NOT deleted.",
        )
        .to_string()
    });
    let clear_btn = Signal::derive(move || pick("清空记录", "Clear").to_string());

    let is_authenticated = move || matches!(state.auth.get(), AuthState::Authenticated(_));

    view! {
        <div class="public-page">
            <div class="page-header">
                <div class="page-header-left">
                    <div class="section-label">
                        <span class="section-num">"03"</span>
                        <span class="section-dash" />
                        <span>{move || pick("本地记录", "LOCAL HISTORY")}</span>
                    </div>
                    <h1 class="page-title">{move || pick("上传历史", "Upload History")}</h1>
                    <p class="page-subtitle">
                        {move || format!(
                            "{} · {} {}",
                            pick("仅保存在当前浏览器，注册/登录后可云端管理", "Saved in this browser only; sign in for cloud library management"),
                            records.get().len(),
                            pick("条记录", "items")
                        )}
                    </p>
                </div>
                <div class="btn-group">
                    <Show when=is_authenticated>
                        <A href=routes::ADMIN_IMAGES attr:class="btn btn-sm btn-primary">
                            {move || pick("打开云端图库 →", "Cloud library →")}
                        </A>
                    </Show>
                    <A href=routes::PUBLIC_HOME attr:class="btn btn-sm">
                        {move || pick("继续上传", "Upload more")}
                    </A>
                    <button
                        type="button"
                        class="btn btn-sm btn-danger"
                        disabled=move || records.get().is_empty()
                        on:click=move |_| clear_modal_open.set(true)
                    >
                        {move || pick("清空本地记录", "Clear local")}
                    </button>
                </div>
            </div>

            <div class="alert alert-info mb-4">
                {move || pick(
                    "隐私说明：历史记录仅保存在本机 localStorage（仅含图片元数据与您自己上传获得的删除凭证），不会保存任何密码或 API Token。",
                    "Privacy notice: History lives strictly in localStorage (image metadata and your own deletion token only). No passwords or API tokens are ever stored.",
                )}
            </div>

            <div class="toolbar">
                <input
                    type="text"
                    class="input"
                    style="min-width: 240px;"
                    placeholder=move || pick("筛选文件名或短 ID…", "Filter by filename or ID…")
                    prop:value=move || keyword.get()
                    on:input=move |ev| keyword.set(event_target_value(&ev))
                />
            </div>

            {move || {
                let list = filtered.get();
                if list.is_empty() {
                    return view! {
                        <div class="empty-state">
                            <p style="margin: 0 0 12px;">
                                {move || if records.get().is_empty() {
                                    pick("当前浏览器尚无上传记录。", "No upload records in this browser yet.")
                                } else {
                                    pick("没有匹配的本地记录。", "No matching records.")
                                }}
                            </p>
                            <A href=routes::PUBLIC_HOME attr:class="btn btn-sm btn-primary">
                                {move || pick("前往首页上传", "Go to uploader")}
                            </A>
                        </div>
                    }.into_any();
                }

                view! {
                    <div class="history-list">
                        {list.into_iter().enumerate().map(|(idx, rec)| {
                            let thumb = rec.thumbnail_url.clone();
                            let fname = rec.filename.clone();
                            let mime_lbl = mime_short_label(&rec.mime);
                            let dims = format_dimensions(rec.width, rec.height);
                            let size_str = format_bytes(rec.size);
                            let ts = short_time(&rec.uploaded_at);
                            let exp = short_opt_time(rec.expires_at.as_deref());
                            let url = rec.url.clone();
                            let md = rec.markdown.clone();
                            let html = rec.html.clone();
                            let bb = rec.bbcode.clone();
                            let viewer = rec.viewer_url.clone();
                            let del_id = rec.id.clone();
                            let del_fname = rec.filename.clone();
                            let del_tok = rec.delete_hash.clone();

                            view! {
                                <article class="history-row">
                                    <button
                                        type="button"
                                        class="history-thumb-btn"
                                        aria-label=fname.clone()
                                        on:click=move |_| lightbox_idx.set(Some(idx))
                                    >
                                        <img src=thumb alt=fname.clone() loading="lazy" class="history-thumb" />
                                    </button>
                                    <div class="history-body">
                                        <div class="history-title-line">
                                            <span class="badge badge-primary">{mime_lbl}</span>
                                            <span class="history-name">{fname}</span>
                                        </div>
                                        <div class="upload-meta mono">
                                            <span>{rec.id}</span>
                                            <span>{format!("{dims} · {size_str}")}</span>
                                            <span>{format!("↑ {ts}")}</span>
                                            {(rec.expires_at.is_some()).then(|| view! {
                                                <span>{format!("TTL {exp}")}</span>
                                            })}
                                        </div>
                                        <div class="btn-group mt-2">
                                            <button type="button" class="btn btn-sm" on:click=move |_| copy_with_toast(state, url.clone(), pick_untracked("已复制直链", "Copied URL"), pick_untracked("复制失败", "Copy failed"))>"Direct"</button>
                                            <button type="button" class="btn btn-sm" on:click=move |_| copy_with_toast(state, md.clone(), pick_untracked("已复制 Markdown", "Copied Markdown"), pick_untracked("复制失败", "Copy failed"))>"MD"</button>
                                            <button type="button" class="btn btn-sm" on:click=move |_| copy_with_toast(state, html.clone(), pick_untracked("已复制 HTML", "Copied HTML"), pick_untracked("复制失败", "Copy failed"))>"HTML"</button>
                                            <button type="button" class="btn btn-sm" on:click=move |_| copy_with_toast(state, bb.clone(), pick_untracked("已复制 BBCode", "Copied BBCode"), pick_untracked("复制失败", "Copy failed"))>"BBCode"</button>
                                            <a href=viewer target="_blank" rel="noopener noreferrer" class="btn btn-sm">
                                                {move || pick("看图页", "Viewer")}
                                            </a>
                                            {del_tok.map(|tok| {
                                                let id_c = del_id.clone();
                                                let fn_c = del_fname.clone();
                                                view! {
                                                    <button
                                                        type="button"
                                                        class="btn btn-sm btn-danger"
                                                        on:click=move |_| {
                                                            delete_target.set(Some((id_c.clone(), fn_c.clone(), tok.clone())));
                                                            delete_modal_open.set(true);
                                                        }
                                                    >
                                                        {move || t!(i18n, delete)}
                                                    </button>
                                                }
                                            })}
                                        </div>
                                    </div>
                                </article>
                            }
                        }).collect_view()}
                    </div>
                }.into_any()
            }}
        </div>

        <LightboxModal items=lightbox_items active_index=lightbox_idx />

        <ConfirmModal
            open=delete_modal_open
            title=delete_title
            message=delete_msg
            confirm_label=delete_btn
            busy=delete_busy
            danger=true
            on_confirm=on_confirm_delete
        />

        <ConfirmModal
            open=clear_modal_open
            title=clear_title
            message=clear_msg
            confirm_label=clear_btn
            busy=clear_busy
            danger=true
            on_confirm=on_confirm_clear
        />
    }
}
