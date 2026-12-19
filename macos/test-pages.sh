#!/usr/bin/env bash
# Check the client of the app's Docker pages against a running engine: Compose
# groups, images, volumes, networks, recent output, start, stop, restart and
# removal. Uses its own data folder and Docker configuration.
set -euo pipefail
app=${1:?"Pass an absolute path to a built Bolt.app"}
command -v docker >/dev/null || { echo 'Install the Docker CLI.' >&2; exit 1; }
here=$(cd "$(dirname "$0")" && pwd -P)
work=$(mktemp -d /tmp/bolt-pages.XXXXXX)
export BOLT_ENGINE_DIR="$work/engine" DOCKER_CONFIG="$work/config"
unset DOCKER_HOST DOCKER_CONTEXT
bolt="$app/Contents/Resources/bin/bolt"
cleanup() {
    "$bolt" engine stop || :
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir -m 700 "$DOCKER_CONFIG"
"$bolt" engine start
d() { docker -H "unix://$BOLT_ENGINE_DIR/docker.sock" "$@"; }
d network create pagetest-net >/dev/null
d volume create pagetest-data >/dev/null
for service in web db; do
    d run -d --pull never --network pagetest-net --name "pagetest-$service-1" -v pagetest-data:/data \
        --label com.docker.compose.project=pagetest --label com.docker.compose.service=$service \
        alpine:demo sh -c 'i=0; while [ $i -lt 1200 ]; do i=$((i+1)); echo "page test line $i"; done; exec sleep 600' >/dev/null
done
until d logs pagetest-web-1 2>&1 | grep -q 'line 1200'; do sleep 0.1; done
out=$(cd "$here" && BOLT_TEST_DOCKER_SOCKET="$BOLT_ENGINE_DIR/docker.sock" swift test --filter DockerLiveTests 2>&1) || { echo "$out" >&2; exit 1; }
grep -q 'LIVE PAGES OK' <<<"$out" || { echo "$out" >&2; echo 'the live test did not run' >&2; exit 1; }
echo 'Docker pages passed: groups, images, volumes, networks, output, start, stop, restart, removal.'
