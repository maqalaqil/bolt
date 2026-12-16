#!/usr/bin/env bash
# Exercise the Docker API socket on the Mac with a real Docker CLI. Uses its own
# data folder and Docker configuration. No other engine or context is touched.
set -euo pipefail
app=${1:?"Pass an absolute path to a built Bolt.app"}
command -v docker >/dev/null || { echo 'Install the Docker CLI.' >&2; exit 1; }
work=$(mktemp -d /tmp/bolt-docker.XXXXXX)
export BOLT_ENGINE_DIR="$work/engine" DOCKER_CONFIG="$work/config"
unset DOCKER_HOST DOCKER_CONTEXT
bolt="$app/Contents/Resources/bin/bolt"
cleanup() {
    "$bolt" engine stop || :
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir -m 700 "$DOCKER_CONFIG"
expect() {
    local label=$1 wanted=$2 actual
    shift 2
    actual=$("$@" 2>&1) || { echo "$label failed: $actual" >&2; exit 1; }
    [[ $actual == "$wanted" ]] || { echo "$label: expected '$wanted', got '$actual'" >&2; exit 1; }
}
expect 'status before the first start' stopped "$bolt" engine status
[[ ! -e $BOLT_ENGINE_DIR ]] || { echo 'status created the data folder' >&2; exit 1; }
# Programs from the Finder start with this limit.
(ulimit -Sn 256; "$bolt" engine start)
"$bolt" engine start
"$bolt" engine status --json | python3 -c 'import json,sys; s=json.load(sys.stdin); assert s["state"]=="running" and s["dockerHost"].startswith("unix:///"), s'
# The desktop app shares a running engine and leaves it running.
python3 - "$app/Contents/MacOS/BoltGuest" "$BOLT_ENGINE_DIR" <<'PY'
import subprocess, sys
app = subprocess.Popen([sys.argv[1], "managed", sys.argv[2]], stdout=subprocess.PIPE)
assert app.stdout.readline() == b"READY\n"
app.terminate()
app.wait(5)
PY
expect 'status after the app has quit' running bash -c '"$0" engine status | head -1' "$bolt"
"$bolt" context create >/dev/null
expect 'creating a context keeps the current one' default docker context show
d() { docker --context bolt "$@"; }
image=alpine:demo
run=(run --pull never --network none --rm)
expect 'architecture' aarch64 d "${run[@]}" "$image" uname -m
code=0; d "${run[@]}" "$image" sh -c 'exit 37' || code=$?
[[ $code == 37 ]] || { echo "exit code $code" >&2; exit 1; }
digest=$(head -c 5000000 /dev/urandom | tee "$work/data" | d "${run[@]}" -i "$image" sha256sum | cut -d' ' -f1)
[[ $digest == "$(shasum -a 256 <"$work/data" | cut -d' ' -f1)" ]] || { echo 'standard input changed' >&2; exit 1; }
expect 'two users' $'0\n1001' d "${run[@]}" "$image" sh -c 'id -u; su -s /bin/sh -c "id -u" nobody >/dev/null; touch /tmp/f; chown 1001 /tmp/f; stat -c %u /tmp/f'
# tail keeps its whole input in memory because it contains no line break.
fill='head -c 150000000 /dev/zero | tail | wc -c'
expect 'a job below its memory limit' 150000000 d "${run[@]}" --memory 400m "$image" sh -c "$fill"
code=0; d "${run[@]}" --memory 64m "$image" sh -c "set -o pipefail; $fill" >/dev/null 2>&1 || code=$?
[[ $code == 137 ]] || { echo "a job above its memory limit exited with $code" >&2; exit 1; }
d run -d --pull never --network none --name clock "$image" sh -c 'echo started; exec sleep 300' >/dev/null
expect 'exec' inside d exec clock echo inside
expect 'logs' started d logs clock
# More open streams than the dispatch thread pool allows.
pids=()
for _ in $(seq 80); do d logs -f clock >/dev/null & pids+=($!); done
sleep 1
expect 'a call beside 80 open streams' clock d ps --format '{{.Names}}'
kill "${pids[@]}"; wait "${pids[@]}" 2>/dev/null || :
d rm -f clock >/dev/null
expect 'open files in a container' $'65536\n1048576' d "${run[@]}" "$image" sh -c 'ulimit -Sn; ulimit -Hn'
python3 - "$BOLT_ENGINE_DIR/docker.sock" <<'PY'
import socket, sys
clients = []
for number in range(120):
    client = socket.socket(socket.AF_UNIX)
    client.settimeout(10)
    client.connect(sys.argv[1])
    client.sendall(b"GET /_ping HTTP/1.1\r\nHost: bolt\r\n\r\n")
    assert client.recv(4096).startswith(b"HTTP/1.1 200"), f"client {number}"
    clients.append(client)
PY
"$bolt" engine restart
expect 'after a restart' ok d "${run[@]}" "$image" echo ok
"$bolt" context use >/dev/null 2>&1
"$bolt" context rm >/dev/null
expect 'removing the active context' default docker context show
"$bolt" engine stop
expect 'status after a stop' stopped "$bolt" engine status
[[ ! -e $BOLT_ENGINE_DIR/docker.sock && ! -e $BOLT_ENGINE_DIR/engine.sock ]] || { echo 'sockets were left behind' >&2; exit 1; }
echo 'Docker on the Mac passed lifecycle, context, streams, users, limits, exec, logs and restart checks.'
