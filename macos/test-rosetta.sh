#!/usr/bin/env bash
# Run programs of an x86-64 image next to the native one. Needs Rosetta, which
# this script never installs, and downloads a pinned Alpine root filesystem.
set -euo pipefail
app=${1:?"Pass an absolute path to a built Bolt.app"}
work=$(mktemp -d /tmp/bolt-rosetta.XXXXXX)
export BOLT_ENGINE_DIR="$work/engine" DOCKER_CONFIG="$work/config"
export DOCKER_HOST="unix://$BOLT_ENGINE_DIR/docker.sock"
unset DOCKER_CONTEXT
bolt="$app/Contents/Resources/bin/bolt"
cleanup() {
    "$bolt" engine stop || :
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir -m 700 "$DOCKER_CONFIG"
"$bolt" engine start
"$bolt" engine status --json | python3 -c 'import json,sys; sys.exit(not json.load(sys.stdin)["rosetta"])' ||
    { echo 'Rosetta is not installed on this Mac.' >&2; exit 1; }
curl -q -fsSL --proto '=https' --retry 2 --max-time 120 -o "$work/alpine.tgz" \
    https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/x86_64/alpine-minirootfs-3.22.8-x86_64.tar.gz
echo "2d7f46af9b7e86ad64ebeba3fe9b75b62dd5b259e708afb2ab21268f627696e5  $work/alpine.tgz" | shasum -a 256 -c - >/dev/null
"$app/Contents/MacOS/BoltGuest" import "$BOLT_ENGINE_DIR" alpine:x86 < "$work/alpine.tgz"
run=(docker run --rm --pull never --network none)
expect() {
    local label=$1 wanted=$2 actual
    shift 2
    actual=$("$@" 2>&1) || { echo "$label failed: $actual" >&2; exit 1; }
    [[ $actual == "$wanted" ]] || { echo "$label: expected '$wanted', got '$actual'" >&2; exit 1; }
}
expect 'architecture' x86_64 "${run[@]}" alpine:x86 uname -m
expect 'native image' aarch64 "${run[@]}" alpine:demo uname -m
expect 'program file' 003e "${run[@]}" alpine:x86 sh -c 'od -An -tx2 -j18 -N2 /bin/busybox | tr -d " "'
expect 'pipes and child processes' 5000050000 "${run[@]}" alpine:x86 \
    sh -c "seq 100000 | awk '{s += \$1} END {printf \"%.0f\", s}'"
expect 'another user, read only' 1234 "${run[@]}" --read-only -u 1234 alpine:x86 id -u
echo 'Rosetta passed architecture, process and user checks.'
