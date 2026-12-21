#!/usr/bin/env bash
# Verify an in-place Linux upgrade and a separate stopped-store rollback.
# Run on a disposable Linux account with delegated IDs and Docker CLI.
set -euo pipefail
if [[ $(uname -s) != Linux || $EUID == 0 || $# -lt 1 || $# -gt 2 ]]; then
    echo "Usage as a regular Linux user: bash $0 CANDIDATE [PREVIOUS]" >&2
    exit 2
fi
candidate=$(realpath -e "$1")
test -x "$candidate"
work=$(mktemp -d /tmp/bolt-recovery.XXXXXXXX)
export HOME="$work" BOLT_HOME="$work/store" DOCKER_CONFIG="$work/docker"
unset DOCKER_HOST DOCKER_CONTEXT DOCKER_API_VERSION DOCKER_TLS_VERIFY DOCKER_CERT_PATH
socket="$work/api.sock"
pid=
mapped=
stop() {
    kill -TERM "$pid"
    wait "$pid"
    pid=
    test ! -e "$socket"
}
cleanup() {
    # Database files belong to subordinate IDs. Clean up with the same mapping.
    if [[ -n $pid ]]; then stop; fi
    if [[ -n $mapped ]]; then
        "$previous" unshare rm -rf -- "$work"
    else
        rm -rf -- "$work"
    fi
}
trap cleanup EXIT
if [[ $# == 2 ]]; then
    previous=$(realpath -e "$2")
else
    arch=$(uname -m)
    case $arch in
        aarch64) sha=4797cc321fc25bea892b8e6292d8d3cd59d9dae30396601747063e0642b8c4f0 ;;
        x86_64) sha=323512a28b325a2cd2f32b8d6f3e02c40a36f61cb4e2361c318062ce6436c828 ;;
        *) echo "No previous release for $arch" >&2; exit 1 ;;
    esac
    file=bolt-0.3.0-dev.30-linux-$arch
    curl -q -fsSL --proto '=https' --retry 2 --max-time 180 -o "$work/previous.tgz" \
        "https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.30/$file.tar.gz"
    echo "$sha  $work/previous.tgz" | sha256sum -c -
    tar -xzf "$work/previous.tgz" -C "$work" "$file/bolt"
    previous="$work/$file/bolt"
fi
sha256sum "$previous" "$candidate"
mkdir -m 700 "$DOCKER_CONFIG" "$BOLT_HOME"
"$previous" unshare true
mapped=1
start() {
    "$1" serve --socket "$socket" --no-standby </dev/null &
    pid=$!
    for _ in {1..300}; do
        kill -0 "$pid"
        if [[ -S $socket ]]; then return; fi
        sleep 0.1
    done
    echo "Server did not start" >&2
    exit 1
}
d() { timeout "${api_timeout:-30}" docker --host "unix://$socket" "$@"; }
sql() { d exec "$id" psql -X -Atq -U postgres -v ON_ERROR_STOP=1 -c "$1"; }
ready() {
    # Wait for the final postmaster, not the temporary initialization server.
    for _ in {1..120}; do
        if [[ $(d exec "$id" cat /proc/1/comm 2>/dev/null) == postgres &&
              $(sql 'SELECT 1' 2>/dev/null) == 1 ]]; then
            return
        fi
        sleep 1
    done
    echo "Database failed to start" >&2
    exit 1
}
check() {
    ready
    test "$(d inspect -f '{{.Id}}' db)" = "$id"
    # Check the real and effective IDs of the postmaster.
    # shellcheck disable=SC2016
    d exec "$id" awk '/^Uid:/ {ok=($2>0 && $3>0)} END {exit !ok}' /proc/1/status
    test "$(d inspect -f '{{range .Mounts}}{{if eq .Destination "/var/lib/postgresql/data"}}{{.Name}}{{end}}{{end}}' db)" = pgdata
    test "$(sql 'SELECT value FROM proof ORDER BY seq')" = "$2"
    echo "PASS $1"
}

# Docker Official Image postgres:16, pinned multi-architecture index.
image=postgres@sha256:ecbbbb0453093dc78b6b392958709fe7a7c631c1e860f0123ef4938c2c5246ea
start "$previous"
api_timeout=600 d pull "$image"
id=$(POSTGRES_PASSWORD="$(cat /proc/sys/kernel/random/uuid)" d run -d --name db \
    --pull never --network none --restart unless-stopped -e POSTGRES_PASSWORD \
    -v pgdata:/var/lib/postgresql/data "$image")
ready
sql "CREATE TABLE proof(seq integer PRIMARY KEY, value text); INSERT INTO proof VALUES(1,'before')"
check "committed write" before
stop
"$previous" unshare cp -a -- "$BOLT_HOME" "$work/backup"
start "$candidate"
check "upgrade" before
sql "INSERT INTO proof VALUES(2,'after')"
d kill --signal KILL "$id"
test "$(d inspect -f '{{.State.Running}}' db)" = false
d start "$id"
check "PostgreSQL SIGKILL recovery" $'before\nafter'
stop
start "$candidate"
check "server restart" $'before\nafter'
stop

# Keep the updated store separate. Only the previous binary opens the restored copy.
"$previous" unshare cp -a -- "$work/backup" "$work/restored"
export BOLT_HOME="$work/restored"
start "$previous"
check "rollback to pre-upgrade backup" before
stop
