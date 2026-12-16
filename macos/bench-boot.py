"""Time cold starts of one or more Bolt.app builds on this Mac.

    python3 macos/bench-boot.py 40 before=/path/Bolt.app after=/path/Bolt.app

Builds alternate, so background load affects them alike. Every sample is kept.
Each build uses its own temporary data folder. The first start, which creates
the disk and imports the bundled image, is reported separately.
"""
import json
import os
from pathlib import Path
import select
import statistics
import subprocess
import sys
import tempfile
import time


def sample(app, folder):
    helper = Path(app) / "Contents/MacOS/BoltGuest"
    start = time.perf_counter()
    vm = subprocess.Popen([helper, "managed", folder], stdout=subprocess.PIPE)
    try:
        if not select.select([vm.stdout], [], [], 40)[0] or vm.stdout.readline() != b"READY\n":
            raise RuntimeError(f"{app} did not start")
        boot = time.perf_counter()
        reply = subprocess.run([helper, "request-stdin", folder], input=b'["images"]',
                               capture_output=True, check=True)
        request = time.perf_counter()
        if b"alpine:demo" not in reply.stdout:
            raise RuntimeError(f"{app} lost its bundled image")
    finally:
        stop = time.perf_counter()
        vm.terminate()
        vm.wait(10)
    end = time.perf_counter()
    return {"boot": (boot - start) * 1e3, "first request": (request - boot) * 1e3, "stop": (end - stop) * 1e3}


def main():
    runs, apps = int(sys.argv[1]), dict(item.split("=", 1) for item in sys.argv[2:])
    if runs < 1 or not apps:
        raise SystemExit(__doc__)
    with tempfile.TemporaryDirectory(prefix="bolt-boot-") as root:
        folders = {name: Path(root) / str(number) for number, name in enumerate(apps)}
        for folder in folders.values():
            folder.mkdir(mode=0o700)
        fresh = {name: sample(app, folders[name]) for name, app in apps.items()}
        samples = {name: [] for name in apps}
        for number in range(runs):
            for name in list(apps)[:: -1 if number % 2 else 1]:
                samples[name].append(sample(apps[name], folders[name]))
    for name, rows in samples.items():
        for phase in rows[0]:
            values = sorted(row[phase] for row in rows)
            tail = [values[min(len(values) - 1, int(len(values) * point))] for point in (0.95, 0.99)]
            print(f"{name:10} {phase:14} median {statistics.median(values):7.1f}  p95 {tail[0]:7.1f}  "
                  f"p99 {tail[1]:7.1f}  max {values[-1]:7.1f} ms  n={len(values)}")
        print(f"{name:10} {'first start':14} {fresh[name]['boot']:14.1f} ms")
    if output := os.environ.get("BENCH_JSON"):
        Path(output).write_text(json.dumps({"first": fresh, "runs": samples}, indent=1) + "\n")


if __name__ == "__main__":
    main()
