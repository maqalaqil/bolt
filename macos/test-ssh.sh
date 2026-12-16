#!/usr/bin/env bash
# Check that a container can ask the Mac's SSH agent for a signature. Uses a
# temporary agent and key. The real agent and ~/.ssh are never touched.
set -euo pipefail
app=${1:?"Pass an absolute path to a built Bolt.app"}
work=$(mktemp -d /tmp/bolt-ssh.XXXXXX)
export BOLT_ENGINE_DIR="$work/engine" DOCKER_CONFIG="$work/config" SSH_AUTH_SOCK="$work/agent.sock"
unset DOCKER_HOST DOCKER_CONTEXT
bolt="$app/Contents/Resources/bin/bolt"
agent=
cleanup() {
    "$bolt" engine stop || :
    [[ -z $agent ]] || kill "$agent" || :
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir -m 700 "$DOCKER_CONFIG" "$work/probe"
ssh-keygen -q -t ed25519 -N '' -C 'bolt test key' -f "$work/key"
ssh-agent -D -a "$SSH_AUTH_SOCK" >/dev/null &
agent=$!
until [[ -S $SSH_AUTH_SOCK ]]; do sleep 0.05; done
ssh-add -q "$work/key"
# Ask for the list of keys, as ssh-add -l does.
cat >"$work/probe.rs" <<'RS'
use std::{io::{Read, Write}, os::unix::net::UnixStream};
fn main() {
    let mut agent = UnixStream::connect(std::env::var("SSH_AUTH_SOCK").unwrap()).unwrap();
    agent.write_all(&[0, 0, 0, 1, 11]).unwrap();
    let mut size = [0; 4];
    agent.read_exact(&mut size).unwrap();
    let mut reply = vec![0; u32::from_be_bytes(size) as usize];
    agent.read_exact(&mut reply).unwrap();
    println!("{} {}", reply[0], String::from_utf8_lossy(&reply).contains("bolt test key"));
}
RS
rustc --edition 2021 --target aarch64-unknown-linux-musl -C linker=rust-lld -o "$work/probe/probe" "$work/probe.rs"
"$bolt" engine start
socket=/run/host-services/ssh-auth.sock
ask() {
    docker -H "unix://$BOLT_ENGINE_DIR/docker.sock" run --rm --pull never --network none "$@" \
        -v "$work/probe:/probe:ro" -v /run/host-services:/run/host-services -e "SSH_AUTH_SOCK=$socket" alpine:demo /probe/probe
}
[[ $(ask) == '12 true' ]] || { echo 'a container cannot see the key of the Mac agent' >&2; exit 1; }
[[ $(ask --user 1000:1000) == '12 true' ]] || { echo 'an ordinary container user cannot reach the agent' >&2; exit 1; }
kill "$agent"; wait "$agent" 2>/dev/null || :; agent=
! ask >/dev/null 2>&1 || { echo 'a stopped agent still answered' >&2; exit 1; }
echo 'SSH agent passed root, ordinary user and stopped agent checks.'
