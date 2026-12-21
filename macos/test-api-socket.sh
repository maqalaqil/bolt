#!/usr/bin/env bash
# Exercise a fresh VM only. Do not install a context or touch the live engine.
set -euo pipefail
app=${1:?"Pass an absolute path to a built Bolt.app"}
bolt="$app/Contents/Resources/bin/bolt"
work=$(mktemp -d /tmp/bolt-socket.XXXXXX)
export BOLT_ENGINE_DIR="$work/Bolt Linux" DOCKER_CONFIG="$work/config"
unset DOCKER_CONTEXT
export DOCKER_HOST="unix://$BOLT_ENGINE_DIR/docker.sock"
mkdir -m 700 "$DOCKER_CONFIG"
plugin="$HOME/.docker/cli-plugins/docker-compose"
if [[ ! -x $plugin ]]; then
    plugin=$(command -v docker-compose || :)
fi
if [[ -x $plugin ]]; then
    mkdir "$DOCKER_CONFIG/cli-plugins"
    ln -s "$plugin" "$DOCKER_CONFIG/cli-plugins/docker-compose"
fi
cleanup() {
    "$bolt" engine stop || :
    rm -rf -- "$work"
}
trap cleanup EXIT
reject() {
    if "$@" >"$work/out" 2>&1; then
        echo "Accepted unexpectedly: $*" >&2
        exit 1
    fi
}
run=(docker run --rm --network none --pull never)
"$bolt" engine set --disk 4
"$bolt" engine start
docker version >/dev/null
reject "$bolt" engine start --allow-api-socket
reject "${run[@]}" -v /var/run/docker.sock:/var/run/docker.sock alpine:demo true
reject "${run[@]}" -v "$BOLT_ENGINE_DIR/docker.sock:/var/run/docker.sock" alpine:demo true
"$bolt" engine restart --allow-api-socket
"$bolt" engine status --json | python3 -c 'import sys,json; assert json.load(sys.stdin)["apiSocketAllowed"]'
reject "${run[@]}" -v /run/bolt/other/docker.sock:/var/run/docker.sock alpine:demo true
reject "${run[@]}" --pid=host alpine:demo true
# Adding a group in the VM must never relax the Mac proxy itself.
[[ $(stat -f %Lp "$BOLT_ENGINE_DIR/docker.sock") == 700 ]]
"${run[@]}" --user 1001:1001 -v /var/run/docker.sock:/var/run/docker.sock alpine:demo sh -ec '
    test -S /var/run/docker.sock
    test "$(id -u)" = 1001
    test ! -w /var/run/docker.sock
    if printf "GET /_ping HTTP/1.1\r\nHost: bolt\r\nConnection: close\r\n\r\n" |
        nc -w 5 local:/var/run/docker.sock | grep -q "200 OK"; then exit 1; fi'
for src in /var/run/docker.sock /run/docker.sock "$BOLT_ENGINE_DIR/docker.sock" "/private$BOLT_ENGINE_DIR/docker.sock"; do
    "${run[@]}" --user 1001:1001 --group-add 0 -v "$src:/var/run/docker.sock:ro" alpine:demo sh -ec '
        test "$(id -u)" = 1001
        test "$(stat -c %a /var/run/docker.sock)" = 660
        test -S /var/run/docker.sock
        printf "GET /_ping HTTP/1.1\r\nHost: bolt\r\nConnection: close\r\n\r\n" |
            nc -w 5 local:/var/run/docker.sock | grep -q "200 OK"'
done
cat >"$work/compose.yaml" <<'YAML'
services:
  controller:
    image: alpine:demo
    network_mode: none
    user: "1001:0"
    volumes:
      - "${PROXY}:/var/run/docker.sock"
    command: ["sleep", "120"]
YAML
export PROXY="$BOLT_ENGINE_DIR/docker.sock"
compose=(docker compose -f "$work/compose.yaml" -p socket-test)
"${compose[@]}" up -d --pull never
# The client has no network access and no command-line Docker binary.
"${compose[@]}" exec -T controller sh -es <<'IN'
test "$(id -u)" = 1001 && test "$(id -g)" = 0 || exit 1
request() {
    payload=${2:-}
    printf 'POST /v1.44/containers/%s HTTP/1.1\r\nHost: bolt\r\nConnection: close\r\nContent-Type: application/json\r\nContent-Length: %s\r\n\r\n%s' "$1" "${#payload}" "$payload" |
        nc -w 5 local:/var/run/docker.sock
}
request 'create?name=sibling' '{"Image":"alpine:demo","Cmd":["echo","sibling-ok"],"HostConfig":{"NetworkMode":"none"}}' | grep '201 Created'
request sibling/start | grep '204 No Content'
IN
[[ $(docker wait sibling) == 0 ]]
[[ $(docker logs sibling) == sibling-ok ]]
docker rm sibling
"${compose[@]}" stop -t 1
"$bolt" engine restart
"$bolt" engine status --json | python3 -c 'import sys,json; assert not json.load(sys.stdin)["apiSocketAllowed"]'
reject "${compose[@]}" start
reject "${run[@]}" -v /var/run/docker.sock:/var/run/docker.sock alpine:demo true
"${compose[@]}" down
echo "PASS Mac socket grants, sibling creation and revocation"
