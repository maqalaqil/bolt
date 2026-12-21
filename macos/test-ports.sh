#!/usr/bin/env bash
# Publish container ports on the Mac and use them from here. Uses ports from
# 27900, its own data folder and its own Docker configuration.
set -euo pipefail
app=${1:?"Pass an absolute path to a built Bolt.app"}
work=$(mktemp -d /tmp/bolt-ports.XXXXXX)
export BOLT_ENGINE_DIR="$work/engine" DOCKER_CONFIG="$work/config"
export DOCKER_HOST="unix://$BOLT_ENGINE_DIR/docker.sock"
unset DOCKER_CONTEXT
bolt="$app/Contents/Resources/bin/bolt"
cleanup() {
    "$bolt" engine stop || return 1
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir -m 700 "$DOCKER_CONFIG"
"$bolt" engine start
python3 - "$bolt" <<'PY'
import concurrent.futures, hashlib, json, os, socket, subprocess, sys, threading, time
from pathlib import Path

ECHO = ["alpine:demo", "nc", "-lk", "-p", "80", "-e", "cat"]

def docker(*args, ok=True):
    done = subprocess.run(["docker", *args], capture_output=True, text=True, timeout=60)
    if ok and done.returncode:
        raise SystemExit(f"docker {' '.join(args)}: {done.stderr}")
    return done.stdout.strip() if ok else done

def serve(name, *options, command=ECHO):
    docker("run", "-d", "--name", name, "--pull", "never", *options, *command)

def remove(*names):
    docker("rm", "-f", *names)

def ask(address, data=b"hello", seconds=5):
    """Send everything, close that direction, then read to the end."""
    until = time.monotonic() + seconds
    while True:
        try:
            with socket.create_connection(address, timeout=20) as client:
                with concurrent.futures.ThreadPoolExecutor(1) as pool:
                    def send():
                        client.sendall(data)
                        client.shutdown(socket.SHUT_WR)
                    sent = pool.submit(send)
                    reply = b"".join(iter(lambda: client.recv(1 << 16), b""))
                    sent.result()
            if reply == data:
                return
            error = f"{len(reply)} of {len(data)} bytes"
        except OSError as problem:
            error = problem
        # The program in the container may not listen yet.
        if time.monotonic() > until:
            raise SystemExit(f"{address}: {error}")
        time.sleep(0.05)

def refused(address):
    try:
        socket.create_connection(address, timeout=2).close()
    except ConnectionRefusedError:
        return True
    return False

serve("one", "-p", "127.0.0.1:27900:80")
ask(("127.0.0.1", 27900))
assert docker("port", "one") == "80/tcp -> 127.0.0.1:27900", docker("port", "one")
data = os.urandom(32 << 20)
ask(("127.0.0.1", 27900), data)
with concurrent.futures.ThreadPoolExecutor(64) as pool:
    list(pool.map(lambda n: ask(("127.0.0.1", 27900), hashlib.sha256(bytes([n])).digest() * 1000), range(200)))

# A taken port names itself, and a range continues with the next one.
taken = docker("run", "--rm", "--pull", "never", "-p", "127.0.0.1:27900:80", *ECHO, ok=False)
assert taken.returncode == 125 and "27900" in taken.stderr, taken.stderr
serve("range", "-p", "127.0.0.1:27900-27902:80")
assert docker("port", "range", "80") == "127.0.0.1:27901", docker("port", "range", "80")
ask(("127.0.0.1", 27901))

# Removing a container frees its port before the command returns.
for _ in range(10):
    remove("one")
    assert refused(("127.0.0.1", 27900))
    serve("one", "-p", "127.0.0.1:27900:80")
ask(("127.0.0.1", 27900))
remove("one", "range")

# The registry client runs in the guest. Simulate a local /v2/ endpoint:
# decline TLS and accept only the expected HTTP Host, including its port.
registry = r"""
first=$(dd bs=1 count=1 2>/dev/null)
[ "$first" = G ] || exit 0
while read -r line; do
    case "$line" in
        "Host: registry.dev.localhost:27913"*) host=yes ;;
        "$(printf '\r')") break ;;
    esac
done
[ "$host" = yes ] || exit 1
printf 'HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n'
"""
serve("registry", "-p", "127.0.0.1:27913:80",
      command=["alpine:demo", "nc", "-lk", "-p", "80", "-e", "sh", "-c", registry])
short_id = docker("ps", "-q", "--filter", "name=registry")
assert len(short_id) == 12
docker("login", "-u", "fixture", "-p", "fixture", "registry.dev.localhost:27913")
remove(short_id)
assert refused(("127.0.0.1", 27913))

# Without an address, both families answer. macOS chooses a free port.
serve("any", "-p", "80")
port = int(docker("port", "any", "80").splitlines()[0].rsplit(":", 1)[1])
ask(("127.0.0.1", port))
ask(("::1", port))
remove("any")
serve("six", "-p", "[::1]:27903:80")
ask(("::1", 27903))
assert refused(("127.0.0.1", 27903))
remove("six")

# Two UDP clients keep their own conversations.
loop = ["alpine:demo", "sh", "-c", "for p in 53 54; do (while :; do nc -u -l -p $p -w 1 -e cat; done) & done; wait"]
serve("udp", "-p", "127.0.0.1:27904:53/udp", "-p", "127.0.0.1:27905:54/udp", command=loop)
for port in (27904, 27905):
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as client:
        client.settimeout(0.5)
        client.connect(("127.0.0.1", port))
        for attempt in range(40):
            message = b"%d %d" % (port, attempt)
            try:
                client.send(message)
                if client.recv(2048) == message:
                    break
            except (ConnectionRefusedError, TimeoutError):
                time.sleep(0.1)
        else:
            raise SystemExit(f"no UDP reply on {port}")
# Keep a UDP client sending while both listeners are withdrawn.
active = threading.Event()
done = threading.Event()
def send_packets():
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sender:
        while not done.is_set():
            for _ in range(128):
                sender.sendto(b"active", ("127.0.0.1", 27904))
            active.set()
            done.wait(0.002)

with concurrent.futures.ThreadPoolExecutor(1) as pool:
    traffic = pool.submit(send_packets)
    try:
        assert active.wait(5)
        remove("udp")
        for port in (27904, 27905):
            with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as listener:
                listener.bind(("127.0.0.1", port))
    finally:
        done.set()
        traffic.result()

def rebind(port):
    with socket.socket() as listener:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.bind(("127.0.0.1", port))
        listener.listen()

# A controller like Floci publishes two ranges and a service port. Removing
# it with an open client must allow immediate reuse of the entire set.
options = ["--restart", "unless-stopped", "--network", "lab",
           "-p", "127.0.0.1:27920-27924:7001-7005",
           "-p", "127.0.0.1:27925-27929:6390-6394", "-p", "127.0.0.1:27930:80"]
docker("network", "create", "lab")
# A late conflict must unwind all the earlier port claims, even if the
# controller never starts.
with socket.socket() as occupied:
    occupied.bind(("127.0.0.1", 27929))
    occupied.listen()
    denied = docker("run", "-d", "--name", "partial", "--pull", "never",
                    *options, *ECHO, ok=False)
    assert denied.returncode == 125 and "27929" in denied.stderr, denied.stderr
    docker("rm", "-f", "partial", ok=False)
    for port in range(27920, 27929):
        rebind(port)
docker("create", "--name", "controller", "--pull", "never", *options, *ECHO)
remove("controller")
for port in range(27920, 27931):
    rebind(port)
serve("controller", *options)
ask(("127.0.0.1", 27930))
with socket.create_connection(("127.0.0.1", 27930), timeout=5):
    remove("controller")
    for port in range(27920, 27931):
        rebind(port)
serve("controller", *options)
docker("stop", "-t", "1", "controller")
remove("controller")
docker("network", "rm", "lab")
for port in range(27920, 27931):
    rebind(port)

# Drop one stop request in this test's private store. Restore the real
# control socket before the client sees EOF, so status still finds the VM.
engine = [sys.argv[1], "engine"]
def vm_pid():
    status = json.loads(subprocess.check_output([*engine, "status", "--json"], timeout=10))
    assert status["dockerHost"].startswith("unix://")
    assert os.path.samefile(status["dockerHost"][7:], os.environ["DOCKER_HOST"][7:])
    return status["pid"]

serve("held", "-p", "127.0.0.1:27930:80")
ask(("127.0.0.1", 27930))
before = vm_pid()
control = Path(os.environ["BOLT_ENGINE_DIR"]) / "engine.sock"
saved = control.with_name("saved.sock")
control.rename(saved)
try:
    # Never describe an unreachable VM as stopped or start over its log.
    for command in (["status", "--json"], ["start"]):
        result = subprocess.run([*engine, *command], capture_output=True, timeout=10)
        assert result.returncode != 0 and b"did not answer" in result.stderr, result
    # If the control socket stays unavailable, the held VM lock must
    # prevent a successful stop, without killing the user's workloads.
    stopped = subprocess.run([*engine, "stop"], capture_output=True, timeout=30)
    assert stopped.returncode != 0 and b"did not confirm shutdown" in stopped.stderr
    ask(("127.0.0.1", 27930))
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as interceptor:
        interceptor.bind(str(control))
        interceptor.listen()
        interceptor.settimeout(10)
        restart = subprocess.Popen([*engine, "restart"])
        with interceptor.accept()[0] as request:
            request.settimeout(5)
            with request.makefile("rb") as stream:
                assert stream.read(16) == b"stop"
            saved.replace(control)
finally:
    if saved.exists():
        saved.replace(control)
assert restart.wait(timeout=60) == 0
assert vm_pid() != before, "restart reused the old VM after losing stop"
rebind(27930)
remove("held")
PY
echo 'Published ports passed TCP, UDP, IPv6, range, conflict, load, reuse and restart checks.'
