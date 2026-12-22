#!/usr/bin/env bash
# Exercise Docker Compose discovery and a local service lifecycle. No pulls,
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
    if ((status == 0)) && [[ ${BOLT_TEST_COMPOSE_LIMITS:-} != only ]]; then
        echo "Verified Docker Compose ls, up, ps, logs, exec, run, port, bridge DNS, restart and down against the private Bolt socket."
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

# Opt in on hosts with delegated cpu, cpuset and memory controllers. The
# release jobs run just this project with the executable from the archive.
if [[ ${BOLT_TEST_COMPOSE_LIMITS:-} == 1 || ${BOLT_TEST_COMPOSE_LIMITS:-} == only ]]; then
    cpu=$(awk '/^Cpus_allowed_list:/ {split($2, ids, /[-,]/); print ids[1]}' /proc/self/status)
    [[ $cpu =~ ^[0-9]+$ ]] || fail "cannot identify an available CPU"
    cat > limits.yaml <<YAML
services:
  worker:
    image: local:demo
    network_mode: none
    command: [sleep, "120"]
    cpu_period: 50000
    cpu_quota: 25000
    cpu_shares: 2
    cpuset: "$cpu"
    mem_limit: 64m
    memswap_limit: 96m
YAML
    limits() {
        client compose -f "$work/limits.yaml" -p bolt-limits "$@"
    }
    limits up -d --pull never --no-build
    worker=$(limits ps --quiet worker)
    [[ -n $worker ]] || fail "Compose did not start the limited service"
    check_limits() {
        local quota=$1 kernel=$2 expected actual
        client inspect --type container "$worker" > worker.json
        python3 - "$cpu" "$quota" <<'PY'
import json
import sys

with open("worker.json") as source:
    [container] = json.load(source)
host = container["HostConfig"]
expected = dict(CpuPeriod=50000, CpuQuota=int(sys.argv[2]), NanoCpus=0,
                CpuShares=2, CpusetCpus=sys.argv[1], Memory=64 << 20, MemorySwap=96 << 20)
for key, value in expected.items():
    if host.get(key) != value:
        raise SystemExit(f"inspect {key} expected {value}, got {host.get(key)!r}")
PY
        actual=$(limits exec -T worker sh -ec \
            'cd /sys/fs/cgroup; cat cpu.max cpu.weight cpuset.cpus cpuset.cpus.effective memory.max memory.swap.max' </dev/null)
        expected=$(printf '%s 50000\n1\n%s\n%s\n67108864\n33554432' "$kernel" "$cpu" "$cpu")
        [[ $actual == "$expected" ]] ||
            fail "unexpected cgroup values after setting quota $quota: $actual"
    }
    check_limits 25000 25000
    client update --cpu-quota=-1 "$worker" >/dev/null
    check_limits 0 max
    limits down -t 0
    remaining=$(client ps -aq --filter label=com.docker.compose.project=bolt-limits)
    [[ -z $remaining ]] || fail "Compose left the limited service behind"
    echo "Verified Compose CPU, placement and swap controls and quota removal on $(uname -m)."
    if [[ $BOLT_TEST_COMPOSE_LIMITS == only ]]; then exit 0; fi
fi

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
    client run -d --stop-timeout 1 --pull never --network none --name "$project-$service-1" \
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
client run -d --stop-timeout 1 --pull never --network none --label com.docker.compose.project=unrelated \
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

# Compose owns this second project from creation through removal. Preserve a
# snapshot of every unrelated container, including the stopped initializer.
cp "$repo/examples/compose-offline.yaml" lifecycle.yaml
lifecycle() {
    client compose -f "$work/lifecycle.yaml" -p bolt-lifecycle "$@"
}
inventory() {
    client ps --all --no-trunc --format '{{.ID}} {{.State}}' | sort
}
before=$(inventory)
grep -Fxq "$web running" <<<"$before" || fail "the original web job is missing"
lifecycle up -d --pull never --no-build
running=$(lifecycle ps --status running --services | sort)
[[ $running == $'reader\nwriter' ]] || fail "expected reader and writer running, got $running"

created=$(inventory)
lifecycle up -d --pull never --no-build
[[ $(inventory) == "$created" ]] || fail "an unchanged project replaced containers"

# Log capture may trail process startup briefly on a loaded runner.
for ((attempt=0; attempt<20; attempt++)); do
    lifecycle logs --no-color --no-log-prefix >lifecycle.log
    if grep -Fxq writer-ready lifecycle.log && grep -Fxq reader-ready lifecycle.log; then
        break
    fi
    sleep 0.05
done
((attempt < 20)) || fail "missing writer or reader output in Compose logs"
[[ $(lifecycle exec -T reader cat /data/status </dev/null) == bolt-ready ]] ||
    fail "exec could not read the shared volume"
[[ $(lifecycle run -T --rm --no-deps --pull never reader cat /data/status </dev/null) == bolt-ready ]] ||
    fail "one-off service could not read the shared volume"
