#!/usr/bin/env bash
# Run as a regular Linux user with the native musl target installed via rustup.
# BOLT_TEST_CGROUP_PARENT optionally enables live delegated limit checks.
# BOLT_TEST_RELEASE=1 runs the same tests with the static release binary, which
# uses another C library than a debug build, and ends after them.
set -euo pipefail
cd "$(dirname "$0")/.."
if [[ $(uname -s) != Linux || $EUID -eq 0 ]]; then
    echo "The integration suite requires an unprivileged Linux account." >&2
    exit 1
fi
if ! unshare -Urnmpf --mount-proc true; then
    echo "This host cannot run Bolt's rootless namespace tests." >&2
    exit 1
fi

# Upstream SHA-256 values for go-containerregistry v0.22.1, slirp4netns v1.3.8 and Compose v5.1.1.
case $(uname -m) in
    x86_64)
        compose_sha=2ac954c9d506b912a12477d72f01601dc72ec918c429c7bae48fd707bdf0f3e5
        slirp_sha=ceb1be636223078d3f7bac59ac65dc316b4d8b04291ba2781553c52b8199309a
        arch=amd64
        asset=x86_64
        digest=0ab7a1d6932a213aed964ce97666c3077fe691c8606413674a8b3e0b9ec4cda0
        export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
        ;;
    aarch64)
        compose_sha=4b5c42952b7dd81f508d01a771df2a9e5dbffe9b8c5c7d983e738504ad38f056
        slirp_sha=10e7e8e39dd0a88b6d867b3167a98b5fb84209ba5262ad4e33ba49a389ae8d05
        arch=arm64
        asset=arm64
        digest=898c0cff975f898a33e8c4580bdafb0e7c02c7faa33374e946762f97c4ab7110
        export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
        ;;
    *) echo "Expected Linux x86-64 or ARM64." >&2; exit 1 ;;
esac

work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
work=$(cd "$work" && pwd -P)
source bench/alpine.sh
prepare_alpine "$work"
curl -q -fsSL --proto '=https' --retry 2 --max-time 120 -o "$work/crane.tgz" \
    "https://github.com/google/go-containerregistry/releases/download/v0.22.1/go-containerregistry_Linux_${asset}.tar.gz"
(cd "$work" && printf '%s  crane.tgz\n' "$digest" | sha256sum -c -)
tar -xzf "$work/crane.tgz" -C "$work" crane
curl -q -fsSL --proto '=https' --retry 2 --max-time 120 -o "$work/slirp4netns" \
    "https://github.com/rootless-containers/slirp4netns/releases/download/v1.3.8/slirp4netns-$(uname -m)"
(cd "$work" && printf '%s  slirp4netns\n' "$slirp_sha" | sha256sum -c -)
chmod 755 "$work/slirp4netns"
export PATH="$work:$PATH"
ip -Version
slirp4netns --version
crane version
export BOLT_TEST_ROOTFS="$work/layer.tar"
if command -v docker >/dev/null; then
    BOLT_TEST_DOCKER_CLI=$(command -v docker)
    export BOLT_TEST_DOCKER_CLI
    "$BOLT_TEST_DOCKER_CLI" --version
    curl -q -fsSL --proto '=https' --retry 2 --max-time 120 -o "$work/docker-compose" \
        "https://github.com/docker/compose/releases/download/v5.1.1/docker-compose-linux-$(uname -m)"
    (cd "$work" && printf '%s  docker-compose\n' "$compose_sha" | sha256sum -c -)
    chmod 755 "$work/docker-compose"
fi
export BOLT_TEST_DOCKER_ARCHIVE="$work/alpine.tar"
python3 bench/mkimage.py "$work/alpine.tgz" "$BOLT_TEST_DOCKER_ARCHIVE" "$arch"
if [[ -S ${XDG_RUNTIME_DIR:-/run/user/$EUID}/systemd/private ]]; then
    echo "Resource limits are tested in this account's systemd session."
else
    echo "No systemd user session: tests of enforced resource limits are skipped."
fi
outbound=outbound_requires_slirp_and_excludes_host_loopback
target="$(uname -m)-unknown-linux-musl"
build=(--locked)
if [[ ${BOLT_TEST_RELEASE:-} == 1 ]]; then
    build+=(--release --target "$target")
