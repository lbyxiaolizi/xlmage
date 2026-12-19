//! Minimal, zero-extra-dependency browser bridge using `leptos::wasm_bindgen`.
//!
//! Security & memory invariants:
//! - Zero `Closure::forget()` anywhere; XHR & event listeners clean up explicitly and drop via
//!   `StoredValue::new_local` / RAII guards.
//! - Zero COOP/COEP or `SharedArrayBuffer` usage.
//! - Client-side image compression MUST call `bitmap.close()` in `finally` to prevent iOS Safari OOM.
//! - `localStorage` is wrapped in `try/catch` and used exclusively for non-sensitive UI preferences.

use std::cell::RefCell;
use std::rc::Rc;

use leptos::wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};
use leptos::__reexports::wasm_bindgen_futures::JsFuture;
use leptos::web_sys::{self, ClipboardEvent, DragEvent, File, HtmlInputElement, KeyboardEvent, ProgressEvent};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
pub struct RawHttpResponse {
    pub ok: bool,
    pub status: u16,
    pub text: String,
}

type UploadCompleteCb = Rc<RefCell<Option<Box<dyn FnOnce(Result<RawHttpResponse, String>)>>>>;
type WorkerFinishCb = Rc<RefCell<Option<Box<dyn FnOnce(Option<String>, bool)>>>>;

#[wasm_bindgen(
    wasm_bindgen = leptos::wasm_bindgen,
    inline_js = r#"
export async function xlmageFetch(method, url, jsonBody, csrfToken) {
  const headers = new Headers();
  headers.set("Accept", "application/json, application/problem+json");
  if (jsonBody !== null && jsonBody !== undefined) {
    headers.set("Content-Type", "application/json");
  }
  if (csrfToken && csrfToken.length > 0) {
    headers.set("X-CSRF-Token", csrfToken);
  }
  const init = {
    method,
    headers,
    credentials: "same-origin",
  };
  if (jsonBody !== null && jsonBody !== undefined) {
    init.body = jsonBody;
  }
  const resp = await fetch(url, init);
  const text = await resp.text();
  return JSON.stringify({
    ok: resp.ok,
    status: resp.status,
    content_type: resp.headers.get("content-type") || "",
    text,
  });
}

