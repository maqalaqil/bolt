#!/usr/bin/env bash
# Check that an unused engine sleeps, stays asleep for status, and wakes intact.
set -euo pipefail
app=${1:?"Pass an absolute path to a built Bolt.app"}
work=$(mktemp -d /tmp/bolt-sleep.XXXXXX)
export BOLT_ENGINE_DIR="$work/engine" BOLT_ENGINE_IDLE=3 DOCKER_CONFIG="$work/config"
unset DOCKER_HOST DOCKER_CONTEXT
bolt="$app/Contents/Resources/bin/bolt"
cleanup() {
    [[ $? == 0 ]] || tail -20 "$BOLT_ENGINE_DIR/engine.log" >&2 || :
    "$bolt" engine stop || :
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir -m 700 "$DOCKER_CONFIG"
fail() { echo "$1" >&2; exit 1; }
field() { "$bolt" engine status --json | python3 -c 'import json,sys; print(json.load(sys.stdin).get(sys.argv[1], ""))' "$1"; }
wait_asleep() {
    for _ in $(seq 150); do
        [[ $(field state) != sleeping ]] || return 0
        sleep 0.2
    done
    fail "$1"
}
"$bolt" engine start
d() { docker -H "unix://$BOLT_ENGINE_DIR/docker.sock" "$@"; }
run=(run --pull never --network none)
d "${run[@]}" -d --name busy alpine:demo sleep 300 >/dev/null
sleep 8
[[ $(field state) == running ]] || fail 'the engine slept while a container was running'
d rm -f busy >/dev/null
d volume create kept >/dev/null
wait_asleep 'the engine did not sleep'
sleep 5
[[ $(field state) == sleeping ]] || fail 'asking for the status woke the engine'
# The engine command and the app accept a sleeping engine as it is.
"$bolt" engine start
python3 - "$app/Contents/MacOS/BoltGuest" "$BOLT_ENGINE_DIR" <<'PY'
import subprocess, sys
app = subprocess.Popen([sys.argv[1], "managed", sys.argv[2]], stdout=subprocess.PIPE)
assert app.stdout.readline() == b"READY\n"
app.terminate()
app.wait(5)
PY
[[ $(field state) == sleeping ]] || fail 'starting a sleeping engine woke it'
helper=$(field pid)
echo "asleep: helper uses $(ps -o rss= -p "$helper" | awk '{printf "%.1f", $1/1024}') MB resident"
for round in 1 2 3; do
    wait_asleep "the engine did not sleep in round $round"
    sleep 2
    now=$(d "${run[@]}" --rm alpine:demo date +%s)
    drift=$((now - $(date +%s)))
    ((drift >= -2 && drift <= 2)) || fail "the clock is $drift s off after waking"
    wake=$(field wakeMilliseconds)
    # macOS does not load saved memory while the screen is locked.
    if [[ $wake == 0 ]]; then echo "wake $round: started again in $(field bootMilliseconds) ms"
    else echo "wake $round: continued from memory in $wake ms"; fi
done
[[ $(d volume ls -q) == kept ]] || fail 'the volume is gone after waking'
# Many clients that arrive during sleep are all served.
# They come at once, while macOS may still be releasing the former VM.
wait_asleep 'the engine did not sleep before the burst'
pids=()
for _ in $(seq 20); do d version --format '{{.Server.Version}}' >/dev/null & pids+=($!); done
for pid in "${pids[@]}"; do wait "$pid" || fail 'a client failed during wake-up'; done
# Without usable memory, Linux starts again and still has its data.
wait_asleep 'the engine did not sleep before its memory was damaged'
head -c 4096 /dev/zero >"$BOLT_ENGINE_DIR/memory.state"
[[ $(d volume ls -q) == kept ]] || fail 'the volume is gone after a start without memory'
[[ $(field state) == running && $(field pid) == "$helper" ]] || fail 'the engine was replaced'
# A stop wakes Linux for a clean shutdown. The store must start again.
wait_asleep 'the engine did not sleep before the stop'
"$bolt" engine stop
[[ ! -e $BOLT_ENGINE_DIR/memory.state ]] || fail 'the memory file was left behind'
"$bolt" engine start
[[ $(d volume ls -q) == kept ]] || fail 'the volume is gone after a restart'
echo 'Sleep passed busy, status, wake, clock, data, burst, lost memory and stop checks.'
