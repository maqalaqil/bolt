#!/usr/bin/env bash
# Trace container starts and write start.ld again. Needs Linux on ARM64, GCC, GNU ld and a
# store in BOLT_HOME. Arguments: local images with a shell, best one with a single layer and one with several.
set -euo pipefail
cd "$(dirname "$0")/../.."
[[ $(uname -sm) == 'Linux aarch64' ]] || { echo 'Run this on Linux on ARM64.' >&2; exit 1; }
[[ $# -gt 0 ]] || { echo "usage: $0 IMAGE..." >&2; exit 1; }
target=aarch64-unknown-linux-musl
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
RUSTFLAGS="-C link-arg=-Wl,-Map,$work/map" CARGO_PROFILE_RELEASE_STRIP=none \
    cargo build --locked --release --target "$target" --target-dir target/start-order
bolt="target/start-order/$target/release/bolt"
gcc -O2 -Wall -o "$work/trace" bench/start-order/trace.c
nm "$bolt" | awk 'tolower($2) == "t" {print $1}' > "$work/functions"
hits=()
for image in "$@"; do
    for option in '' --read-only; do
        hits+=("$work/hits${#hits[@]}")
        timeout 60 "$work/trace" "$work/functions" "${hits[-1]}" \
            "$bolt" run --rm ${option:+"$option"} --pull never "$image" /bin/echo started
    done
done
python3 bench/start-order/order.py "$work/map" "${hits[@]}" > "$work/start.ld"
mv "$work/start.ld" bench/start-order/start.ld
