#!/usr/bin/env bash
# Reproducible local benchmark harness for xlmage.
#
# Starts an isolated temporary xlmage instance (SQLite + local disk + random loopback port),
# measures static delivery (cold/warm/gzip/304), gateway original & range throughput,
# upload latency (small in-memory fast path vs large >4 MiB disk-spill path), and
# async media variant generation, then cleans up all processes and temp files.
#
# Usage:
#   scripts/bench.sh [options]
#
# Options:
#   --bin PATH         Path to xlmage binary (default: ./target/release/xlmage)
#   --static-reqs N    Requests per static benchmark phase (default: 200)
#   --gateway-reqs N   Requests per gateway benchmark phase (default: 100)
#   --upload-small N   Number of unique small (~188 KiB) uploads (default: 6)
#   --upload-large N   Number of unique large (~5.0 MiB) uploads (default: 3)
#   --label TEXT       Optional label recorded in output and JSON
#   --json PATH        Optional path to write structured JSON metrics
#   -h, --help         Show this help message
set -euo pipefail

BIN="./target/release/xlmage"
STATIC_REQS=200
GATEWAY_REQS=100
UPLOAD_SMALL=6
UPLOAD_LARGE=3
LABEL=""
JSON_OUT=""

while [ "$#" -gt 0 ]; do
  case "$1" in
    --bin)
      BIN="$2"
      shift 2
      ;;
    --static-reqs)
      STATIC_REQS="$2"
      shift 2
      ;;
    --gateway-reqs)
      GATEWAY_REQS="$2"
      shift 2
      ;;
    --upload-small)
      UPLOAD_SMALL="$2"
      shift 2
      ;;
    --upload-large)
      UPLOAD_LARGE="$2"
      shift 2
      ;;
    --label)
      LABEL="$2"
      shift 2
      ;;
    --json)
      JSON_OUT="$2"
      shift 2
      ;;
    -h|--help)
      sed -n '2,20p' "$0" | sed 's/^# \{0,1\}//'
      exit 0
      ;;
    *)
      echo "error: unknown option: $1" >&2
      exit 2
      ;;
  esac
done

if [ ! -x "$BIN" ]; then
  echo "error: binary not executable: $BIN" >&2
  echo "hint: build it with: cargo build --release --locked -p xlmage-bin" >&2
  exit 1
fi

for cmd in python3 curl; do
  if ! command -v "$cmd" >/dev/null 2>&1; then
    echo "error: required command not found: $cmd" >&2
    exit 1
  fi
done

TMPDIR_ROOT="$(mktemp -d "${TMPDIR:-/tmp}/xlmage-bench.XXXXXX")"
SERVER_PID=""

cleanup() {
  local exit_code=$?
  if [ -n "$SERVER_PID" ] && kill -0 "$SERVER_PID" 2>/dev/null; then
    kill -TERM "$SERVER_PID" 2>/dev/null || true
    for _ in 1 2 3 4 5 6 7 8 9 10; do
      if ! kill -0 "$SERVER_PID" 2>/dev/null; then
        break
      fi
      sleep 0.2
    done
    if kill -0 "$SERVER_PID" 2>/dev/null; then
      kill -KILL "$SERVER_PID" 2>/dev/null || true
    fi
    wait "$SERVER_PID" 2>/dev/null || true
  fi
  rm -rf "$TMPDIR_ROOT"
  exit "$exit_code"
}
trap cleanup EXIT INT TERM

mkdir -p "$TMPDIR_ROOT/tmp" "$TMPDIR_ROOT/storage"

PORT="$(python3 - <<'PY'
import socket
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
)"
BASE_URL="http://127.0.0.1:${PORT}"
MASTER_KEY="$("$BIN" keygen)"
CONFIG_PATH="$TMPDIR_ROOT/xlmage.toml"
LOG_PATH="$TMPDIR_ROOT/server.log"

cat >"$CONFIG_PATH" <<EOF
[server]
bind = "127.0.0.1:${PORT}"
public_base_url = "${BASE_URL}"
trusted_proxies = ["127.0.0.1/32"]
global_max_body_bytes = 52428800
request_timeout_secs = 60

[security]
master_key = "${MASTER_KEY}"
allow_registration = false
allow_url_fetch = false
allow_svg_upload = false
secure_cookies = false