fi
cargo test "${build[@]}" --no-fail-fast -- --include-ignored --skip "$outbound"
# Give the HTTP fixture a non-loopback address in a disposable outer network.
# No access to the host's interfaces or the public internet is needed here.
unshare -Urn sh -ec '
    ip link set lo up
    ip addr add 192.0.2.1/32 dev lo
    export BOLT_TEST_OUTBOUND=192.0.2.1
    name=$1
    shift
    cargo test "$@" --offline --test network -- --ignored --exact "$name"
' sh "$outbound" "${build[@]}"

cargo build --locked --release --target "$target"
bolt="${CARGO_TARGET_DIR:-target}/$target/release/bolt"
readelf -l "$bolt" >"$work/elf.txt"
if grep -q 'INTERP' "$work/elf.txt"; then
    echo "The release binary needs a dynamic loader." >&2
    exit 1
fi
version=$(cargo metadata --locked --no-deps --format-version=1 |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["packages"][0]["version"])')
cli_version=$("$bolt" --version)
[[ $cli_version == "bolt $version" ]]
if [[ ${BOLT_TEST_RELEASE:-} == 1 ]]; then
    echo "Tested the release binary of Bolt $version on $target."
    exit 0
fi
"$bolt" --help
if [[ ${BOLT_TEST_MCP:-} == 1 ]]; then
    python3 mcp/package.py "$(dirname "$bolt")/bolt-mcp"
    python3 mcp/smoke.py "$(dirname "$bolt")/bolt-mcp" --engine
    BOLT_BIN="$(realpath "$bolt")" npm test --prefix mcp
fi
export BOLT_HOME="$work/store"
"$bolt" import alpine:demo "$work/alpine.tgz"
# Pull from an independent registry implementation, natively and for Docker.
registry=127.0.0.1:21099
crane registry serve --address "$registry" >"$work/registry.log" 2>&1 &
registry_pid=$!
trap 'kill "$registry_pid" ${api_pid:-} 2>/dev/null || true; rm -rf -- "$work"' EXIT
for _ in $(seq 50); do
    if curl -q -fs "http://$registry/v2/" >/dev/null; then break; fi
    sleep 0.1
done
crane push "$BOLT_TEST_DOCKER_ARCHIVE" "$registry/team/alpine:1"
output=$("$bolt" run --read-only "$registry/team/alpine:1" /bin/cat /etc/alpine-release)
[[ -n $output ]]
if [[ -n ${BOLT_TEST_DOCKER_CLI:-} ]]; then
    crane copy "$registry/team/alpine:1" "$registry/team/alpine:2"
    "$bolt" serve --socket "$work/pull.sock" &
    api_pid=$!
    for _ in $(seq 50); do [[ -S $work/pull.sock ]] && break; sleep 0.1; done
    DOCKER_CONFIG="$work" "$BOLT_TEST_DOCKER_CLI" -H "unix://$work/pull.sock" \
        run --rm --network none "$registry/team/alpine:2" /bin/cat /etc/alpine-release |
        grep -qx "$output"
    DOCKER_CONFIG="$work" "$BOLT_TEST_DOCKER_CLI" -H "unix://$work/pull.sock" \
        pull "$registry/team/alpine:2" | grep -q 'Image is up to date'
    kill "$api_pid"
    wait "$api_pid" || true
fi
if [[ -x $work/docker-compose ]]; then
    BOLT_BIN="$bolt" BOLT_FIXTURE="$work/alpine.tgz" BOLT_COMPOSE_PLUGIN="$work/docker-compose" \
        bash scripts/check-compose-discovery.sh
fi
if [[ ${BOLT_TEST_USERMAP:-} == 1 ]]; then
    # Exercise nested ID mappings with the native outbound helper. The
    # command checks identity locally and makes no external request.
    mapped=$("$bolt" run --network slirp --user 1001:1002 alpine:demo id -u)
    [[ $mapped == 1001 ]]
fi
machine=$("$bolt" run --read-only alpine:demo /bin/uname -m)
[[ $machine == "$(uname -m)" ]]
output=$("$bolt" compose -f examples/compose.yaml up)
[[ $output == $'prepared\nverified' ]]
output=$("$bolt" compose -f examples/bridge.yaml up --exit-code-from client)
[[ $output == "hello bridge" ]]
"$bolt" pool --size 4 --parallel 2 --runs 8 alpine:demo /bin/true
echo "Verified Bolt $version on $target."