export async function xlmageCopyText(text) {
  try {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch (_) {}
  try {
    const ta = document.createElement("textarea");
    ta.value = text;
    ta.setAttribute("readonly", "");
    ta.style.position = "fixed";
    ta.style.left = "-9999px";
    document.body.appendChild(ta);
    ta.select();
    const ok = document.execCommand("copy");
    document.body.removeChild(ta);
    return !!ok;
  } catch (_) {
    return false;
  }
}

export function xlmageDownloadText(filename, contentType, content) {
  const blob = new Blob([content], { type: contentType || "application/octet-stream" });
  const url = URL.createObjectURL(blob);
  const a = document.createElement("a");
  a.href = url;
  a.download = filename;
  a.style.display = "none";
  document.body.appendChild(a);
  a.click();
  document.body.removeChild(a);
  setTimeout(() => URL.revokeObjectURL(url), 1000);
}

export function xlmageCreateObjectUrl(file) {
  try {
    return URL.createObjectURL(file);
  } catch (_) {
    return "";
  }
}

export function xlmageRevokeObjectUrl(url) {
  if (url) {
    try { URL.revokeObjectURL(url); } catch (_) {}
  }
}

export function xlmageLsGet(key) {
  try {
    return window.localStorage.getItem(key);
  } catch (_) {
    return null;
  }
}

export function xlmageLsSet(key, val) {
  try {
    window.localStorage.setItem(key, val);
  } catch (_) {}
}

export function xlmageLsRemove(key) {
  try {
    window.localStorage.removeItem(key);
  } catch (_) {}
}

export function xlmageIsoNow() {
  try {
    return new Date().toISOString();
  } catch (_) {
    return "";
  }
}

export function xlmageSetHtmlAttr(name, val) {
  document.documentElement.setAttribute(name, val);
}

export function xlmageSetThemeInstant(val) {
  const root = document.documentElement;
  root.classList.add("theme-switching");
  root.setAttribute("data-theme", val);
  void root.offsetHeight;
  if (typeof window.requestAnimationFrame === "function") {
    window.requestAnimationFrame(() => {
      window.requestAnimationFrame(() => {
        root.classList.remove("theme-switching");
      });
    });
  } else {
    root.classList.remove("theme-switching");
  }
}

export function xlmageTimeout(ms, cb) {
  return window.setTimeout(cb, ms);
}

export function xlmageClearTimeout(id) {
  window.clearTimeout(id);
}

export function xlmagePrefersLight() {
  try {
    return window.matchMedia && window.matchMedia("(prefers-color-scheme: light)").matches;
  } catch (_) {
    return false;
  }
}

export function xlmageScrollTop() {
  window.scrollTo({ top: 0 });
}

export function xlmageFocusId(id) {
  const el = document.getElementById(id);
  if (el) el.focus();
}

export function xlmageFileMeta(file) {
  let name = (file && file.name) ? file.name : "";
  if (!name) {
    const ext = (file && file.type && file.type.includes("/"))
      ? file.type.split("/")[1].replace("jpeg", "jpg").replace(/[^a-z0-9]/gi, "")
      : "png";
    name = `clipboard-${Date.now()}.${ext || "png"}`;
  }
  return JSON.stringify({
    name,
    size: (file && typeof file.size === "number") ? file.size : 0,
    type: (file && file.type) ? file.type : "application/octet-stream",
  });
}

export function xlmageFileListToArray(fileList) {
  const out = [];
  if (!fileList) return out;
  for (let i = 0; i < fileList.length; i++) {
    const f = fileList[i];
    if (f) out.push(f);
  }
  return out;
}

export function xlmageClipboardImages(ev) {
  const out = [];
  const cd = ev && ev.clipboardData;
  if (!cd) return out;
  if (cd.items) {
    for (let i = 0; i < cd.items.length; i++) {
      const item = cd.items[i];
      if (item && item.kind === "file" && (!item.type || item.type.startsWith("image/"))) {
        const f = item.getAsFile();
        if (f) out.push(f);
      }
    }
  }
  if (out.length === 0 && cd.files) {
    for (let i = 0; i < cd.files.length; i++) {
      const f = cd.files[i];
      if (f && (!f.type || f.type.startsWith("image/"))) out.push(f);
    }
  }
  return out;
}

export function xlmageTargetIsEditable(ev) {
  const t = ev && ev.target;
  if (!t || !t.tagName) return false;
  const tag = t.tagName.toLowerCase();
  return tag === "input" || tag === "textarea" || tag === "select" || !!t.isContentEditable;
}

export function xlmageNowMs() {
  return Date.now();
}

export async function xlmageCompressImage(file, maxDim, quality) {
  if (!file) return file;
  const mime = (file.type || "").toLowerCase();
  // Preserve GIF/SVG/AVIF untouched to avoid losing animation frames or triggering browser decode bugs.
  if (mime !== "image/jpeg" && mime !== "image/png" && mime !== "image/webp") {
    return file;
  }
  if (typeof createImageBitmap !== "function" || typeof OffscreenCanvas !== "function") {
    return file;
  }
  let bitmap = null;
  try {
    bitmap = await createImageBitmap(file);
    let w = bitmap.width;
    let h = bitmap.height;
    if (w <= 0 || h <= 0) return file;
    const scale = Math.min(1, maxDim / Math.max(w, h));
    const tw = Math.max(1, Math.round(w * scale));
    const th = Math.max(1, Math.round(h * scale));
    const canvas = new OffscreenCanvas(tw, th);
    const ctx = canvas.getContext("2d");
    if (!ctx) return file;
    ctx.drawImage(bitmap, 0, 0, tw, th);
    const outType = mime === "image/png" ? "image/webp" : mime;
    const blob = await canvas.convertToBlob({ type: outType, quality });
    if (!blob || blob.size === 0 || blob.size >= file.size) {
      return file;
    }
    const baseName = (file.name || "image").replace(/\.[^.]+$/, "");
    const ext = outType === "image/webp" ? "webp" : (outType === "image/jpeg" ? "jpg" : "png");
    return new File([blob], `${baseName}.${ext}`, { type: outType });
  } catch (_) {
    return file;
  } finally {
    if (bitmap && typeof bitmap.close === "function") {
      try { bitmap.close(); } catch (_) {}
    }
  }
}

export function xlmageNewXhr() {
  return new XMLHttpRequest();
}

export function xlmageXhrUpload(xhr) {
  return xhr.upload;
}

export function xlmageXhrOpen(xhr, method, url) {
  xhr.open(method, url, true);
  xhr.withCredentials = true;
}

export function xlmageXhrSetHeader(xhr, name, value) {
  xhr.setRequestHeader(name, value);
}

export function xlmageXhrSendFormData(xhr, fd) {
  xhr.send(fd);
}

export function xlmageXhrAbort(xhr) {
  try { xhr.abort(); } catch (_) {}
}

export function xlmageXhrStatus(xhr) {
  return xhr.status || 0;
}

export function xlmageXhrResponseText(xhr) {
  return xhr.responseText || "";
}

export function xlmageXhrContentType(xhr) {
  return xhr.getResponseHeader("content-type") || "";
}

export function xlmageNewFormData() {
  return new FormData();
}

export function xlmageFormAppendFile(fd, key, file, filename) {
  fd.append(key, file, filename);
}

export function xlmageFormAppendStr(fd, key, value) {
  fd.append(key, value);
}

export function xlmageAddEventListener(target, eventName, cb) {
  target.addEventListener(eventName, cb);
}

export function xlmageRemoveEventListener(target, eventName, cb) {
  try { target.removeEventListener(eventName, cb); } catch (_) {}
}

export function xlmageCreateHashWorker(url) {
  try {
    return new Worker(url, { type: "module" });
  } catch (_) {
    return null;
  }
}

export function xlmageWorkerPostHash(worker, id, file) {
  worker.postMessage({ id, type: "hash", file });
}

export function xlmageWorkerPostCancel(worker, id) {
  try { worker.postMessage({ id, type: "cancel" }); } catch (_) {}
}

export function xlmageWorkerTerminate(worker) {
  try { worker.terminate(); } catch (_) {}
}

export function xlmageParseWorkerMsg(ev) {
  const d = ev && ev.data;
  if (!d || typeof d !== "object") return "{}";
  return JSON.stringify({
    id: d.id,
    type: d.type || "",
    loaded: typeof d.loaded === "number" ? d.loaded : 0,
    total: typeof d.total === "number" ? d.total : 0,
    hash: typeof d.hash === "string" ? d.hash : "",
    message: typeof d.message === "string" ? d.message : "",
  });
}

export function xlmageProgressValues(ev) {
  const computable = !!(ev && ev.lengthComputable);
  const loaded = (ev && typeof ev.loaded === "number") ? ev.loaded : 0;
  const total = (ev && typeof ev.total === "number") ? ev.total : 0;
  return JSON.stringify({ computable, loaded, total });
}

export function xlmageWindow() {
  return window;
}

export function xlmageDocument() {
  return document;
}

export function xlmageArrayLen(arr) {
  return arr ? arr.length : 0;
}

export function xlmageArrayGet(arr, idx) {
  return arr[idx];
}

export function xlmageConfirm(msg) {
  return window.confirm(msg);
}

export function xlmageOpenBlank(url) {
  window.open(url, "_blank", "noopener,noreferrer");
}

export function xlmageOrigin() {
  return window.location.origin || "";
}
"#
)]
extern "C" {
    #[wasm_bindgen(js_name = xlmageFetch)]
    fn js_fetch(method: &str, url: &str, json_body: Option<&str>, csrf_token: Option<&str>) -> JsValue;

    #[wasm_bindgen(js_name = xlmageCopyText)]
    fn js_copy_text(text: &str) -> JsValue;

    #[wasm_bindgen(js_name = xlmageDownloadText)]
    pub fn download_text_file(filename: &str, content_type: &str, content: &str);

    #[wasm_bindgen(js_name = xlmageCreateObjectUrl)]
    pub fn create_object_url(file: &File) -> String;

    #[wasm_bindgen(js_name = xlmageRevokeObjectUrl)]
    pub fn revoke_object_url(url: &str);

    #[wasm_bindgen(js_name = xlmageLsGet)]
    pub fn ls_get(key: &str) -> Option<String>;

    #[wasm_bindgen(js_name = xlmageLsSet)]
    pub fn ls_set(key: &str, val: &str);

    #[wasm_bindgen(js_name = xlmageLsRemove)]
    pub fn ls_remove(key: &str);

    #[wasm_bindgen(js_name = xlmageIsoNow)]
    pub fn iso_now() -> String;

    #[wasm_bindgen(js_name = xlmageSetHtmlAttr)]
    pub fn set_html_attr(name: &str, val: &str);

    #[wasm_bindgen(js_name = xlmageSetThemeInstant)]
    pub fn set_theme_instant(val: &str);

    #[wasm_bindgen(js_name = xlmageTimeout)]
    fn js_timeout(ms: i32, cb: &JsValue) -> i32;

    #[wasm_bindgen(js_name = xlmageClearTimeout)]
    pub fn clear_timeout(id: i32);

    #[allow(dead_code)]
    #[wasm_bindgen(js_name = xlmagePrefersLight)]
    pub fn prefers_light() -> bool;

    #[wasm_bindgen(js_name = xlmageFocusId)]
    pub fn focus_id(id: &str);

    #[wasm_bindgen(js_name = xlmageFileMeta)]
    fn js_file_meta(file: &File) -> String;

    #[wasm_bindgen(js_name = xlmageFileListToArray)]
    fn js_file_list_to_array(file_list: &JsValue) -> JsValue;

    #[wasm_bindgen(js_name = xlmageClipboardImages)]
    fn js_clipboard_images(ev: &ClipboardEvent) -> JsValue;

    #[wasm_bindgen(js_name = xlmageTargetIsEditable)]
    pub fn target_is_editable(ev: &KeyboardEvent) -> bool;

    #[wasm_bindgen(js_name = xlmageNowMs)]
    pub fn now_ms() -> f64;

    #[wasm_bindgen(js_name = xlmageCompressImage)]
    fn js_compress_image(file: &File, max_dim: u32, quality: f64) -> JsValue;

    #[wasm_bindgen(js_name = xlmageNewXhr)]
    fn js_new_xhr() -> JsValue;

    #[wasm_bindgen(js_name = xlmageXhrUpload)]
    fn js_xhr_upload(xhr: &JsValue) -> JsValue;

    #[wasm_bindgen(js_name = xlmageXhrOpen)]
    fn js_xhr_open(xhr: &JsValue, method: &str, url: &str);

    #[wasm_bindgen(js_name = xlmageXhrSetHeader)]
    fn js_xhr_set_header(xhr: &JsValue, name: &str, value: &str);

    #[wasm_bindgen(js_name = xlmageXhrSendFormData)]
    fn js_xhr_send_form_data(xhr: &JsValue, fd: &JsValue);

    #[wasm_bindgen(js_name = xlmageXhrAbort)]
    fn js_xhr_abort(xhr: &JsValue);

    #[wasm_bindgen(js_name = xlmageXhrStatus)]
    fn js_xhr_status(xhr: &JsValue) -> u16;

    #[wasm_bindgen(js_name = xlmageXhrResponseText)]
    fn js_xhr_response_text(xhr: &JsValue) -> String;

    #[wasm_bindgen(js_name = xlmageNewFormData)]
    fn js_new_form_data() -> JsValue;

    #[wasm_bindgen(js_name = xlmageFormAppendFile)]
    fn js_form_append_file(fd: &JsValue, key: &str, file: &File, filename: &str);

    #[wasm_bindgen(js_name = xlmageFormAppendStr)]
    fn js_form_append_str(fd: &JsValue, key: &str, value: &str);

    #[wasm_bindgen(js_name = xlmageAddEventListener)]
    fn js_add_listener(target: &JsValue, event_name: &str, cb: &JsValue);

    #[wasm_bindgen(js_name = xlmageRemoveEventListener)]
    fn js_remove_listener(target: &JsValue, event_name: &str, cb: &JsValue);

    #[wasm_bindgen(js_name = xlmageCreateHashWorker)]
    fn js_create_hash_worker(url: &str) -> JsValue;

    #[wasm_bindgen(js_name = xlmageWorkerPostHash)]
    fn js_worker_post_hash(worker: &JsValue, id: u32, file: &File);

    #[wasm_bindgen(js_name = xlmageWorkerPostCancel)]
    fn js_worker_post_cancel(worker: &JsValue, id: u32);

    #[wasm_bindgen(js_name = xlmageWorkerTerminate)]
    fn js_worker_terminate(worker: &JsValue);

    #[wasm_bindgen(js_name = xlmageParseWorkerMsg)]
    fn js_parse_worker_msg(ev: &JsValue) -> String;

    #[wasm_bindgen(js_name = xlmageProgressValues)]
    fn js_progress_values(ev: &ProgressEvent) -> String;

    #[wasm_bindgen(js_name = xlmageWindow)]
    fn js_window() -> JsValue;

    #[wasm_bindgen(js_name = xlmageDocument)]
    fn js_document() -> JsValue;

    #[wasm_bindgen(js_name = xlmageArrayLen)]
    fn js_array_len(arr: &JsValue) -> u32;

    #[wasm_bindgen(js_name = xlmageArrayGet)]
    fn js_array_get(arr: &JsValue, idx: u32) -> JsValue;

    #[wasm_bindgen(js_name = xlmageConfirm)]
    pub fn confirm(msg: &str) -> bool;

    #[wasm_bindgen(js_name = xlmageOrigin)]
    pub fn origin() -> String;
}

