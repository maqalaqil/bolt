#!/usr/bin/env bash
# Mount Mac folders into containers and check ownership, both directions of
# change and file events. Uses its own data folder and Docker configuration.
set -euo pipefail
app=${1:?"Pass an absolute path to a built Bolt.app"}
work=$(mktemp -d /tmp/bolt-shares.XXXXXX)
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
mkdir "$work/project"
"$bolt" engine start
run=(docker run --pull never --network none --rm)
expect() {
    local label=$1 wanted=$2 actual
    shift 2
    actual=$("$@" 2>&1) || { echo "$label failed: $actual" >&2; exit 1; }
    [[ $actual == "$wanted" ]] || { echo "$label: expected '$wanted', got '$actual'" >&2; exit 1; }
}
echo mac > "$work/project/input"
chmod 600 "$work/project/input"
expect 'reading a private Mac file' mac "${run[@]}" -v "$work/project:/work" alpine:demo cat /work/input
expect 'ownership' 0 "${run[@]}" -v "$work/project:/work" alpine:demo stat -c %u /work/input
"${run[@]}" -v "$work/project:/work" alpine:demo sh -c 'mkdir /work/out && echo linux > /work/out/file && chmod 755 /work/out/file'
[[ $(cat "$work/project/out/file") == linux && -x "$work/project/out/file" && -O "$work/project/out/file" ]] || {
    echo 'a file written by a container is wrong on the Mac' >&2
    exit 1
}
if "${run[@]}" -v "$work/project:/work:ro" alpine:demo touch /work/no 2>/dev/null; then
    echo 'a read-only mount was writable' >&2
    exit 1
fi
temporary=$(mktemp -d)
echo temporary > "$temporary/file"
expect 'the per-user temporary folder' temporary "${run[@]}" -v "$temporary:/work" alpine:demo cat /work/file
rm -rf -- "$temporary"
if "${run[@]}" -v /etc:/work alpine:demo true 2>/dev/null; then
    echo 'a folder outside the shares was mounted' >&2
    exit 1
fi
# inotifyd reports: c = modified, e = metadata, n = created, d = deleted.
docker run -d --pull never --network none --name watch -v "$work/project:/work" alpine:demo \
    sh -c 'echo ready; exec inotifyd - /work:cendym' >/dev/null
until docker logs watch | grep -q ready; do sleep 0.05; done
sleep 0.5
python3 - "$work/project" <<'PY'
import pathlib, subprocess, sys, time
folder = pathlib.Path(sys.argv[1])
def lines():
    return subprocess.run(["docker", "logs", "watch"], capture_output=True, text=True, check=True).stdout.splitlines()
def wait(what, change, name):
    before, start = len(lines()), time.monotonic()
    change()
    while time.monotonic() < start + 5:
        if any(name in line for line in lines()[before:]):
            print(f"{what}: reported after {1000 * (time.monotonic() - start):.0f} ms")
            return
        time.sleep(0.02)
    raise SystemExit(f"{what}: no event within 5 s, log: {lines()}")
wait("changed file", lambda: (folder / "input").write_text("second"), "input")
wait("new file", lambda: (folder / "added").write_text("x"), "added")
# A change right after another one must not be lost, whatever Linux has cached.
for number in range(30):
    before = len(lines())
    (folder / "input").write_text("x" * (number + 1))
    start = time.monotonic()
    while not any("input" in line for line in lines()[before:]):
        if time.monotonic() > start + 5:
            raise SystemExit(f"quick change {number} was lost")
        time.sleep(0.01)
# Files outside the mounted folder stay untouched by the engine.
outside = folder.parent / "outside"
outside.write_text("x")
changed = outside.stat().st_ctime_ns
time.sleep(1.5)
if outside.stat().st_ctime_ns != changed:
    raise SystemExit("the engine touched a file that no container mounts")
time.sleep(1)
quiet = len(lines())
time.sleep(2)
if len(lines()) != quiet:
    raise SystemExit(f"events repeat without a change: {lines()}")
PY
docker rm -f watch >/dev/null
echo 'Shared folders passed ownership, both write directions, read-only, isolation and file event checks.'
