"""Diagnose one-client latency separately from the scored comparisons."""
import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
from contextlib import closing, contextmanager
from pathlib import Path

from api_control import Engine, IMAGE
from throughput import bodies


class TimedEngine(Engine):
    def call(self, method, route, expected, body=None):
        start = time.perf_counter_ns()
        response = super().call(method, route, expected, body)
        self.times.append(time.perf_counter_ns() - start)
        return response

    def measure(self, job):
        self.times = []
        total = self.sample_ms(job)
        if len(self.times) != 4:
            raise RuntimeError("expected create, start, wait and remove")
        return [round(total * 1_000_000), *self.times]


@contextmanager
def server(binary):
    with tempfile.TemporaryDirectory() as work:
        socket = Path(work) / "bolt.sock"
        with subprocess.Popen([binary, "serve", "--socket", socket]) as process:
            try:
                for _ in range(200):
                    if socket.is_socket():
                        break
                    if process.poll() is not None:
                        raise RuntimeError("server quit")
                    time.sleep(.025)
                with closing(TimedEngine(str(socket))) as client:
                    client.times = []
                    client.check("bolt")
                    yield client
            finally:
                process.terminate()
                try:
                    process.wait(5)
                except subprocess.TimeoutExpired:
                    process.kill()
                    raise


def main(output, layer, release, *candidate):
    subprocess.run([release, "import", IMAGE, layer], check=True)
    variants = {os.environ.get("PHASE_BASELINE", "dev.21"): release}
    if candidate:
        variants[os.environ.get("BUILD", "source")] = candidate[0]
    measure(output, variants, pairs=6, runs=1200, rest=.5)
    if candidate and os.environ.get("BUILD") in ("source", "dev.27"):
        # Recheck the host after the short blocks. Keep this diagnostic out
        # of both the original paired series and the competitive scores.
        from quiet import main as preflight

        directory = Path(output).parent
        preflight()
        Path("preflight.json").replace(directory / "long-preflight.json")
        measure(directory / "long.json", variants, pairs=2, runs=6400, rest=4)


def measure(output, variants, *, pairs, runs, rest):
    # Reverse the order in every other pair. Each block starts a fresh daemon.
    blocks = []
    for pair in range(pairs):
        for name in list(variants)[::1 if pair % 2 == 0 else -1]:
            jobs = bodies("true", "", runs + 5)
            with server(variants[name]) as client:
                warmups = [client.measure(body) for body in jobs[:5]]
                samples = [client.measure(body) for body in jobs[5:]]
            blocks.append(dict(build=name, pair=pair, warmups=warmups, samples=samples))
            print(name, pair, "median ns", statistics.median(s[0] for s in samples),
                  "slowest ns", max(samples), flush=True)
            time.sleep(rest)
    Path(output).write_text(json.dumps(dict(
        fields_ns=["total", "create", "start", "wait", "remove"], blocks=blocks)) + "\n")


if __name__ == "__main__":
    main(*sys.argv[1:])