#[derive(Debug, Clone, Deserialize)]
pub struct FileMeta {
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct ProgressVals {
    computable: bool,
    loaded: u64,
    total: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct WorkerMsg {
    id: Option<u32>,
    #[serde(rename = "type")]
    kind: String,
    loaded: u64,
    total: u64,
    hash: String,
    message: String,
}

pub fn file_meta(file: &File) -> FileMeta {
    let raw = js_file_meta(file);
    serde_json::from_str(&raw).unwrap_or(FileMeta {
        name: "image".to_string(),
        size: 0,
    })
}

fn extract_files(arr: &JsValue) -> Vec<File> {
    let len = js_array_len(arr);
    let mut out = Vec::with_capacity(len as usize);
    for i in 0..len {
        if let Ok(file) = js_array_get(arr, i).dyn_into::<File>() {
            out.push(file);
        }
    }
    out
}

pub fn files_from_input(input: &HtmlInputElement) -> Vec<File> {
    let Some(list) = input.files() else {
        return Vec::new();
    };
    let arr = js_file_list_to_array(list.as_ref());
    extract_files(&arr)
}

pub fn files_from_drag_event(ev: &DragEvent) -> Vec<File> {
    let Some(dt) = ev.data_transfer() else {
        return Vec::new();
    };
    let Some(list) = dt.files() else {
        return Vec::new();
    };
    let arr = js_file_list_to_array(list.as_ref());
    extract_files(&arr)
}

pub fn files_from_clipboard_event(ev: &ClipboardEvent) -> Vec<File> {
    let arr = js_clipboard_images(ev);
    extract_files(&arr)
}

pub async fn fetch_raw(
    method: &str,
    url: &str,
    json_body: Option<&str>,
    csrf_token: Option<&str>,
) -> Result<RawHttpResponse, String> {
    let promise: web_sys::js_sys::Promise = js_fetch(method, url, json_body, csrf_token).unchecked_into();
    let val = JsFuture::from(promise)
        .await
        .map_err(js_err_string)?;
    let raw = val
        .as_string()
        .ok_or_else(|| "invalid fetch response wrapper".to_string())?;
    serde_json::from_str(&raw).map_err(|e| format!("failed parsing response wrapper: {e}"))
}

pub async fn copy_text(text: &str) -> bool {
    let promise: web_sys::js_sys::Promise = js_copy_text(text).unchecked_into();
    JsFuture::from(promise)
        .await
        .ok()
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
}

pub async fn compress_image(file: &File, max_dim: u32, quality: f64) -> File {
    let promise: web_sys::js_sys::Promise = js_compress_image(file, max_dim, quality).unchecked_into();
    match JsFuture::from(promise).await {
        Ok(val) => val.dyn_into::<File>().unwrap_or_else(|_| file.clone()),
        Err(_) => file.clone(),
    }
}

type TimeoutSlot = Rc<RefCell<Option<Closure<dyn FnMut()>>>>;

pub fn set_timeout_once(ms: i32, f: impl FnOnce() + 'static) {
    // Self-owned Rc slot (NOT StoredValue::new_local) so the Closure is never dropped early when
    // the calling component unmounts before the timeout fires, and breaks the cycle on trigger.
    let slot: TimeoutSlot = Rc::new(RefCell::new(None));
    let slot_cb = Rc::clone(&slot);
    let cb = Closure::<dyn FnMut()>::once(move || {
        let _ = slot_cb.borrow_mut().take();
        f();
    });
    let _ = js_timeout(ms, cb.as_ref());
    *slot.borrow_mut() = Some(cb);
}

fn js_err_string(val: JsValue) -> String {
    val.as_string()
        .or_else(|| {
            let msg = leptos::web_sys::js_sys::Reflect::get(&val, &JsValue::from_str("message")).ok()?;
            msg.as_string()
        })
        .unwrap_or_else(|| "network error".to_string())
}

// ---------------------------------------------------------------------------
// Managed global event listeners (cleanup on component unmount, zero leaks)
// ---------------------------------------------------------------------------

pub struct ListenerGuard {
    target: JsValue,
    event_name: &'static str,
    cb: Option<Closure<dyn FnMut(JsValue)>>,
}

impl ListenerGuard {
    pub fn window_keydown(mut handler: impl FnMut(KeyboardEvent) + 'static) -> Self {
        let target = js_window();
        let cb = Closure::<dyn FnMut(JsValue)>::new(move |val: JsValue| {
            if let Ok(ev) = val.dyn_into::<KeyboardEvent>() {
                handler(ev);
            }
        });
        js_add_listener(&target, "keydown", cb.as_ref());
        Self {
            target,
            event_name: "keydown",
            cb: Some(cb),
        }
    }

    pub fn document_paste(mut handler: impl FnMut(ClipboardEvent) + 'static) -> Self {
        let target = js_document();
        let cb = Closure::<dyn FnMut(JsValue)>::new(move |val: JsValue| {
            if let Ok(ev) = val.dyn_into::<ClipboardEvent>() {
                handler(ev);
            }
        });
        js_add_listener(&target, "paste", cb.as_ref());
        Self {
            target,
            event_name: "paste",
            cb: Some(cb),
        }
    }
}

impl Drop for ListenerGuard {
    fn drop(&mut self) {
        if let Some(cb) = self.cb.take() {
            js_remove_listener(&self.target, self.event_name, cb.as_ref());
        }
    }
}

// ---------------------------------------------------------------------------
// Managed XMLHttpRequest upload handle (StoredValue::new_local, NO forget!)
// ---------------------------------------------------------------------------

pub struct XhrUploadHandle {
    xhr: JsValue,
    upload_target: JsValue,
    on_progress: Option<Closure<dyn FnMut(JsValue)>>,
    on_load: Option<Closure<dyn FnMut(JsValue)>>,
    on_error: Option<Closure<dyn FnMut(JsValue)>>,
    on_abort: Option<Closure<dyn FnMut(JsValue)>>,
    finished: bool,
}

impl XhrUploadHandle {
    fn detach_and_drop(&mut self) {
        if let Some(cb) = self.on_progress.take() {
            js_remove_listener(&self.upload_target, "progress", cb.as_ref());
        }
        if let Some(cb) = self.on_load.take() {
            js_remove_listener(&self.xhr, "load", cb.as_ref());
        }
        if let Some(cb) = self.on_error.take() {
            js_remove_listener(&self.xhr, "error", cb.as_ref());
        }
        if let Some(cb) = self.on_abort.take() {
            js_remove_listener(&self.xhr, "abort", cb.as_ref());
        }
    }

    pub fn cancel(&mut self) {
        if !self.finished {
            self.finished = true;
            js_xhr_abort(&self.xhr);
        }
        self.detach_and_drop();
    }
}

impl Drop for XhrUploadHandle {
    fn drop(&mut self) {
        if !self.finished {
            js_xhr_abort(&self.xhr);
            self.finished = true;
        }
        self.detach_and_drop();
    }
}

pub struct UploadFormMeta {
    pub filename: String,
    pub visibility: String,
    pub strategy_id: Option<i64>,
    pub album_id: Option<String>,
    pub expires_in_seconds: Option<u64>,
    pub csrf_token: Option<String>,
}

pub type XhrHandle = Rc<RefCell<Option<XhrUploadHandle>>>;
pub type WorkerHandle = Rc<RefCell<Option<HashWorkerJob>>>;

pub fn cancel_xhr_handle(handle: &XhrHandle) {
    if let Some(mut h) = handle.borrow_mut().take() {
        h.cancel();
    }
}

pub fn cancel_worker_handle(handle: &WorkerHandle) {
    if let Some(mut w) = handle.borrow_mut().take() {
        w.cancel();
    }
}

/// Starts a multipart `POST /api/v1/upload` using `XMLHttpRequest` so `upload.onprogress` reports
/// real byte progress. All `Closure`s are owned by the returned `XhrHandle` (independent of
/// `Owner::current()`, so safe inside `spawn_local` and Worker callbacks) and explicitly detached
/// + dropped when the transfer finishes, aborts, or the caller drops/cancels the handle.
pub fn start_xhr_upload(
    file: &File,
    meta: UploadFormMeta,
    on_progress: impl Fn(u64, u64) + 'static,
    on_complete: impl FnOnce(Result<RawHttpResponse, String>) + 'static,
) -> XhrHandle {
    let xhr = js_new_xhr();
    let upload_target = js_xhr_upload(&xhr);
    js_xhr_open(&xhr, "POST", "/api/v1/upload");
    if let Some(csrf) = meta.csrf_token.as_deref()
        && !csrf.is_empty()
    {
        js_xhr_set_header(&xhr, "X-CSRF-Token", csrf);
    }

    let handle_store: XhrHandle = Rc::new(RefCell::new(None));
    let complete_cb: UploadCompleteCb =
        Rc::new(RefCell::new(Some(Box::new(on_complete))));

    let progress_closure = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
        if let Ok(pe) = ev.dyn_into::<ProgressEvent>() {
            let raw = js_progress_values(&pe);
            if let Ok(vals) = serde_json::from_str::<ProgressVals>(&raw)
                && vals.computable
                && vals.total > 0
            {
                on_progress(vals.loaded, vals.total);
            }
        }
    });

