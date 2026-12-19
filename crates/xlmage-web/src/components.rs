//! Shared Swiss UI primitives: `CopyRow`, centered `ConfirmModal`, and `LightboxModal`.

use leptos::prelude::*;
use xlmage_shared::PublicImageDto;

use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::js::{ListenerGuard, LocalUploadRecord};
use crate::state::use_app_state;
use crate::util::{copy_with_toast, format_bytes, format_dimensions, mime_short_label, short_time};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LightboxItem {
    pub id: String,
    pub filename: String,
    pub mime: String,
    pub size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    pub is_animated: bool,
    pub url: String,
    pub viewer_url: String,
    pub medium_url: String,
    pub markdown: String,
    pub html: String,
    pub bbcode: String,
    pub timestamp: String,
}

impl From<PublicImageDto> for LightboxItem {
    fn from(img: PublicImageDto) -> Self {
        Self {
            id: img.id.to_string(),
            filename: img.filename,
            mime: img.mime,
            size: img.size,
            width: img.width,
            height: img.height,
            is_animated: img.is_animated,
            url: img.url,
            viewer_url: img.viewer_url,
            medium_url: img.medium_url,
            markdown: img.links.markdown,
            html: img.links.html,
            bbcode: img.links.bbcode,
            timestamp: img.created_at,
        }
    }
}

impl From<LocalUploadRecord> for LightboxItem {
    fn from(rec: LocalUploadRecord) -> Self {
        Self {
            id: rec.id,
            filename: rec.filename,
            mime: rec.mime,
            size: rec.size,
            width: rec.width,
            height: rec.height,
            is_animated: rec.is_animated,
            url: rec.url,
            viewer_url: rec.viewer_url,
            medium_url: rec.medium_url,
            markdown: rec.markdown,
            html: rec.html,
            bbcode: rec.bbcode,
            timestamp: rec.uploaded_at,
        }
    }
}

