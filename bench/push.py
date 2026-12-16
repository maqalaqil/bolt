#!/usr/bin/env python3
"""Compare pushes, saves, loads and removals through one Docker CLI.

Set BOLT to a release binary, CRANE to crane, KIRI_SOCKET to another engine's
socket if you have one, and ARCHIVE to a `docker save` file with one image.
Make that image with unique.py: the run stops if an engine has one of its
layers already. Every push goes to a new, empty registry on loopback. Every
sample is kept. The engines take turns in alternating order. Only names that
this script made are removed.
"""
import json
import os
from pathlib import Path
import shutil
import statistics
import subprocess
import sys
import tarfile
import tempfile
import time

from pull import Bolt, Engine, timed

CRANE = os.environ["CRANE"]
ARCHIVE = os.environ["ARCHIVE"]
RUNS = int(os.environ.get("RUNS", "15"))
PORT = int(os.environ.get("PORT", "21060"))
NAME = f"127.0.0.1:{PORT}/bolt-bench/push:1"


class Registry:
    def __enter__(self):
        self.folder = tempfile.mkdtemp(prefix="bolt-registry-", dir=Path.home())
        self.server = subprocess.Popen(
            [CRANE, "registry", "serve", "--address", f"127.0.0.1:{PORT}", "--disk", self.folder],
            stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        for _ in range(500):
            done = subprocess.run(["curl", "-fs", f"http://127.0.0.1:{PORT}/v2/"], check=False,
                                  stdout=subprocess.DEVNULL)
            if done.returncode == 0:
                return self
            time.sleep(0.01)
        raise SystemExit("the registry did not start")

    def __exit__(self, *_):
        self.server.terminate()
        self.server.wait()
        shutil.rmtree(self.folder, ignore_errors=True)


def layers():
    """The uncompressed layer digests of the archive."""
    with tarfile.open(ARCHIVE) as archive:
        manifest = json.load(archive.extractfile("manifest.json"))
        return set(json.load(archive.extractfile(manifest[0]["Config"]))["rootfs"]["diff_ids"])


def main():
    bolt = Bolt()
    engines = [bolt, Engine("docker", os.environ.get("DOCKER_SOCKET", "/var/run/docker.sock"))]
    if os.environ.get("KIRI_SOCKET"):
        engines.append(Engine("kiri", os.environ["KIRI_SOCKET"]))
    samples = {}

    def add(phase, engine, value):
        samples.setdefault(phase, {}).setdefault(engine.name, []).append(round(value, 3))

    source = os.environ["IMAGE"]
    try:
        bolt.reset("")
        for engine in engines:
            if found := layers() & engine.layers():
                raise SystemExit(f"{engine.name} already has {len(found)} layers of {source}")
        for turn in range(RUNS):
            for engine in engines if turn % 2 else reversed(engines):
                add("load", engine, timed(engine.docker("load", "-i", ARCHIVE)))
                timed(engine.docker("tag", source, NAME))
                with Registry():
                    add("push", engine, timed(engine.docker("push", NAME)))
                    add("push again", engine, timed(engine.docker("push", NAME)))
                with Registry():
                    add("push elsewhere", engine, timed(engine.docker("push", NAME)))
                output = Path.home() / "bolt-bench-save.tar"
                add("save", engine, timed(engine.docker("save", "-o", str(output), NAME)))
                output.unlink()
                timed(engine.docker("rmi", NAME))
                add("remove", engine, timed(engine.docker("rmi", source)))
    finally:
        for engine in engines[1:]:
            engine.reset(NAME)
        bolt.close()
    Path(os.environ.get("RESULT", "push.json")).write_text(json.dumps(samples, indent=1) + "\n")
    print(f"{'phase':15} {'engine':9} {'median':>9} {'p95':>9} {'max':>9} ms")
    for phase, rows in samples.items():
        for name, values in rows.items():
            ordered = sorted(values)
            p95 = ordered[min(len(ordered) - 1, int(len(ordered) * 0.95))]
            print(f"{phase:15} {name:9} {statistics.median(values):9.1f} {p95:9.1f} {ordered[-1]:9.1f}")


if __name__ == "__main__":
    sys.exit(main())
