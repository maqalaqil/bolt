#!/usr/bin/env bash
# Build an ad-hoc signed, local Apple Silicon application. Never copy the kernel.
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
if [[ -z ${BOLT_BIN:-} ]]; then
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --locked --release --target aarch64-unknown-linux-musl
    BOLT_BIN="$repo/target/aarch64-unknown-linux-musl/release/bolt"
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
mke2fs -q -t ext4 -O ^has_journal -F -d "$work/root" "$res/guest.img" 32M
install -m 755 "$BOLT_COMPANION" "$bin/Bolt"
clang -Wall -Wextra -Werror -mmacosx-version-min=13.0 -fobjc-arc -framework Foundation \
    -framework Virtualization "$here/Offline/Guest.m" -o "$bin/BoltGuest"
mkdir "$work/Bolt.iconset"
clang -Wall -Wextra -Werror -fobjc-arc -framework AppKit "$here/Offline/Icon.m" -o "$work/icon"
"$work/icon" "$work/Bolt.iconset"
iconutil --convert icns --output "$res/Bolt.icns" "$work/Bolt.iconset"
cp "$here/Offline/Info.plist" "$app/Contents/"
codesign --force --sign - --entitlements "$here/Offline/entitlements.plist" "$bin/BoltGuest"
codesign --force --sign - "$app"
codesign --verify --deep --strict "$app"
mkdir -p "$(dirname "$dest")"
mv "$app" "$dest"
printf 'Built %s\n' "$dest"
