#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0

# Build the wasm app via trunk and sync the output into the lightphotos.app
# site repo's public/ (its Astro build copies public/ straight into dist/),
# automating the manual steps documented in that repo's public/app.html
# comment: build, copy the four asset files, the snippets/ dir, the full Chinese font,
# the sample photos and the license files (LICENSE-MIT, LICENSE-APACHE, LICENSE-LGPL for rawler,
# THIRD-PARTY-LICENSES.txt) into
# public/app/ (deleting stale hashed ones), update the two hashed URLs in
# public/app.html. Also copies the app icons to public/ and links them from
# app.html. Does NOT commit or push in the site repo — review the diff there
# and do that yourself.
#
# Run scripts/setup-web.sh first; this stops with a pointer to it if a setup
# step is missing.

set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
SITE_DIR="${LIGHTPHOTOS_SITE_DIR:-$ROOT/../lightphotos-app}"
SITE_PUBLIC="$SITE_DIR/public"

if [[ ! -f "$SITE_PUBLIC/app.html" ]]; then
  echo "error: no public/app.html found in $SITE_DIR" >&2
  echo "       set LIGHTPHOTOS_SITE_DIR to the lightphotos.app checkout if it's elsewhere" >&2
  exit 1
fi

cd "$ROOT"
source "$ROOT/scripts/web-env.sh"

missing() {
  echo "error: $1; run ./scripts/setup-web.sh" >&2
  exit 1
}

command -v trunk >/dev/null 2>&1 || missing "trunk not found"
# Checked first because querying a missing toolchain makes rustup install it.
rustup toolchain list | grep -q "^$WEB_TOOLCHAIN-" \
  || missing "$WEB_TOOLCHAIN is not installed"
rustup target list --toolchain "$WEB_TOOLCHAIN" --installed 2>/dev/null \
  | grep -qx wasm32-unknown-unknown \
  || missing "$WEB_TOOLCHAIN has no wasm32-unknown-unknown target"
rustup component list --toolchain "$WEB_TOOLCHAIN" --installed 2>/dev/null \
  | grep -qx rust-src \
  || missing "$WEB_TOOLCHAIN has no rust-src"
"$ROOT/scripts/setup-vendor-rawler.sh" --check \
  || missing "vendored rawler is missing or out of date"

# index.html has trunk copy the full Chinese font into the build. A no-op once
# the file is present and verified.
echo "==> Ensuring the full Chinese font is present"
"$ROOT/scripts/fetch-cjk-font.sh"

# Always --release: a debug wasm build is 10-30x slower at RAW decode.
echo "==> Building (trunk build --release)"
trunk build --release --config "$ROOT/Trunk.toml"

DIST="$ROOT/dist"
NEW_JS="$(find "$DIST" -maxdepth 1 -name 'lightphotos-*.js' | head -1)"
NEW_WASM="$(find "$DIST" -maxdepth 1 -name 'lightphotos-*_bg.wasm' | head -1)"
if [[ -z "$NEW_JS" || -z "$NEW_WASM" ]]; then
  echo "error: no lightphotos-*.js and lightphotos-*_bg.wasm found in $DIST after build" >&2
  exit 1
fi
# trunk hashes the JS glue and the wasm separately, so they differ.
NEW_JS_HASH="$(basename "$NEW_JS" .js | sed 's/^lightphotos-//')"
NEW_WASM_HASH="$(basename "$NEW_WASM" _bg.wasm | sed 's/^lightphotos-//')"

OLD_JS_HASH="$(grep -o 'lightphotos-[0-9a-f]*\.js' "$SITE_PUBLIC/app.html" | head -1 | sed 's/^lightphotos-//; s/\.js$//')"
OLD_WASM_HASH="$(grep -o 'lightphotos-[0-9a-f]*_bg\.wasm' "$SITE_PUBLIC/app.html" | head -1 | sed 's/^lightphotos-//; s/_bg\.wasm$//')"
echo "==> JS hash:   ${OLD_JS_HASH:-none} -> $NEW_JS_HASH"
echo "==> wasm hash: ${OLD_WASM_HASH:-none} -> $NEW_WASM_HASH"

