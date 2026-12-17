"""Throwaway measurement: local names of Bolt and Kiri.

names.py ROUNDS REQUESTS STARTS NAME=BINARY[+net] ... NAME=@SOCKET
Each round runs one block per engine, and the order rotates. All engines serve
the same nginx image and page, published on 127.0.0.1. Every sample is kept.
direct  GET on a new connection to the published port, no router
http    GET on a new connection through the name
https   the same with a new TLS connection, session not resumed
kept    GET on an HTTPS connection that is already open
first   create, start and the first page of a new container through its name
after   the part of "first" after the start request was answered
"""
import http.client, json, math, os, random, shutil, socket, ssl, statistics as st, subprocess, sys, tempfile, time

ROUNDS, REQUESTS, STARTS = map(int, sys.argv[1:4])
CELLS = ("direct", "http", "https", "kept", "first", "after")
IMAGE, ARCHIVE = os.environ["IMAGE"], os.environ["ARCHIVE"]
TLS = ssl._create_unverified_context()
clock = time.perf_counter


def api(path, method, url, body=None):
    c = http.client.HTTPConnection("x", timeout=60)
    c.sock = socket.socket(socket.AF_UNIX)
    c.sock.connect(path)
    c.request(method, "/v1.44" + url, json.dumps(body) if body else None, {"Content-Type": "application/json"})
    r = c.getresponse()
    data = r.read()
    c.close()
    assert r.status < 400, (path, method, url, r.status, data[:300])
    return json.loads(data) if data.strip() else None


def dial(port, name=None):
    s = socket.create_connection(("127.0.0.1", port), 10)
    s.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    return TLS.wrap_socket(s, server_hostname=name) if name else s


def get(s, host, keep=False, text=False):
    s.sendall(f"GET / HTTP/1.1\r\nHost: {host}\r\nConnection: {'keep-alive' if keep else 'close'}\r\n\r\n".encode())
    data = b""
    while b"\r\n\r\n" not in data:
        part = s.recv(65536)
        if not part:
            raise OSError("closed")
        data += part
    head, body = data.split(b"\r\n\r\n", 1)
    status = int(head.split()[1])
    size = next((int(l.split(b":")[1]) for l in head.lower().split(b"\r\n") if l.startswith(b"content-length:")), 0)
    while len(body) < size:
        part = s.recv(65536)
        if not part:
            raise OSError("closed")
        body += part
    return status, body if text else len(body)


def timed(port, host, tls=False):
    start = clock()
    s = dial(port, host if tls else None)
    reply = get(s, host)
    spent = (clock() - start) * 1e3
    s.close()
    assert reply == PAGE, (port, host, reply)
    return spent


class Engine:
    def __init__(self, index, name, target):
        self.name, self.index, self.count, self.process = name, index, 0, []
        self.cells = {c: [] for c in CELLS}
        self.network = "bridge"
        if target[0] == "@":
            self.path, self.http, self.https, self.zone = target[1:], 80, 443, "kiri.local"
            subprocess.run(["docker", "-H", "unix://" + self.path, "load", "-i", ARCHIVE], check=True, stdout=subprocess.DEVNULL)
            return
        target, _, net = target.partition("+")
        self.home = tempfile.mkdtemp(prefix="names-")
        self.http, self.https, self.zone = 28000 + 2 * index, 28001 + 2 * index, "bolt.localhost"
        os.makedirs(self.home + "/store/run", 0o700)  # `bolt domains` asks the server at its default socket.
        self.path = self.home + "/store/run/bolt.sock"
        env = {**os.environ, "BOLT_HOME": self.home + "/store"}
        subprocess.run([target, "pull", "docker-archive:" + ARCHIVE, IMAGE], env=env, check=True, stdout=subprocess.DEVNULL)
        log = open(self.home + "/log", "w")
        self.process.append(subprocess.Popen([target, "serve", "--socket", self.path], env=env, stderr=log))
        while not os.path.exists(self.path):
            assert self.process[0].poll() is None, open(self.home + "/log").read()
            time.sleep(0.01)
        self.process.append(subprocess.Popen([target, "domains", "serve", "--http", str(self.http), "--https", str(self.https)], env=env, stdout=subprocess.DEVNULL, stderr=log))
        self.network = "bolt-loopback"
        if net:
            self.network = "names"
            api(self.path, "POST", "/networks/create", {"Name": "names", "Driver": "bridge", "Internal": True})

    def start(self):
        """Start a container. Returns its name, host port and both times."""
        self.count += 1
        name = f"n{self.index}x{self.count}"
        # Slot 0 belongs to the first (live) container, which runs for the whole measurement.
        port = 28100 + 100 * self.index + (0 if self.count == 1 else 1 + (self.count - 2) % 99)
        host = f"{name}.{self.zone}"
        begin = clock()
        api(self.path, "POST", f"/containers/create?name={name}", {
            "Image": IMAGE, "ExposedPorts": {"80/tcp": {}},
            "HostConfig": {"NetworkMode": self.network, "PortBindings": {"80/tcp": [{"HostIp": "127.0.0.1", "HostPort": str(port)}]}}})
        api(self.path, "POST", f"/containers/{name}/start")
        started = clock()
        while True:
            try:
                s = dial(self.http)
                reply = get(s, host, text=True)
                s.close()
            except OSError as e:
                reply = e
            if isinstance(reply, tuple) and reply[0] == 200:
                break
            assert clock() - begin < 20, (self.name, host, reply)
            time.sleep(0.0005)
        end = clock()
        return name, host, port, (end - begin) * 1e3, (end - started) * 1e3

    def remove(self, name):
        api(self.path, "DELETE", f"/containers/{name}?force=1")

    def block(self, keep):
        out = {c: [] for c in CELLS}
        for _ in range(STARTS):
            name, _, _, first, after = self.start()
            out["first"].append(first)
            out["after"].append(after)
            self.remove(name)
        time.sleep(0.1)
        _, host, port = self.live
        line = dial(self.https, host)
        assert get(line, host, True) == PAGE
        for _ in range(REQUESTS):
            out["direct"].append(timed(port, "localhost"))
            out["http"].append(timed(self.http, host))
            out["https"].append(timed(self.https, host, True))
            begin = clock()
            reply = get(line, host, True)
            out["kept"].append((clock() - begin) * 1e3)
            assert reply == PAGE
        line.close()
        time.sleep(0.05)
        if keep:
            for cell, values in out.items():
                self.cells[cell].append(values)


