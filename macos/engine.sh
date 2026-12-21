#!/usr/bin/env bash
# Build the Linux VM, its boot files and the BoltGuest helper into an app layout.
# package.sh adds the desktop app around it. The result works on its own for
# engine tests: Contents/MacOS/BoltGuest and Contents/Resources, signed ad hoc.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
repo=$(cd "$here/.." && pwd -P)
cd "$repo"
[[ $(uname -sm) == 'Darwin arm64' ]] || { echo 'Build the engine on an Apple Silicon Mac.' >&2; exit 1; }
contents=${1:?'Pass the Contents folder to fill'}
[[ ! -e $contents/MacOS/BoltGuest && ! -e $contents/Resources/vmlinuz ]] || { echo 'Specify an unused Contents folder.' >&2; exit 1; }
command -v mke2fs >/dev/null || { echo 'Install e2fsprogs and put mke2fs on PATH.' >&2; exit 1; }
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
bin="$contents/MacOS"
res="$contents/Resources"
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
# Keep build folders out of the panic messages of both Linux programs.
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=/build/home"$'\x1f'"--remap-path-prefix=$PWD=/bolt"
# The ar of Xcode 27 drops Linux objects and leaves an empty library, which shows
# only much later as missing symbols. Try each archiver on one small object.
keeps_linux_objects() {
    rm -f "$work/probe.a"
    "$1" cq "$work/probe.a" "$work/probe.o" && "$1" s "$work/probe.a" &&
        "$1" t "$work/probe.a" | grep -qx probe.o
} 2>/dev/null
if [[ -z ${BOLT_BIN:-} ]]; then
    echo 'int probe;' | cc --target=aarch64-unknown-linux-musl -ffreestanding -x c -c - -o "$work/probe.o"
    archiver=${AR_aarch64_unknown_linux_musl:-ar}
    keeps_linux_objects "$archiver" ||
        archiver=$(rustc --print sysroot)/lib/rustlib/aarch64-apple-darwin/bin/llvm-ar
    keeps_linux_objects "$archiver" || {
        echo 'The ar of this Mac creates empty Linux libraries. Run: rustup component add llvm-tools' >&2
        exit 1
    }
    export AR_aarch64_unknown_linux_musl=$archiver
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --locked --release --target aarch64-unknown-linux-musl
    BOLT_BIN="${CARGO_TARGET_DIR:-$repo/target}/aarch64-unknown-linux-musl/release/bolt"
fi
file "$BOLT_BIN" | grep -q 'ELF 64-bit.*ARM aarch64' || { echo 'Expected ARM64 Linux Bolt.' >&2; exit 1; }
tar -xzf "$work/alpine.tgz" -C "$work/root"
# The unprivileged offline runner also imports this verified public fixture.
install -m 644 "$work/alpine.tgz" "$work/root/alpine.tgz"
install -m 755 "$BOLT_BIN" "$work/root/bin/bolt"
install -m 755 "$here/Offline/init" "$here/Offline/run-job" "$work/root/"
mkdir "$work/root/store"
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --locked --release \
    --target aarch64-unknown-linux-musl --manifest-path "$here/guest/Cargo.toml" --target-dir "$here/guest/target"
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
# Templates for new disks at their final size: 4 GiB for small disks, 64 GiB for
# the default. Both stay sparse. Linux never grows a disk while it runs.
for size in 4 64; do
    mke2fs -q -F -t ext4 -m 0 -E lazy_itable_init=1,lazy_journal_init=1 "$work/store-$size.img" ${size}G
done
python3 "$here/Offline/prepare-store.py" "$work" "$res"
# Init copies the mapping helpers to a RAM disk that it owns, because files in
# this image keep the account of the build machine. They enforce these ranges.
mkdir -p "$work/root/setid" "$work/root/usr/libexec" "$work/root/var/folders" \
    "$work/root/Users" "$work/root/Volumes" "$work/root/private"
install -m 755 "$guest" "$work/root/usr/libexec/bolt-idmap"
for kind in uid gid; do
    ln -s "/setid/new${kind}map" "$work/root/usr/bin/new${kind}map"
    echo 'bolt:100000:65536' > "$work/root/etc/sub$kind"
done
# The Mac answers names. See guest/src/names.rs.
rm -f "$work/root/etc/resolv.conf"
ln -s /run/resolv.conf "$work/root/etc/resolv.conf"
printf 'RESOLV_CONF=no\n' > "$work/root/etc/udhcpc/udhcpc.conf"
mke2fs -q -t ext4 -O ^has_journal -F -d "$work/root" "$res/guest.img" 96M
clang -Wall -Wextra -Werror -mmacosx-version-min=13.0 -fobjc-arc -framework Foundation \
    -framework Virtualization -framework CoreServices "$here/Offline/"{Guest,Managed,Engine,Names,Ports,Relay,Settings,Share}.m -o "$bin/BoltGuest"
install -d "$res/bin"
install -m 755 "$here/cli/bolt" "$res/bin/bolt"
# bolt import runs on the Mac, so Linux never gets the socket of another engine.
cargo build --locked --release --manifest-path "$here/import/Cargo.toml" --target-dir "$here/import/target"
install -m 755 "$here/import/target/release/bolt-import" "$bin/bolt-import"
/usr/bin/strip -S "$bin/bolt-import"
codesign --force --sign - "$bin/bolt-import"
codesign --force --sign - --entitlements "$here/Offline/entitlements.plist" "$bin/BoltGuest"
