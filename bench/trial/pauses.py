"""Throwaway measurement: pauses of kept and auto-removed containers.

pauses.py OUT ROUNDS JOBS PEER_JOBS NAME=BINARY|NAME=@SOCKET...
Each round runs one block per engine with 4 clients (create, start, wait,
remove), and the order rotates. A block starts only after the helpers of the
last one have finished, so that nobody pays for the work of another engine.
"""
import glob, http.client, json, math, multiprocessing as mp, os, random, socket, statistics as st, subprocess, sys, tempfile, threading, time

AUTO = os.environ.get("AUTO") == "1"
FORCE = os.environ.get("FORCE") == "1"
TRACE = os.environ.get("TRACE") == "1"
OUT, ROUNDS, JOBS, PEER = sys.argv[1], *map(int, sys.argv[2:5])
LAYER = os.environ["LAYER"]
BODY = json.dumps({"Image": "pausedemo:latest", "Cmd": ["/bin/sleep", "1000"] if FORCE else ["/bin/true"], "HostConfig": {"NetworkMode": "none", "AutoRemove": AUTO}})


class Client(http.client.HTTPConnection):
    def __init__(self, path):
        super().__init__("x")
        self.path = path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.connect(self.path)

    def call(self, method, url, body=None):
        self.request(method, url, body, {"Content-Type": "application/json"} if body else {})
        reply = self.getresponse()
        data = reply.read()
        assert reply.status < 300 or (AUTO and reply.status == 404 and url.endswith("/wait")), (reply.status, data)
        return data


def work(path, jobs, out):
    client = Client(path)
    for _ in range(jobs):
        start = time.monotonic()
        name = json.loads(client.call("POST", "/v1.44/containers/create", BODY))["Id"]
        marks = [time.monotonic()]
        client.call("POST", f"/v1.44/containers/{name}/start")
        marks.append(time.monotonic())
        if not FORCE:
            client.call("POST", f"/v1.44/containers/{name}/wait")
        marks.append(time.monotonic())
        if not AUTO:
            client.call("DELETE", f"/v1.44/containers/{name}" + ("?force=1" if FORCE else ""))
        end = time.monotonic()
        out.append((start, (end - start) * 1e3, [round((b - a) * 1e3, 1) for a, b in zip([start] + marks, marks + [end])]))


def watch(stop, queue):
    """Another process sees the pauses of the whole machine."""
    gaps, last = [], time.monotonic()
    while not stop.is_set():
        time.sleep(0.001)
        now = time.monotonic()
        if now - last > 0.01:
            gaps.append((last, (now - last) * 1e3))
        last = now
    queue.put(gaps)


def pct(values, p):
    values = sorted(values)
    return values[max(0, math.ceil(len(values) * p) - 1)]


def commits():
    return sum(int(open(p).read().split()[0]) for p in glob.glob("/proc/fs/jbd2/*/info"))


def helpers(pid):
    for child in open(f"/proc/{pid}/task/{pid}/children").read().split():
        try:
            if b"__reclaim" in open(f"/proc/{child}/cmdline", "rb").read():
                return True
        except OSError:
            pass
    return False


engines = []
for arg in sys.argv[5:]:
    name, target = arg.split("=")
    if target[0] == "@":
        subprocess.run(["docker", "-H", "unix://" + target[1:], "import", LAYER, "pausedemo:latest"], check=True, stdout=subprocess.DEVNULL)
        engines.append(dict(name=name, path=target[1:], jobs=PEER, process=None, blocks=[], commits=0, time=0))
        continue
    home = tempfile.mkdtemp(prefix="pause-", dir=os.environ.get("WHERE"))
    env = {**os.environ, "BOLT_HOME": home + "/store"}
    subprocess.run([target, "import", "pausedemo:latest", LAYER], env=env, check=True, stdout=subprocess.DEVNULL)
    process = subprocess.Popen([target, "serve", "--socket", home + "/s"], env=env, stdin=subprocess.DEVNULL, stderr=open(home + "/log", "w"))
    while not os.path.exists(home + "/s"):
        time.sleep(0.01)
    sampler = None
    if TRACE:
        log = open(f"{OUT}.{name}.blocked", "w")
        sampler = subprocess.Popen(["sudo", "-n", "python3", os.path.join(os.path.dirname(__file__), "sampler.py"), str(process.pid)], stdout=log)
    engines.append(dict(name=name, path=home + "/s", home=home, jobs=JOBS, process=process, blocks=[], commits=0, time=0, sampler=sampler))

