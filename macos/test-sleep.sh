#!/usr/bin/env bash
# Check that an unused engine sleeps, stays asleep for status, and wakes intact.
set -euo pipefail
app=${1:?"Pass an absolute path to a built Bolt.app"}
work=$(mktemp -d /tmp/bolt-sleep.XXXXXX)
export BOLT_ENGINE_DIR="$work/engine" BOLT_ENGINE_IDLE=3 DOCKER_CONFIG="$work/config"
unset DOCKER_HOST DOCKER_CONTEXT
bolt="$app/Contents/Resources/bin/bolt"
trap '"$bolt" engine stop || :; rm -rf -- "$work"' EXIT
mkdir -m 700 "$DOCKER_CONFIG"
fail() { echo "$1" >&2; tail -20 "$BOLT_ENGINE_DIR/engine.log" >&2; exit 1; }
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
helper=$(field pid)
echo "asleep: helper uses $(ps -o rss= -p "$helper" | awk '{printf "%.1f", $1/1024}') MB resident"
for round in 1 2 3; do
    wait_asleep "the engine did not sleep in round $round"
    sleep 2
    now=$(d "${run[@]}" --rm alpine:demo date +%s)
    drift=$((now - $(date +%s)))
    ((drift >= -2 && drift <= 2)) || fail "the clock is $drift s off after waking"
    echo "wake $round: $(field wakeMilliseconds) ms"
done
[[ $(d volume ls -q) == kept ]] || fail 'the volume is gone after waking'
# Many clients that arrive during sleep are all served.
# They come at once, while macOS may still be releasing the former VM.
wait_asleep 'the engine did not sleep before the burst'
pids=()
for _ in $(seq 20); do d version --format '{{.Server.Version}}' >/dev/null & pids+=($!); done
for pid in "${pids[@]}"; do wait "$pid" || fail 'a client failed during wake-up'; done
# A stop wakes Linux for a clean shutdown. The store must start again.
wait_asleep 'the engine did not sleep before the stop'
"$bolt" engine stop
[[ ! -e $BOLT_ENGINE_DIR/memory.state ]] || fail 'the memory file was left behind'
"$bolt" engine start
[[ $(d volume ls -q) == kept ]] || fail 'the volume is gone after a restart'
echo 'Sleep passed busy, status, wake, clock, data, burst and stop checks.'
