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
    "$bolt" engine stop || :
    rm -rf -- "$work"
}
trap cleanup EXIT
mkdir -m 700 "$DOCKER_CONFIG"
"$bolt" engine start
python3 - <<'PY'
import concurrent.futures, hashlib, os, socket, subprocess, time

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
remove("udp")
PY
echo 'Published ports passed TCP, UDP, IPv6, range, conflict, load and reuse checks.'
