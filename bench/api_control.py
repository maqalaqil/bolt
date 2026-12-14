#!/usr/bin/env python3
"""Measure Bolt, Docker and Kiri APIs with no CLI startup per sample.

Uses one HTTP/1.1 client per engine over a local Unix socket (keep-alive when
available). A sample includes create, start, wait for exit code zero, explicit
remove, local HTTP/JSON handling and any reconnects. No attach, output streaming,
image pulls, external networking or pre-created containers. Version and image
checks, request serialization, warmups and report writing are outside the timer.
Each engine gets the same command in a round. The first engine rotates.
Pass "none" as any socket to explicitly omit that engine.
"""

import argparse
import http.client
import json
import math
import os
import platform
import re
import socket
import statistics
import sys
import time
from pathlib import Path

if __package__:
    from .compare import WORKLOADS
else:
    from compare import WORKLOADS

API = "/v1.44"
IMAGE = "bolt-local:bench"


class Engine(http.client.HTTPConnection):
    def __init__(self, path):
        super().__init__("localhost", timeout=60)
        self.path = path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self.sock.settimeout(self.timeout)
        self.sock.connect(self.path)

    def call(self, method, route, expected, body=None):
        headers = {"Content-Type": "application/json"} if body else {}
        self.request(method, route, body, headers)
        response = self.getresponse()
        raw = response.read()
        if response.status != expected:
            raise RuntimeError(f"{method} {route}: HTTP {response.status}, {raw[:400]!r}")
        return json.loads(raw) if raw.strip() else None

    def check(self, name):
        version = self.call("GET", "/version", 200)
        label = (version.get("Platform") or {}).get("Name", "")
        if version.get("BoltVersion") or label == "Bolt":
            actual = "bolt"
        elif version.get("KiriVersion") or label == "Kiri":
            actual = "kiri"
        elif "Docker" in label:
            actual = "docker"
        else:
            actual = "unknown"
        if actual != name:
            raise RuntimeError(f"expected {name} at {self.path}, got {actual} ({label})")
        image = self.call("GET", f"{API}/images/{IMAGE}/json", 200)
        if not image["RootFS"]["Layers"]:
            raise RuntimeError("image has no layers")
        return {
            "socket": self.path,
            "version": version.get("BoltVersion") or version.get("KiriVersion") or version["Version"],
            "api_version": version["ApiVersion"],
            "image_id": image["Id"],
            "diff_ids": image["RootFS"]["Layers"],
            "raw_ms": [],
        }

    def sample_ms(self, body):
        start = time.perf_counter_ns()
        cid = self.call("POST", API + "/containers/create", 201, body)["Id"]
        if not re.fullmatch(r"[a-f0-9]{12,64}", cid):
            raise RuntimeError(f"unexpected container id {cid!r}")
        path = f"{API}/containers/{cid}"
        try:
            self.call("POST", path + "/start", 204)
            result = self.call("POST", path + "/wait?condition=not-running", 200)
            if result.get("StatusCode") != 0 or result.get("Error"):
                raise RuntimeError(f"container {cid} failed: {result!r}")
            self.call("DELETE", path, 204)
        except BaseException:
            self.close()
            try:
                self.call("DELETE", path + "?force=1", 204)
            except Exception as exc:
                print(f"cleanup failed for {cid}: {exc}", file=sys.stderr)
            raise
        return (time.perf_counter_ns() - start) / 1_000_000


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bolt", default="/run/bolt.sock")
    parser.add_argument("--docker", default="/run/docker.sock")
    parser.add_argument("--kiri", default="/run/kiri/docker.sock")
    parser.add_argument("--workload", choices=WORKLOADS, default="true")
    parser.add_argument("--runs", type=int, default=20)
    parser.add_argument("--warmups", type=int, default=3)
    parser.add_argument("--output", type=Path, default=Path("api.json"))
    args = parser.parse_args(argv)
    if args.runs < 1 or args.warmups < 0:
        parser.error("need runs >= 1 and warmups >= 0")
    sockets = {"bolt": args.bolt, "docker": args.docker, "kiri": args.kiri}
    clients = {k: Engine(v) for k, v in sockets.items() if v != "none"}
    if not clients:
        parser.error("at least one socket is required")
    names = list(clients)
    engines = {k: {"status": "omitted" if v == "none" else "pending"}
               for k, v in sockets.items()}
    job = {"Image": IMAGE, "Cmd": WORKLOADS[args.workload], "HostConfig": {"NetworkMode": "none"}}
    report = {
        "utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "host": {"kernel": platform.release(), "arch": platform.machine(),
                 "cpus": os.cpu_count(), "python": platform.python_version()},
        "method": "create/start/wait/remove, HTTP over AF_UNIX, no attach, nearest-rank p95",
        "job": job, "api": API, "runs": args.runs, "warmups": args.warmups,
        "workload": args.workload,
        "order": "rotate left by one per round, starting with listed names at round 0",
        "names": names, "engines": engines, "iterations": [], "complete": False,
    }
    nonce = os.urandom(6).hex()
    try:
        for name, client in clients.items():
            engines[name].update(client.check(name))
        if len({tuple(engines[k]["diff_ids"]) for k in clients}) != 1:
            raise RuntimeError("refusing to compare different root filesystems")
        for index in range(-args.warmups, args.runs):
            first = index % len(names)
            token = f"{nonce}-{index:08d}" if args.workload == "shell" else None
            command = job["Cmd"] + ([token] if token else [])
            body = json.dumps(dict(job, Cmd=command)).encode()
            for name in names[first:] + names[:first]:
                ms = clients[name].sample_ms(body)
                if index >= 0:
                    engines[name]["raw_ms"].append(ms)
                    report["iterations"].append({"round": index, "engine": name,
                                                 "elapsed_ms": ms, "token": token})
        for name in clients:
            data = engines[name]
            xs = data["raw_ms"]
            data.update(status="ok", median_ms=statistics.median(xs),
                        p95_ms=sorted(xs)[math.ceil(len(xs)*0.95)-1])
            print(f"{name}: n={len(xs)} median={data['median_ms']:.3f} ms "
                  f"p95={data['p95_ms']:.3f} ms")
        report["complete"] = True
    except Exception as exc:
        report["error"] = str(exc)
        raise
    finally:
        for client in clients.values():
            client.close()
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")


if __name__ == "__main__":
    main()
