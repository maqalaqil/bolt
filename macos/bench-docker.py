#!/usr/bin/env python3
"""Compare container starts of several Docker API sockets on this Mac.

Usage: bench-docker.py ROUNDS NAME=SOCKET=IMAGE...
Each round runs one short container per socket, in alternating order, and keeps
every sample. Containers get a unique name and are removed. Nothing else on the
other engine is read or changed. The image must already exist there.
"""
import http.client
import json
import math
import os
import socket
import statistics
import sys
import time
import uuid


class Client(http.client.HTTPConnection):
    def __init__(self, path):
        super().__init__("localhost", timeout=60)
        self.path = path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(60)
        self.sock.connect(self.path)

    def call(self, method, url, body=None):
        data = None if body is None else json.dumps(body)
        self.request(method, "/v1.44" + url, data, {"Content-Type": "application/json"})
        reply = self.getresponse()
        text = reply.read()
        if reply.status >= 300:
            raise SystemExit(f"{method} {url}: {reply.status} {text[:300]!r}")
        return json.loads(text) if text.strip() else None


def run(client, image):
    """Milliseconds for the start call and for the whole life of a container."""
    name = f"bolt-bench-{uuid.uuid4().hex[:12]}"
    begin = time.perf_counter()
    client.call("POST", f"/containers/create?name={name}", {
        "Image": image, "Entrypoint": ["/bin/true"], "Cmd": [], "HostConfig": {"NetworkMode": "none"}})
    created = time.perf_counter()
    try:
        client.call("POST", f"/containers/{name}/start")
        started = time.perf_counter()
        code = client.call("POST", f"/containers/{name}/wait")["StatusCode"]
        if code:
            raise SystemExit(f"the container exited with {code}")
    finally:
        client.call("DELETE", f"/containers/{name}?force=1")
    return {"start": 1000 * (started - created), "create to removed": 1000 * (time.perf_counter() - begin)}


def percentile(values, share):
    return sorted(values)[math.ceil(share * len(values)) - 1]


def main():
    rounds, targets = int(sys.argv[1]), [item.split("=", 2) for item in sys.argv[2:]]
    clients = {name: (Client(path), image) for name, path, image in targets}
    samples = {name: [] for name in clients}
    for client, image in clients.values():
        run(client, image)  # Connect and load the image once before counting.
    for number in range(rounds):
        order = list(clients)
        for name in order if number % 2 == 0 else order[::-1]:
            samples[name].append(run(*clients[name]))
    for name, rows in samples.items():
        for what in rows[0]:
            values = [row[what] for row in rows]
            print(f"{name:<10} {what:<18} median {statistics.median(values):7.2f}  p95 {percentile(values, .95):7.2f}  "
                  f"p99 {percentile(values, .99):7.2f}  max {max(values):7.2f} ms  n={len(values)}")
    if "BENCH_JSON" in os.environ:
        with open(os.environ["BENCH_JSON"], "w") as file:
            json.dump(samples, file)


main()
