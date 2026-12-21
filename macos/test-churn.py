#!/usr/bin/env python3
"""Check container and port cleanup on an isolated Bolt Linux VM on macOS.

Usage: python3 macos/test-churn.py /absolute/path/to/Bolt.app [--network bridge]
Requires Python 3 and the bundled alpine:demo image. No Docker CLI, registry
access, socket grants or changes to a running engine are needed.
"""
import argparse
import concurrent.futures
import errno
import http.client
import json
import os
from pathlib import Path
import random
import shutil
import socket
import subprocess
import tempfile
import time


class Client(http.client.HTTPConnection):
    def __init__(self, path):
        super().__init__("localhost", timeout=60)
        self.path = path

    def connect(self):
        self.sock = socket.socket(socket.AF_UNIX)
        self.sock.settimeout(self.timeout)
        self.sock.connect(str(self.path))

    def call(self, method, url, body=None):
        data = json.dumps(body) if body is not None else None
        self.request(method, "/v1.44" + url, data, {"Content-Type": "application/json"})
        reply = self.getresponse()
        text = reply.read()
        if not 200 <= reply.status < 300:
            raise RuntimeError(f"{method} {url}: {reply.status} {text[:300]!r}")
        return json.loads(text) if text.strip() else None


def bound(port):
    """Match Bolt's listener options. A successful listen proves immediate reuse."""
    with socket.socket() as listener:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        listener.bind(("127.0.0.1", port))
        listener.listen()
        return listener.getsockname()[1]


def cycle(client, port, network):
    # Reuse the same name and port to catch stale claims at either end.
    created = client.call("POST", f"/containers/create?name=churn-{port}", {
        "Image": "alpine:demo",
        "Cmd": ["sleep", "120"],
        "ExposedPorts": {"8080/tcp": {}},
        "HostConfig": {
            "NetworkMode": network,
            "PortBindings": {"8080/tcp": [{"HostIp": "127.0.0.1", "HostPort": str(port)}]},
        },
    })
    path = "/containers/" + created["Id"]
    try:
        client.call("POST", path + "/start")
        try:
            bound(port)
        except OSError as error:
            if error.errno != errno.EADDRINUSE:
                raise
        else:
            raise RuntimeError(f"Bolt never opened port {port}")
    finally:
        client.call("DELETE", path + "?force=1")
    bound(port)


def fd_count(pid):
    output = subprocess.check_output(
        ["/usr/sbin/lsof", "-nP", "-p", str(pid), "-Ff"], timeout=10, text=True
    )
    return sum(line.startswith("f") and line[1:].isdigit() for line in output.splitlines())


def exercise(path, ports, cycles, pid, network):
    def worker(port, count):
        client = Client(path)
        try:
            for _ in range(count):
                cycle(client, port, network)
        finally:
            client.close()

    started = time.monotonic()
    completed = 0
    with concurrent.futures.ThreadPoolExecutor(len(ports)) as pool:
        while completed < cycles:
            batch = min(500, cycles - completed)
            per_worker, extra = divmod(batch, len(ports))
            futures = [pool.submit(worker, port, per_worker + (i < extra))
                       for i, port in enumerate(ports)]
            for future in futures:
                future.result()
            client = Client(path)
            try:
                if client.call("GET", "/containers/json?all=1") != []:
                    raise RuntimeError("Retained containers after removal")
            finally:
                client.close()
            completed += batch
            print(f"{completed}/{cycles} cycles, {time.monotonic() - started:.1f}s, "
                  f"{fd_count(pid)} helper descriptors", flush=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", type=Path)
    parser.add_argument("--cycles", type=int, default=10000)
    parser.add_argument("--workers", type=int, default=4)
    parser.add_argument("--network", choices=("bolt-loopback", "bridge"), default="bolt-loopback",
                        help="Check dedicated relays (default) or shared bridge listeners")
    args = parser.parse_args()
    if args.cycles < 1 or not 1 <= args.workers <= 32:
        parser.error("Use positive cycles and 1 to 32 workers")
    bolt = args.app.resolve() / "Contents/Resources/bin/bolt"
    if not os.access(bolt, os.X_OK):
        parser.error("Pass a built Bolt.app")
    # Avoid the ephemeral client ports that either kernel may reuse while a
    # worker briefly releases its listener between containers.
    ports = []
    for port in random.sample(range(28000, 32000), 4000):
        try:
            ports.append(bound(port))
        except OSError as error:
            if error.errno != errno.EADDRINUSE:
                raise
        if len(ports) == min(args.workers, args.cycles):
            break
    else:
        parser.error("Not enough free local ports in 28000–31999")
    work = Path(tempfile.mkdtemp(prefix="bolt-churn.", dir="/private/tmp"))
    path = work / "docker.sock"
    env = dict(os.environ, BOLT_ENGINE_DIR=str(work))

    def engine(*command):
        return subprocess.check_output([bolt, "engine", *command], env=env, timeout=60)

    def status():
        return json.loads(engine("status", "--json"))

    try:
        engine("start")
        before = status()
        if before["dockerHost"] != "unix://" + str(path) or before["state"] != "running":
            raise RuntimeError(f"Expected a private engine at {path}")
        pid = before["pid"]
        print(f"VM {pid}, network {args.network}, loopback ports {sorted(ports)}, "
              f"{fd_count(pid)} helper descriptors", flush=True)
        exercise(path, ports, args.cycles, pid, args.network)
        if status()["pid"] != before["pid"]:
            raise RuntimeError("The test VM restarted")
    finally:
        engine("stop")
        if status()["state"] != "stopped":
            raise RuntimeError(f"VM still running in {work}")
        shutil.rmtree(work)
    print("Passed published port lifecycle and immediate reuse checks.")


if __name__ == "__main__":
    main()
