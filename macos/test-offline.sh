#!/usr/bin/env bash
# Exercise the actual signed helper, guest kernel, Alpine image and Linux CLI.
set -euo pipefail
app=${1:?Usage: bash macos/test-offline.sh /path/to/Bolt.app}
guest="$app/Contents/MacOS/BoltGuest"
# engine.sh builds only the signed helper, not a complete bundle.
if [[ -e $app/Contents/Info.plist ]]; then
    codesign --verify --deep --strict "$app"
else
    codesign --verify --strict "$guest"
fi
test -x "$guest"
# The isolated job must see PID 1, no route and only its own loopback device.
# shellcheck disable=SC2016
out=$("$guest" run ro '
    test "$$" -eq 1
    routes=$(ip route show)
    test -z "$routes"
    uname -m
    tail -n +3 /proc/net/dev | cut -d: -f1 | tr -d " "
')
[[ $out == $'aarch64\nlo' ]]
out=$("$guest" run rw 'echo "only this job" >/tmp/bolt-marker; cat /tmp/bolt-marker')
[[ $out == "only this job" ]]
"$guest" run ro 'test ! -e /tmp/bolt-marker; if touch /tmp/forbidden 2>/dev/null; then exit 1; fi'
rc=0
out=$("$guest" run ro 'echo "spaces and ☀"; echo "error" >&2; exit 37') || rc=$?
[[ $rc == 37 && $out == $'spaces and ☀\nerror' ]]
# The GUI displays 256 KiB. One extra byte tells it to append a truncation note.
bytes=$("$guest" run ro 'head -c 310000 /dev/zero' | wc -c)
[[ $bytes -eq 262145 ]]
echo 'Offline guest passed architecture, isolation, read-only, output and exit-status checks.'

# Exercise the same stdin protocol as the editor, including the byte limit.
# The guest evaluates uname.
# shellcheck disable=SC2016
out=$(printf '%s\n' 'echo "guest $(uname -r)"' | "$guest" run-stdin ro)
if [[ -z ${BOLT_KERNEL:-} && -f "$app/Contents/Resources/vmlinuz" ]]; then
    [[ $out == "guest 6.12.115-0-virt" ]]
else
    [[ $out == "guest "* ]]
fi
python3 -c 'import sys;sys.stdout.write("echo full\n#".ljust(16384,"x"))' |
    "$guest" run-stdin ro | grep -qx full
for payload in empty nul oversize; do
    rc=0
    python3 -c 'import sys;sys.stdout.buffer.write({"empty":b"","nul":b"echo bad\0","oversize":b"x"*16385}[sys.argv[1]])' "$payload" |
        "$guest" run-stdin ro >/dev/null 2>&1 || rc=$?
    [[ $rc -eq 125 ]]
done
# Observe partial lines before completion, including binary and split UTF-8
# bytes. Verify that the final authoritative copy never duplicates a prefix.
python3 - "$guest" <<'PY'
import os
import select
import subprocess
import sys

script = br"""printf 'started\000\342'; sleep 2; printf '\230\200\n' >&2; exit 19"""
with subprocess.Popen([sys.argv[1], "run-stdin", "ro"], stdin=subprocess.PIPE,
                      stdout=subprocess.PIPE) as job:
    try:
        job.stdin.write(script)
        job.stdin.close()
        if not select.select([job.stdout], [], [], 15)[0]:
            raise RuntimeError("no output from the live guest")
        prefix = os.read(job.stdout.fileno(), 4096)
        if not prefix or not b"started\x00\xe2".startswith(prefix) or job.poll() is not None:
            raise RuntimeError(f"expected an early partial line, saw {prefix!r}")
        if job.wait(timeout=15) != 19 or prefix + job.stdout.read() != b"started\x00\xe2\x98\x80\n":
            raise RuntimeError("live log or exit status changed")
    finally:
        if job.poll() is None:
            job.terminate()
            job.wait(timeout=5)
# A short first read must not reduce the byte limit for subsequent writes.
burst = subprocess.run([sys.argv[1], "run", "ro", "printf A; sleep 1; head -c 310000 /dev/zero"],
                       stdout=subprocess.PIPE, check=True, timeout=20)
if burst.stdout != b"A" + bytes(262144):
    raise RuntimeError("log limit changed after a short write")

# A reader that leaves a full pipe must not prevent the Stop action.
with subprocess.Popen([sys.argv[1], "run", "ro", "head -c 310000 /dev/zero; sleep 40"],
                      stdout=subprocess.PIPE) as blocked:
    try:
        if not select.select([blocked.stdout], [], [], 15)[0]:
            raise RuntimeError("guest did not publish a log prefix")
        blocked.terminate()
        if blocked.wait(timeout=5) != 143:
            raise RuntimeError("guest did not stop cleanly with a full log pipe")
    finally:
        if blocked.poll() is None:
            blocked.kill()
print("Verified live output before exit, binary data, final log boundary and cancellation.")
PY

# A long-running job must terminate promptly, including helper cleanup.
"$guest" run ro 'sleep 45' >/dev/null &
pid=$!
sleep 1
kill -TERM "$pid"
rc=0
wait "$pid" || rc=$?
[[ $rc -eq 143 ]]
echo 'Verified the boot kernel, script transport, input limits and cancellation.'