    let xhr_load = xhr.clone();
    let handle_load = Rc::clone(&handle_store);
    let complete_load = Rc::clone(&complete_cb);
    let load_closure = Closure::<dyn FnMut(JsValue)>::new(move |_| {
        let status = js_xhr_status(&xhr_load);
        let resp = RawHttpResponse {
            ok: (200..300).contains(&status),
            status,
            text: js_xhr_response_text(&xhr_load),
        };
        if let Some(mut h) = handle_load.borrow_mut().take() {
            h.finished = true;
            h.detach_and_drop();
        }
        if let Some(cb) = complete_load.borrow_mut().take() {
            cb(Ok(resp));
        }
    });

    let handle_err = Rc::clone(&handle_store);
    let complete_err = Rc::clone(&complete_cb);
    let error_closure = Closure::<dyn FnMut(JsValue)>::new(move |_| {
        if let Some(mut h) = handle_err.borrow_mut().take() {
            h.finished = true;
            h.detach_and_drop();
        }
        if let Some(cb) = complete_err.borrow_mut().take() {
            cb(Err("network error during upload".to_string()));
        }
    });

    let handle_abort = Rc::clone(&handle_store);
    let complete_abort = Rc::clone(&complete_cb);
    let abort_closure = Closure::<dyn FnMut(JsValue)>::new(move |_| {
        if let Some(mut h) = handle_abort.borrow_mut().take() {
            h.finished = true;
            h.detach_and_drop();
        }
        if let Some(cb) = complete_abort.borrow_mut().take() {
            cb(Err("aborted".to_string()));
        }
    });