[database]
url = "sqlite://${TMPDIR_ROOT}/xlmage.db?mode=rwc"
max_connections = 8

[media]
temp_dir = "${TMPDIR_ROOT}/tmp"
decode_concurrency = 2
max_image_pixels = 50000000
thumb_max_px = 400
medium_max_px = 1280

[worker]
enabled = true
concurrency = 2
ttl_sweep_interval_secs = 60

[telemetry]
log_level = "info"
log_format = "json"
EOF

"$BIN" serve --config "$CONFIG_PATH" >"$LOG_PATH" 2>&1 &
SERVER_PID=$!

# Wait for readiness probe.
READY=0
for _ in $(seq 1 100); do
  if ! kill -0 "$SERVER_PID" 2>/dev/null; then
    echo "error: xlmage server exited prematurely" >&2
    cat "$LOG_PATH" >&2 || true
    exit 1
  fi
  if curl -sf "${BASE_URL}/readyz" >/dev/null 2>&1; then
    READY=1
    break
  fi
  sleep 0.1
done
if [ "$READY" -ne 1 ]; then
  echo "error: server did not become ready within 10s" >&2
  cat "$LOG_PATH" >&2 || true
  exit 1
fi

python3 - "$BIN" "$BASE_URL" "$PORT" "$TMPDIR_ROOT" "$LOG_PATH" \
  "$STATIC_REQS" "$GATEWAY_REQS" "$UPLOAD_SMALL" "$UPLOAD_LARGE" "$LABEL" "$JSON_OUT" <<'PY'
import http.client
import json
import os
import re
import statistics
import struct
import sys
import time
import urllib.parse
import zlib

(
    bin_path,
    base_url,
    port_s,
    tmpdir,
    log_path,
    static_reqs_s,
    gateway_reqs_s,
    upload_small_s,
    upload_large_s,
    label,
    json_out,
) = sys.argv[1:]

port = int(port_s)
static_reqs = int(static_reqs_s)
gateway_reqs = int(gateway_reqs_s)
upload_small = int(upload_small_s)
upload_large = int(upload_large_s)
bin_size_bytes = os.path.getsize(bin_path)


def extract_setup_token(path: str) -> str:
    deadline = time.monotonic() + 5.0
    while time.monotonic() < deadline:
        with open(path, "r", encoding="utf-8", errors="replace") as f:
            for line in f:
                if "setup_token" in line:
                    try:
                        obj = json.loads(line)
                        tok = obj.get("fields", {}).get("setup_token") or obj.get("setup_token")
                        if tok:
                            return str(tok)
                    except json.JSONDecodeError:
                        m = re.search(r"setup_token[=:\"\s]+([A-Za-z0-9_-]{16,})", line)
                        if m:
                            return m.group(1)
        time.sleep(0.05)
    raise RuntimeError("failed to find setup_token in server log")


def png_chunk(chunk_type: bytes, data: bytes) -> bytes:
    crc = zlib.crc32(chunk_type + data) & 0xFFFFFFFF
    return struct.pack(">I", len(data)) + chunk_type + data + struct.pack(">I", crc)


def make_png(width: int, height: int, seed: int) -> bytes:
    """Builds a valid RGB PNG using deterministic pseudo-random bytes and zlib level 0
    so generation is fast and sizes stay predictable (small < 512 KiB, large > 4 MiB)."""
    row_len = width * 3
    # Generate a pseudo-random base scanline once, then vary per row/seed cheaply.
    state = (seed * 1103515245 + 12345) & 0xFFFFFFFF
    base = bytearray(row_len)
    for i in range(row_len):
        state = (state * 1664525 + 1013904223) & 0xFFFFFFFF
        base[i] = (state >> 16) & 0xFF
    base_bytes = bytes(base)
    raw = bytearray()
    for y in range(height):
        raw.append(0)  # filter type 0 (None)
        shift = (y * 13 + seed * 7) % row_len
        raw.extend(base_bytes[shift:])
        raw.extend(base_bytes[:shift])
    # Embed seed at pixel (0, 0) to guarantee unique hashes even for small variations.
    raw[1] = seed & 0xFF
    raw[2] = (seed >> 8) & 0xFF
    raw[3] = (seed >> 16) & 0xFF
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    idat = zlib.compress(bytes(raw), level=0)
    return b"\x89PNG\r\n\x1a\n" + png_chunk(b"IHDR", ihdr) + png_chunk(b"IDAT", idat) + png_chunk(b"IEND", b"")


