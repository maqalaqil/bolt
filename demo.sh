#!/usr/bin/env bash
# Trusted Alpine demo in a disposable, private store. No Docker needed.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
source "$here/bench/alpine.sh"
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
prepare_alpine "$work"
binary=${BOLT_BIN:-$here/target/release/bolt}
export BOLT_HOME=$work/store
"$binary" --version
"$binary" import alpine:demo "$work/layer.tar"
"$binary" run --rm --network none --hostname test-one -e CHECK=first alpine:demo /bin/sh -ec '
    echo "Run one: pid=$$ hostname=$(hostname) uid=$(id -u)"
    test "$CHECK" = first
    echo "$CHECK" >/tmp/marker
    test "$(cat /tmp/marker)" = first
'
"$binary" run --rm --network none --hostname test-two alpine:demo /bin/sh -ec '
    test ! -e /tmp/marker
    test -z "${CHECK+x}"
    echo "Run two: pid=$$ hostname=$(hostname), clean filesystem and environment."
'
echo "Running 30 timed launches of each workload."
export BOLT_CMD
BOLT_CMD=$(python3 -c 'import shlex,sys; print(shlex.quote(sys.argv[1]))' "$binary")
python3 "$here/bench/compare.py" --runs 30 --warmups 3 --image alpine:demo --engines bolt --output "$work/demo.json"
