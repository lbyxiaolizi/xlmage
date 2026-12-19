/**
 * Standalone single-thread BLAKE3 streaming Web Worker (ES Module).
 *
 * Deployment layout: place this file alongside the generated `pkg/` artifacts
 * (`xlmage_hasher_wasm.js` and `xlmage_hasher_wasm_bg.wasm`), e.g. under `dist/hasher/`.
 * Zero external JS dependencies, no SharedArrayBuffer, no COOP/COEP required.
 *
 * Incoming messages:
 *   { id, type: "hash", file }  - Stream-hash a File/Blob via ReadableStream reader
 *   { id, type: "cancel" }      - Gracefully abort an in-flight hash job
 *
 * Outgoing messages:
 *   { id, type: "progress", loaded, total }
 *   { id, type: "done", hash }
 *   { id, type: "error", message }
 */

import init, { StreamingBlake3Hasher } from "./xlmage_hasher_wasm.js";

const PROGRESS_INTERVAL_MS = 80;
const PROGRESS_BYTE_DELTA = 1024 * 1024;

let wasmInitPromise = null;
const activeJobs = new Map();

function ensureWasm() {
  if (!wasmInitPromise) {
    wasmInitPromise = init().catch((err) => {
      // Allow a subsequent message to retry initialization after transient failures.
      wasmInitPromise = null;
      throw err;
    });
  }
  return wasmInitPromise;
}

function formatError(err) {
  if (err && typeof err.message === "string" && err.message.length > 0) {
    return err.message;
  }
  return String(err);
}

async function handleHash(id, file) {
  if (activeJobs.has(id)) {
    self.postMessage({
      id,
      type: "error",
      message: `Duplicate active hash job id: ${id}`,
    });
    return;
  }

  if (!file || typeof file.stream !== "function") {
    self.postMessage({
      id,
      type: "error",
      message: "File.stream() is not available in this browser",
    });
    return;
  }

  const job = { cancelled: false, reader: null };
  activeJobs.set(id, job);

  let hasher = null;
  let reader = null;
  const total = typeof file.size === "number" ? file.size : 0;
  let loaded = 0;
  let lastReportedLoaded = -1;
  let lastReportedAt = 0;

  try {
    await ensureWasm();
    if (job.cancelled) {
      return;
    }

    hasher = new StreamingBlake3Hasher();
    reader = file.stream().getReader();
    job.reader = reader;

    for (;;) {
      if (job.cancelled) {
        return;
      }

      const { done, value } = await reader.read();
      if (job.cancelled) {
        return;
      }
      if (done) {
        break;
      }

      if (value && value.byteLength > 0) {
        hasher.update(value);
        loaded += value.byteLength;

        const now = performance.now();
        if (
          lastReportedLoaded === -1 ||
          now - lastReportedAt >= PROGRESS_INTERVAL_MS ||
          loaded - lastReportedLoaded >= PROGRESS_BYTE_DELTA
        ) {
          self.postMessage({ id, type: "progress", loaded, total });
          lastReportedLoaded = loaded;
          lastReportedAt = now;
        }
      }
    }

    if (job.cancelled) {
      return;
    }

    if (lastReportedLoaded !== loaded) {
      self.postMessage({ id, type: "progress", loaded, total });
    }

    const hash = hasher.finalize_hex();
    self.postMessage({ id, type: "done", hash });
  } catch (err) {
    if (!job.cancelled) {
      self.postMessage({ id, type: "error", message: formatError(err) });
    }
  } finally {
    activeJobs.delete(id);
    if (reader) {
      try {
        reader.releaseLock();
      } catch (_) {
        // Ignore if stream is already released/errored.
      }
    }
    if (hasher) {
      hasher.free();
    }
  }
}

function handleCancel(id) {
  const job = activeJobs.get(id);
  if (!job) {
    return;
  }
  job.cancelled = true;
  if (job.reader) {
    job.reader.cancel("cancelled").catch(() => {
      // Stream cancellation rejections are expected during graceful abort.
    });
  }
}

self.addEventListener("message", (event) => {
  const data = event && event.data;
  if (!data || typeof data !== "object") {
    return;
  }

  const { id, type, file } = data;
  if (id === undefined || id === null) {
    return;
  }

  if (type === "hash") {
    void handleHash(id, file);
  } else if (type === "cancel") {
    handleCancel(id);
  }
});
