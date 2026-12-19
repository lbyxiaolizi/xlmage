//! `/admin/upload` — Authenticated batch uploader powered by the shared `upload_engine`.

use leptos::prelude::*;

use crate::i18n::{pick, t, use_i18n};
use crate::upload_engine::UploadWorkbench;

#[component]
pub fn UploadPage() -> impl IntoView {
    let i18n = use_i18n();

    view! {
        <div class="page-header">
            <div class="page-header-left">
                <div class="section-label">
                    <span class="section-num">"02"</span>
                    <span class="section-dash" />
                    <span>{move || pick("批量上传", "UPLOAD")}</span>
                </div>
                <h1 class="page-title">{move || t!(i18n, nav_upload)}</h1>
                <p class="page-subtitle">
                    {move || pick("支持拖拽、剪贴板粘贴与批量队列（并发上限 2）", "Drag & drop, clipboard paste, and batch queue (max concurrency 2)")}
                </p>
            </div>
        </div>

        <UploadWorkbench allow_auth_options=true record_history=false compact=false />
    }
}
