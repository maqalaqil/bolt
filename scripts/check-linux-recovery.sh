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
    version=0.3.0-dev.33
    case $arch in
        aarch64) sha=3f059411898a06c8b455c1d446286307b42cfeacb70fdd31d560a55ea29fb693 ;;
        x86_64) sha=4dabbdb4f803f9bc057dedcba214b5b0c2e67767fe202315830a574b33a9a748 ;;
        *) echo "No previous release for $arch" >&2; exit 1 ;;
    esac
    file=bolt-$version-linux-$arch
    curl -q -fsSL --proto '=https' --retry 2 --max-time 180 -o "$work/previous.tgz" \
        "https://github.com/maqalaqil/bolt/releases/download/v$version/$file.tar.gz"
    echo "$sha  $work/previous.tgz" | sha256sum -c -
    tar -xzf "$work/previous.tgz" -C "$work" "$file/bolt"
    previous="$work/$file/bolt"
fi
# A candidate and the previous release can share a version string. Record both
# binary digests alongside the architecture to identify exactly what ran.
printf 'Linux %s PostgreSQL recovery, previous then candidate\n' "$(uname -m)"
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
    echo "Checking $1"
    ready
    test "$(d image inspect --format '{{.Id}}' "$image")" = "$image_id"
    test "$(d inspect -f '{{.Id}} {{.Image}} {{.State.Running}}' db)" = "$id $image_id true"
    test "$(d inspect -f '{{.HostConfig.NetworkMode}} {{.HostConfig.RestartPolicy.Name}}' db)" = 'none unless-stopped'
    # Check the real and effective IDs of the postmaster.
    # shellcheck disable=SC2016
    d exec "$id" awk '/^Uid:/ {ok=($2>0 && $3>0)} END {exit !ok}' /proc/1/status
    test "$(d inspect -f '{{range .Mounts}}{{if eq .Destination "/var/lib/postgresql/data"}}{{.Type}}:{{.Name}}{{end}}{{end}}' db)" = volume:pgdata
    test "$(sql 'SELECT value FROM proof ORDER BY seq')" = "$2"
    echo "PASS $1"
}

# Docker Official Image postgres:16, pinned multi-architecture index.
image=postgres@sha256:ecbbbb0453093dc78b6b392958709fe7a7c631c1e860f0123ef4938c2c5246ea
start "$previous"
api_timeout=600 d pull "$image"
image_id=$(d image inspect --format '{{.Id}}' "$image")
[[ $image_id =~ ^sha256:[0-9a-f]{64}$ ]]
printf 'PostgreSQL image %s\n' "$image_id"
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
# A write on the restored database must never appear in the upgraded store.
sql "INSERT INTO proof VALUES(3,'restored')"
check "write to restored copy" $'before\nrestored'
stop
export BOLT_HOME="$work/store"
start "$candidate"
check "upgraded store intact after rollback" $'before\nafter'
stop
