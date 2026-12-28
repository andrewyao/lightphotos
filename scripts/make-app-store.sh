#!/usr/bin/env bash
# SPDX-License-Identifier: MIT OR Apache-2.0

# Build LightPhotos for the Mac App Store: a sandboxed app without the
# features that need the network (Cargo.toml's `app-store`). The direct
# download is scripts/make-dmg.sh.
#
#   ./scripts/make-app-store.sh --local      # sandboxed .app for this Mac, to test
#   ./scripts/make-app-store.sh              # signed universal .pkg
#   ./scripts/make-app-store.sh --validate   # ... and have Apple check it
#   ./scripts/make-app-store.sh --upload     # ... and send it to App Store Connect
#
# Output goes to target/app-store/. An upload is not a review submission; that
# is a separate step on the App Store Connect site.
#
# The .pkg needs, from the Apple Developer account:
#   APP_STORE_PROFILE       the Mac App Store Connect provisioning profile's path
#   an "Apple Distribution" and a "Mac Installer Distribution" certificate in
#   the keychain. Set APP_SIGN_IDENTITY or PKG_SIGN_IDENTITY to pick one by hash.
# --validate and --upload also need an App Store Connect API key:
#   APPLE_API_KEY_PATH (the .p8 file), APPLE_API_KEY_ID and APPLE_API_ISSUER
# Optional:
#   APP_VERSION    defaults to the newest v* tag
#   BUILD_NUMBER   defaults to the commit count. Apple refuses a repeat, so set
#                  it to upload one commit twice.
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
cd "$ROOT"
BUNDLE_ID="app.lightphotos"
OUT="$ROOT/target/app-store"
APP="$OUT/LightPhotos.app"
PKG="$OUT/LightPhotos.pkg"

die() { echo "error: $*" >&2; exit 1; }

mode="${1:-package}"
case "$mode" in
  package | --local | --validate | --upload) ;;
  *) die "usage: $0 [--local | --validate | --upload]" ;;
esac

# The first identity in the keychain whose name starts with one of the given
# prefixes. Installer certificates sign packages, not code, so the search
# isn't limited to the codesigning policy.
identity() {
  local found prefix
  found="$(security find-identity -v)"
  for prefix in "$@"; do
    awk -v p="\"$prefix: " 'index($0, p) { print $2; exit }' <<<"$found" | grep . && return
  done
  return 1
}

# Everything the signing needs is checked before the long build.
if [[ "$mode" == --local ]]; then
  sign_as="$(identity "Apple Development")" || sign_as="-"
  targets=("$(rustc -vV | sed -n 's/^host: //p')")
else
  profile="${APP_STORE_PROFILE:-}"
  [[ -f "$profile" ]] || die "set APP_STORE_PROFILE to the Mac App Store Connect provisioning profile for $BUNDLE_ID"
  sign_as="${APP_SIGN_IDENTITY:-$(identity "Apple Distribution" "3rd Party Mac Developer Application")}" \
    || die "no Apple Distribution certificate in the keychain (Xcode > Settings > Accounts > Manage Certificates)"
  installer="${PKG_SIGN_IDENTITY:-$(identity "3rd Party Mac Developer Installer" "Mac Installer Distribution")}" \
    || die "no Mac Installer Distribution certificate in the keychain (Xcode > Settings > Accounts > Manage Certificates)"
  if [[ "$mode" != package ]]; then
    for var in APPLE_API_KEY_PATH APPLE_API_KEY_ID APPLE_API_ISSUER; do
      [[ -n "${!var:-}" ]] || die "$mode needs $var"
    done
  fi
  targets=(aarch64-apple-darwin x86_64-apple-darwin)
fi

version="${APP_VERSION:-$(git tag --list 'v*' --sort=-v:refname | head -1)}"
version="${version#v}"
[[ "$version" =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]] || die "the version must look like 1.2.3, got '$version'; set APP_VERSION"
build="${BUILD_NUMBER:-$(git rev-list --count HEAD)}"
[[ "$build" =~ ^[0-9]+(\.[0-9]+){0,2}$ ]] || die "BUILD_NUMBER must be a number like 42, got '$build'"

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

