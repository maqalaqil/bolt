"""How long after DELETE is the disk space of a large layer back, while four
clients start and remove kept containers? space.py BINARY ROUNDS MIB"""
import http.client, json, os, socket, statistics, subprocess, sys, tempfile, threading, time

binary, rounds, mib = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
home = tempfile.mkdtemp(prefix="space-", dir=os.environ.get("WHERE"))
env = {**os.environ, "BOLT_HOME": home + "/store"}
subprocess.run([binary, "import", "demo", os.environ["LAYER"]], env=env, check=True, stdout=subprocess.DEVNULL)
server = subprocess.Popen([binary, "serve", "--socket", home + "/s"], env=env, stdin=subprocess.DEVNULL)
while not os.path.exists(home + "/s"):
    time.sleep(0.01)


class Client(http.client.HTTPConnection):
    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.connect(home + "/s")

    def call(self, method, url, body=None):
        self.request(method, url, json.dumps(body) if body else None, {"Content-Type": "application/json"} if body else {})
        reply = self.getresponse()
        data = reply.read()
        assert reply.status < 300, (reply.status, data)
        return json.loads(data) if data else None

    def run(self, command):
        name = self.call("POST", "/v1.44/containers/create", {"Image": "demo", "Cmd": command, "HostConfig": {"NetworkMode": "none"}})["Id"]
        self.call("POST", f"/v1.44/containers/{name}/start")
        assert self.call("POST", f"/v1.44/containers/{name}/wait")["StatusCode"] == 0
        return name


stop, jobs, failed = threading.Event(), [0] * 4, []


def load(index):
    try:
        client = Client("x")
        while not stop.is_set():
            client.call("DELETE", "/v1.44/containers/" + client.run(["/bin/true"]))
            jobs[index] += 1
    except Exception as error:
        failed.append(repr(error))


def used():
    info = os.statvfs(home)
    return (info.f_blocks - info.f_bfree) * info.f_frsize / 2**20


client = Client("x")
start_used, peak = used(), [0.0]


def watch():
    # The highest use over the start, sampled while everything runs.
    while not done.is_set():
        peak[0] = max(peak[0], used() - start_used)
        time.sleep(0.002)


done = threading.Event()
watcher = threading.Thread(target=watch)
watcher.start()
for busy in (False, True):
    stop.clear()
    jobs[:] = [0] * 4
    began, threads = time.monotonic(), []
    if busy:
        threads = [threading.Thread(target=load, args=(i,)) for i in range(4)]
        [t.start() for t in threads]
        time.sleep(2)
    times, calls = [], []
    for _ in range(rounds if not busy else int(os.environ.get("BUSY_ROUNDS", rounds))):
        before = used()
        name = client.run(["/bin/dd", "if=/dev/zero", "of=/big", "bs=1M", f"count={mib}"])
        full = used()
        assert full - before > mib * 0.8, (before, full)
        start = time.monotonic()
        client.call("DELETE", f"/v1.44/containers/{name}")
        calls.append((time.monotonic() - start) * 1e3)
        while used() > full - mib * 0.95:
            assert time.monotonic() - start < 60, "the space is still not back"
            time.sleep(0.005)
        times.append((time.monotonic() - start) * 1e3)
    stop.set()
    [t.join() for t in threads]
    assert not failed, failed
    assert not busy or sum(jobs) > 0, "the load ran no jobs"
    print(f"load {busy}: {mib} MiB back after p50 {statistics.median(times):.0f} / max {max(times):.0f} ms, DELETE answered in p50 {statistics.median(calls):.1f} / max {max(calls):.1f} ms, n={rounds}, {sum(jobs) / (time.monotonic() - began):.0f} other jobs/s", flush=True)
done.set()
watcher.join()
print(f"disk use above the start: max {peak[0]:.0f} MiB", flush=True)
assert peak[0] < 2048 + 64, "the disk grew by more than 2 GiB"
assert all(len(failed) == 0 for _ in [0])
server.terminate()
server.wait()
subprocess.run(["rm", "-rf", home])
print("ALL OK")
