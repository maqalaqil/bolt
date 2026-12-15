#!/usr/bin/env bash
# Exercise the actual signed helper, guest kernel, Alpine image and Linux CLI.
set -euo pipefail
app=${1:?Usage: bash macos/test-offline.sh /path/to/Bolt.app}
codesign --verify --deep --strict "$app"
guest="$app/Contents/MacOS/BoltGuest"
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
# A long-running job must terminate promptly, including helper cleanup.
"$guest" run ro 'sleep 45' >/dev/null &
pid=$!
sleep 1
kill -TERM "$pid"
rc=0
wait "$pid" || rc=$?
[[ $rc -eq 143 ]]
echo 'Verified the boot kernel, script transport, input limits and cancellation.'