entitlements="$work/app.entitlements"
cp "$ROOT/packaging/app-store.entitlements" "$entitlements"
if [[ "$mode" != --local ]]; then
  security cms -D -i "$profile" -o "$work/profile.plist"
  from_profile() { /usr/libexec/PlistBuddy -c "Print :Entitlements:$1" "$work/profile.plist"; }
  team="$(from_profile com.apple.developer.team-identifier)"
  app_id="$(from_profile com.apple.application-identifier)" \
    || die "$profile is not a macOS provisioning profile"
  [[ "$app_id" == "$team.$BUNDLE_ID" ]] || die "$profile is for $app_id, not $team.$BUNDLE_ID"
  /usr/libexec/PlistBuddy \
    -c "Add :com.apple.application-identifier string $app_id" \
    -c "Add :com.apple.developer.team-identifier string $team" "$entitlements"
fi

"$ROOT/scripts/setup-vendor-rawler.sh"

export MACOSX_DEPLOYMENT_TARGET=11.0
export LIGHTPHOTOS_VERSION="$version"
target_args=()
for target in "${targets[@]}"; do
  target_args+=(--target "$target")
  if cargo tree --target "$target" --features app-store -e normal | grep -q rawler; then
    die "rawler (LGPL) is in the $target dependency graph; it must not ship in the App Store"
  fi
done
rustup target add "${targets[@]}"
echo "==> Building $version ($build) for ${targets[*]}"
cargo build --release --features app-store --bin lightphotos "${target_args[@]}"

echo "==> Assembling $APP"
rm -rf "$APP" "$PKG"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
bin="$APP/Contents/MacOS/lightphotos"
built=()
for target in "${targets[@]}"; do built+=("$ROOT/target/$target/release/lightphotos"); done
lipo -create -output "$bin" "${built[@]}"
strip "$bin"
chmod 755 "$bin"

# Apple refuses private symbols. src/shell/private_api.rs keeps winit's out.
if private="$(nm -u "$bin" | grep -E '\b_(CGS|SLS)[A-Z]')"; then
  die "the app imports private symbols: $private"
fi

# Apple Photos is in the direct download only (Cargo.toml's `apple-photos`).
if otool -L "$bin" | grep -q '/Photos\.framework/'; then
  die "the app links Photos.framework, which needs a permission this build doesn't declare"
fi

plist="$APP/Contents/Info.plist"
cp "$ROOT/Info.plist" "$plist"
plutil -replace CFBundleShortVersionString -string "$version" "$plist"
plutil -replace CFBundleVersion -string "$build" "$plist"
plutil -replace CFBundleSupportedPlatforms -json '["MacOSX"]' "$plist"
plutil -replace LSApplicationCategoryType -string public.app-category.photography "$plist"
cp "$ROOT/assets/icon/AppIcon.icns" "$APP/Contents/Resources/"
cp "$ROOT/LICENSE-MIT" "$ROOT/LICENSE-APACHE" "$ROOT/THIRD-PARTY-LICENSES.txt" "$APP/Contents/Resources/"
if [[ "$mode" != --local ]]; then
  cp "$profile" "$APP/Contents/embedded.provisionprofile"
fi
# A downloaded profile carries a quarantine flag, which Apple refuses.
xattr -cr "$APP"

echo "==> Signing"
codesign --force --sign "$sign_as" --entitlements "$entitlements" "$APP"
codesign --verify --strict --verbose=2 "$APP"
if [[ "$mode" == --local ]]; then
  echo "==> Wrote $APP (sandboxed, for testing on this Mac)"
  exit 0
fi

productbuild --component "$APP" /Applications --sign "$installer" "$PKG"
pkgutil --check-signature "$PKG"
echo "==> Wrote $PKG"

if [[ "$mode" != package ]]; then
  key=(--api-key "$APPLE_API_KEY_ID" --api-issuer "$APPLE_API_ISSUER" --p8-file-path "$APPLE_API_KEY_PATH")
  echo "==> Asking Apple to validate it"
  xcrun altool --validate-app "$PKG" "${key[@]}"
fi
if [[ "$mode" == --upload ]]; then
  echo "==> Uploading $version ($build) to App Store Connect"
  xcrun altool --upload-package "$PKG" "${key[@]}"
fi
