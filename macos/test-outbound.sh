#!/usr/bin/env bash
# Reach the internet from a container on the default bridge of the Mac engine,
# and check that other containers stay offline. Contacts Apple's captive portal.
set -euo pipefail
app=${1:?"Pass an absolute path to a built Bolt.app"}
work=$(mktemp -d /tmp/bolt-outbound.XXXXXX)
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
fetch=(alpine:demo wget -q -T 10 -O - http://captive.apple.com/)
"$bolt" engine start
# The first container may not be faster than the network of Linux.
[[ $(docker run --rm --pull never "${fetch[@]}") == *Success* ]] || { echo 'no outbound access' >&2; exit 1; }
for mode in none bolt-loopback; do
    ! docker run --rm --pull never --network "$mode" "${fetch[@]}" 2>/dev/null ||
        { echo "$mode reached the internet" >&2; exit 1; }
done
echo 'Outbound access passed on the default bridge. Offline containers stayed offline.'
