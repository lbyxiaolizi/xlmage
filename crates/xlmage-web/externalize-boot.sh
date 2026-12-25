#!/bin/sh
# Post-build hook for Trunk:
# Extracts Trunk's inline <script type="module">...</script> (or minified <script type=module>)
# bootstrap from index.html into a SHA-256 hashed external .js module with SRI integrity so
# all SPA routes strictly satisfy:
#   Content-Security-Policy: script-src 'self' 'wasm-unsafe-eval'
set -eu

DIR="${TRUNK_STAGING_DIR:-dist}"
HTML="${DIR}/index.html"
[ -f "$HTML" ] || exit 0

TMP_JS="${DIR}/.boot.tmp.js"
TMP_HTML="${DIR}/.index.tmp.html"

awk '
  BEGIN { in_script = 0; found = 0; }
  {
    line = $0
    if (!found && match(line, /<script type="?module"?>/)) {
      before = substr(line, 1, RSTART - 1)
      rest = substr(line, RSTART + RLENGTH)
      found = 1
      if (match(rest, /<\/script>/)) {
        code = substr(rest, 1, RSTART - 1)
        after = substr(rest, RSTART + RLENGTH)
        print code > js_out
        print before "__XLMAGE_BOOT_SCRIPT_PLACEHOLDER__" after
      } else {
        in_script = 1
        if (length(before) > 0) print before
        if (length(rest) > 0) print rest > js_out
      }
      next
    }
    if (in_script) {
      if (match(line, /<\/script>/)) {
        code = substr(line, 1, RSTART - 1)
        after = substr(line, RSTART + RLENGTH)
        if (length(code) > 0) print code > js_out
        in_script = 0
        print "__XLMAGE_BOOT_SCRIPT_PLACEHOLDER__" after
      } else {
        print line > js_out
      }
      next
    }
    print line
  }
' js_out="$TMP_JS" "$HTML" > "$TMP_HTML"

if [ ! -s "$TMP_JS" ]; then
  rm -f "$TMP_JS" "$TMP_HTML"
  exit 0
fi

if command -v sha256sum >/dev/null 2>&1; then
  HASH="$(sha256sum "$TMP_JS" | awk '{print substr($1,1,16)}')"
elif command -v shasum >/dev/null 2>&1; then
  HASH="$(shasum -a 256 "$TMP_JS" | awk '{print substr($1,1,16)}')"
else
  HASH="bootstrap"
fi

BOOT_FILE="boot-${HASH}.js"
mv "$TMP_JS" "${DIR}/${BOOT_FILE}"

if command -v openssl >/dev/null 2>&1; then
  SRI="sha384-$(openssl dgst -sha384 -binary "${DIR}/${BOOT_FILE}" | openssl base64 -A)"
  TAG="<script type=\"module\" src=\"/${BOOT_FILE}\" crossorigin=\"anonymous\" integrity=\"${SRI}\"></script>"
else
  TAG="<script type=\"module\" src=\"/${BOOT_FILE}\"></script>"
fi

awk -v tag="$TAG" '{
  idx = index($0, "__XLMAGE_BOOT_SCRIPT_PLACEHOLDER__")
  if (idx > 0) {
    print substr($0, 1, idx - 1) tag substr($0, idx + length("__XLMAGE_BOOT_SCRIPT_PLACEHOLDER__"))
  } else {
    print
  }
}' "$TMP_HTML" > "$HTML"
rm -f "$TMP_HTML"

# Append content-hash query `?v=<sha256_16>` to wasm-bindgen `snippets/` imports
# and modulepreload links (wasm-bindgen hashes snippet dirs by source location,
# not content, which otherwise causes SRI mismatches against stale immutable caches)
# and refresh the SRI digest for any rewritten root `xlmage-web-*.js`.
if [ -d "${DIR}/snippets" ] && command -v python3 >/dev/null 2>&1; then
  python3 - "$DIR" <<'PY'
import base64, hashlib, pathlib, re, sys

root = pathlib.Path(sys.argv[1])
html_path = root / "index.html"
html = html_path.read_text(encoding="utf-8")

snippet_versions = {}
for js_file in sorted((root / "snippets").rglob("*.js")):
    rel = js_file.relative_to(root).as_posix()
    digest = hashlib.sha256(js_file.read_bytes()).hexdigest()[:16]
    snippet_versions[rel] = digest

