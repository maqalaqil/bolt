#!/usr/bin/env bash
# Recreate the emulated comparison on a Debian 13 x86-64 host.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
repo=${BOLT_ROOT:-$(cd "$here/../.." && pwd -P)}
binary=${BOLT_BIN:-$repo/target/x86_64-unknown-linux-musl/release/bolt}
runs=${RUNS:-20}
warmups=${WARMUPS:-3}
if [[ $(uname -sm) != "Linux x86_64" || $EUID -eq 0 ]]; then
    echo 'Run as a regular user on Debian 13 x86-64.' >&2
    exit 1
fi
if [[ ! $runs =~ ^[1-9][0-9]*$ || ! $warmups =~ ^[0-9]+$ ]]; then
    echo 'RUNS must be a positive integer and WARMUPS a nonnegative integer.' >&2
    exit 1
fi
if [[ ! -f "$binary" ]]; then
    echo 'Build with cargo build --locked --release --target x86_64-unknown-linux-musl or set BOLT_BIN.' >&2
    exit 1
fi
for command in curl python3 dpkg-deb ldd xzcat tar timeout sha256sum; do
    command -v "$command" >/dev/null || { echo "Missing $command" >&2; exit 1; }
done
binary=$(realpath "$binary")
repo=$(realpath "$repo")
work=$(mktemp -d "$PWD/.bolt-vm.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
if [[ $work == *,* ]]; then
    echo 'Use a directory without commas for the QEMU 9p share.' >&2
    exit 1
fi
cache=$(realpath -m "${BOLT_VM_CACHE:-$work/cache}")
out=$(realpath -m "${RESULT_DIR:-$PWD/bolt-vm-$(date -u +%Y%m%dT%H%M%SZ)}")
mkdir -- "$out"
echo "Writing results to $out"
cd "$work"
mkdir kernel emu ram alpine kiri share
python3 "$here/fetch.py" "$cache"
python3 "$repo/bench/mkimage.py" alpine.tgz alpine.tar
echo '117557ada6b07f26afc4df0a1af548e9e5f90aeeaec8794e615557615b8ae1ac  alpine.tar' | sha256sum -c -
kernel=6.12.117+deb13-amd64
mkdir -p ram/modules
ln -s usr/lib kernel/lib
(
    export LD_LIBRARY_PATH="$work/emu/usr/lib/x86_64-linux-gnu"
    "$work/emu/usr/sbin/depmod" -b "$work/kernel" "$kernel"
    for mod in virtio_pci 9pnet_virtio 9p overlay bridge veth br_netfilter nf_tables xt_addrtype ip_tables nf_nat; do
        "$work/emu/usr/sbin/modprobe" -d "$work/kernel" -S "$kernel" --show-depends "$mod"
    done | awk '/^insmod / && !seen[$2]++ {print $2}' >modules
)
n=100
while read -r module; do
    n=$((n+1))
    xzcat "$module" >"ram/modules/$n-$(basename "$module" .xz)"
done <modules

cp -a alpine/. ram/
mkdir -p ram/{lib/x86_64-linux-gnu,lib64,fixtures,dev,sys,proc,tmp,root,run,share,etc/docker}
cp -L /lib64/ld-linux-x86-64.so.2 ram/lib64/
ldd ram/usr/bin/python3.13 ram/usr/lib/python3.13/lib-dynload/*.so >python-deps
if grep -F 'not found' python-deps; then
    echo 'Install the missing Debian 13 shared libraries for Python.' >&2
    exit 1
fi
awk '/=> \// {print $3}' python-deps | sort -u | xargs cp -L -t ram/lib/x86_64-linux-gnu
cp -L /lib/x86_64-linux-gnu/libgcc_s.so.1 ram/lib/x86_64-linux-gnu/
cp kiri/usr/bin/{kiri,kiri-init} ram/usr/bin/
cp docker/{docker,dockerd,runc,containerd,containerd-shim-runc-v2,docker-init,docker-proxy} ram/usr/bin/
cp alpine.tar alpine.tgz ram/fixtures/
ln -s python3.13 ram/usr/bin/python3
echo '{"features":{"containerd-snapshotter":false}}' >ram/etc/docker/daemon.json
cp "$binary" ram/usr/bin/bolt
cp "$here/init" "$here/bootinit" ram/
chmod +x ram/init ram/bootinit ram/usr/bin/bolt
cp "$repo/bench/host_info.py" "$repo/bench/compare.py" "$repo/bench/api_control.py" "$here/guest.sh" share/
printf '%s %s\n' "$runs" "$warmups" >share/settings
(cd ram && find . -print0 | ../emu/usr/bin/cpio --null -o -H newc --owner 0:0) >initrd
export LD_LIBRARY_PATH="$work/emu/usr/lib/x86_64-linux-gnu"
emu/usr/bin/qemu-system-x86_64 --version
echo 'Booting a disposable offline VM. Full runs can take several minutes.'
status=0
timeout --kill-after=10s "${VM_TIMEOUT:-1800}" emu/usr/bin/qemu-system-x86_64 \
    -L "$work/emu/usr/share/qemu" -bios "$work/emu/usr/share/seabios/bios-256k.bin" \
    -nodefaults -no-user-config -nographic -serial stdio -machine pc \
    -accel tcg,thread=multi,tb-size=512 -cpu max -smp 2 -m 2304 \
    -nic none -monitor none -no-reboot -kernel "kernel/boot/vmlinuz-$kernel" \
    -append "console=ttyS0 quiet panic=1 rdinit=/init" -initrd initrd \
    -fsdev local,id=sh,path="$work/share",security_model=none \
    -device virtio-9p-pci,fsdev=sh,mount_tag=data </dev/null 2>&1 | tee "$out/console.log" || status=$?
for f in guest-status docker.log kiri.log bolt.log cli.json api.json api-shell.json; do
    if [[ -f share/$f && ! -L share/$f ]]; then cp "share/$f" "$out/"; fi
done
if [[ $status != 0 || ! -s $out/guest-status || $(cat "$out/guest-status") != 0 ]]; then
    echo "Guest benchmark failed. See logs in $out" >&2
    exit 1
fi
python3 - "$out/cli.json" "$out/api.json" "$out/api-shell.json" <<'PY'
import json
import sys
from pathlib import Path
for name in sys.argv[1:]:
    if json.loads(Path(name).read_text()).get("complete") is not True:
        raise SystemExit(f"incomplete comparison in {name}")
PY
echo "Emulated comparison complete. See $out"
