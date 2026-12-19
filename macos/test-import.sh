#!/usr/bin/env bash
# Check `bolt import` on the Mac against a real Docker engine. BOLT_IMPORT_SOURCE
# names the socket of a Docker engine that this test may write to, for example
# one in a Linux VM forwarded with `ssh -L`. The test creates an image, two
# volumes and one container there, all named bolt-import-test-*, and removes
# them again. It refuses the sockets of Docker Desktop and OrbStack.
set -euo pipefail
app=${1:?"Pass an absolute path to a built Bolt.app"}
source=${BOLT_IMPORT_SOURCE:?"Set BOLT_IMPORT_SOURCE to the socket of a Docker engine that the test may change"}
command -v docker >/dev/null || { echo 'Install the Docker CLI.' >&2; exit 1; }
[[ -S $source ]] || { echo "$source is not a socket" >&2; exit 1; }
for kept in "$HOME/.docker/run/docker.sock" "$HOME/.docker/desktop/docker.sock" "$HOME/.orbstack/run/docker.sock" /var/run/docker.sock; do
    [[ ! $source -ef $kept ]] || { echo "refusing to change the engine at $kept" >&2; exit 1; }
done
work=$(mktemp -d /tmp/bolt-import.XXXXXX)
export BOLT_ENGINE_DIR="$work/engine" DOCKER_CONFIG="$work/config"
unset DOCKER_HOST DOCKER_CONTEXT
bolt="$app/Contents/Resources/bin/bolt"
name=bolt-import-test-$$
image=$name:v1 volume=$name-data busy=$name-busy
src() { docker -H "unix://$source" "$@"; }
dst() { docker -H "unix://$BOLT_ENGINE_DIR/docker.sock" "$@"; }
cleanup() {
    src rm -f "$name" >/dev/null 2>&1 || :
    src volume rm -f "$volume" "$busy" >/dev/null 2>&1 || :
    src rmi -f "$image" >/dev/null 2>&1 || :
    "$bolt" engine stop || :
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir -m 700 "$DOCKER_CONFIG"
fail() { echo "$*" >&2; exit 1; }

# An image of the source's own architecture, made without a registry.
arch=$(src version --format '{{.Server.Arch}}')
[[ $arch == arm64 ]] || fail "the source engine runs $arch; the Mac engine needs arm64 images"
curl -q -fsSL --proto '=https' --retry 2 --max-time 120 -o "$work/alpine.tgz" \
    https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/aarch64/alpine-minirootfs-3.22.8-aarch64.tar.gz
(cd "$work" && echo '36091efacd083c1cf5a8c837272530bff4fc72db1fbfdef559f52de0d890bca4  alpine.tgz' | shasum -a 256 -c -) >/dev/null
src import -c 'CMD ["/bin/sh"]' "$work/alpine.tgz" "$image" >/dev/null
src volume create "$volume" >/dev/null
src volume create "$busy" >/dev/null
# Files with owners, modes, a link, a nested folder and 20 MB of random data.
src run --rm --network none -v "$volume:/data" "$image" sh -c '
    set -e
    mkdir -p /data/a/b && echo hello > /data/a/b/note && chmod 640 /data/a/b/note
    head -c 20000000 /dev/urandom > /data/blob
    ln -s a/b/note /data/link
    touch /data/owned && chown 1000:1001 /data/owned
'
listing='cd /data && find . | sort | while read -r f; do stat -c "%n %u %g %a %F %s" "$f"; done; find . -type f | sort | xargs sha256sum'
expected=$(src run --rm --network none -v "$volume:/data:ro" "$image" sh -c "$listing")
src run -d --name "$name" --network none -v "$busy:/data" "$image" sleep 600 >/dev/null

# The engine is stopped: bolt import starts it.
dry=$("$bolt" import --from "$source" --image "$image" --dry-run)
[[ $dry == *"$image"*"would copy"* ]] || fail "dry run printed: $dry"
dst image inspect "$image" >/dev/null 2>&1 && fail 'the dry run copied the image'
"$bolt" import --from "$source" --image "$image" --volume "$volume"
dst image inspect "$image" >/dev/null || fail 'the image is missing in Bolt'
actual=$(dst run --rm --pull never --network none -v "$volume:/data:ro" "$image" sh -c "$listing")
[[ $actual == "$expected" ]] || { diff <(echo "$expected") <(echo "$actual") >&2 || :; fail 'the volume differs'; }

# A volume of a running container is refused and leaves nothing behind.
if out=$("$bolt" import --from "$source" --volume "$busy" 2>&1); then fail "copied the volume of a running container: $out"; fi
dst volume inspect "$busy" >/dev/null 2>&1 && fail 'a refused volume was created in Bolt'

# The source is unchanged: its container still runs, nothing of the import is left.
[[ $(src inspect -f '{{.State.Running}}' "$name") == true ]] || fail 'the import stopped a container of the source'
src image inspect "$image" >/dev/null || fail 'the source lost its image'
[[ -z $(src ps -aq --filter label=bolt.import) ]] || fail 'a helper container is left in the source'
echo 'Import passed: dry run, image, volume with owners and links, refused busy volume, source unchanged.'