def pct(values, p):
    values = sorted(values)
    return values[max(0, math.ceil(len(values) * p) - 1)]


def paired(a, b, cell, p):
    """Median difference per round, with a 95 % bootstrap interval."""
    rows = [pct(x, p) - pct(y, p) for x, y in zip(a.cells[cell], b.cells[cell])]
    draws = sorted(st.median(random.choices(rows, k=len(rows))) for _ in range(2000))
    return f"{st.median(rows):+.3f} [{draws[50]:+.3f}, {draws[1949]:+.3f}]"


engines = []
try:
    for i, arg in enumerate(sys.argv[4:]):
        engines.append(Engine(i, *arg.split("=", 1)))
    for e in engines:
        name, host, port, _, _ = e.start()
        e.live = name, host, port
        PAGE = get(dial(port), "localhost")
        assert PAGE[0] == 200 and PAGE[1] > 100, PAGE
        check = dial(e.https, host)
        print(f"{e.name}: {e.network}, page {PAGE[1]} bytes, {check.version()}, {check.cipher()[0]}")
        print("  certificate:", ssl.DER_cert_to_PEM_cert(check.getpeercert(True)).count("\n"), "lines")
    for turn in range(ROUNDS + 1):  # The first round only warms up.
        order = engines[turn % len(engines):] + engines[:turn % len(engines)]
        if turn // len(engines) % 2:
            order.reverse()
        for e in order:
            e.block(turn > 0)
    print(f"cpus {os.cpu_count()}, kernel {os.uname().release}, {ROUNDS} rounds, client {ssl.OPENSSL_VERSION}")
    print("cell | engine | n | p50 | p95 | p99 | max ms")
    value = {}
    for cell in CELLS:
        for e in engines:
            v = [x for block in e.cells[cell] for x in block]
            value[cell, e.name] = [pct(v, p) for p in (0.5, 0.95, 0.99)]
            print(f"{cell} | {e.name} | {len(v)} | " + " | ".join(f"{x:.3f}" for x in value[cell, e.name]) + f" | {max(v):.2f}")
    random.seed(1)
    named = {e.name: e for e in engines}
    print("\nVERDICT: usable when bolt and copy agree within 5 % (p50) and 15 % (p99)")
    for cell in CELLS:
        b, c, k = (value[cell, n] for n in ("bolt", "copy", "kiri"))
        gap = [abs(x / y - 1) * 100 for x, y in zip(b, c)]
        usable = gap[0] <= 5 and gap[2] <= 15
        for who in ("bolt", "net"):
            ratio = [x / y for x, y in zip(value[cell, who], k)]
            print(f"{cell:6} {who:4} / kiri p50 {ratio[0]:.2f} p95 {ratio[1]:.2f} p99 {ratio[2]:.2f} {'WIN' if max(ratio) < 1 else 'LOSS'} | control gap p50 {gap[0]:.1f} % p99 {gap[2]:.1f} % {'usable' if usable else 'NOT USABLE'} | paired p50 {paired(named[who], named['kiri'], cell, .5)} ms")
    print("MEASURED")
finally:
    for e in engines:
        for c in api(e.path, "GET", "/containers/json?all=1"):
            if c["Names"][0].startswith(f"/n{e.index}x"):
                e.remove(c["Id"])
        for p in reversed(e.process):
            p.terminate()
            p.wait()
        if e.process:
            print(f"log of {e.name}:", open(e.home + "/log").read()[-1500:])
