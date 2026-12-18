"""docker cp through the API (each running container is timed from its start to a first HEAD apart), like for like: cp.py ROUNDS NAME=BINARY|NAME=@SOCKET...
Per round and engine (order rotates): upload a 4 KiB file (PUT archive), read it
back (GET archive), stat it (HEAD archive), and copy 64 MiB in and out, into a
created container and a running one. Every sample is kept."""
import http.client, io, json, os, socket, statistics as st, subprocess, sys, tarfile, tempfile, time

LAYER = os.environ["LAYER"]
rounds, specs = int(sys.argv[1]), sys.argv[2:]


class Client(http.client.HTTPConnection):
    def __init__(self, path):
        super().__init__("x", timeout=120)
        self.path = path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.connect(self.path)

    def call(self, method, url, body=None, json_body=True):
        headers = {}
        if body is not None and json_body:
            body, headers = json.dumps(body), {"Content-Type": "application/json"}
        elif body is not None:
            headers = {"Content-Type": "application/x-tar"}
        self.request(method, "/v1.44" + url, body, headers)
        reply = self.getresponse()
        data = reply.read()
        assert reply.status < 300, (method, url, reply.status, data[:300])
        return data


def tar(name, size):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w") as archive:
        info = tarfile.TarInfo(name)
        info.size = size
        archive.addfile(info, io.BytesIO(b"x" * size))
    return buffer.getvalue()


SMALL, BIG = tar("small", 4096), tar("big", 64 << 20)
servers, engines = [], {}
for spec in specs:
    name, target = spec.split("=", 1)
    if target[0] == "@":
        subprocess.run(["docker", "-H", "unix://" + target[1:], "import", LAYER, "cpdemo:latest"], check=True, stdout=subprocess.DEVNULL)
        engines[name] = target[1:]
        continue
    home = tempfile.mkdtemp(prefix="cp-")
    env = {**os.environ, "BOLT_HOME": home + "/store"}
    subprocess.run([target, "import", "cpdemo:latest", LAYER], env=env, check=True, stdout=subprocess.DEVNULL)
    servers.append(subprocess.Popen([target, "serve", "--socket", home + "/s"], env=env, stdin=subprocess.DEVNULL))
    while not os.path.exists(home + "/s"):
        time.sleep(0.01)
    engines[name] = home + "/s"

samples = {name: {} for name in engines}
names = list(engines)
for r in range(rounds):
    order = names[r % len(names):] + names[:r % len(names)]
    for name in order:
        c = Client(engines[name])
        for state in ("created", "running"):
            cmd = ["/bin/sleep", "1000"]
            cid = json.loads(c.call("POST", "/containers/create", {"Image": "cpdemo:latest", "Cmd": cmd, "HostConfig": {"NetworkMode": "none"}}))["Id"]
            if state == "running":
                # Bolt's start returns before the program runs; Docker's after.
                # Count the start up to the first answered copy request, apart.
                start = time.perf_counter()
                c.call("POST", f"/containers/{cid}/start")
                c.call("HEAD", f"/containers/{cid}/archive?path=/", None, json_body=False)
                samples[name].setdefault("running start+head", []).append((time.perf_counter() - start) * 1e3)
            for op, method, url, body in [
                ("put 4K", "PUT", f"/containers/{cid}/archive?path=/tmp", SMALL),
                ("get 4K", "GET", f"/containers/{cid}/archive?path=/tmp/small", None),
                ("head", "HEAD", f"/containers/{cid}/archive?path=/tmp/small", None),
                ("put 64M", "PUT", f"/containers/{cid}/archive?path=/tmp", BIG),
                ("get 64M", "GET", f"/containers/{cid}/archive?path=/tmp/big", None),
            ]:
                start = time.perf_counter()
                c.call(method, url, body, json_body=False)
                samples[name].setdefault(f"{state} {op}", []).append((time.perf_counter() - start) * 1e3)
            c.call("DELETE", f"/containers/{cid}?force=true")
        c.close()

def pct(values, p):
    values = sorted(values)
    return values[min(len(values) - 1, int(round(p / 100 * (len(values) - 1))))]

print("| operation | engine | n | median ms | p95 | p99 | max |")
print("|---|---|---|---|---|---|---|")
for op in samples[names[0]]:
    for name in names:
        v = samples[name][op]
        print(f"| {op} | {name} | {len(v)} | {st.median(v):.2f} | {pct(v, 95):.2f} | {pct(v, 99):.2f} | {max(v):.2f} |", flush=True)
for s in servers:
    s.terminate()
    s.wait()
print("ALL OK")
