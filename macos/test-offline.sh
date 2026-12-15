#!/usr/bin/env bash
# Exercise the actual signed helper, guest kernel, Alpine image and Linux CLI.
set -euo pipefail
app=${1:?Usage: bash macos/test-offline.sh /path/to/Bolt.app}
codesign --verify --deep --strict "$app"
guest="$app/Contents/MacOS/BoltGuest"
test -x "$guest"
# The guest shell expands the process ID and route command.
# shellcheck disable=SC2016
out=$("$guest" run ro 'test "$$" -eq 1; test -z "$(ip route show)"; uname -m')
[[ $out == aarch64 ]]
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