def encode_multipart(file_bytes: bytes, filename: str, visibility: str = "public") -> tuple[bytes, str]:
    boundary = "----xlmageBenchBoundary7MA4YWxkTrZu0gW"
    parts = [
        f"--{boundary}\r\n"
        f'Content-Disposition: form-data; name="visibility"\r\n\r\n'
        f"{visibility}\r\n".encode("utf-8"),
        f"--{boundary}\r\n"
        f'Content-Disposition: form-data; name="file"; filename="{filename}"\r\n'
        f"Content-Type: image/png\r\n\r\n".encode("utf-8"),
        file_bytes,
        f"\r\n--{boundary}--\r\n".encode("utf-8"),
    ]
    return b"".join(parts), f"multipart/form-data; boundary={boundary}"


def http_json(conn: http.client.HTTPConnection, method: str, path: str, body=None, headers=None):
    hdrs = dict(headers or {})
    payload = None
    if body is not None:
        payload = json.dumps(body).encode("utf-8")
        hdrs.setdefault("Content-Type", "application/json")
    conn.request(method, path, body=payload, headers=hdrs)
    resp = conn.getresponse()
    raw = resp.read()
    resp_hdrs = {k.lower(): v for k, v in resp.getheaders()}
    parsed = json.loads(raw.decode("utf-8")) if raw else None
    return resp.status, resp_hdrs, parsed


def parse_cookie(set_cookie_list: list[str], name: str) -> str:
    for raw in set_cookie_list:
        kv = raw.split(";", 1)[0].strip()
        if kv.startswith(name + "="):
            return kv
    raise RuntimeError(f"cookie {name} missing from {set_cookie_list}")


