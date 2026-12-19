#!/usr/bin/env bash
# Check that the large default disk takes little space on the Mac, returns what
# is deleted, keeps data while it grows and stays intact when the Mac is full.
set -euo pipefail
app=${1:?"Pass an absolute path to a built Bolt.app"}
work=$(mktemp -d /tmp/bolt-disk.XXXXXX)
export BOLT_ENGINE_DIR="$work/engine" DOCKER_CONFIG="$work/config"
unset DOCKER_HOST DOCKER_CONTEXT
bolt="$app/Contents/Resources/bin/bolt"
volume="$work/small"
cleanup() {
    [[ $? == 0 ]] || tail -20 "$BOLT_ENGINE_DIR/engine.log" >&2 || :
    [[ ! -d $BOLT_ENGINE_DIR ]] || "$bolt" engine stop || :
    if mount | grep -q " on $(realpath "$volume" 2>/dev/null || echo none) "; then hdiutil detach -quiet -force "$volume" || :; fi
    rm -rf -- "$work"
}
trap cleanup EXIT
fail() { echo "$1" >&2; exit 1; }
mkdir -m 700 "$DOCKER_CONFIG"
d() { docker -H "unix://$BOLT_ENGINE_DIR/docker.sock" "$@"; }
inside() { d run --rm --pull never --network none -v kept:/data alpine:demo "$@"; }
get() { "$bolt" engine status --json | python3 -c 'import json,sys; print(json.load(sys.stdin)[sys.argv[1]])' "$1"; }
stored() { du -sm "$BOLT_ENGINE_DIR/images.ext4" | cut -f1; }
# Megabytes that a program in a container could still write.
free() { inside df -m /data | awk 'END {print $4}'; }
until_true() { for _ in $(seq 100); do if "$@"; then return 0; fi; sleep 0.2; done; return 1; }
grown() { (($(inside df -m /data | awk 'END {print $2}') > 60000)); }
below() { (($(stored) < $1)); }

# BOLT_DISK_ROUNDS=N runs only the full-Mac checks, N times.
rounds=${BOLT_DISK_ROUNDS:-0}
if ((rounds == 0)); then
"$bolt" engine start
first=$(get bootMilliseconds)
[[ $(get diskBytes) == $((64 << 30)) ]] || fail 'a new disk is not 64 GiB'
# A new disk has its final size at once: nothing grows while Linux runs.
grown || fail 'a new filesystem is not 64 GiB'
sleep 6
empty=$(stored)
((empty < 200)) || fail "an empty disk takes $empty MB"
echo "first start: $first ms, empty 64 GiB disk: $empty MB on the Mac"

# Write 300 MB of data that does not compress into a volume, then delete it.
inside sh -c 'head -c 300000000 /dev/urandom >/data/bulky; sync'
until_true eval '(($(stored) > empty + 250))' || fail "the data is not on the disk: $(stored) MB"
full=$(stored)
inside sh -c 'rm /data/bulky; sync'
until_true below $((empty + 60)) || fail "deleting the data left $(stored) of $full MB"
echo "with 300 MB of data: $full MB, after deleting it: $(stored) MB"
"$bolt" engine stop
rm -r "$BOLT_ENGINE_DIR"

"$bolt" engine set --disk 4 >/dev/null
"$bolt" engine start | grep -q 'set --disk 64' || fail 'a small disk gets no offer to grow'
inside sh -c 'head -c 50000000 /dev/urandom >/data/file; sha256sum /data/file' >"$work/sum"
images=$(d images -q | sort)
"$bolt" engine set --disk 64 >/dev/null
"$bolt" engine stop
start=$(python3 -c 'import time; print(time.time())')
"$bolt" engine start >/dev/null
echo "first start after enlarging a 4 GiB disk to 64 GiB: $(python3 -c "import time; print(round((time.time() - $start) * 1000))") ms, boot $(get bootMilliseconds) ms"
grown || fail 'the existing disk did not grow before Linux served'
inside sha256sum /data/file | diff - "$work/sum" || fail 'the volume changed'
[[ $(d images -q | sort) == "$images" ]] || fail 'images are missing'
"$bolt" engine stop
rm -r "$BOLT_ENGINE_DIR"
fi

