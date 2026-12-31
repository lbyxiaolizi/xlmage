//! Shared upload queue engine reused by both `/` (public portal workbench) and `/admin/upload`.
//!
//! Guarantees:
//! - Drag/drop, file picker, and `Ctrl/⌘+V` clipboard paste ingestion.
//! - Concurrency capped at `MAX_UPLOAD_CONCURRENCY = 2`.
//! - Real byte progress via `XMLHttpRequest.upload.onprogress` with owner-independent RAII handles.
//! - Optional `OffscreenCanvas` compression (`bitmap.close()` enforced inside `js.rs`).
//! - Optional single-thread BLAKE3 Worker (`/hasher/worker.js`):
//!   - Authenticated users perform full server dedup precheck (`POST /api/v1/upload/precheck`).
//!   - Anonymous guests compute local digest without issuing unauthenticated 401 prechecks.
//! - Optional `localStorage` guest history persistence (metadata + own `delete_hash` ONLY).

use std::collections::{HashMap, HashSet};
use std::str::FromStr;

use leptos::prelude::*;
use leptos::task::spawn_local;
use leptos::web_sys::{self, DragEvent, File, HtmlInputElement};
use xlmage_shared::{
    AlbumDto, ImageVisibility, ShortId, StorageStrategyDto, UploadDataDto, UploadFromUrlRequest,
    UploadInstantRequest, UploadPrecheckResponse,
};

use crate::api;
use crate::i18n::{pick, pick_untracked, t, use_i18n};
use crate::js::{self, ListenerGuard, UploadFormMeta, WorkerHandle, XhrHandle};
use crate::state::{AuthState, ToastKind, use_app_state};
use crate::util::{copy_with_toast, format_bytes, parse_i64, parse_positive_u64};

pub const MAX_UPLOAD_CONCURRENCY: usize = 2;

#[derive(Debug, Clone, PartialEq)]
pub enum UploadStatus {
    Queued,
    Compressing,
    Hashing(u8),
    Prechecking,
    Uploading(u8),
    Done(Box<UploadDataDto>),
    Failed(String),
    Cancelled,
}

impl UploadStatus {
    pub fn is_queued(&self) -> bool {
        matches!(self, Self::Queued)
    }

    pub fn is_active(&self) -> bool {
        matches!(
            self,
            Self::Queued
                | Self::Compressing
                | Self::Hashing(_)
                | Self::Prechecking
                | Self::Uploading(_)
        )
    }

    pub fn is_finished(&self) -> bool {
        matches!(self, Self::Done(_) | Self::Failed(_) | Self::Cancelled)
    }

    pub fn progress(&self) -> f64 {
        match self {
            Self::Queued | Self::Cancelled => 0.0,
            Self::Compressing => 0.1,
            Self::Hashing(p) | Self::Uploading(p) => (*p as f64) / 100.0,
            Self::Prechecking => 0.5,
            Self::Done(_) | Self::Failed(_) => 1.0,
        }
    }
}

#[derive(Clone)]
pub struct QueueItem {
    pub id: u32,
    pub name: String,
    pub size: u64,
    pub preview_url: String,
    pub status: RwSignal<UploadStatus>,
    pub precheck_hit: RwSignal<bool>,
    pub note: RwSignal<Option<String>>,
}

struct ActiveHandles {
    files: HashMap<u32, File>,
    xhrs: HashMap<u32, XhrHandle>,
    workers: HashMap<u32, WorkerHandle>,
    in_flight_ids: HashSet<u32>,
    urls: Vec<String>,
}

impl ActiveHandles {
    fn new() -> Self {
        Self {
            files: HashMap::new(),
            xhrs: HashMap::new(),
            workers: HashMap::new(),
            in_flight_ids: HashSet::new(),
            urls: Vec::new(),
        }
    }

    fn cancel_item(&mut self, id: u32) {
        self.in_flight_ids.remove(&id);
        if let Some(xhr) = self.xhrs.remove(&id) {
            js::cancel_xhr_handle(&xhr);
        }
        if let Some(worker) = self.workers.remove(&id) {
            js::cancel_worker_handle(&worker);
        }
        self.files.remove(&id);
    }

    fn finish_slot(&mut self, id: u32) {
        self.in_flight_ids.remove(&id);
        self.xhrs.remove(&id);
        self.workers.remove(&id);
        self.files.remove(&id);
    }

    fn cleanup_all(&mut self) {
        let ids: Vec<u32> = self
            .in_flight_ids
            .iter()
            .chain(self.xhrs.keys())
            .chain(self.workers.keys())
            .chain(self.files.keys())
            .copied()
            .collect();
        for id in ids {
            self.cancel_item(id);
        }
        self.files.clear();
        self.in_flight_ids.clear();
        for url in self.urls.drain(..) {
            js::revoke_object_url(&url);
        }
    }
}

