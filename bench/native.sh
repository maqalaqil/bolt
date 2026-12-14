#!/usr/bin/env bash
# Compare against installed, local Docker and Kiri servers on Linux x86-64.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
source "$here/alpine.sh"
binary=$(realpath "${BOLT_BIN:-$here/../target/release/bolt}")
ds=${DOCKER_SOCKET:-/run/docker.sock}
ks=${KIRI_SOCKET:-/run/kiri/docker.sock}
runs=${RUNS:-100}
warmups=${WARMUPS:-5}
out=${RESULT_DIR:-$PWD/bolt-native-$(date -u +%Y%m%dT%H%M%SZ)}
[[ -S $ds && -S $ks && ! $ds -ef $ks ]] || { echo 'Specify two different local Unix sockets with DOCKER_SOCKET and KIRI_SOCKET.' >&2; exit 1; }
command -v docker >/dev/null
work=$(mktemp -d)
server=
cleanup() {
    if [[ -n $server ]]; then
        kill "$server" 2>/dev/null || true
        wait "$server" 2>/dev/null || true
    fi
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir -- "$out"
export BOLT_HOME=$work/store
prepare_alpine "$work"
python3 "$here/mkimage.py" "$work/alpine.tgz" "$work/docker.tar"
"$binary" import bolt-local:bench "$work/layer.tar"
unset DOCKER_CONTEXT DOCKER_HOST DOCKER_API_VERSION
for socket in "$ds" "$ks"; do
    client=(docker -H "unix://$socket")
    names=$("${client[@]}" image ls --format '{{.Repository}}:{{.Tag}}')
    if ! grep -Fxq 'bolt-local:bench' <<<"$names"; then
        "${client[@]}" load -i "$work/docker.tar"
    fi
    id=$("${client[@]}" image inspect --format '{{.Id}}' bolt-local:bench)
    if [[ $id != sha256:824a03f2939cd7e5ac0bf171d92c942f60521b4957677468f882057930c843eb ]]; then
        echo "The name bolt-local:bench already refers to a different image on $socket." >&2
        exit 1
    fi
done
"$binary" serve --socket "$work/bolt.sock" </dev/null >"$out/bolt.log" 2>&1 &
server=$!
for i in {1..100}; do
    [[ ! -S $work/bolt.sock ]] || break
    kill -0 "$server" || { cat "$out/bolt.log"; exit 1; }
    sleep .05
done
quote_args() { python3 -c 'import shlex,sys;print(shlex.join(sys.argv[1:]))' "$@"; }
export BOLT_CMD KIRI_CMD DOCKER_CMD
BOLT_CMD=$(quote_args "$binary")
DOCKER_CMD=$(quote_args docker -H "unix://$ds")
KIRI_CMD=$(quote_args docker -H "unix://$ks")
common=(--warmups "$warmups" --runs "$runs")
endpoints=(--bolt "$work/bolt.sock" --docker "$ds" --kiri "$ks")
python3 "$here/api_control.py" "${common[@]}" "${endpoints[@]}" --output "$out/api.json"
python3 "$here/api_control.py" "${common[@]}" "${endpoints[@]}" --workload shell --output "$out/api-shell.json"
python3 "$here/compare.py" "${common[@]}" --output "$out/cli.json"
echo "Results saved in $out"
