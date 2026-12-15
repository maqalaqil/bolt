#!/usr/bin/env bash
# Compare Bolt with the selected local engines. A missing socket is an error.
set -euo pipefail
here=$(cd "$(dirname "$0")" && pwd -P)
# shellcheck source=alpine.sh
source "$here/alpine.sh"
binary=$(realpath "${BOLT_BIN:-$here/../target/release/bolt}")
ds=${DOCKER_SOCKET:-/run/docker.sock}
ks=${KIRI_SOCKET:-/run/kiri/docker.sock}
runs=${RUNS:-100}
warmups=${WARMUPS:-5}
out=${RESULT_DIR:-$PWD/bolt-native-$(date -u +%Y%m%dT%H%M%SZ)}
for socket in "$ds" "$ks"; do
    if [[ $socket != none && ! -S $socket ]]; then
        echo "Missing engine socket $socket. Set DOCKER_SOCKET or KIRI_SOCKET to none to exclude it." >&2
        exit 1
    fi
done
if [[ $ds != none && $ks != none && $ds -ef $ks ]]; then
    echo 'Specify two different local Unix sockets with DOCKER_SOCKET and KIRI_SOCKET.' >&2
    exit 1
fi
if [[ $ds != none || $ks != none ]]; then
    command -v docker >/dev/null || { echo 'Docker CLI required for the selected engines.' >&2; exit 1; }
fi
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
sha256sum -- "$binary" > "$out/bolt.sha256"
"$binary" import bolt-local:bench "$work/layer.tar"
unset DOCKER_CONTEXT DOCKER_HOST DOCKER_API_VERSION
if [[ $ds != none || $ks != none ]]; then
    case $(uname -m) in
        x86_64) arch=amd64 ;;
        aarch64|arm64) arch=arm64 ;;
        *) echo 'Unsupported native architecture.' >&2; exit 1 ;;
    esac
    info=$(python3 "$here/mkimage.py" "$work/alpine.tgz" "$work/docker.tar" "$arch")
    read -r _ expected _ <<<"$info"
    [[ $expected =~ ^sha256:[0-9a-f]{64}$ ]] || { echo "Unexpected image metadata: $info" >&2; exit 1; }
    for socket in "$ds" "$ks"; do
        [[ $socket != none ]] || continue
        client=(docker -H "unix://$socket")
        names=$("${client[@]}" image ls --format '{{.Repository}}:{{.Tag}}')
        if ! grep -Fxq 'bolt-local:bench' <<<"$names"; then
            "${client[@]}" load -i "$work/docker.tar"
        fi
        id=$("${client[@]}" image inspect --format '{{.Id}}' bolt-local:bench)
        if [[ $id != "$expected" ]]; then
            echo "The name bolt-local:bench already refers to a different image on $socket." >&2
            exit 1
        fi
    done
fi
"$binary" serve --socket "$work/bolt.sock" </dev/null >"$out/bolt.log" 2>&1 &
server=$!
for _ in {1..100}; do
    [[ ! -S $work/bolt.sock ]] || break
    kill -0 "$server" || { cat "$out/bolt.log"; exit 1; }
    sleep .05
done
[[ -S $work/bolt.sock ]] || { echo "Bolt did not start. See $out/bolt.log" >&2; exit 1; }
quote_args() { python3 -c 'import shlex,sys;print(shlex.join(sys.argv[1:]))' "$@"; }
export BOLT_CMD KIRI_CMD DOCKER_CMD
BOLT_CMD=$(quote_args "$binary")
engines=bolt
if [[ $ds != none ]]; then
    DOCKER_CMD=$(quote_args docker -H "unix://$ds")
    engines+=,docker
fi
if [[ $ks != none ]]; then
    KIRI_CMD=$(quote_args docker -H "unix://$ks")
    engines+=,kiri
fi
common=(--warmups "$warmups" --runs "$runs")
endpoints=(--bolt "$work/bolt.sock" --docker "$ds" --kiri "$ks")
matrix=(--repeats "${REPEATS:-3}")
if [[ -n ${LEVELS:-} ]]; then matrix+=(--levels "$LEVELS"); fi
echo "Selected engines: $engines"
python3 "$here/api_control.py" "${common[@]}" "${endpoints[@]}" --output "$out/api.json"
python3 "$here/api_control.py" "${common[@]}" "${endpoints[@]}" --workload shell --output "$out/api-shell.json"
python3 "$here/compare.py" "${common[@]}" --engines "$engines" --output "$out/cli.json"
python3 "$here/throughput.py" "${common[@]}" "${endpoints[@]}" "${matrix[@]}" --output "$out/throughput.json"
python3 "$here/native_report.py" "$out" --environment "${BENCH_ENVIRONMENT:-Linux host}"
echo "Results saved in $out"