/// Pure slot-selection logic (unit-tested): never returns an id that is already in flight
/// or exceeds `max_concurrency`.
pub fn pick_next_queued_id(
    candidates: &[(u32, bool)],
    in_flight_ids: &HashSet<u32>,
    max_concurrency: usize,
) -> Option<u32> {
    if in_flight_ids.len() >= max_concurrency {
        return None;
    }
    candidates
        .iter()
        .find(|(id, is_queued)| *is_queued && !in_flight_ids.contains(id))
        .map(|(id, _)| *id)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrecheckAction {
    BypassMutatingPolicy,
    InstantCommit,
    DirectUpload,
}

/// Pure decision helper mapping a precheck response to the next upload action.
pub fn decide_precheck_action(pre: &UploadPrecheckResponse) -> PrecheckAction {
    if pre.policy_mutates_bytes {
        PrecheckAction::BypassMutatingPolicy
    } else if pre.hit {
        PrecheckAction::InstantCommit
    } else {
        PrecheckAction::DirectUpload
    }
}

/// Returns `true` when an instant-upload commit error should fall back to full file upload.
pub fn should_fallback_after_instant_error(status: u16) -> bool {
    matches!(status, 404 | 409)
}

/// Lightweight client-side check that a remote fetch URL uses HTTP(S) with a non-empty host.
/// Full SSRF validation and DNS pinning remain authoritative on the server.
pub fn is_valid_http_url(raw: &str) -> bool {
    let trimmed = raw.trim();
    let rest = trimmed
        .strip_prefix("https://")
        .or_else(|| trimmed.strip_prefix("http://"));
    let Some(after_scheme) = rest else {
        return false;
    };
    let host = after_scheme.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty() && !host.chars().any(char::is_whitespace)
}

fn format_url_fetch_error(status: u16, detail: &str) -> String {
    let en = !pick_untracked("", "1").is_empty();
    match status {
        403 if en => format!("URL fetch forbidden (403): {detail}"),
        403 => format!("无权远程拉取 URL（403）：{detail}"),
        422 if en => format!("URL rejected (422): {detail}"),
        422 => format!("URL 被安全策略拒绝或图片无效（422）：{detail}"),
        _ => detail.to_string(),
    }
}

#[derive(Clone)]
struct RcCallback(std::rc::Rc<dyn Fn(RcCallback)>);

impl RcCallback {
    fn new(f: impl Fn(RcCallback) + 'static) -> Self {
        Self(std::rc::Rc::new(f))
    }

    fn call(&self) {
        (self.0)(self.clone());
    }
}

fn is_item_active(handles: StoredValue<ActiveHandles, LocalStorage>, id: u32) -> bool {
    handles
        .try_with_value(|h| h.in_flight_ids.contains(&id))
        .unwrap_or(false)
}

fn finish_slot(handles: StoredValue<ActiveHandles, LocalStorage>, id: u32) {
    let _ = handles.try_update_value(|h| h.finish_slot(id));
}

#[component]
pub fn UploadWorkbench(
    /// Show visibility/album/strategy selectors when authenticated.
    allow_auth_options: bool,
    /// Save finished uploads into `localStorage` guest history (`/history`).
    record_history: bool,
    /// Compact mode tailored for the right half of the `/` Hero split.
    compact: bool,
    /// Optional hook triggered after an upload completes successfully.
    #[prop(optional)]
    on_uploaded: Option<Callback<()>>,
) -> impl IntoView {
    let state = use_app_state();
    let i18n = use_i18n();

    let items = RwSignal::new(Vec::<QueueItem>::new());
    let next_id = RwSignal::new(1u32);
    let drag_over = RwSignal::new(false);

    let visibility = RwSignal::new("public".to_string());
    let album_id = RwSignal::new(String::new());
    let strategy_id = RwSignal::new(String::new());
    let ttl_secs = RwSignal::new(String::new());
    let compress_enabled = RwSignal::new(js::ls_get("xlmage_up_compress").as_deref() == Some("1"));
    let precheck_enabled = RwSignal::new(js::ls_get("xlmage_up_precheck").as_deref() == Some("1"));
    let compress_quality = RwSignal::new(82u32);
    let compress_max_dim = RwSignal::new(2560u32);

    let albums = RwSignal::new(Vec::<AlbumDto>::new());
    let strategies = RwSignal::new(Vec::<StorageStrategyDto>::new());
    let file_input_ref = NodeRef::<leptos::html::Input>::new();
    let remote_url = RwSignal::new(String::new());
    let url_busy = RwSignal::new(false);
    let url_error = RwSignal::new(Option::<String>::None);

    let handles: StoredValue<ActiveHandles, LocalStorage> =
        StoredValue::new_local(ActiveHandles::new());

    let is_authenticated = move || matches!(state.auth.get(), AuthState::Authenticated(_));
    let show_url_fetch = move || {
        is_authenticated()
            && state
                .public_settings
                .get()
                .is_some_and(|s| s.allow_url_fetch)
    };

    // Load albums (and strategies if admin) only when signed in.
    Effect::new(move |_| {
        if !allow_auth_options || !matches!(state.auth.get(), AuthState::Authenticated(_)) {
            albums.set(Vec::new());
            strategies.set(Vec::new());
            return;
        }
        let is_admin = state.is_admin_untracked();
        spawn_local(async move {
            if let Ok(page) = api::list_albums(1, 100).await {
                let _ = albums.try_set(page.items);
            }
            if is_admin
                && let Ok(list) = api::admin_list_strategies().await
            {
                let _ = strategies.try_set(list.into_iter().filter(|s| s.is_enabled).collect());
            }
        });
    });

    // Save non-sensitive UI preferences only.
    Effect::new(move |_| {
        js::ls_set(
            "xlmage_up_compress",
            if compress_enabled.get() { "1" } else { "0" },
        );
    });
    Effect::new(move |_| {
        js::ls_set(
            "xlmage_up_precheck",
            if precheck_enabled.get() { "1" } else { "0" },
        );
    });

    let pump_queue = RcCallback::new(move |pump_self: RcCallback| {
        while let Some(candidates) = items.try_with_untracked(|list| {
            list.iter()
                .map(|it| {
                    (
                        it.id,
                        it.status
                            .try_with_untracked(UploadStatus::is_queued)
                            .unwrap_or(false),
                    )
                })
                .collect::<Vec<_>>()
        }) {
            let maybe_next_id = handles
                .try_with_value(|h| {
                    pick_next_queued_id(&candidates, &h.in_flight_ids, MAX_UPLOAD_CONCURRENCY)
                })
                .flatten();
            let Some(id) = maybe_next_id else {
                break;
            };

            let Some(item) = items
                .try_with_untracked(|list| list.iter().find(|x| x.id == id).cloned())
                .flatten()
            else {
                break;
            };

            let maybe_file = handles
                .try_with_value(|h| h.files.get(&id).cloned())
                .flatten();
            let Some(orig_file) = maybe_file else {
                let _ = item
                    .status
                    .try_set(UploadStatus::Failed("file missing".to_string()));
                continue;
            };

            let authed = matches!(
                state.auth.try_get_untracked(),
                Some(AuthState::Authenticated(_))
            );
            let do_compress = compress_enabled.try_get_untracked().unwrap_or(false);
            let q =
                (compress_quality.try_get_untracked().unwrap_or(82).clamp(30, 98) as f64) / 100.0;
            let max_dim = compress_max_dim
                .try_get_untracked()
                .unwrap_or(2560)
                .clamp(320, 8192);
            let do_worker = precheck_enabled.try_get_untracked().unwrap_or(false)
                && !state.worker_unavailable.try_get_untracked().unwrap_or(false)
                && (!authed
                    || state.policy_mutates_bytes.try_get_untracked().flatten() != Some(true));

            // Guests MUST always upload public with no album/strategy overrides.
            let vis = if authed {
                visibility
                    .try_get_untracked()
                    .unwrap_or_else(|| "public".to_string())
            } else {
                "public".to_string()
            };
            let aid = if authed {
                album_id.try_get_untracked().filter(|s| !s.is_empty())
            } else {
                None
            };
            let sid = if authed {
                strategy_id.try_get_untracked().and_then(|s| parse_i64(&s))
            } else {
                None
            };
            let ttl = ttl_secs
                .try_get_untracked()
                .and_then(|s| parse_positive_u64(&s));
            let csrf = if authed { state.csrf_token() } else { None };

            let initial_status = if do_compress {
                UploadStatus::Compressing
            } else if do_worker {
                UploadStatus::Hashing(0)
            } else {
                UploadStatus::Uploading(0)
            };
            let _ = item.status.try_set(initial_status);
            let claimed = handles
                .try_update_value(|h| h.in_flight_ids.insert(id))
                .unwrap_or(false);
            if !claimed {
                continue;
            }

            let name = item.name.clone();
            let orig_size = item.size;
            let status_sig = item.status;
            let hit_sig = item.precheck_hit;
            let note_sig = item.note;
            let pump_after = pump_self.clone();

            spawn_local(async move {
                let file_to_upload = if do_compress {
                    let _ = status_sig.try_set(UploadStatus::Compressing);
                    let compressed = js::compress_image(&orig_file, max_dim, q).await;
                    let cmeta = js::file_meta(&compressed);
                    if cmeta.size > 0 && cmeta.size < orig_size {
                        let _ = note_sig.try_set(Some(format!(
                            "{} → {}",
                            format_bytes(orig_size),
                            format_bytes(cmeta.size)
                        )));
                    }
                    compressed
                } else {
                    orig_file
                };

                if !is_item_active(handles, id) {
                    finish_slot(handles, id);
                    pump_after.call();
                    return;
                }

                let final_meta = js::file_meta(&file_to_upload);
                let final_name = if final_meta.name.is_empty() {
                    name
                } else {
                    final_meta.name
                };
                let final_size = final_meta.size;

                let vis_for_pre = vis.clone();
                let aid_for_pre = aid.clone();
                let pump_start = pump_after.clone();
                let start_upload = move |file_arg: File,
                                         name_arg: String,
                                         precheck_hit: bool,
                                         note_override: Option<String>| {
                    if !is_item_active(handles, id) {
                        finish_slot(handles, id);
                        pump_start.call();
                        return;
                    }
                    if let Some(n) = note_override {
                        let _ = note_sig.try_set(Some(n));
                    }
                    if precheck_hit {
                        let _ = hit_sig.try_set(true);
                    }
                    let _ = status_sig.try_set(UploadStatus::Uploading(0));
                    let form_meta = UploadFormMeta {
                        filename: name_arg,
                        visibility: vis.clone(),
                        strategy_id: sid,
                        album_id: aid.clone(),
                        expires_in_seconds: ttl,
                        csrf_token: csrf.clone(),
                    };
                    let pump_done = pump_start.clone();
                    let xhr_handle = js::start_xhr_upload(
                        &file_arg,
                        form_meta,
                        move |loaded, total| {
                            let pct =
                                ((loaded.saturating_mul(100)) / total.max(1)).min(100) as u8;
                            let _ = status_sig.try_set(UploadStatus::Uploading(pct));
                        },
                        move |res| {
                            finish_slot(handles, id);
                            match res {
                                Ok(raw) => match api::parse_api_response::<UploadDataDto>(raw) {
                                    Ok(data) => {
                                        if record_history {
                                            js::push_guest_history(&data);
                                        }
                                        let _ = status_sig.try_set(UploadStatus::Done(Box::new(data)));
                                        if let Some(cb) = on_uploaded {
                                            cb.run(());
                                        }
                                    }
                                    Err(err) => {
                                        if err.is_unauthorized() {
                                            state.clear_auth();
                                        }
                                        let _ = status_sig
                                            .try_set(UploadStatus::Failed(err.display_message()));
                                    }
                                },
                                Err(msg) if msg == "aborted" => {
                                    let _ = status_sig.try_set(UploadStatus::Cancelled);
                                }
                                Err(msg) => {
                                    let _ = status_sig.try_set(UploadStatus::Failed(msg));
                                }
                            }
                            pump_done.call();
                        },
                    );
                    let inserted = handles
                        .try_update_value(|h| {
                            if h.in_flight_ids.contains(&id) {
                                h.xhrs.insert(id, xhr_handle.clone());
                                true
                            } else {
                                false
                            }
                        })
                        .unwrap_or(false);
                    if !inserted {
                        js::cancel_xhr_handle(&xhr_handle);
                    }
                };

                if do_worker {
                    let _ = status_sig.try_set(UploadStatus::Hashing(0));
                    let file_for_upload = file_to_upload.clone();
                    let name_for_upload = final_name.clone();
                    let csrf_for_pre = state.csrf_token().unwrap_or_default();
                    let start_upload_worker = start_upload.clone();
                    let pump_worker_cancel = pump_after.clone();
                    let worker_opt = js::start_blake3_worker(
                        id,
                        &file_to_upload,
                        move |loaded, total| {
                            let pct =
                                ((loaded.saturating_mul(100)) / total.max(1)).min(100) as u8;
                            let _ = status_sig.try_set(UploadStatus::Hashing(pct));
                        },
                        move |hash_opt, worker_failed| {
                            let _ = handles.try_update_value(|h| {
                                h.workers.remove(&id);
                            });
                            if !is_item_active(handles, id) {
                                finish_slot(handles, id);
                                pump_worker_cancel.call();
                                return;
                            }
                            if worker_failed {
                                let _ = state.worker_unavailable.try_set(true);
                                start_upload_worker(
                                    file_for_upload,
                                    name_for_upload,
                                    false,
                                    Some(
                                        pick_untracked(
                                            "BLAKE3 Worker 不可用，已自动降级直传",
                                            "BLAKE3 Worker unavailable; uploaded directly",
                                        )
                                        .to_string(),
                                    ),
                                );
                                return;
                            }
                            let Some(hash) = hash_opt else {
                                start_upload_worker(file_for_upload, name_for_upload, false, None);
                                return;
                            };
                            if !authed {
                                let short: String = hash.chars().take(12).collect();
                                start_upload_worker(
                                    file_for_upload,
                                    name_for_upload,
                                    false,
                                    Some(format!("BLAKE3: {short}…")),
                                );
                                return;
                            }
                            let _ = status_sig.try_set(UploadStatus::Prechecking);
                            spawn_local(async move {
                                let pre_res = api::upload_precheck(
                                    &hash,
                                    sid,
                                    Some(final_size),
                                    &csrf_for_pre,
                                )
                                .await;
                                if !is_item_active(handles, id) {
                                    finish_slot(handles, id);
                                    pump_worker_cancel.call();
                                    return;
                                }
                                match pre_res {
                                    Ok(pre) => match decide_precheck_action(&pre) {
                                        PrecheckAction::BypassMutatingPolicy => {
                                            let _ = state.policy_mutates_bytes.try_set(Some(true));
                                            start_upload_worker(
                                                file_for_upload,
                                                name_for_upload,
                                                false,
                                                Some(
                                                    pick_untracked(
                                                        "当前策略会改写字节（剥离EXIF/转码），将直接上传校验",
                                                        "Policy mutates bytes; uploading directly",
                                                    )
                                                    .to_string(),
                                                ),
                                            );
                                        }
                                        PrecheckAction::InstantCommit => {
                                            let parsed_album = match aid_for_pre.as_deref() {
                                                Some(raw) => match ShortId::parse(raw) {
                                                    Ok(id) => Some(id),
                                                    Err(_) => {
                                                        start_upload_worker(
                                                            file_for_upload,
                                                            name_for_upload,
                                                            false,
                                                            None,
                                                        );
                                                        return;
                                                    }
                                                },
                                                None => None,
                                            };
                                            let instant_req = UploadInstantRequest {
                                                blake3: hash,
                                                filename: Some(name_for_upload.clone()),
                                                strategy_id: sid,
                                                album_id: parsed_album,
                                                visibility: ImageVisibility::from_str(&vis_for_pre)
                                                    .ok(),
                                                expires_in_seconds: ttl,
                                                size: Some(final_size),
                                            };
                                            let instant_res =
                                                api::upload_instant(&instant_req, &csrf_for_pre)
                                                    .await;
                                            if !is_item_active(handles, id) {
                                                finish_slot(handles, id);
                                                pump_worker_cancel.call();
                                                return;
                                            }
                                            match instant_res {
                                                Ok(data) => {
                                                    finish_slot(handles, id);
                                                    if record_history {
                                                        js::push_guest_history(&data);
                                                    }
                                                    let _ = hit_sig.try_set(true);
                                                    let _ = note_sig.try_set(Some(
                                                        pick_untracked(
                                                            "秒传命中：已跳过文件上传",
                                                            "Instant upload: skipped file transfer",
                                                        )
                                                        .to_string(),
                                                    ));
                                                    let _ = status_sig.try_set(UploadStatus::Done(
                                                        Box::new(data),
                                                    ));
                                                    if let Some(cb) = on_uploaded {
                                                        cb.run(());
                                                    }
                                                    pump_worker_cancel.call();
                                                }
                                                Err(err)
                                                    if should_fallback_after_instant_error(
                                                        err.status,
                                                    ) =>
                                                {
                                                    start_upload_worker(
                                                        file_for_upload,
                                                        name_for_upload,
                                                        false,
                                                        Some(
                                                            pick_untracked(
                                                                "秒传已失效，正在重新上传",
                                                                "Instant upload unavailable; uploading file",
                                                            )
                                                            .to_string(),
                                                        ),
                                                    );
                                                }
                                                Err(err) => {
                                                    if err.is_unauthorized() {
                                                        state.clear_auth();
                                                    }
                                                    finish_slot(handles, id);
                                                    let _ = status_sig.try_set(
                                                        UploadStatus::Failed(err.display_message()),
                                                    );
                                                    pump_worker_cancel.call();
                                                }
                                            }
                                        }
                                        PrecheckAction::DirectUpload => {
                                            start_upload_worker(
                                                file_for_upload,
                                                name_for_upload,
                                                false,
                                                None,
                                            );
                                        }
                                    },
                                    Err(_) => {
                                        start_upload_worker(
                                            file_for_upload,
                                            name_for_upload,
                                            false,
                                            None,
                                        );
                                    }
                                }
                            });
                        },
                    );
                    if let Some(worker_handle) = worker_opt {
                        let inserted = handles
                            .try_update_value(|h| {
                                if h.in_flight_ids.contains(&id) {
                                    h.workers.insert(id, worker_handle.clone());
                                    true
                                } else {
                                    false
                                }
                            })
                            .unwrap_or(false);
                        if !inserted {
                            js::cancel_worker_handle(&worker_handle);
                        }
                    } else {
                        let _ = state.worker_unavailable.try_set(true);
                        start_upload(file_to_upload, final_name, false, None);
                    }
                } else {
                    start_upload(file_to_upload, final_name, false, None);
                }
            });
        }
    });

    let pump_store: StoredValue<RcCallback, LocalStorage> =
        StoredValue::new_local(pump_queue.clone());

    let enqueue_files = move |files: Vec<File>| {
        if files.is_empty() {
            return;
        }
        let mut added = 0usize;
        for file in files {
            let meta = js::file_meta(&file);
            let Some(id) = next_id.try_get_untracked() else {
                return;
            };
            let _ = next_id.try_set(id.wrapping_add(1));
            let preview_url = js::create_object_url(&file);
            let stored = handles
                .try_update_value(|h| {
                    h.files.insert(id, file);
                    if !preview_url.is_empty() {
                        h.urls.push(preview_url.clone());
                    }
                })
                .is_some();
            if !stored {
                js::revoke_object_url(&preview_url);
                return;
            }
            let _ = items.try_update(|list| {
                list.push(QueueItem {
                    id,
                    name: meta.name,
                    size: meta.size,
                    preview_url,
                    status: RwSignal::new(UploadStatus::Queued),
                    precheck_hit: RwSignal::new(false),
                    note: RwSignal::new(None),
                });
            });
            added += 1;
        }
        if added > 0 {
            pump_queue.call();
        }
    };

    // Global clipboard paste handler, cleaned up on unmount.
    let enqueue_paste = enqueue_files.clone();
    let paste_guard: StoredValue<Option<ListenerGuard>, LocalStorage> = StoredValue::new_local(
        Some(ListenerGuard::document_paste(move |ev| {
            let files = js::files_from_clipboard_event(&ev);
            if !files.is_empty() {
                ev.prevent_default();
                enqueue_paste(files);
            }
        })),
    );

    on_cleanup(move || {
        let _ = paste_guard.try_update_value(|g| {
            let _ = g.take();
        });
        let _ = handles.try_update_value(ActiveHandles::cleanup_all);
    });

    let enqueue_drop = enqueue_files.clone();
    let on_drop = move |ev: DragEvent| {
        ev.prevent_default();
        drag_over.set(false);
        let files = js::files_from_drag_event(&ev);
        enqueue_drop(files);
    };

    let on_file_change = move |ev: web_sys::Event| {
        if let Some(input) = ev
            .target()
            .and_then(|t| leptos::wasm_bindgen::JsCast::dyn_into::<HtmlInputElement>(t).ok())
        {
            let files = js::files_from_input(&input);
            input.set_value("");
            enqueue_files(files);
        }
    };

    let copy_all_markdown = move |_| {
        let lines: Vec<String> = items
            .get_untracked()
            .into_iter()
            .filter_map(|it| match it.status.get_untracked() {
                UploadStatus::Done(d) => Some(d.links.markdown),
                _ => None,
            })
            .collect();
        if !lines.is_empty() {
            copy_with_toast(
                state,
                lines.join("\n"),
                pick_untracked("已复制全部 Markdown", "Copied all Markdown links"),
                pick_untracked("复制失败", "Copy failed"),
            );
        }
    };

    let copy_all_urls = move |_| {
        let lines: Vec<String> = items
            .get_untracked()
            .into_iter()
            .filter_map(|it| match it.status.get_untracked() {
                UploadStatus::Done(d) => Some(d.url),
                _ => None,
            })
            .collect();
        if !lines.is_empty() {
            copy_with_toast(
                state,
                lines.join("\n"),
                pick_untracked("已复制全部直链", "Copied all direct URLs"),
                pick_untracked("复制失败", "Copy failed"),
            );
        }
    };

    let on_url_submit = move |ev: leptos::ev::SubmitEvent| {
        ev.prevent_default();
        if url_busy.get_untracked() {
            return;
        }
        let raw_url = remote_url.get_untracked().trim().to_string();
        if !is_valid_http_url(&raw_url) {
            url_error.set(Some(
                pick_untracked(
                    "请输入有效的 http:// 或 https:// 图片 URL",
                    "Enter a valid http:// or https:// image URL",
                )
                .to_string(),
            ));
            return;
        }
        let vis = ImageVisibility::from_str(&visibility.get_untracked()).ok();
        let aid_raw = album_id.get_untracked();
        let aid = if aid_raw.trim().is_empty() {
            None
        } else {
            match ShortId::parse(aid_raw.trim()) {
                Ok(id) => Some(id),
                Err(_) => {
                    url_error.set(Some(
                        pick_untracked("所选相册 ID 无效", "Selected album ID is invalid")
                            .to_string(),
                    ));
                    return;
                }
            }
        };
        let sid = parse_i64(&strategy_id.get_untracked());
        let ttl = parse_positive_u64(&ttl_secs.get_untracked());
        let csrf = state.csrf_token();
        let req = UploadFromUrlRequest {
            url: raw_url,
            filename: None,
            strategy_id: sid,
            album_id: aid,
            visibility: vis,
            expires_in_seconds: ttl,
        };
        url_busy.set(true);
        url_error.set(None);
        spawn_local(async move {
            let res = api::upload_from_url(&req, csrf.as_deref()).await;
            let _ = url_busy.try_set(false);
            match res {
                Ok(data) => {
                    if record_history {
                        js::push_guest_history(&data);
                    }
                    let Some(id) = next_id.try_get_untracked() else {
                        return;
                    };
                    let _ = next_id.try_set(id.wrapping_add(1));
                    let name = data.filename.clone();
                    let size = data.size;
                    let preview_url = data.thumbnail_url.clone();
                    let _ = items.try_update(|list| {
                        list.push(QueueItem {
                            id,
                            name,
                            size,
                            preview_url,
                            status: RwSignal::new(UploadStatus::Done(Box::new(data))),
                            precheck_hit: RwSignal::new(false),
                            note: RwSignal::new(Some(
                                pick_untracked("远程 URL 拉取", "Fetched from URL").to_string(),
                            )),
                        });
                    });
                    let _ = remote_url.try_set(String::new());
                    let _ = url_error.try_set(None);
                    if let Some(cb) = on_uploaded {
                        cb.run(());
                    }
                    state.toast(
                        ToastKind::Success,
                        pick_untracked("已从 URL 上传图片", "Uploaded image from URL"),
                    );
                }
                Err(err) => {
                    if err.is_unauthorized() {
                        state.clear_auth();
                    }
                    if err.status == 403 && err.detail.to_ascii_lowercase().contains("disabled") {
                        state.reload_public_settings();
                    }
                    let msg = format_url_fetch_error(err.status, &err.display_message());
                    let _ = url_error.try_set(Some(msg));
                }
            }
        });
    };

    let clear_finished = move |_| {
        let to_remove: Vec<(u32, String)> = items
            .get_untracked()
            .into_iter()
            .filter(|it| it.status.get_untracked().is_finished())
            .map(|it| (it.id, it.preview_url))
            .collect();
        for (id, url) in &to_remove {
            let _ = handles.try_update_value(|h| {
                h.cancel_item(*id);
                h.urls.retain(|u| u != url);
            });
            if url.starts_with("blob:") {
                js::revoke_object_url(url);
            }
        }
        items.update(|list| {
            list.retain(|it| !it.status.get_untracked().is_finished());
        });
    };

    let has_done = move || {
        items
            .get()
            .iter()
            .any(|it| matches!(it.status.get(), UploadStatus::Done(_)))
    };
    let has_finished = move || items.get().iter().any(|it| it.status.get().is_finished());

    view! {
        <div class=if compact { "workbench-compact" } else { "card mb-4" }>
            <div class=if compact { "workbench-controls" } else { "grid-3" }>
                <Show when=move || allow_auth_options && is_authenticated()>
                    <div class="field">
                        <label>{move || t!(i18n, visibility)}</label>
                        <select
                            class="select"
                            prop:value=move || visibility.get()
                            on:change=move |ev| visibility.set(event_target_value(&ev))
                        >
                            <option value={ImageVisibility::Public.as_str()}>{move || t!(i18n, public)}</option>
                            <option value={ImageVisibility::Private.as_str()}>{move || t!(i18n, private)}</option>
                        </select>
                    </div>

                    <div class="field">
                        <label>{move || t!(i18n, nav_albums)}</label>
                        <select
                            class="select"
                            prop:value=move || album_id.get()
                            on:change=move |ev| album_id.set(event_target_value(&ev))
                        >
                            <option value="">{move || pick("不加入相册", "None")}</option>
                            <For
                                each=move || albums.get()
                                key=|a| a.id.to_string()
                                children=move |alb| {
                                    let id = alb.id.to_string();
                                    view! { <option value=id>{alb.name}</option> }
                                }
                            />
                        </select>
                    </div>
                </Show>

                <div class="field">
                    <label>{move || pick("过期时间 (TTL)", "Expiration (TTL)")}</label>
                    <select
                        class="select"
                        prop:value=move || ttl_secs.get()
                        on:change=move |ev| ttl_secs.set(event_target_value(&ev))
                    >
                        <option value="">{move || pick("永久", "Never")}</option>
                        <option value="3600">{move || pick("1 小时", "1 hour")}</option>
                        <option value="86400">{move || pick("24 小时", "24 hours")}</option>
                        <option value="604800">{move || pick("7 天", "7 days")}</option>
                        <option value="2592000">{move || pick("30 天", "30 days")}</option>
                        {(!compact).then(|| view! {
                            <option value="31536000">{move || pick("1 年", "1 year")}</option>
                        })}
                    </select>
                </div>
            </div>

            <div class="toolbar workbench-toolbar">
                <Show when=move || allow_auth_options && is_authenticated() && !strategies.get().is_empty()>
                    <select
                        class="select"
                        prop:value=move || strategy_id.get()
                        on:change=move |ev| strategy_id.set(event_target_value(&ev))
                    >
                        <option value="">{move || pick("默认策略", "Default strategy")}</option>
                        <For
                            each=move || strategies.get()
                            key=|s| s.id
                            children=move |s| {
                                view! {
                                    <option value=s.id.to_string()>
                                        {format!("{} ({})", s.name, s.driver.as_str())}
                                    </option>
                                }
                            }
                        />
                    </select>
                </Show>

                <label class="checkbox-row">
                    <input
                        type="checkbox"
                        prop:checked=move || compress_enabled.get()
                        on:change=move |ev| compress_enabled.set(event_target_checked(&ev))
                    />
                    <span>{move || pick("预压缩 (OffscreenCanvas)", "Pre-compress")}</span>
                </label>

                <Show when=move || compress_enabled.get()>
                    <label class="hint" style="margin:0;">{move || pick("最大边", "Max px")}</label>
                    <input
                        type="number"
                        class="input"
                        style="width: 84px; min-width: 84px;"
                        min="320"
                        max="8192"
                        prop:value=move || compress_max_dim.get().to_string()
                        on:input=move |ev| {
                            if let Ok(v) = event_target_value(&ev).parse::<u32>() {
                                compress_max_dim.set(v);
                            }
                        }
                    />
                    <label class="hint" style="margin:0;">{move || pick("质量", "Quality")}</label>
                    <input
                        type="number"
                        class="input"
                        style="width: 68px; min-width: 68px;"
                        min="30"
                        max="98"
                        prop:value=move || compress_quality.get().to_string()
                        on:input=move |ev| {
                            if let Ok(v) = event_target_value(&ev).parse::<u32>() {
                                compress_quality.set(v);
                            }
                        }
                    />
                </Show>

                <label class="checkbox-row">
                    <input
                        type="checkbox"
                        prop:checked=move || precheck_enabled.get()
                        on:change=move |ev| precheck_enabled.set(event_target_checked(&ev))
                    />
                    <span>
                        {move || if is_authenticated() {
                            pick("秒传预检 (BLAKE3 Worker)", "Dedup precheck (BLAKE3)")
                        } else {
                            pick("BLAKE3 校验 (Worker)", "BLAKE3 digest (Worker)")
                        }}
                    </span>
                </label>
            </div>

            <Show when=move || is_authenticated() && state.policy_mutates_bytes.get() == Some(true)>
                <div class="alert alert-info mt-2 mb-3">
                    {move || pick("当前角色组策略包含字节转换（如 EXIF 剥离或 WebP 转码），已自动跳过秒传预检并直接上传。", "Active group policy mutates bytes (EXIF strip / WebP transcode); precheck is bypassed automatically.")}
                </div>
            </Show>
            <Show when=move || state.worker_unavailable.get()>
                <div class="alert alert-warning mt-2 mb-3">
                    {move || pick("未检测到 /hasher/worker.js 或浏览器不支持，已自动降级为原图直传。", "Hasher worker unavailable at /hasher/worker.js; automatically uploading directly.")}
                </div>
            </Show>
        </div>

        <div
            class=move || match (drag_over.get(), compact) {
                (true, true) => "dropzone dropzone-compact drag-over",
                (false, true) => "dropzone dropzone-compact",
                (true, false) => "dropzone drag-over",
                (false, false) => "dropzone",
            }
            on:dragover=move |ev: DragEvent| {
                ev.prevent_default();
                drag_over.set(true);
            }
            on:dragleave=move |_| drag_over.set(false)
            on:drop=on_drop
            on:click=move |_| {
                if let Some(inp) = file_input_ref.get() {
                    inp.click();
                }
            }
        >
            <input
                node_ref=file_input_ref
                type="file"
                accept="image/*"
                multiple=true
                class="hidden-input"
                on:click=move |ev| ev.stop_propagation()
                on:change=on_file_change
            />
            <div class="dropzone-title">{move || pick("拖拽图片到此处，或点击选择文件", "Drop images here or click to select")}</div>
            <div class="dropzone-sub">{move || pick("支持多图队列（并发 ≤ 2）与 Ctrl/⌘ + V 粘贴截图", "Multi-image queue (concurrency ≤ 2) · Ctrl/⌘ + V paste")}</div>
            <button type="button" class="btn btn-primary">{move || pick("选择图片", "Select images")}</button>
        </div>

        <Show when=show_url_fetch>
            <form class="url-fetch-bar" on:submit=on_url_submit>
                <input
                    type="url"
                    class="input mono"
                    aria-label=move || pick("远程图片 URL", "Remote image URL")
                    placeholder=move || pick("粘贴远程图片 URL (https://…) 直接拉取上传", "Paste image URL (https://…) to fetch and upload")
                    prop:value=move || remote_url.get()
                    disabled=move || url_busy.get()
                    required=true
                    on:input=move |ev| {
                        remote_url.set(event_target_value(&ev));
                        if url_error.get_untracked().is_some() {
                            url_error.set(None);
                        }
                    }
                />
                <button
                    type="submit"
                    class="btn btn-primary"
                    disabled=move || url_busy.get()
                >
                    {move || if url_busy.get() { pick("拉取中…", "Fetching…") } else { pick("拉取上传", "Fetch URL") }}
                </button>
            </form>
            {move || url_error.get().map(|msg| view! {
                <div class="alert alert-error mt-2" style="margin-bottom: 0;" role="alert">{msg}</div>
            })}
        </Show>

        <Show when=move || has_finished() || has_done()>
            <div class="btn-group mt-3">
                <Show when=has_done>
                    <button type="button" class="btn btn-sm" on:click=copy_all_urls>
                        {move || pick("复制全部直链", "Copy all URLs")}
                    </button>
                    <button type="button" class="btn btn-sm" on:click=copy_all_markdown>
                        {move || pick("复制全部 Markdown", "Copy all Markdown")}
                    </button>
                </Show>
                <Show when=has_finished>
                    <button type="button" class="btn btn-sm" on:click=clear_finished>
                        {move || pick("清理已完成", "Clear finished")}
                    </button>
                </Show>
            </div>
        </Show>

        <Show when=move || !items.get().is_empty()>
            <div class="upload-list">
                <For
                    each=move || items.get()
                    key=|it| it.id
                    children=move |it| {
                        let id = it.id;
                        let preview_url = it.preview_url.clone();
                        let preview_for_remove = preview_url.clone();
                        let name_clone = it.name.clone();
                        let status_sig = it.status;
                        let hit_sig = it.precheck_hit;
                        let note_sig = it.note;

                        let pct = Signal::derive(move || {
                            (status_sig.get().progress() * 100.0).round().clamp(0.0, 100.0) as u32
                        });
                        let progress_class = move || match status_sig.get() {
                            UploadStatus::Done(_) => "swiss-progress swiss-progress--success",
                            UploadStatus::Failed(_) => "swiss-progress swiss-progress--error",
                            UploadStatus::Cancelled => "swiss-progress swiss-progress--warning",
                            _ => "swiss-progress",
                        };
                        let badge_class = move || match status_sig.get() {
                            UploadStatus::Done(_) => "badge badge-success",
                            UploadStatus::Failed(_) => "badge badge-danger",
                            _ if hit_sig.get() => "badge badge-primary",
                            _ => "badge",
                        };
                        let label_text = move || match status_sig.get() {
                            UploadStatus::Queued => pick("排队中", "Queued").to_string(),
                            UploadStatus::Compressing => pick("压缩中…", "Compressing…").to_string(),
                            UploadStatus::Hashing(p) => {
                                format!("{} {p}%", pick("BLAKE3 计算中", "Hashing"))
                            }
                            UploadStatus::Prechecking => pick("秒传预检中…", "Prechecking…").to_string(),
                            UploadStatus::Uploading(p) => {
                                format!("{} {p}%", pick("上传中", "Uploading"))
                            }
                            UploadStatus::Done(d) => {
                                if d.deduplicated {
                                    pick("完成 · 秒传去重", "Done · Deduplicated").to_string()
                                } else {
                                    pick("完成", "Done").to_string()
                                }
                            }
                            UploadStatus::Failed(err) => err,
                            UploadStatus::Cancelled => pick("已取消", "Cancelled").to_string(),
                        };

                        view! {
                            <div class="upload-item">
                                <img src=preview_url alt=name_clone.clone() class="upload-thumb" />
                                <div style="min-width: 0;">
                                    <div class="upload-name">{name_clone}</div>
                                    <div class="upload-meta">
                                        <span>{format_bytes(it.size)}</span>
                                        <span class=badge_class>{label_text}</span>
                                        {move || note_sig.get().map(|n| view! { <span class="hint" style="margin:0;">{n}</span> })}
                                    </div>
                                    <div style="margin-top: 6px;">
                                        <div
                                            class=progress_class
                                            role="progressbar"
                                            aria-valuemin="0"
                                            aria-valuemax="100"
                                            aria-valuenow=move || pct.get()
                                        >
                                            <div
                                                class="swiss-progress__bar"
                                                style=move || format!("width: {}%", pct.get())
                                            ></div>
                                        </div>
                                    </div>

                                    {move || match status_sig.get() {
                                        UploadStatus::Done(data) => {
                                            let url = data.url.clone();
                                            let md = data.links.markdown.clone();
                                            let html = data.links.html.clone();
                                            let bb = data.links.bbcode.clone();
                                            let del = data.deletion_url.clone();
                                            let viewer = data.viewer_url.clone();
                                            view! {
                                                <div class="btn-group mt-2">
                                                    <button type="button" class="btn btn-sm" on:click=move |_| copy_with_toast(state, url.clone(), pick_untracked("已复制直链", "Copied URL"), pick_untracked("复制失败", "Copy failed"))>"Direct"</button>
                                                    <button type="button" class="btn btn-sm" on:click=move |_| copy_with_toast(state, md.clone(), pick_untracked("已复制 Markdown", "Copied Markdown"), pick_untracked("复制失败", "Copy failed"))>"MD"</button>
                                                    <button type="button" class="btn btn-sm" on:click=move |_| copy_with_toast(state, html.clone(), pick_untracked("已复制 HTML", "Copied HTML"), pick_untracked("复制失败", "Copy failed"))>"HTML"</button>
                                                    <button type="button" class="btn btn-sm" on:click=move |_| copy_with_toast(state, bb.clone(), pick_untracked("已复制 BBCode", "Copied BBCode"), pick_untracked("复制失败", "Copy failed"))>"BBCode"</button>
                                                    <a href=viewer target="_blank" rel="noopener noreferrer" class="btn btn-sm">{move || pick("看图页", "Viewer")}</a>
                                                    {del.map(|durl| view! {
                                                        <button type="button" class="btn btn-sm btn-danger" on:click=move |_| copy_with_toast(state, durl.clone(), pick_untracked("已复制删除链接", "Copied delete URL"), pick_untracked("复制失败", "Copy failed"))>
                                                            {move || pick("删除链接", "Delete URL")}
                                                        </button>
                                                    })}
                                                </div>
                                            }.into_any()
                                        }
                                        _ => ().into_any(),
                                    }}
                                </div>

                                <div class="upload-actions">
                                    {move || {
                                        if status_sig.get().is_active() {
                                            view! {
                                                <button
                                                    type="button"
                                                    class="btn btn-sm btn-danger"
                                                    on:click=move |_| {
                                                        let _ = handles.try_update_value(|h| h.cancel_item(id));
                                                        let _ = status_sig.try_set(UploadStatus::Cancelled);
                                                        let _ = pump_store.try_with_value(RcCallback::call);
                                                    }
                                                >
                                                    {move || t!(i18n, cancel)}
                                                </button>
                                            }.into_any()
                                        } else {
                                            let remove_url = preview_for_remove.clone();
                                            view! {
                                                <button
                                                    type="button"
                                                    class="btn btn-sm btn-ghost"
                                                    on:click=move |_| {
                                                        let _ = handles.try_update_value(|h| {
                                                            h.cancel_item(id);
                                                            h.urls.retain(|x| x != &remove_url);
                                                        });
                                                        if remove_url.starts_with("blob:") {
                                                            js::revoke_object_url(&remove_url);
                                                        }
                                                        let _ = items.try_update(|list| list.retain(|x| x.id != id));
                                                    }
                                                >
                                                    "×"
                                                </button>
                                            }.into_any()
                                        }
                                    }}
                                </div>
                            </div>
                        }
                    }
                />
            </div>
        </Show>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pick_next_queued_id_never_claims_in_flight_item_twice() {
        let candidates = vec![(1, true)];
        let mut in_flight = HashSet::new();

        let first = pick_next_queued_id(&candidates, &in_flight, MAX_UPLOAD_CONCURRENCY);
        assert_eq!(first, Some(1));
        in_flight.insert(1);

        let second = pick_next_queued_id(&candidates, &in_flight, MAX_UPLOAD_CONCURRENCY);
        assert_eq!(second, None);
    }

    #[test]
    fn pick_next_queued_id_enforces_max_concurrency() {
        let mut candidates = vec![(1, true), (2, true), (3, true)];
        let mut in_flight = HashSet::new();

        assert_eq!(pick_next_queued_id(&candidates, &in_flight, 2), Some(1));
        in_flight.insert(1);
        candidates[0].1 = false;
        assert_eq!(pick_next_queued_id(&candidates, &in_flight, 2), Some(2));
        in_flight.insert(2);
        candidates[1].1 = false;
        assert_eq!(pick_next_queued_id(&candidates, &in_flight, 2), None);

        in_flight.remove(&1);
        assert_eq!(pick_next_queued_id(&candidates, &in_flight, 2), Some(3));
    }

    #[test]
    fn pick_next_queued_id_skips_non_queued_items() {
        let candidates = vec![(1, false), (2, false), (3, true)];
        let in_flight = HashSet::new();
        assert_eq!(pick_next_queued_id(&candidates, &in_flight, 2), Some(3));
    }

    #[test]
    fn decide_precheck_action_commits_only_on_non_mutating_hit() {
        assert_eq!(
            decide_precheck_action(&UploadPrecheckResponse {
                hit: true,
                policy_mutates_bytes: false,
            }),
            PrecheckAction::InstantCommit
        );
        assert_eq!(
            decide_precheck_action(&UploadPrecheckResponse {
                hit: false,
                policy_mutates_bytes: false,
            }),
            PrecheckAction::DirectUpload
        );
        assert_eq!(
            decide_precheck_action(&UploadPrecheckResponse {
                hit: true,
                policy_mutates_bytes: true,
            }),
            PrecheckAction::BypassMutatingPolicy
        );
        assert_eq!(
            decide_precheck_action(&UploadPrecheckResponse {
                hit: false,
                policy_mutates_bytes: true,
            }),
            PrecheckAction::BypassMutatingPolicy
        );
    }

    #[test]
    fn instant_error_fallback_only_for_not_found_and_conflict() {
        assert!(should_fallback_after_instant_error(404));
        assert!(should_fallback_after_instant_error(409));
        assert!(!should_fallback_after_instant_error(401));
        assert!(!should_fallback_after_instant_error(403));
        assert!(!should_fallback_after_instant_error(413));
        assert!(!should_fallback_after_instant_error(415));
        assert!(!should_fallback_after_instant_error(429));
    }

    #[test]
    fn is_valid_http_url_checks_scheme_and_host() {
        assert!(is_valid_http_url("https://example.com/a.png"));
        assert!(is_valid_http_url("  http://cdn.example.org/img?x=1  "));
        assert!(!is_valid_http_url(""));
        assert!(!is_valid_http_url("ftp://example.com/a.png"));
        assert!(!is_valid_http_url("https://"));
        assert!(!is_valid_http_url("https:///path"));
        assert!(!is_valid_http_url("https://exa mple.com/a.png"));
        assert!(!is_valid_http_url("javascript:alert(1)"));
    }
}