    js_add_listener(&upload_target, "progress", progress_closure.as_ref());
    js_add_listener(&xhr, "load", load_closure.as_ref());
    js_add_listener(&xhr, "error", error_closure.as_ref());
    js_add_listener(&xhr, "abort", abort_closure.as_ref());

    let fd = js_new_form_data();
    js_form_append_file(&fd, "file", file, &meta.filename);
    js_form_append_str(&fd, "visibility", &meta.visibility);
    if let Some(sid) = meta.strategy_id {
        js_form_append_str(&fd, "strategy_id", &sid.to_string());
    }
    if let Some(aid) = meta.album_id.as_deref()
        && !aid.is_empty()
    {
        js_form_append_str(&fd, "album_id", aid);
    }
    if let Some(ttl) = meta.expires_in_seconds
        && ttl > 0
    {
        js_form_append_str(&fd, "expires_in_seconds", &ttl.to_string());
    }

    *handle_store.borrow_mut() = Some(XhrUploadHandle {
        xhr: xhr.clone(),
        upload_target,
        on_progress: Some(progress_closure),
        on_load: Some(load_closure),
        on_error: Some(error_closure),
        on_abort: Some(abort_closure),
        finished: false,
    });

    js_xhr_send_form_data(&xhr, &fd);
    handle_store
}