if snippet_versions:
    # 1. Rewrite ES module `from "./snippets/..."` specifiers only (NEVER touch
    #    WASM import-table keys `"./snippets/...":F`). If a bundle's bytes
    #    change, rename it to match its new SHA-256 prefix so immutable caching
    #    never serves stale bytes under the old Trunk hash.
    renames = {}
    for bundle in sorted(root.glob("xlmage-web-*.js")):
        text = bundle.read_text(encoding="utf-8")
        new_text = text
        for rel, ver in snippet_versions.items():
            target = f"./{rel}"
            new_text = re.sub(
                r'(from\s*["\'])' + re.escape(target) + r'(?:\?v=[0-9a-f]+)?(["\'])',
                rf'\g<1>{target}?v={ver}\g<2>',
                new_text,
            )
        if new_text != text:
            raw = new_text.encode("utf-8")
            old_name = bundle.name
            new_hash = hashlib.sha256(raw).hexdigest()[:16]
            new_name = f"xlmage-web-{new_hash}.js"
            new_path = root / new_name
            new_path.write_bytes(raw)
            if new_path != bundle:
                bundle.unlink()
            renames[old_name] = (new_name, raw)

    for old_name, (new_name, raw) in renames.items():
        sri = "sha384-" + base64.b64encode(hashlib.sha384(raw).digest()).decode("ascii")
        old_url = f"/{old_name}"
        new_url = f"/{new_name}"
        old_re = re.escape(old_url)
        def update_bundle_tag(m):
            tag = m.group(0)
            if re.search(rf'(?:href|src)=["\']?{old_re}(?:["\'\s>])', tag):
                tag = tag.replace(old_url, new_url)
                tag = re.sub(
                    r'(integrity=["\']?)sha384-[A-Za-z0-9+/=]+',
                    rf'\g<1>{sri}',
                    tag,
                )
            return tag
        html = re.sub(r'<(?:link|script)\b[^>]*>', update_bundle_tag, html)

    # Update boot-*.js reference & rename boot-*.js if any bundle changed.
    if renames:
        for boot in sorted(root.glob("boot-*.js")):
            btext = boot.read_text(encoding="utf-8")
            new_btext = btext
            for old_name, (new_name, _) in renames.items():
                new_btext = new_btext.replace(f"/{old_name}", f"/{new_name}")
            if new_btext != btext:
                braw = new_btext.encode("utf-8")
                old_boot = boot.name
                new_boot = f"boot-{hashlib.sha256(braw).hexdigest()[:16]}.js"
                new_boot_path = root / new_boot
                new_boot_path.write_bytes(braw)
                if new_boot_path != boot:
                    boot.unlink()
                bsri = "sha384-" + base64.b64encode(hashlib.sha384(braw).digest()).decode("ascii")
                old_boot_re = re.escape(f"/{old_boot}")
                def update_boot_tag(m):
                    tag = m.group(0)
                    if re.search(rf'src=["\']?{old_boot_re}(?:["\'\s>])', tag):
                        tag = tag.replace(f"/{old_boot}", f"/{new_boot}")
                        tag = re.sub(
                            r'(integrity=["\']?)sha384-[A-Za-z0-9+/=]+',
                            rf'\g<1>{bsri}',
                            tag,
                        )
                    return tag
                html = re.sub(r'<script\b[^>]*>', update_boot_tag, html)

    # 2. Rewrite modulepreload hrefs in index.html to match the exact ES module URL.
    for rel, ver in snippet_versions.items():
        href = f"/{rel}"
        html = re.sub(
            r'(href=["\']?)' + re.escape(href) + r'(?:\?v=[0-9a-f]+)?(["\']?(?=[\s>]))',
            rf'\g<1>{href}?v={ver}\g<2>',
            html,
        )

    html_path.write_text(html, encoding="utf-8")
PY
fi

# Generate deterministic gzip-9 sidecars for static web/wasm assets so the
# server can serve Content-Encoding: gzip directly with zero runtime deflate CPU.
if command -v python3 >/dev/null 2>&1; then
  python3 - "$DIR" <<'PY'
import gzip, pathlib, sys

root = pathlib.Path(sys.argv[1])
compressible = {".wasm", ".js", ".mjs", ".css", ".svg", ".json", ".txt"}

for stale_gz in root.rglob("*.gz"):
    stale_gz.unlink()

for path in sorted(root.rglob("*")):
    if not path.is_file():
        continue
    if path.name == "index.html" or path.suffix.lower() not in compressible:
        continue
    raw = path.read_bytes()
    gz = gzip.compress(raw, compresslevel=9, mtime=0)
    if len(gz) < len(raw):
        path.with_name(path.name + ".gz").write_bytes(gz)
PY
fi
