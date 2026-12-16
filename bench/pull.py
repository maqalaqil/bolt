#!/usr/bin/env python3
"""Compare image pulls through one Docker CLI and one registry on loopback.

Set BOLT to a release binary, KIRI_SOCKET to another engine's socket if you
have one, and REGISTRY to a registry that holds the images. Every sample is
kept. The engines take turns in alternating order.

NAME:TAG stands for the copies NAME:TAG-0, NAME:TAG-1 and so on that unique.py
makes, one for each of the COLD rounds. All engines pull the same copy in a
round. The run stops if an engine has one of their layers already, under any
name: it would not download that layer. Only these copies are ever deleted.
"""
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import sys
import tempfile
import time

from unique import Registry

BOLT = os.environ["BOLT"]
REGISTRY = os.environ.get("REGISTRY", "127.0.0.1:21050")
COLD = int(os.environ.get("COLD", "20"))
WARM = int(os.environ.get("WARM", "50"))
IMAGES = sys.argv[1:]


def timed(command, **options):
    start = time.perf_counter()
    done = subprocess.run(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                          stderr=subprocess.STDOUT, **options)
    spent = (time.perf_counter() - start) * 1000
    if done.returncode:
        raise SystemExit(f"{command}: {done.stdout.decode()}")
    return spent


class Engine:
    """An engine with a permanent store. Cold means: the image was removed."""

    def __init__(self, name, socket):
        self.name, self.host = name, f"unix://{socket}"

    def docker(self, *args):
        return ["docker", "-H", self.host, *args]

    def reset(self, image):
        subprocess.run(self.docker("rmi", "-f", image), check=False,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

    def layers(self):
        """Every uncompressed layer digest in this engine's store."""
        def ask(*args):
            return subprocess.run(self.docker("image", *args), check=True, capture_output=True, text=True).stdout
        ids = sorted(set(ask("ls", "--all", "--quiet", "--no-trunc").split()))
        if not ids:
            return set()
        found = ask("inspect", "--format", "{{json .RootFS.Layers}}", *ids)
        return {layer for line in found.splitlines() for layer in json.loads(line) or []}

    def pull(self, image):
        return timed(self.docker("pull", image))

    def run(self, image):
        return timed(self.docker("run", "--rm", "--network", "none", "--entrypoint", "/bin/true", image))

    def close(self):
        pass


class Bolt(Engine):
    """Cold means: a new store and server."""

    def __init__(self):
        super().__init__("bolt", "")
        self.server = self.folder = None

    def reset(self, image):
        self.close()
        self.folder = Path(tempfile.mkdtemp(prefix="bolt-pull-", dir=Path.home()))
        socket = self.folder / "api.sock"
        self.host = f"unix://{socket}"
        self.server = subprocess.Popen(
            [BOLT, "serve", "--socket", str(socket)], stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL, env={**os.environ, "BOLT_HOME": str(self.folder / "store")})
        while not socket.exists():
            time.sleep(0.005)

    def layers(self):
        return set()

    def close(self):
        if self.server:
            self.server.terminate()
            self.server.wait()
            # Files of other container users need their own mapping to delete.
            subprocess.run([BOLT, "unshare", "rm", "-rf", str(self.folder / "store")], check=False,
                           stderr=subprocess.DEVNULL, env={**os.environ, "BOLT_HOME": str(self.folder / "store")})
            shutil.rmtree(self.folder, ignore_errors=True)
            self.server = None


class Native(Bolt):
    """The same engine without the Docker CLI and API."""

    def __init__(self):
        super().__init__()
        self.name = "bolt-cli"

    def environment(self):
        return {**os.environ, "BOLT_HOME": str(self.folder / "store")}

    def pull(self, image):
        return timed([BOLT, "pull", image], env=self.environment())

    def run(self, image):
        return timed([BOLT, "run", "--rm", "--entrypoint", "/bin/true", image], env=self.environment())


def main():
    engines = [Bolt(), Native(), Engine("docker", os.environ.get("DOCKER_SOCKET", "/var/run/docker.sock"))]
    if os.environ.get("KIRI_SOCKET"):
        engines.append(Engine("kiri", os.environ["KIRI_SOCKET"]))
    samples = {}

    def add(image, phase, engine, value):
        samples.setdefault(image, {}).setdefault(phase, {}).setdefault(engine.name, []).append(round(value, 3))

    try:
        for name in IMAGES:
            copies = [f"{REGISTRY}/{name}-{turn}" for turn in range(COLD)]
            repository, tag = name.rsplit(":", 1)
            wanted = set()
            for turn in range(COLD):
                wanted.update(Registry(REGISTRY).config(repository, f"{tag}-{turn}")["rootfs"]["diff_ids"])
            for engine in engines:
                if found := wanted & engine.layers():
                    raise SystemExit(f"{engine.name} already has {len(found)} layers of {name}")
            print(f"{name}: no engine has any of the {len(wanted)} layers of {COLD} copies", flush=True)
            for turn, image in enumerate(copies):
                for engine in engines if turn % 2 else reversed(engines):
                    engine.reset(copies[max(turn - 1, 0)])
                    add(name, "cold pull", engine, engine.pull(image))
                    add(name, "first start", engine, engine.run(image))
            for turn in range(WARM):
                for engine in engines if turn % 2 else reversed(engines):
                    add(name, "warm pull", engine, engine.pull(image))
            for engine in engines[2:]:
                engine.reset(image)
    finally:
        for engine in engines:
            engine.close()
    Path(os.environ.get("RESULT", "pull.json")).write_text(json.dumps(samples, indent=1) + "\n")
    print(f"{'image':34} {'phase':12} {'engine':9} {'median':>9} {'p95':>9} {'max':>9} ms")
    for image, phases in samples.items():
        for phase, rows in phases.items():
            for name, values in rows.items():
                ordered = sorted(values)
                p95 = ordered[min(len(ordered) - 1, int(len(ordered) * 0.95))]
                print(f"{image:34} {phase:12} {name:9} "
                      f"{statistics.median(values):9.1f} {p95:9.1f} {ordered[-1]:9.1f}")


if __name__ == "__main__":
    main()