for round in $(seq "$((rounds > 0 ? rounds : 1))"); do
# A small disk of its own stands for a Mac that runs full.
hdiutil create -quiet -size 3300m -fs APFS -type SPARSE -volname bolt-disk-test "$work/mac"
mkdir "$volume"
hdiutil attach -quiet -nobrowse -mountpoint "$volume" "$work/mac.sparseimage"
export BOLT_ENGINE_DIR="$volume/engine"
"$bolt" engine start
room=$(free)
((room > 200 && room < 1300)) || fail "Linux expects $room MB on a Mac with $(df -m "$volume" | awk 'END {print $4}') MB"
inside sh -c 'head -c 50000000 /dev/urandom >/data/file; sha256sum /data/file; sync' >"$work/sum"
if inside sh -c 'cat /dev/zero >/data/big' 2>"$work/error"; then fail 'a write beyond the storage worked'; fi
grep -q 'No space left on device' "$work/error" || fail "unclear error: $(cat "$work/error")"
inside sync
left=$(df -m "$volume" | awk 'END {print $4}')
((left > 1500)) || fail "Linux left only $left MB on the Mac"
echo "full Mac: Linux stopped with $left MB left"
# Another program takes what is left to spare, more than Linux had expected.
inside rm /data/big
until_true eval '(($(free) > 200))' || fail 'deleted files did not make room'
mkfile $(($(df -m "$volume" | awk 'END {print $4}') - 1000))m "$volume/other"
# Filesystem metadata is on the Mac but not in Linux's count of used blocks, so
# a little more than nothing may remain. The 2 GiB spare covers it.
until_true eval '(($(free) < 200))' || fail "Linux did not notice the other program: $(free) MB free"
echo "full Mac taken by another program: Linux has $(free) MB left"
if inside sh -c 'cat /dev/zero >/data/big' 2>/dev/null; then fail 'a write on the full Mac worked'; fi
until_true grep -q 'low on storage' "$BOLT_ENGINE_DIR/engine.log" || fail 'the log does not name the cause'
inside sha256sum /data/file | diff - "$work/sum" || fail 'the volume changed on a full Mac'
"$bolt" engine restart
inside sha256sum /data/file | diff - "$work/sum" || fail 'the volume changed after a restart'
rm "$volume/other"
until_true eval '(($(free) > 200))' || fail 'free space did not come back'
inside sh -c 'rm -f /data/big; echo works >/data/new'
"$bolt" engine stop
# The filesystem must have no damage at all.
# macOS has no e2fsck: BOLT_E2FSCK can name a program that runs it elsewhere.
checker=${BOLT_E2FSCK:-$(command -v e2fsck || :)}
if [[ $checker ]]; then "$checker" -fn "$BOLT_ENGINE_DIR/images.ext4" >"$work/check" 2>&1 || fail "$(cat "$work/check")"
else echo 'e2fsck is missing, so the filesystem itself was not checked'; fi
# Nothing may have failed inside Linux either.
if grep -E 'stopped unexpectedly|I/O error|os error (5|74|117)\)|EXT4-fs error' "$BOLT_ENGINE_DIR/engine.log"; then
    fail 'Linux met errors on the full Mac'
fi
# Too little for a first start is said at once.
rm -r "$BOLT_ENGINE_DIR"
mkfile $(($(df -m "$volume" | awk 'END {print $4}') - 2200))m "$volume/other"
if "$bolt" engine start 2>"$work/error"; then fail 'the first start ignored low storage'; fi
grep -q 'low on storage' "$work/error" || fail "unclear error: $(cat "$work/error")"
hdiutil detach -quiet -force "$volume"
rm -r "$volume" "$work/mac.sparseimage"
echo "full Mac round $round passed"
done
echo 'Disk passed size, returned space, growth and full Mac checks.'
