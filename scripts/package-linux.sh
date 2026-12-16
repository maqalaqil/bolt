#!/usr/bin/env bash
# Produce static CLI archives locally. This script never uploads a release.
set -euo pipefail
cd "$(dirname "$0")/.."
out=${1:-"$PWD/target/release-files"}
[[ ! -e $out && ! -L $out ]] || { echo "Choose an unused output directory." >&2; exit 2; }
mkdir -p "$(dirname "$out")"
work=$(mktemp -d "$(dirname "$out")/.bolt-package.XXXXXX")
trap 'rm -rf -- "$work"' EXIT
mkdir "$work/release"
version=$(awk -F'"' '/^version =/ {print $2; exit}' Cargo.toml)
[[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+(-[0-9a-z.]+)?$ ]]
sysroot=$(rustc --print sysroot)
notices="$sysroot/share/doc/rust/COPYRIGHT-library.html"
[[ -f $notices ]] || { echo 'Install the rust-docs component for the standard library notices.' >&2; exit 1; }

export CARGO_TARGET_DIR="$PWD/target/distribution"
export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
# One compiler for both targets. GCC only builds for its own architecture.
export CC_aarch64_unknown_linux_musl=clang CC_x86_64_unknown_linux_musl=clang
# Cargo's registry and build paths can be embedded even in a stripped executable.
export CARGO_ENCODED_RUSTFLAGS="--remap-path-prefix=$HOME=/build/home"$'\x1f'"--remap-path-prefix=$PWD=/bolt"
cargo build --release --locked --target aarch64-unknown-linux-musl --target x86_64-unknown-linux-musl

for arch in aarch64 x86_64; do
    target="$arch-unknown-linux-musl"
    libc="$sysroot/lib/rustlib/$target/lib/self-contained/libc.a"
    strings "$libc" > "$work/libc-strings"
    grep -qx '1.2.5' "$work/libc-strings" || { echo "Review the musl notices for $target." >&2; exit 1; }
    name="bolt-$version-linux-$arch"
    folder="$work/$name"
    mkdir -p "$folder/bench" "$folder/licenses"
    install -m 755 "$CARGO_TARGET_DIR/$target/release/bolt" "$folder/bolt"
    if LC_ALL=C grep -aFq "$HOME/" "$folder/bolt"; then
        echo "Unexpected local build path in $target." >&2
        exit 1
    fi
    mcp_arch=arm64
    if [[ $arch == x86_64 ]]; then mcp_arch=x64; fi
    python3 mcp/package.py "$folder/bolt-mcp" "linux-$mcp_arch"
    cp LICENSE SECURITY.md THIRD_PARTY.md demo.sh "$folder/"
    mkdir -p "$folder/docs" "$folder/examples/stack" "$folder/src/api"
    cp examples/{compose,bridge,compose-offline,compose-localhost,docker-bridge}.yaml "$folder/examples/"
    cp examples/stack/{Dockerfile,compose.yaml,counter.py,check.py,README.md} "$folder/examples/stack/"
    cp src/api/detached-defaults.json "$folder/src/api/"
    cp docs/*.md "$folder/docs/"
    cp bench/alpine.sh bench/compare.py bench/host_info.py "$folder/bench/"
    cp "$notices" licenses/musl-1.2.5.txt "$folder/licenses/"
    cp "$sysroot/share/doc/rust/licenses/"{MIT,Apache-2.0}.txt "$folder/licenses/"
    python3 scripts/licenses.py "$target" > "$folder/licenses/Cargo.txt"
    printf 'Bolt %s for Linux %s\n\nRun ./bolt --version, then BOLT_BIN="$PWD/bolt" bash demo.sh as a regular user.\nRead SECURITY.md before use. Documentation and source are at https://github.com/maqalaqil/bolt\n' "$version" "$arch" > "$folder/START.txt"
    python3 scripts/archive.py "$folder" "$work/release/$name.tar.gz"
done
(cd "$work/release" && shasum -a 256 ./*.tar.gz > SHA256SUMS && shasum -a 256 -c SHA256SUMS)
python3 scripts/check-archive.py "$work/release"
mv "$work/release" "$out"