// ---------------------------------------------------------------------------
// Optional single-thread BLAKE3 Worker (/hasher/worker.js)
// Protocol aligned with #70:
//   in:  { id, type: "hash", file } | { id, type: "cancel" }
//   out: { id, type: "progress", loaded, total } | { id, type: "done", hash } | { id, type: "error", message }
// ---------------------------------------------------------------------------

pub struct HashWorkerJob {
    worker: JsValue,
    job_id: u32,
    on_message: Option<Closure<dyn FnMut(JsValue)>>,
    on_error: Option<Closure<dyn FnMut(JsValue)>>,
    finished: bool,
}

impl HashWorkerJob {
    fn cleanup(&mut self) {
        if let Some(cb) = self.on_message.take() {
            js_remove_listener(&self.worker, "message", cb.as_ref());
        }
        if let Some(cb) = self.on_error.take() {
            js_remove_listener(&self.worker, "error", cb.as_ref());
        }
        js_worker_terminate(&self.worker);
    }

    pub fn cancel(&mut self) {
        if !self.finished {
            self.finished = true;
            js_worker_post_cancel(&self.worker, self.job_id);
        }
        self.cleanup();
    }
}

impl Drop for HashWorkerJob {
    fn drop(&mut self) {
        if !self.finished {
            self.finished = true;
            js_worker_post_cancel(&self.worker, self.job_id);
        }
        self.cleanup();
    }
}