stop, queue = mp.Event(), mp.Queue()
watcher = mp.Process(target=watch, args=(stop, queue))
watcher.start()
for turn in range(ROUNDS + 1):  # The first round only warms up.
    order = engines[turn % len(engines):] + engines[: turn % len(engines)]
    if turn // len(engines) % 2:
        order.reverse()
    for engine in order:
        out, before, began = [], commits(), time.monotonic()
        threads = [threading.Thread(target=work, args=(engine["path"], engine["jobs"] // 4, out)) for _ in range(4)]
        [t.start() for t in threads]
        [t.join() for t in threads]
        spent = time.monotonic() - began
        assert len(out) == engine["jobs"] // 4 * 4, "a client failed"
        time.sleep(0.1)
        limit = time.monotonic() + 10
        while engine["process"] and helpers(engine["process"].pid) and time.monotonic() < limit:
            time.sleep(0.01)
        if turn:
            engine["blocks"].append(out)
            engine["commits"] += commits() - before
            engine["time"] += spent
stop.set()
gaps = queue.get()
watcher.join()

print(f"cpus {os.cpu_count()}, kernel {os.uname().release}, {ROUNDS} rounds, pauses of the machine over 10 ms: {len(gaps)}, longest {max([g for _, g in gaps], default=0):.0f} ms")
print("engine | jobs | p50 | p95 | p99 | p99.9 | max | per 1000 jobs over 20 / 50 / 100 ms | jobs/s | commits/s")
for engine in engines:
    v = [ms for block in engine["blocks"] for _, ms, _ in block]
    over = [1000 * sum(x > limit for x in v) / len(v) for limit in (20, 50, 100)]
    print(f"{engine['name']} | {len(v)} | {pct(v, .5):.3f} | {pct(v, .95):.2f} | {pct(v, .99):.2f} | {pct(v, .999):.2f} | {max(v):.0f} | {over[0]:.2f} / {over[1]:.2f} / {over[2]:.2f} | {len(v) / engine['time']:.0f} | {engine['commits'] / engine['time']:.1f}")


def paired(a, b, p):
    """Median difference per round, with a 95 % bootstrap interval."""
    rows = [pct([ms for _, ms, _ in x], p) - st.fmean(pct([ms for _, ms, _ in y["blocks"][i]], p) for y in b) for i, x in enumerate(a["blocks"])]
    draws = sorted(st.median(random.choices(rows, k=len(rows))) for _ in range(2000))
    return f"{st.median(rows):+.3f} ms [{draws[50]:+.3f}, {draws[1949]:+.3f}]"


random.seed(1)
named = {e["name"]: e for e in engines}
if {"branch", "base", "copy"} <= named.keys():
    controls = [named["base"], named["copy"]]
    for label, p in (("median", 0.5), ("p99", 0.99)):
        print(f"paired {label}: branch - controls {paired(named['branch'], controls, p)}; copy - base {paired(named['copy'], controls[:1], p)}")

print("\nLongest jobs, with the milliseconds of create, start, wait, remove:")
for engine in engines:
    if not engine["process"]:
        continue
    blocked = []
    if engine["sampler"]:
        engine["process"].terminate()
        engine["process"].wait()
        engine["sampler"].wait()
        blocked = [json.loads(line) for line in open(f"{OUT}.{engine['name']}.blocked")]
    jobs = sorted((job for block in engine["blocks"] for job in block), key=lambda job: -job[1])
    shown = []
    for start, ms, parts in jobs:
        # The four clients usually stop together.
        if any(start < s + m / 1e3 and s < start + ms / 1e3 for s, m in shown):
            continue
        shown.append((start, ms))
        machine = max([g for t, g in gaps if t < start + ms / 1e3 and start < t + g / 1e3], default=0)
        print(f"{engine['name']}: {ms:.0f} ms {parts}, another process stood still for {machine:.0f} ms meanwhile")
        near = sorted((b for b in blocked if b["at"] < start + ms / 1e3 and start < b["at"] + b["ms"] / 1e3), key=lambda b: -b["ms"])
        for b in near[:7]:
            print(f"    {b['ms']:.0f} ms {b['who']} | {b['stack'][:420]}")
        if len(shown) == (8 if TRACE else 5):
            break
for engine in engines:
    if engine["process"]:
        engine["process"].terminate()
        engine["process"].wait()
        subprocess.run(["rm", "-rf", engine["home"]])