def summarize_latencies(lat_ms: list[float], total_wall_s: float, bytes_per_req: int) -> dict:
    s = sorted(lat_ms)
    n = len(s)
    p50 = s[n // 2] if n else 0.0
    p95_idx = min(n - 1, max(0, int(round(0.95 * (n - 1)))))
    p95 = s[p95_idx] if n else 0.0
    mean = statistics.fmean(s) if n else 0.0
    rps = (n / total_wall_s) if total_wall_s > 0 else 0.0
    mib_s = ((bytes_per_req * n) / (1024 * 1024) / total_wall_s) if (total_wall_s > 0 and bytes_per_req > 0) else 0.0
    return {
        "count": n,
        "bytes_per_req": bytes_per_req,
        "mean_ms": round(mean, 4),
        "p50_ms": round(p50, 4),
        "p95_ms": round(p95, 4),
        "min_ms": round(s[0], 4) if n else 0.0,
        "max_ms": round(s[-1], 4) if n else 0.0,
        "rps": round(rps, 1),
        "mib_s": round(mib_s, 2),
    }


def bench_get(path: str, headers: dict, count: int, expect_status: int, expect_encoding: str | None = None, expect_len: int | None = None) -> dict:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    lat_ms = []
    body_len = 0
    wall_start = time.perf_counter()
    try:
        for _ in range(count):
            t0 = time.perf_counter()
            conn.request("GET", path, headers=headers)
            resp = conn.getresponse()
            data = resp.read()
            dt = (time.perf_counter() - t0) * 1000.0
            if resp.status != expect_status:
                raise RuntimeError(f"GET {path} expected {expect_status}, got {resp.status}")
            if expect_encoding is not None:
                got_enc = resp.getheader("Content-Encoding")
                if got_enc != expect_encoding:
                    raise RuntimeError(f"GET {path} expected Content-Encoding={expect_encoding}, got {got_enc}")
            if expect_len is not None and len(data) != expect_len:
                raise RuntimeError(f"GET {path} expected {expect_len} bytes, got {len(data)}")
            body_len = len(data)
            lat_ms.append(dt)
    finally:
        conn.close()
    total_wall = time.perf_counter() - wall_start
    return summarize_latencies(lat_ms, total_wall, body_len)


def bench_head(path: str, headers: dict, count: int, expect_status: int) -> dict:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    lat_ms = []
    wall_start = time.perf_counter()
    try:
        for _ in range(count):
            t0 = time.perf_counter()
            conn.request("HEAD", path, headers=headers)
            resp = conn.getresponse()
            _ = resp.read()
            dt = (time.perf_counter() - t0) * 1000.0
            if resp.status != expect_status:
                raise RuntimeError(f"HEAD {path} expected {expect_status}, got {resp.status}")
            lat_ms.append(dt)
    finally:
        conn.close()
    total_wall = time.perf_counter() - wall_start
    return summarize_latencies(lat_ms, total_wall, 0)


def one_shot_get(path: str, headers: dict) -> tuple[int, dict, bytes, float]:
    conn = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
    try:
        t0 = time.perf_counter()
        conn.request("GET", path, headers=headers)
        resp = conn.getresponse()
        data = resp.read()
        dt = (time.perf_counter() - t0) * 1000.0
        hdrs = {k.lower(): v for k, v in resp.getheaders()}
        return resp.status, hdrs, data, dt
    finally:
        conn.close()


def upload_png(conn: http.client.HTTPConnection, token: str, png_bytes: bytes, filename: str) -> tuple[str, float, bool]:
    body, content_type = encode_multipart(png_bytes, filename, "public")
    t0 = time.perf_counter()
    conn.request(
        "POST",
        "/api/v1/upload",
        body=body,
        headers={
            "Authorization": f"Bearer {token}",
            "Content-Type": content_type,
        },
    )
    resp = conn.getresponse()
    raw = resp.read()
    dt = (time.perf_counter() - t0) * 1000.0
    if resp.status != 201:
        raise RuntimeError(f"upload {filename} failed: HTTP {resp.status}: {raw.decode('utf-8', 'replace')}")
    parsed = json.loads(raw.decode("utf-8"))
    data = parsed["data"]
    return data["id"], dt, bool(data.get("deduplicated", False))


# 1. Static delivery benchmarks (before setup so cold hit is genuinely cold)
cold_status, cold_hdrs, cold_body, cold_ms = one_shot_get("/", {"Accept-Encoding": "identity"})
if cold_status != 200:
    raise RuntimeError(f"GET / cold failed: {cold_status}")
index_etag = cold_hdrs.get("etag", "")
index_html = cold_body.decode("utf-8", errors="replace")

gz_status, gz_hdrs, gz_body, gz_cold_ms = one_shot_get("/", {"Accept-Encoding": "gzip"})
if gz_status != 200 or gz_hdrs.get("content-encoding") != "gzip":
    raise RuntimeError(f"GET / gzip failed: status={gz_status}, enc={gz_hdrs.get('content-encoding')}")
index_gz_etag = gz_hdrs.get("etag", "")

static_results = {
    "index_cold_ms": round(cold_ms, 4),
    "index_raw_bytes": len(cold_body),
    "index_gz_bytes": len(gz_body),
    "index_warm": bench_get("/", {"Accept-Encoding": "identity"}, static_reqs, 200),
    "index_gzip": bench_get("/", {"Accept-Encoding": "gzip"}, static_reqs, 200, expect_encoding="gzip"),
    "index_304": bench_get("/", {"Accept-Encoding": "identity", "If-None-Match": index_etag}, static_reqs, 304),
    "index_gzip_304": bench_get("/", {"Accept-Encoding": "gzip", "If-None-Match": index_gz_etag}, static_reqs, 304),
}

# Detect an embedded hashed WASM/JS/CSS asset from index.html (preferring _bg.wasm;
# skipped gracefully on placeholder checkouts where only dist/index.html is embedded).
wasm_candidates = re.findall(r'(?:src|href)=["\']?(/xlmage-web-[0-9a-f]+_bg\.wasm)["\'\s>]', index_html)
other_candidates = re.findall(r'(?:src|href)=["\']?(/(?:xlmage-web-[0-9a-f]+\.js|styles-[0-9a-f]+\.css))["\'\s>]', index_html)
asset_candidates = wasm_candidates + other_candidates
static_asset_result = None
for cand in asset_candidates:
    st, ah, ab, ams = one_shot_get(cand, {"Accept-Encoding": "identity"})
    if st == 200:
        gst, gah, gab, _ = one_shot_get(cand, {"Accept-Encoding": "gzip"})
        asset_gz_ok = (gst == 200 and gah.get("content-encoding") == "gzip")
        static_asset_result = {
            "path": cand,
            "cold_ms": round(ams, 4),
            "raw_bytes": len(ab),
            "gz_bytes": len(gab) if asset_gz_ok else None,
            "warm": bench_get(cand, {"Accept-Encoding": "identity"}, static_reqs, 200),
            "304": bench_get(cand, {"Accept-Encoding": "identity", "If-None-Match": ah.get("etag", "")}, static_reqs, 304),
        }
        if asset_gz_ok:
            static_asset_result["gzip"] = bench_get(cand, {"Accept-Encoding": "gzip"}, static_reqs, 200, expect_encoding="gzip")
        break
static_results["embedded_asset"] = static_asset_result

# 2. Bootstrap isolated admin + API token
setup_token = extract_setup_token(log_path)
ctrl = http.client.HTTPConnection("127.0.0.1", port, timeout=30)
st, _, body = http_json(
    ctrl,
    "POST",
    "/api/v1/setup/init",
    {
        "setup_token": setup_token,
        "admin_username": "benchadmin",
        "admin_email": "benchadmin@example.com",
        "admin_password": "BenchStrongPassword!1",
        "local_storage_root": os.path.join(tmpdir, "storage"),
        "public_base_url": base_url,
    },
)
if st != 201:
    raise RuntimeError(f"setup/init failed: {st} {body}")

ctrl.request(
    "POST",
    "/api/v1/auth/login",
    body=json.dumps({"username": "benchadmin", "password": "BenchStrongPassword!1"}).encode("utf-8"),
    headers={"Content-Type": "application/json"},
)
login_resp = ctrl.getresponse()
login_raw = login_resp.read()
if login_resp.status != 200:
    raise RuntimeError(f"login failed: {login_resp.status} {login_raw}")
set_cookies = login_resp.headers.get_all("Set-Cookie") or []
session_cookie = parse_cookie(set_cookies, "xlmage_session")
csrf_token = json.loads(login_raw.decode("utf-8"))["data"]["csrf_token"]

st, _, tok_body = http_json(
    ctrl,
    "POST",
    "/api/v1/tokens",
    {"name": "bench-token", "scopes": ["upload", "read", "delete"]},
    {"Cookie": session_cookie, "X-CSRF-Token": csrf_token},
)
if st != 201:
    raise RuntimeError(f"token creation failed: {st} {tok_body}")
api_token = tok_body["data"]["plaintext_token"]
ctrl.close()

# 3. Upload latency benchmarks (unique images; verify non-dedup; 1 discarded warmup each)
#    small: 320x200 RGB PNG (level 0) -> ~188 KiB (< 512 KiB RAM cache & < 4 MiB in-memory path)
#    large: 1600x1100 RGB PNG (level 0) -> ~5.04 MiB (> 4 MiB disk-spill & > 512 KiB streaming path)
small_samples = [make_png(320, 200, 100 + i) for i in range(max(1, upload_small) + 1)]
large_samples = [make_png(1600, 1100, 5000 + i) for i in range(max(1, upload_large) + 1)]
variant_probe_png = make_png(1600, 1100, 9001)

up_conn = http.client.HTTPConnection("127.0.0.1", port, timeout=60)
# Warmup uploads (discarded from latency stats so connection/media/SQLite caches are warm).
_warm_small_id, _, _ = upload_png(up_conn, api_token, small_samples[0], "warmup-small.png")
_warm_large_id, _, _ = upload_png(up_conn, api_token, large_samples[0], "warmup-large.png")

small_ids = []
small_lats = []
t_wall_small = time.perf_counter()
for i in range(upload_small):
    img_id, dt, dedup = upload_png(up_conn, api_token, small_samples[i + 1], f"small-{i}.png")
    if dedup:
        raise RuntimeError(f"unexpected dedup on small upload {i}")
    small_ids.append(img_id)
    small_lats.append(dt)
wall_small = time.perf_counter() - t_wall_small

large_ids = []
large_lats = []
t_wall_large = time.perf_counter()
for i in range(upload_large):
    img_id, dt, dedup = upload_png(up_conn, api_token, large_samples[i + 1], f"large-{i}.png")
    if dedup:
        raise RuntimeError(f"unexpected dedup on large upload {i}")
    large_ids.append(img_id)
    large_lats.append(dt)
wall_large = time.perf_counter() - t_wall_large

# Wait for existing large uploads to finish generating WebP variants so worker queue is idle.
# (Before variants finish, /r/{id}/thumb|medium may fall back to serving the original PNG.)
deadline = time.monotonic() + 30.0
for lid in [_warm_large_id] + large_ids:
    while time.monotonic() < deadline:
        st_t, ht, _, _ = one_shot_get(f"/r/{lid}/thumb", {})
        st_m, hm, _, _ = one_shot_get(f"/r/{lid}/medium", {})
        if (
            st_t == 200
            and st_m == 200
            and ht.get("content-type", "").startswith("image/webp")
            and hm.get("content-type", "").startswith("image/webp")
        ):
            break
        time.sleep(0.05)

# Dedicated fresh large upload to measure end-to-end WebP variant generation CPU latency.
probe_id, _, probe_dedup = upload_png(up_conn, api_token, variant_probe_png, "variant-probe.png")
if probe_dedup:
    raise RuntimeError("unexpected dedup on variant probe upload")
up_conn.close()

target_small_id = small_ids[0]
target_large_id = large_ids[0]
small_size = len(small_samples[0])
large_size = len(large_samples[0])

variant_t0 = time.perf_counter()
variant_ready_ms = None
thumb_bytes = 0
medium_bytes = 0
deadline = time.monotonic() + 30.0
while time.monotonic() < deadline:
    st_t, ht, bt, _ = one_shot_get(f"/r/{probe_id}/thumb", {})
    st_m, hm, bm, _ = one_shot_get(f"/r/{probe_id}/medium", {})
    if (
        st_t == 200
        and st_m == 200
        and ht.get("content-type", "").startswith("image/webp")
        and hm.get("content-type", "").startswith("image/webp")
    ):
        variant_ready_ms = (time.perf_counter() - variant_t0) * 1000.0
        thumb_bytes = len(bt)
        medium_bytes = len(bm)
        break
    time.sleep(0.01)

upload_results = {
    "small": summarize_latencies(small_lats, wall_small, small_size),
    "large": summarize_latencies(large_lats, wall_large, large_size),
    "large_variant_ready_ms": round(variant_ready_ms, 2) if variant_ready_ms is not None else None,
    "large_thumb_bytes": thumb_bytes,
    "large_medium_bytes": medium_bytes,
}

# 4. Gateway delivery benchmarks
# Warm up small image once to populate the public RAM cache (<= 512 KiB).
sg_st, sg_hdrs, sg_body, sg_cold_ms = one_shot_get(f"/r/{target_small_id}", {})
if sg_st != 200 or len(sg_body) != small_size:
    raise RuntimeError(f"small gateway warmup failed: status={sg_st}, len={len(sg_body)}")
small_etag = sg_hdrs.get("etag", "")

lg_st, lg_hdrs, lg_body, lg_cold_ms = one_shot_get(f"/r/{target_large_id}", {})
if lg_st != 200 or len(lg_body) != large_size:
    raise RuntimeError(f"large gateway warmup failed: status={lg_st}, len={len(lg_body)}")

gateway_results = {
    "small_cold_ms": round(sg_cold_ms, 4),
    "small_orig_warm": bench_get(f"/r/{target_small_id}", {}, gateway_reqs, 200, expect_len=small_size),
    "small_304": bench_get(f"/r/{target_small_id}", {"If-None-Match": small_etag}, gateway_reqs, 304),
    "small_head": bench_head(f"/r/{target_small_id}", {}, gateway_reqs, 200),
    "large_cold_ms": round(lg_cold_ms, 4),
    "large_orig_stream": bench_get(f"/r/{target_large_id}", {}, max(10, gateway_reqs // 4), 200, expect_len=large_size),
    "large_range_64k": bench_get(
        f"/r/{target_large_id}",
        {"Range": "bytes=0-65535"},
        gateway_reqs,
        206,
        expect_len=65536,
    ),
    "large_range_1m": bench_get(
        f"/r/{target_large_id}",
        {"Range": "bytes=1048576-2097151"},
        max(10, gateway_reqs // 2),
        206,
        expect_len=1048576,
    ),
}

report = {
    "label": label or os.path.basename(bin_path),
    "binary_path": bin_path,
    "binary_size_bytes": bin_size_bytes,
    "binary_size_mib": round(bin_size_bytes / (1024 * 1024), 2),
    "config": {
        "static_reqs": static_reqs,
        "gateway_reqs": gateway_reqs,
        "upload_small": upload_small,
        "upload_large": upload_large,
        "small_png_bytes": small_size,
        "large_png_bytes": large_size,
    },
    "static": static_results,
    "gateway": gateway_results,
    "upload": upload_results,
}

if json_out:
    os.makedirs(os.path.dirname(os.path.abspath(json_out)), exist_ok=True)
    with open(json_out, "w", encoding="utf-8") as f:
        json.dump(report, f, indent=2)
        f.write("\n")


def fmt_row(name: str, m: dict) -> str:
    mib = f"{m['mib_s']:7.2f} MiB/s" if m["mib_s"] > 0 else "          -"
    return (
        f"  {name:<26} n={m['count']:<4} "
        f"p50={m['p50_ms']:7.3f} ms  p95={m['p95_ms']:7.3f} ms  mean={m['mean_ms']:7.3f} ms  "
        f"{m['rps']:8.1f} req/s  {mib}"
    )


print(f"=== xlmage benchmark ({report['label']}) ===")
print(f"Binary : {bin_path} ({report['binary_size_bytes']:,} bytes / {report['binary_size_mib']:.2f} MiB)")
print(f"Fixture: small PNG = {small_size:,} bytes, large PNG = {large_size:,} bytes")
print()
print("Static delivery:")
print(f"  index.html cold          : {static_results['index_cold_ms']:.3f} ms (raw {static_results['index_raw_bytes']:,} B, gzip {static_results['index_gz_bytes']:,} B)")
print(fmt_row("GET / (warm, identity)", static_results["index_warm"]))
print(fmt_row("GET / (gzip)", static_results["index_gzip"]))
print(fmt_row("GET / (304 identity)", static_results["index_304"]))
print(fmt_row("GET / (304 gzip)", static_results["index_gzip_304"]))
if static_asset_result is not None:
    gz_info = f"{static_asset_result['gz_bytes']:,} B" if static_asset_result["gz_bytes"] is not None else "n/a"
    print(f"  asset cold               : {static_asset_result['path']} {static_asset_result['cold_ms']:.3f} ms (raw {static_asset_result['raw_bytes']:,} B, gzip {gz_info})")
    print(fmt_row("GET asset (warm)", static_asset_result["warm"]))
    if "gzip" in static_asset_result:
        print(fmt_row("GET asset (gzip)", static_asset_result["gzip"]))
    print(fmt_row("GET asset (304)", static_asset_result["304"]))
else:
    print("  embedded asset           : skipped (placeholder dist/index.html only)")
print()
print("Gateway delivery:")
print(f"  small orig cold          : {gateway_results['small_cold_ms']:.3f} ms")
print(fmt_row("GET /r/small (RAM cache)", gateway_results["small_orig_warm"]))
print(fmt_row("GET /r/small (304)", gateway_results["small_304"]))
print(fmt_row("HEAD /r/small", gateway_results["small_head"]))
print(f"  large orig cold          : {gateway_results['large_cold_ms']:.3f} ms")
print(fmt_row("GET /r/large (stream)", gateway_results["large_orig_stream"]))
print(fmt_row("GET /r/large Range 64K", gateway_results["large_range_64k"]))
print(fmt_row("GET /r/large Range 1M", gateway_results["large_range_1m"]))
print()
print("Upload & media pipeline:")
print(fmt_row("POST upload small (~190K)", upload_results["small"]))
print(fmt_row("POST upload large (~5.0M)", upload_results["large"]))
if upload_results["large_variant_ready_ms"] is not None:
    print(
        f"  large variants ready     : {upload_results['large_variant_ready_ms']:.2f} ms "
        f"(thumb={thumb_bytes:,} B, medium={medium_bytes:,} B)"
    )
else:
    print("  large variants ready     : timed out after 30s")
PY
