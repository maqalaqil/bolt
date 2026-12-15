#!/usr/bin/env bash
# Run as a regular Linux user with the native musl target installed via rustup.
# BOLT_TEST_CGROUP_PARENT optionally enables live delegated limit checks.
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

# SHA-256 values from the upstream go-containerregistry v0.22.1 release.
case $(uname -m) in
    x86_64)
        arch=amd64
        asset=x86_64
        digest=0ab7a1d6932a213aed964ce97666c3077fe691c8606413674a8b3e0b9ec4cda0
        export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
        ;;
    aarch64)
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
crane version
export BOLT_TEST_ROOTFS="$work/layer.tar"
if command -v docker >/dev/null; then
    BOLT_TEST_DOCKER_CLI=$(command -v docker)
    export BOLT_TEST_DOCKER_CLI
    "$BOLT_TEST_DOCKER_CLI" --version
fi
export BOLT_TEST_DOCKER_ARCHIVE="$work/alpine.tar"
python3 bench/mkimage.py "$work/alpine.tgz" "$BOLT_TEST_DOCKER_ARCHIVE" "$arch"
cargo test --locked -- --include-ignored

target="$(uname -m)-unknown-linux-musl"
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
"$bolt" --help
export BOLT_HOME="$work/store"
"$bolt" import alpine:demo "$work/alpine.tgz"
machine=$("$bolt" run --read-only alpine:demo /bin/uname -m)
[[ $machine == "$(uname -m)" ]]
output=$("$bolt" compose -f examples/compose.yaml up)
[[ $output == $'prepared\nverified' ]]
"$bolt" pool --size 4 --parallel 2 --runs 8 alpine:demo /bin/true
echo "Verified Bolt $version on $target."