[[ $(inventory) == "$created" ]] || fail "the one-off service left a container behind"
lifecycle down -t 1
remaining=$(lifecycle ps --all --quiet)
[[ -z $remaining ]] || fail "Compose down left containers behind: $remaining"
after=$(inventory)
[[ $before == "$after" ]] || fail "Compose down did not restore the original jobs and states"
# The named volume must remain readable after all of its services are gone.
client run --rm --pull never --network none -v bolt-lifecycle_cache:/data:ro \
    local:demo grep -qx bolt-ready /data/status

# An explicit loopback mode supports TCP publication without creating a
# project bridge. Keep this separate from the fully offline example.
cp "$repo/examples/compose-localhost.yaml" localhost.yaml
local_web() {
    client compose -f "$work/localhost.yaml" -p bolt-localhost "$@"
}
local_web up -d --pull never --no-build --wait --wait-timeout 10
check_web() {
    local address
    address=$("$1" port web 8080)
    python3 -I - "$address" <<'PY'
import http.client
import sys
import time

host, separator, port = sys.argv[1].partition(":")
if host != "127.0.0.1" or not separator or not port.isdecimal() or not 0 < int(port) <= 65535:
    raise SystemExit(f"Expected a localhost TCP mapping, got {sys.argv[1]!r}")

# Compose waits for the process. The example has no HTTP health check.
deadline = time.monotonic() + 10
while True:
    client = http.client.HTTPConnection(host, int(port), timeout=2)
    try:
        client.request("GET", "/")
        response = client.getresponse()
        if response.status != 200 or response.read(64) != b"hello Bolt\n":
            raise SystemExit("Unexpected response from the published service")
        break
    except (OSError, http.client.HTTPException):
        if time.monotonic() >= deadline:
            raise
        time.sleep(0.1)
    finally:
        client.close()
PY
}
check_web local_web
previous=$(local_web ps --quiet web)
[[ -n $previous ]] || fail "the web service is missing"
local_web stop -t 1 web
local_web up -d --force-recreate --pull never --no-build --wait --wait-timeout 10
current=$(local_web ps --quiet web)
[[ -n $current && $current != "$previous" ]] || fail "Compose did not recreate the service"
check_web local_web
local_web down -t 1
[[ $(inventory) == "$before" ]] || fail "localhost project changed other containers"

# Use a separate project to exercise actual DNS, veth traffic, in-place
# restarts and automatic network removal through the Compose plugin.
cp "$repo/examples/docker-bridge.yaml" bridge.yaml
bridge_files=(-f "$work/bridge.yaml")
if [[ ${BOLT_TEST_USERMAP:-} == 1 ]]; then
    cat >mapped.yaml <<'YAML'
services:
  web:
    user: "1001:1002"
  reader:
    user: "1003:1004"
YAML
    bridge_files+=(-f "$work/mapped.yaml")
fi
bridge_project() {
    client compose "${bridge_files[@]}" -p bolt-bridge "$@"
}
bridge_project up -d --pull never --no-build --wait --wait-timeout 10
web_id=$(bridge_project ps --quiet web)
[[ -n $web_id ]] || fail "the bridge web service is missing"
bridge_fetch() {
    local host=$1 attempt response
    for ((attempt=0; attempt<20; attempt++)); do
        if response=$(bridge_project exec -T reader wget -T 2 -qO- "http://$host:8080" </dev/null) &&
            [[ $response == "hello Bolt" ]]; then
            return
        fi
        sleep 0.1
    done
    fail "could not reach the web service through $host"
}
bridge_fetch web
bridge_fetch server
check_web bridge_project
if [[ ${BOLT_TEST_USERMAP:-} == 1 ]]; then
    [[ $(bridge_project exec -T web id -u </dev/null) == 1001 ]] || fail "wrong web UID"
    [[ $(bridge_project exec -T reader id -g </dev/null) == 1004 ]] || fail "wrong reader GID"
fi
bridge_project exec -T web sh -ec 'echo retained >/tmp/marker' </dev/null
bridge_project restart -t 1 web
bridge_fetch server
check_web bridge_project
[[ $(bridge_project ps --quiet web) == "$web_id" ]] || fail "restart changed container ID"
[[ $(bridge_project exec -T web cat /tmp/marker </dev/null) == retained ]] ||
    fail "restart lost a writable file"
if [[ ${BOLT_TEST_USERMAP:-} == 1 ]]; then
    [[ $(bridge_project exec -T web stat -c %u:%g /tmp/marker </dev/null) == 1001:1002 ]] ||
        fail "restart lost mapped ownership"
fi
bridge_project down -t 1
[[ -z $(client network ls -q --filter name=bolt-bridge_default) ]] ||
    fail "Compose down left the project bridge behind"
[[ $(inventory) == "$before" ]] || fail "bridge project changed other containers"