/// Spawns a single-thread BLAKE3 ES Module Worker at `/hasher/worker.js`.
/// Returns `None` if Workers are unsupported so caller degrades gracefully to direct upload.
pub fn start_blake3_worker(
    job_id: u32,
    file: &File,
    on_progress: impl Fn(u64, u64) + 'static,
    on_finish: impl FnOnce(Option<String>, bool) + 'static,
) -> Option<WorkerHandle> {
    let worker = js_create_hash_worker("/hasher/worker.js");
    if worker.is_null() || worker.is_undefined() {
        return None;
    }

    let store: WorkerHandle = Rc::new(RefCell::new(None));
    let finish_cb: WorkerFinishCb =
        Rc::new(RefCell::new(Some(Box::new(on_finish))));

    let store_msg = Rc::clone(&store);
    let finish_msg = Rc::clone(&finish_cb);
    let on_message = Closure::<dyn FnMut(JsValue)>::new(move |ev: JsValue| {
        let raw = js_parse_worker_msg(&ev);
        let Ok(msg) = serde_json::from_str::<WorkerMsg>(&raw) else {
            return;
        };
        if msg.id.is_some() && msg.id != Some(job_id) {
            return;
        }
        match msg.kind.as_str() {
            "progress" => {
                if msg.total > 0 {
                    on_progress(msg.loaded, msg.total);
                }
            }
            "done" => {
                if let Some(mut j) = store_msg.borrow_mut().take() {
                    j.finished = true;
                    j.cleanup();
                }
                if let Some(cb) = finish_msg.borrow_mut().take() {
                    let hash = if msg.hash.len() == 64 { Some(msg.hash) } else { None };
                    cb(hash, false);
                }
            }
            "error" => {
                let _ = msg.message;
                if let Some(mut j) = store_msg.borrow_mut().take() {
                    j.finished = true;
                    j.cleanup();
                }
                if let Some(cb) = finish_msg.borrow_mut().take() {
                    cb(None, true);
                }
            }
            _ => {}
        }
    });

    let store_err = Rc::clone(&store);
    let finish_err = Rc::clone(&finish_cb);
    let on_error = Closure::<dyn FnMut(JsValue)>::new(move |_| {
        if let Some(mut j) = store_err.borrow_mut().take() {
            j.finished = true;
            j.cleanup();
        }
        if let Some(cb) = finish_err.borrow_mut().take() {
            // Worker missing (404) or failed to initialize -> mark unavailable & degrade gracefully.
            cb(None, true);
        }
    });

    js_add_listener(&worker, "message", on_message.as_ref());
    js_add_listener(&worker, "error", on_error.as_ref());

    *store.borrow_mut() = Some(HashWorkerJob {
        worker: worker.clone(),
        job_id,
        on_message: Some(on_message),
        on_error: Some(on_error),
        finished: false,
    });

    js_worker_post_hash(&worker, job_id, file);
    Some(store)
}

