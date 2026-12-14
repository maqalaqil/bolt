#!/usr/bin/env bash
# Download Alpine minirootfs directly inside the selected Linux VM.
set -euo pipefail
vm=${1:?Usage: bash macos/import-alpine.sh INSTANCE}
[[ $vm =~ ^[a-zA-Z0-9][a-zA-Z0-9._-]*$ ]] || { echo 'Invalid VM name' >&2; exit 2; }
"${BOLT_LIMACTL:-limactl}" shell --workdir=/ "$vm" /bin/bash -ec '
    set -eu
    arch=$(uname -m)
    case "$arch" in
        aarch64) sha=36091efacd083c1cf5a8c837272530bff4fc72db1fbfdef559f52de0d890bca4 ;;
        x86_64) sha=2d7f46af9b7e86ad64ebeba3fe9b75b62dd5b259e708afb2ab21268f627696e5 ;;
        *) echo "Unsupported guest architecture $arch" >&2; exit 1 ;;
    esac
    bolt="$HOME/.local/bin/bolt"
    names=$("$bolt" images)
    if grep -q "^alpine:demo " <<<"$names"; then
        echo "Image alpine:demo already exists. Leaving it unchanged."
        exit 0
    fi
    work=$(mktemp -d)
    trap "rm -rf -- \"\$work\"" EXIT
    cd "$work"
    curl -q -fsSL --proto "=https" --max-time 120 --retry 2 \
        "https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/$arch/alpine-minirootfs-3.22.8-$arch.tar.gz" -o alpine.tgz
    echo "$sha  alpine.tgz" | sha256sum -c -
    "$bolt" import alpine:demo alpine.tgz
    "$bolt" run --read-only alpine:demo /bin/uname -m
'
