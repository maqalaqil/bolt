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

# Upstream SHA-256 values for go-containerregistry v0.22.1 and Compose v5.1.1.
case $(uname -m) in
    x86_64)
        compose_sha=2ac954c9d506b912a12477d72f01601dc72ec918c429c7bae48fd707bdf0f3e5
        arch=amd64
        asset=x86_64
        digest=0ab7a1d6932a213aed964ce97666c3077fe691c8606413674a8b3e0b9ec4cda0
        export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
        ;;
    aarch64)
        compose_sha=4b5c42952b7dd81f508d01a771df2a9e5dbffe9b8c5c7d983e738504ad38f056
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
export PATH="$work:$PATH"
ip -Version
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
TESTS="six1=isolation::ipv6_reaches_neither_host_loopback_nor_helper_sockets six2=isolation::ipv6_reaches_neither_host_loopback_nor_helper_sockets six3=isolation::ipv6_reaches_neither_host_loopback_nor_helper_sockets six4=isolation::ipv6_reaches_neither_host_loopback_nor_helper_sockets" bash scripts/loop.sh "$work"
