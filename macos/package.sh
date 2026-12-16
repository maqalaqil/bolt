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
mkdir -p "$bin" "$res" "$work/root"
if [[ -n ${BOLT_FIXTURE:-} ]]; then
    cp "$BOLT_FIXTURE" "$work/alpine.tgz"
else
    curl -q -fsSL --proto '=https' --max-time 120 --retry 2 -o "$work/alpine.tgz" \
        https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/aarch64/alpine-minirootfs-3.22.8-aarch64.tar.gz
fi
(cd "$work" && echo '36091efacd083c1cf5a8c837272530bff4fc72db1fbfdef559f52de0d890bca4  alpine.tgz' | shasum -a 256 -c -)
iso=${BOLT_ALPINE_ISO:-"$work/alpine.iso"}
if [[ -z ${BOLT_ALPINE_ISO:-} ]]; then
    curl -q -fsSL --proto '=https' --max-time 300 --retry 2 -o "$iso" \
        https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/aarch64/alpine-virt-3.22.8-aarch64.iso
fi
digest=$(shasum -a 256 <"$iso" | cut -d' ' -f1)
[[ $digest == dd3cec79d32a726d40bace8fc97c2d04f58d7da9dd9084e62a817ed6228181b7 ]] || {
    echo 'Alpine virtual ISO failed SHA-256 verification.' >&2
    exit 1
}
/usr/bin/tar -xf "$iso" -C "$work" boot/vmlinuz-virt boot/modloop-virt
if [[ -z ${BOLT_BIN:-} ]]; then
    export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=/build/home"$'\x1f'"--remap-path-prefix=$PWD=/bolt"
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --locked --release --target aarch64-unknown-linux-musl
    BOLT_BIN="${CARGO_TARGET_DIR:-$repo/target}/aarch64-unknown-linux-musl/release/bolt"
fi
file "$BOLT_BIN" | grep -q 'ELF 64-bit.*ARM aarch64' || { echo 'Expected ARM64 Linux Bolt.' >&2; exit 1; }
if [[ -z ${BOLT_COMPANION:-} ]]; then
    swift build --package-path macos -c release
    BOLT_COMPANION="$(swift build --package-path macos -c release --show-bin-path)/BoltCompanion"
fi
tar -xzf "$work/alpine.tgz" -C "$work/root"
cp "$work/alpine.tgz" "$work/root/"
install -m 755 "$BOLT_BIN" "$work/root/bin/bolt"
install -m 755 "$here/Offline/init" "$here/Offline/run-job" "$work/root/"
mkdir "$work/root/store"
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld RUSTFLAGS="--remap-path-prefix=$HOME=/build/home" \
    cargo build --locked --release --target aarch64-unknown-linux-musl --manifest-path "$here/guest/Cargo.toml"
guest="$here/guest/target/aarch64-unknown-linux-musl/release/bolt-guest"
# Extract only matching drivers from the verified kernel ISO. This
# build-only Python wheel is never copied into the app or the guest.
if [[ -n ${BOLT_SQUASHFS_WHEEL:-} ]]; then
    cp "$BOLT_SQUASHFS_WHEEL" "$work/squashfs.whl"
else
    curl -q -fsSL --proto '=https' --proto-redir '=https' --max-time 120 --retry 2 -o "$work/squashfs.whl" \
        https://files.pythonhosted.org/packages/py2.py3/P/PySquashfsImage/PySquashfsImage-0.9.0-py2.py3-none-any.whl
fi
(cd "$work" && echo 'a8ea154bf946f985c65fab7d8c08dc73da7ad47a0aebf0d13ae50ae56e369f90  squashfs.whl' | shasum -a 256 -c -)
python3 "$here/Offline/prepare-boot.py" "$work" "$guest" "$res"
mke2fs -q -F -t ext4 -E lazy_itable_init=1,lazy_journal_init=1 "$work/store.img" 4G
python3 "$here/Offline/prepare-store.py" "$work" "$res"
mke2fs -q -t ext4 -O ^has_journal -F -d "$work/root" "$res/guest.img" 32M
install -m 755 "$BOLT_COMPANION" "$bin/Bolt"
/usr/bin/strip -S "$bin/Bolt"
clang -Wall -Wextra -Werror -mmacosx-version-min=13.0 -fobjc-arc -framework Foundation \
    -framework Virtualization "$here/Offline/Guest.m" "$here/Offline/Managed.m" -o "$bin/BoltGuest"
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
cp LICENSE THIRD_PARTY.md docs/mcp.md "$res/"
python3 mcp/package.py "$bin/bolt-mcp"
mv "$bin/MCP-NOTICES.txt" "$res/"
python3 mcp/smoke.py "$bin/bolt-mcp"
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
codesign "${sign[@]}" "$app"
codesign --verify --deep --strict "$app"
mkdir -p "$(dirname "$dest")"
mv "$app" "$dest"
printf 'Built %s\n' "$dest"