#[component]
pub fn CopyRow(label: &'static str, value: String) -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();
    let v_copy = value.clone();
    view! {
        <div class="copy-row">
            <span class="copy-row-label">{label}</span>
            <input
                type="text"
                class="input mono"
                readonly=true
                style="padding: 5px 8px; font-size: 12px;"
                prop:value=value
            />
            <button
                type="button"
                class="btn btn-sm"
                on:click=move |_| {
                    copy_with_toast(
                        state,
                        v_copy.clone(),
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

/// Centered Swiss image lightbox supporting `←` / `→` / `Escape` keyboard controls,
/// full-color un-filtered image preview, metadata summary, and one-click link copying.
#[component]
pub fn LightboxModal(
    items: Signal<Vec<LightboxItem>>,
    active_index: RwSignal<Option<usize>>,
) -> impl IntoView {
    let i18n = use_i18n();

    let key_guard: StoredValue<Option<ListenerGuard>, LocalStorage> =
        StoredValue::new_local(Some(ListenerGuard::window_keydown(move |ev| {
            let Some(idx) = active_index.try_get_untracked().flatten() else {
                return;
            };
            let len = items.try_with_untracked(|v| v.len()).unwrap_or(0);
            match ev.key().as_str() {
                "Escape" => {
                    ev.prevent_default();
                    let _ = active_index.try_set(None);
                }
                "ArrowLeft" if idx > 0 => {
                    ev.prevent_default();
                    let _ = active_index.try_set(Some(idx - 1));
                }
                "ArrowRight" if idx + 1 < len => {
                    ev.prevent_default();
                    let _ = active_index.try_set(Some(idx + 1));
                }
                _ => {}
            }
        })));
    on_cleanup(move || {
        let _ = key_guard.try_update_value(|g| {
            let _ = g.take();
        });
    });

    view! {
        <Show when=move || active_index.get().is_some()>
            {move || {
                let Some(idx) = active_index.get() else {
                    return ().into_any();
                };
                let list = items.get();
                let total = list.len();
                let Some(item) = list.get(idx).cloned() else {
                    return ().into_any();
                };
                let mime_badge = mime_short_label(&item.mime);
                let dims = format_dimensions(item.width, item.height);
                let size_text = format_bytes(item.size);
                let ts_text = short_time(&item.timestamp);
                let has_prev = idx > 0;
                let has_next = idx + 1 < total;
                let viewer_url = item.viewer_url.clone();

                view! {
                    <div
                        class="overlay"
                        on:click=move |_| active_index.set(None)
                    >
                        <div
                            class="modal modal-lightbox"
                            role="dialog"
                            aria-modal="true"
                            aria-label=item.filename.clone()
                            on:click=move |ev| ev.stop_propagation()
                        >
                            <div class="modal-header">
                                <div class="lightbox-header-meta">
                                    <span class="badge badge-primary">{mime_badge}</span>
                                    {item.is_animated.then(|| view! { <span class="badge badge-warning">"ANIM"</span> })}
                                    <h2 class="modal-title">{item.filename.clone()}</h2>
                                </div>
                                <div class="btn-group">
                                    <span class="lightbox-counter mono">{format!("{} / {}", idx + 1, total)}</span>
                                    <button
                                        type="button"
                                        class="btn btn-sm"
                                        disabled={!has_prev}
                                        aria-label=move || pick("上一张", "Previous")
                                        on:click=move |_| {
                                            if idx > 0 {
                                                active_index.set(Some(idx - 1));
                                            }
                                        }
                                    >
                                        "←"
                                    </button>
                                    <button
                                        type="button"
                                        class="btn btn-sm"
                                        disabled={!has_next}
                                        aria-label=move || pick("下一张", "Next")
                                        on:click=move |_| {
                                            if idx + 1 < total {
                                                active_index.set(Some(idx + 1));
                                            }
                                        }
                                    >
                                        "→"
                                    </button>
                                    <button
                                        type="button"
                                        class="btn btn-sm btn-ghost"
                                        aria-label=move || pick("关闭", "Close")
                                        on:click=move |_| active_index.set(None)
                                    >
                                        "×"
                                    </button>
                                </div>
                            </div>

                            <div class="lightbox-layout">
                                <div class="lightbox-stage">
                                    <img
                                        src=item.medium_url.clone()
                                        alt=item.filename.clone()
                                        class="lightbox-image"
                                    />
                                </div>
                                <div class="lightbox-sidebar">
                                    <div class="section-label">
                                        <span class="section-num">"01"</span>
                                        <span class="section-dash" />
                                        <span>{move || pick("快捷复制", "QUICK COPY")}</span>
                                    </div>
                                    <CopyRow label="URL" value=item.url.clone() />
                                    <CopyRow label="Markdown" value=item.markdown.clone() />
                                    <CopyRow label="HTML" value=item.html.clone() />
                                    <CopyRow label="BBCode" value=item.bbcode.clone() />

                                    <div class="card-compact mt-3">
                                        <div class="kv-row">
                                            <span class="kv-key">"ID"</span>
                                            <span class="mono">{item.id.clone()}</span>
                                        </div>
                                        <div class="kv-row">
                                            <span class="kv-key">"MIME"</span>
                                            <span class="mono">{item.mime.clone()}</span>
                                        </div>
                                        <div class="kv-row">
                                            <span class="kv-key">{move || pick("尺寸 / 大小", "Dims / Size")}</span>
                                            <span class="mono">{format!("{dims} · {size_text}")}</span>
                                        </div>
                                        <div class="kv-row">
                                            <span class="kv-key">{move || t!(i18n, created_at)}</span>
                                            <span class="mono">{ts_text}</span>
                                        </div>
                                    </div>

                                    <div class="btn-group mt-3">
                                        <a
                                            href=viewer_url
                                            target="_blank"
                                            rel="noopener noreferrer"
                                            class="btn btn-sm btn-primary"
                                        >
                                            {move || pick("打开看图页 (/i/…)", "Open viewer")}
                                        </a>
                                        <a
                                            href=item.url
                                            target="_blank"
                                            rel="noopener noreferrer"
                                            class="btn btn-sm"
                                        >
                                            {move || pick("查看原图", "Open original")}
                                        </a>
                                    </div>
                                    <div class="hint mt-2">
                                        {move || pick("键盘快捷键：← / → 切换 · Esc 关闭", "Shortcuts: ← / → navigate · Esc close")}
                                    </div>
                                </div>
                            </div>
                        </div>
                    </div>
                }.into_any()
            }}
        </Show>
    }
}

/// Centered Swiss confirmation dialog with `role="dialog" aria-modal="true"` and `Escape` close.
#[component]
pub fn ConfirmModal(
    open: RwSignal<bool>,
    title: Signal<String>,
    message: Signal<String>,
    confirm_label: Signal<String>,
    busy: RwSignal<bool>,
    danger: bool,
    on_confirm: Callback<()>,
) -> impl IntoView {
    let i18n = use_i18n();
    let key_guard: StoredValue<Option<ListenerGuard>, LocalStorage> =
        StoredValue::new_local(Some(ListenerGuard::window_keydown(move |ev| {
            if ev.key() == "Escape"
                && open.try_get_untracked().unwrap_or(false)
                && !busy.try_get_untracked().unwrap_or(false)
            {
                ev.prevent_default();
                let _ = open.try_set(false);
            }
        })));
    on_cleanup(move || {
        let _ = key_guard.try_update_value(|g| {
            let _ = g.take();
        });
    });

    view! {
        <Show when=move || open.get()>
            <div
                class="overlay"
                on:click=move |_| {
                    if !busy.get_untracked() {
                        open.set(false);
                    }
                }
            >
                <div
                    class="modal"
                    role="dialog"
                    aria-modal="true"
                    aria-label=move || title.get()
                    on:click=move |ev| ev.stop_propagation()
                >
                    <div class="modal-header">
                        <h2 class="modal-title">{move || title.get()}</h2>
                        <button
                            type="button"
                            class="btn btn-sm btn-ghost"
                            disabled=move || busy.get()
                            on:click=move |_| open.set(false)
                        >
                            "×"
                        </button>
                    </div>
                    <p style="margin: 0; line-height: 1.5;">{move || message.get()}</p>
                    <div class="modal-footer">
                        <button
                            type="button"
                            class=if danger { "btn btn-sm btn-danger" } else { "btn btn-sm btn-primary" }
                            disabled=move || busy.get()
                            on:click=move |_| on_confirm.run(())
                        >
                            {move || confirm_label.get()}
                        </button>
                        <button
                            type="button"
                            class="btn btn-sm"
                            disabled=move || busy.get()
                            on:click=move |_| open.set(false)
                        >
                            {move || t!(i18n, cancel)}
                        </button>
                    </div>
                </div>
            </div>
        </Show>
    }
}