// ---------------------------------------------------------------------------
// Guest localStorage upload history (metadata + own delete_hash ONLY;
// NEVER store admin passwords, sessions, CSRF tokens, or API tokens!).
// ---------------------------------------------------------------------------

pub const GUEST_HISTORY_KEY: &str = "xlmage_guest_history_v1";
const GUEST_HISTORY_MAX: usize = 200;

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct LocalUploadRecord {
    pub id: String,
    pub filename: String,
    pub mime: String,
    pub size: u64,
    pub width: Option<u32>,
    pub height: Option<u32>,
    #[serde(default)]
    pub is_animated: bool,
    pub url: String,
    pub viewer_url: String,
    pub thumbnail_url: String,
    pub medium_url: String,
    pub markdown: String,
    pub html: String,
    pub bbcode: String,
    pub deletion_url: Option<String>,
    pub delete_hash: Option<String>,
    pub expires_at: Option<String>,
    pub uploaded_at: String,
}

impl LocalUploadRecord {
    pub fn from_upload_data(data: &xlmage_shared::UploadDataDto, uploaded_at: String) -> Self {
        Self {
            id: data.id.to_string(),
            filename: data.filename.clone(),
            mime: data.mime.clone(),
            size: data.size,
            width: data.width,
            height: data.height,
            is_animated: data.is_animated,
            url: data.url.clone(),
            viewer_url: data.viewer_url.clone(),
            thumbnail_url: data.thumbnail_url.clone(),
            medium_url: data.medium_url.clone(),
            markdown: data.links.markdown.clone(),
            html: data.links.html.clone(),
            bbcode: data.links.bbcode.clone(),
            deletion_url: data.deletion_url.clone(),
            delete_hash: data.delete_hash.clone(),
            expires_at: data.expires_at.clone(),
            uploaded_at,
        }
    }
}

pub fn merge_history_record(
    mut list: Vec<LocalUploadRecord>,
    record: LocalUploadRecord,
) -> Vec<LocalUploadRecord> {
    list.retain(|item| item.id != record.id);
    list.insert(0, record);
    if list.len() > GUEST_HISTORY_MAX {
        list.truncate(GUEST_HISTORY_MAX);
    }
    list
}

pub fn load_guest_history() -> Vec<LocalUploadRecord> {
    let Some(raw) = ls_get(GUEST_HISTORY_KEY) else {
        return Vec::new();
    };
    serde_json::from_str::<Vec<LocalUploadRecord>>(&raw).unwrap_or_default()
}

pub fn save_guest_history(items: &[LocalUploadRecord]) {
    if let Ok(json) = serde_json::to_string(items) {
        ls_set(GUEST_HISTORY_KEY, &json);
    }
}

pub fn push_guest_history(data: &xlmage_shared::UploadDataDto) {
    let rec = LocalUploadRecord::from_upload_data(data, iso_now());
    let next = merge_history_record(load_guest_history(), rec);
    save_guest_history(&next);
}

pub fn remove_guest_history(id: &str) -> Vec<LocalUploadRecord> {
    let mut items = load_guest_history();
    items.retain(|it| it.id != id);
    save_guest_history(&items);
    items
}

pub fn clear_guest_history() {
    ls_remove(GUEST_HISTORY_KEY);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record(id: &str) -> LocalUploadRecord {
        LocalUploadRecord {
            id: id.to_string(),
            filename: format!("{id}.png"),
            mime: "image/png".to_string(),
            size: 1234,
            width: Some(100),
            height: Some(80),
            is_animated: false,
            url: format!("/r/{id}"),
            viewer_url: format!("/i/{id}"),
            thumbnail_url: format!("/r/{id}/thumb"),
            medium_url: format!("/r/{id}/medium"),
            markdown: format!("![{id}](/r/{id})"),
            html: format!("<img src=\"/r/{id}\" alt=\"{id}\">"),
            bbcode: format!("[img]/r/{id}[/img]"),
            deletion_url: Some(format!("/api/v1/images/by-token/tok_{id}")),
            delete_hash: Some(format!("tok_{id}")),
            expires_at: None,
            uploaded_at: "2026-12-19T00:00:00Z".to_string(),
        }
    }

    #[test]
    fn merge_history_deduplicates_and_prepends_newest() {
        let mut list = vec![sample_record("a"), sample_record("b")];
        list = merge_history_record(list, sample_record("b"));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id, "b");
        assert_eq!(list[1].id, "a");
    }

    #[test]
    fn merge_history_caps_at_max_entries() {
        let mut list = Vec::new();
        for i in 0..(GUEST_HISTORY_MAX + 15) {
            list = merge_history_record(list, sample_record(&format!("img{i}")));
        }
        assert_eq!(list.len(), GUEST_HISTORY_MAX);
        assert_eq!(list[0].id, format!("img{}", GUEST_HISTORY_MAX + 14));
    }
}
