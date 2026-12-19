#!/usr/bin/env bash
# Build a self-contained Apple Silicon app from pinned Alpine guest media.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
repo=$(cd "$here/.." && pwd -P)
cd "$repo"
[[ $(uname -sm) == 'Darwin arm64' ]] || { echo 'Build the offline app on an Apple Silicon Mac.' >&2; exit 1; }
dest=${1:-"$repo/target/Bolt.app"}
[[ ! -e $dest && ! -L $dest && $dest == *.app ]] || { echo 'Specify an unused .app path.' >&2; exit 1; }
command -v mke2fs >/dev/null || { echo 'Install e2fsprogs and put mke2fs on PATH.' >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
app="$work/Bolt.app"
bin="$app/Contents/MacOS"
res="$app/Contents/Resources"
mkdir -p "$bin" "$res"
bash "$here/engine.sh" "$app/Contents"
if [[ -z ${BOLT_COMPANION:-} ]]; then
    swift build --package-path macos -c release
    BOLT_COMPANION="$(swift build --package-path macos -c release --show-bin-path)/BoltCompanion"
fi
install -m 755 "$BOLT_COMPANION" "$bin/Bolt"
/usr/bin/strip -S "$bin/Bolt"
mkdir "$work/Bolt.iconset"
clang -Wall -Wextra -Werror -fobjc-arc -framework AppKit "$here/Offline/Icon.m" -o "$work/icon"
"$work/icon" "$repo/assets/bolt.svg" "$work/Bolt.iconset"
iconutil --convert icns --output "$res/Bolt.icns" "$work/Bolt.iconset"
cp "$here/Offline/Info.plist" "$app/Contents/"
version=$(awk -F'"' '/^version =/ {print $2; exit}' Cargo.toml)
[[ $version == "$(plutil -extract BoltEngineVersion raw -o - "$app/Contents/Info.plist")" ]] || {
    echo 'BoltEngineVersion does not match Cargo.toml.' >&2
    exit 1
}
cp LICENSE THIRD_PARTY.md docs/mcp.md docs/remote.md "$res/"
python3 mcp/package.py "$bin/bolt-mcp"
mv "$bin/MCP-NOTICES.txt" "$res/"
python3 mcp/smoke.py "$bin/bolt-mcp"
python3 mesh/scripts/package.py "$bin/bolt-mesh" "$res/mesh"
rustdocs="$(rustc --print sysroot)/share/doc/rust"
[[ -s "$rustdocs/COPYRIGHT-library.html" ]] || { echo 'Install rust-docs for the toolchain notices.' >&2; exit 1; }
mkdir -p "$res/licenses"
cp "$rustdocs/COPYRIGHT-library.html" "$rustdocs/licenses/"{MIT,Apache-2.0}.txt \
    licenses/musl-1.2.5.txt "$res/licenses/"
python3 scripts/licenses.py aarch64-unknown-linux-musl > "$res/Dependencies.txt"
sign=(--force --sign -)
if [[ -n ${BOLT_SIGN_IDENTITY:-} ]]; then
    [[ $BOLT_SIGN_IDENTITY == "Developer ID Application: "* ]] || {
        echo 'Set BOLT_SIGN_IDENTITY to a Developer ID Application identity.' >&2
        exit 1
    }
    sign=(--force --timestamp --options runtime --sign "$BOLT_SIGN_IDENTITY")
fi
codesign "${sign[@]}" --entitlements "$here/Offline/mcp-entitlements.plist" "$bin/bolt-mcp"
codesign "${sign[@]}" --entitlements "$here/Offline/entitlements.plist" "$bin/BoltGuest"
codesign "${sign[@]}" "$bin/bolt-mesh"
codesign "${sign[@]}" "$bin/bolt-import"
codesign "${sign[@]}" "$app"
codesign --verify --deep --strict "$app"
mkdir -p "$(dirname "$dest")"
mv "$app" "$dest"
printf 'Built %s\n' "$dest"
