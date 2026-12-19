#!/usr/bin/env bash
# Check CPU, memory, swap and disk settings of the Mac engine, and that a disk
# with data can grow.
set -euo pipefail
app=${1:?"Pass an absolute path to a built Bolt.app"}
work=$(mktemp -d /tmp/bolt-settings.XXXXXX)
export BOLT_ENGINE_DIR="$work/engine" DOCKER_CONFIG="$work/config"
unset DOCKER_HOST DOCKER_CONTEXT
bolt="$app/Contents/Resources/bin/bolt"
trap '"$bolt" engine stop || :; rm -rf -- "$work"' EXIT
mkdir -m 700 "$DOCKER_CONFIG"
d() { docker -H "unix://$BOLT_ENGINE_DIR/docker.sock" "$@"; }
inside() { d run --rm --pull never --network none "$@"; }
get() { "$bolt" engine status --json | python3 -c 'import json,sys; v=json.load(sys.stdin)
for k in sys.argv[1].split("."): v=v[k]
print(v)' "$1"; }
fails() { if "$@" 2>"$work/error"; then echo "accepted: $*" >&2; exit 1; fi; }

"$bolt" engine set --disk 4 | grep -q Saved
"$bolt" engine start
[[ $(get cpus) == 2 && $(get memoryBytes) == $((1 << 30)) && $(get diskBytes) == $((4 << 30)) ]]
[[ $(inside alpine:demo awk '/SwapTotal/ {print $2}' /proc/meminfo) == 0 ]]
# A volume with known contents must survive the larger disk.
inside -v kept:/data alpine:demo sh -c 'head -c 50000000 /dev/urandom >/data/file; sha256sum /data/file' >"$work/sum"

for bad in '--disk 3' '--cpus 0' '--memory 1.5' '--swap -1' '--cpus' '--other 1' ''; do
    # shellcheck disable=SC2086
    fails "$bolt" engine set $bad
done
"$bolt" engine set --cpus 3 --memory 2 --swap 1 --disk 64 | grep -q restart
# Saving changes nothing until the restart.
[[ $(get cpus) == 2 && $(get settings.cpus) == 3 ]]
"$bolt" engine restart
[[ $(get cpus) == 3 && $(get memoryBytes) == $((2 << 30)) && $(get diskBytes) == $((64 << 30)) ]]
[[ $(inside alpine:demo nproc) == 3 ]]
(($(inside alpine:demo awk '/SwapTotal/ {print $2}' /proc/meminfo) > 1000000))
# The free space also depends on the Mac, so look at the size.
for _ in $(seq 50); do
    size=$(inside -v kept:/data alpine:demo df -k /data | awk 'END {print $2}')
    ((size < 60000000)) || break
    sleep 0.2
done
((size > 60000000)) || { echo "the larger disk has only $size KiB" >&2; exit 1; }
inside -v kept:/data alpine:demo sha256sum /data/file | diff - "$work/sum"
# Use more than the original size has left, without keeping it.
inside -v kept:/data alpine:demo sh -c 'head -c 4500000000 /dev/zero >/data/big && rm /data/big'
fails "$bolt" engine set --disk 32
grep -q 'only grow' "$work/error"
"$bolt" engine stop
[[ $(get settings.diskGiB) == 64 && $(get state) == stopped ]]
echo "Mac storage used by the 64 GiB disk: $(du -m "$BOLT_ENGINE_DIR/images.ext4" | cut -f1) MB"
"$bolt" engine set --swap 0
"$bolt" engine start
inside -v kept:/data alpine:demo sha256sum /data/file | diff - "$work/sum"
[[ ! -e $BOLT_ENGINE_DIR/swap.img ]]
echo "Boot with the 64 GiB disk: $(get bootMilliseconds) ms"
echo 'Settings passed limits, growth and data checks.'
