#!/usr/bin/env bash
# Compile this checkout under the chosen guest user. No VM, host or sudo setup.
set -euo pipefail
vm=${1:?Usage: bash macos/install-guest.sh INSTANCE}
[[ $vm =~ ^[a-zA-Z0-9][a-zA-Z0-9._-]*$ ]] || { echo 'Invalid VM name' >&2; exit 2; }
lima=${BOLT_LIMACTL:-limactl}
repo=$(cd "$(dirname "$0")/.." && pwd -P)
cd "$repo"
# No host credentials, dotfiles or target directory travel to the VM.
COPYFILE_DISABLE=1 tar -cf - Cargo.toml Cargo.lock src | "$lima" shell --workdir=/ "$vm" /bin/bash -ec '
    set -u
    test -x /usr/bin/timeout || { echo "Install GNU coreutils in the VM." >&2; exit 1; }
    if [ -f "$HOME/.cargo/env" ]; then . "$HOME/.cargo/env"; fi
    command -v cargo >/dev/null || { echo "Install stable Rust in the VM." >&2; exit 1; }
    target="$HOME/.local/bin/bolt"
    if [ -e "$target" ] || [ -L "$target" ]; then
        echo "Refusing to replace $target. Move the old binary aside before upgrading." >&2
        exit 1
    fi
    work=$(mktemp -d "$HOME/bolt-install.XXXXXXXX")
    trap "rm -rf -- \"\$work\"" EXIT
    cd "$work"
    tar -xf -
    cargo build --release --locked --target-dir "$work/target"
    mkdir -p "$HOME/.local/bin"
    cp "$work/target/release/bolt" "$work/bolt"
    chmod 755 "$work/bolt"
    ln -T "$work/bolt" "$target"
    "$target" --version
'