# The icons go to the site root rather than app/, so every page on the site
# can link them, and iOS finds /apple-touch-icon.png without being told.
# This runs before the hashed files are swapped: if it fails, public/app/ and
# the URLs in app.html still agree.
echo "==> Copying icons into $SITE_PUBLIC"
cp "$ROOT/assets/icon/favicon.png" "$ROOT/assets/icon/apple-touch-icon.png" "$SITE_PUBLIC/"
if ! grep -q 'rel="icon"' "$SITE_PUBLIC/app.html"; then
  echo "==> Linking icons from public/app.html"
  perl -0pi -e 's{(<meta name="viewport"[^>]*>\n)}{$1  <link rel="icon" type="image/png" href="/favicon.png" />\n  <link rel="apple-touch-icon" href="/apple-touch-icon.png" />\n}' \
    "$SITE_PUBLIC/app.html"
  grep -q 'rel="icon"' "$SITE_PUBLIC/app.html" \
    || { echo "error: no viewport <meta> in public/app.html to put the icon links after" >&2; exit 1; }
fi

# The app runs its decode workers as wasm threads over a SharedArrayBuffer,
# which a browser only hands to a cross-origin isolated page. Cloudflare
# Pages reads response headers from public/_headers. Without these the app
# page fails to load at all rather than running slower.
if ! grep -q "Cross-Origin-Embedder-Policy" "$SITE_PUBLIC/_headers" 2>/dev/null; then
  echo "==> Adding cross-origin isolation headers to public/_headers"
  cat >> "$SITE_PUBLIC/_headers" <<'HEADERS'
/app
  Cross-Origin-Opener-Policy: same-origin
  Cross-Origin-Embedder-Policy: require-corp
/app.html
  Cross-Origin-Opener-Policy: same-origin
  Cross-Origin-Embedder-Policy: require-corp
/app/*
  Cross-Origin-Opener-Policy: same-origin
  Cross-Origin-Embedder-Policy: require-corp
HEADERS
fi

mkdir -p "$SITE_PUBLIC/app"

echo "==> Removing stale hashed files from $SITE_PUBLIC/app"
rm -f "$SITE_PUBLIC"/app/lightphotos-*.js "$SITE_PUBLIC"/app/lightphotos-*_bg.wasm

echo "==> Copying build output into $SITE_PUBLIC/app"
cp "$NEW_JS" "$NEW_WASM" "$SITE_PUBLIC/app/"
cp "$DIST/NotoSansSC-Regular.otf" "$SITE_PUBLIC/app/"
rm -rf "$SITE_PUBLIC/app/samples"
cp -R "$DIST/samples" "$SITE_PUBLIC/app/"
cp "$ROOT/LICENSE-MIT" "$ROOT/LICENSE-APACHE" "$ROOT/patches/LICENSE-LGPL" "$ROOT/THIRD-PARTY-LICENSES.txt" "$SITE_PUBLIC/app/"
# The Web Worker pool's bundle is gone; decodes run as wasm threads now.
rm -f "$SITE_PUBLIC/app/wasm_worker.js" "$SITE_PUBLIC/app/wasm_worker_bg.wasm"
# wasm-bindgen `inline_js` blocks land in snippets/, and the JS glue imports
# them as modules. Missing, they 404 and the whole app fails to load.
rm -rf "$SITE_PUBLIC/app/snippets"
if [[ -d "$DIST/snippets" ]]; then
  cp -R "$DIST/snippets" "$SITE_PUBLIC/app/"
fi

echo "==> Updating hashed URLs in public/app.html"
if [[ -n "$OLD_JS_HASH" ]]; then
  sed -i '' "s/lightphotos-${OLD_JS_HASH}\.js/lightphotos-${NEW_JS_HASH}.js/g" "$SITE_PUBLIC/app.html"
fi
if [[ -n "$OLD_WASM_HASH" ]]; then
  sed -i '' "s/lightphotos-${OLD_WASM_HASH}_bg\.wasm/lightphotos-${NEW_WASM_HASH}_bg.wasm/g" "$SITE_PUBLIC/app.html"
fi

echo "==> Done. Review the diff in $SITE_DIR and commit/push there yourself:"
echo "    cd $SITE_DIR && git status"
