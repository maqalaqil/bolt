#!/usr/bin/env bash
# Exercise the Docker Compose plugin's read-only discovery commands. No pulls,
# builds, Docker Engine, active Docker context or external network are needed.
set -euo pipefail
umask 077

fail() { printf 'Compose discovery check failed: %s\n' "$*" >&2; exit 1; }
[[ $(uname -s) == Linux && $EUID -ne 0 ]] || fail "run as an unprivileged Linux user"
repo=$(cd -- "$(dirname -- "$0")/.." && pwd -P)
bolt=${BOLT_BIN:-"$repo/target/release/bolt"}
[[ -f $bolt && -x $bolt ]] || fail "set BOLT_BIN to the Linux Bolt executable"
[[ -n ${BOLT_FIXTURE:-} && -f $BOLT_FIXTURE ]] ||
    fail "set BOLT_FIXTURE to the pinned native Alpine 3.22.8 minirootfs .tar.gz"
docker=$(type -P -- "${BOLT_TEST_DOCKER_CLI:-docker}") || fail "install the Docker CLI"
bolt=$(realpath -- "$bolt")
docker=$(realpath -- "$docker")
work=$(mktemp -d /tmp/bolt-discovery.XXXXXXXX)
daemon=
cleanup() {
    local status=$? n
    trap - EXIT INT TERM HUP
    if [[ -n $daemon ]]; then
        kill -TERM "$daemon" 2>/dev/null || status=1
        for ((n=0; n<100; n++)); do
            kill -0 "$daemon" 2>/dev/null || break
            sleep 0.05
        done
        if kill -0 "$daemon" 2>/dev/null; then
            echo "Bolt did not exit after SIGTERM, forcing cleanup." >&2
            kill -KILL "$daemon" 2>/dev/null || true
            status=1
        fi
        wait "$daemon" || status=1
    fi
    if ((status != 0)) && [[ -s $work/bolt.log ]]; then
        tail -n 40 "$work/bolt.log" >&2
    fi
    rm -rf -- "$work"
    if ((status == 0)); then
        echo "Verified Docker Compose ls and ps against the private Bolt socket."
    fi
    exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
trap 'exit 129' HUP

# The fixture is mandatory above so prepare_alpine never downloads anything.
# shellcheck source=bench/alpine.sh
source "$repo/bench/alpine.sh"
prepare_alpine "$work"
mkdir "$work/home" "$work/store" "$work/docker" "$work/docker/cli-plugins"
if [[ -n ${BOLT_COMPOSE_PLUGIN:-} ]]; then
    [[ -x $BOLT_COMPOSE_PLUGIN && -f $BOLT_COMPOSE_PLUGIN ]] ||
        fail "BOLT_COMPOSE_PLUGIN must point to the Compose plugin executable"
    ln -s -- "$(realpath -- "$BOLT_COMPOSE_PLUGIN")" "$work/docker/cli-plugins/docker-compose"
fi
cd "$work"
socket="$work/bolt.sock"
endpoint="unix://$socket"
clean=(env -i "HOME=$work/home" "PATH=$PATH")
client() {
    local status
    timeout -k 5s 30s "${clean[@]}" DOCKER_CONFIG="$work/docker" DOCKER_HOST="$endpoint" \
        COMPOSE_DISABLE_ENV_FILE=1 DOCKER_CLI_HINTS=false "$docker" --host "$endpoint" "$@" || {
        status=$?
        printf 'Docker CLI exited with status %s running %s\n' "$status" "$*" >&2
        return "$status"
    }
}
"${clean[@]}" BOLT_HOME="$work/store" "$bolt" import local:demo "$work/layer.tar"
"${clean[@]}" BOLT_HOME="$work/store" "$bolt" serve --socket "$socket" \
    </dev/null >"$work/bolt.log" 2>&1 &
daemon=$!
for ((attempt=0; attempt<200; attempt++)); do
    [[ -S $socket ]] && break
    kill -0 "$daemon" 2>/dev/null || fail "Bolt exited before opening its private socket"
    sleep 0.05
done
[[ -S $socket ]] || fail "timed out waiting for Bolt's private socket"
client --version
client compose version || fail "install a system-wide Compose plugin or set BOLT_COMPOSE_PLUGIN"
[[ $(client version --format '{{.Server.Platform.Name}}') == Bolt ]] ||
    fail "the private endpoint did not identify itself as Bolt"

# Supply our own local project to avoid walking up to a user's Compose file.
# Docker run supplies the metadata. Compose only reads project and job state.
cat > compose.yaml <<'YAML'
services:
  web:
    image: local:demo
    network_mode: none
  init:
    image: local:demo
    network_mode: none
YAML
launch() {
    local project=$1 service=$2
    shift 2
    client run -d --pull never --network none --name "$project-$service-1" \
        --label "com.docker.compose.project=$project" \
        --label "com.docker.compose.service=$service" \
        --label com.docker.compose.config-hash=fixture \
        --label com.docker.compose.container-number=1 \
        --label com.docker.compose.oneoff=False \
        --label "com.docker.compose.project.config_files=$work/compose.yaml" \
        --label "com.docker.compose.project.working_dir=$work" \
        local:demo "$@"
}
web=$(launch bolt-lab web /bin/sleep 300)
init=$(launch bolt-lab init /bin/sh -c 'exit 17')
[[ $(client wait "$init") == 17 ]] || fail "the initializer did not exit with status 17"
launch bolt-other web /bin/sleep 300 >/dev/null
# A project label by itself must not enroll an unrelated job in Compose.
client run -d --pull never --network none --label com.docker.compose.project=unrelated \
    local:demo /bin/sleep 300 >/dev/null
client compose ls --all --format json >projects.json
client compose -f "$work/compose.yaml" -p bolt-lab ps --all --format json >services.json

python3 -I - "$web" "$init" <<'PY'
import json
from pathlib import Path
import sys

def rows(path):
    raw = Path(path).read_text(encoding="utf-8").strip()
    # Compose versions emit a JSON array or one JSON object per line.
    if raw.startswith("["):
        return json.loads(raw)
    return [json.loads(line) for line in raw.splitlines() if line.strip()]

def require(condition, message, actual):
    if not condition:
        raise SystemExit(f"Compose discovery check failed: {message}. Received {actual!r}")

projects = rows("projects.json")
require(sorted(p.get("Name", "") for p in projects) == ["bolt-lab", "bolt-other"],
        "expected exactly the two labeled projects", projects)
services = rows("services.json")
require(sorted(s.get("Service", "") for s in services) == ["init", "web"],
        "expected just bolt-lab's web and init services", services)
expected = {"web": (sys.argv[1], "running"), "init": (sys.argv[2], "exited")}
for row in services:
    service = row["Service"]
    full_id, state = expected[service]
    reported = row.get("ID", "")
    require(len(full_id) == 64 and len(reported) >= 12 and full_id.startswith(reported),
            f"{service} has the wrong container ID", row)
    require(row.get("Name") == f"bolt-lab-{service}-1" and row.get("State") == state,
            f"{service} has the wrong name or state", row)
    if service == "init":
        require(row.get("ExitCode") == 17, "lost the initializer's exit status", row)
PY
