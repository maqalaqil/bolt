#!/usr/bin/env python3
"""Benchmark preloaded, identical images on one Linux host (Python 3.9+).

Run in the project directory. Override argv prefixes with BOLT_CMD, DOCKER_CMD
or KIRI_CMD (e.g. KIRI_CMD='docker --context kiri'). No host shell is used.
Prefixes are recorded in the report. Do not put credentials in them.
"""
import argparse
import json
import math
import os
import platform
import random
import shlex
import statistics
import subprocess
import sys
import threading
import time
from pathlib import Path

DEFAULTS = {"bolt": "target/release/bolt", "docker": "docker", "kiri": "kiri"}
SHELL = r'''p=/tmp/bolt-bench-data
test ! -e "$p"
printf '%s\n' "$1" > "$p"
IFS= read -r value < "$p"
test "$value" = "$1"
printf 'ok:%s\n' "$value"'''
WORKLOADS = {"true": ["/bin/true"], "shell": ["/bin/sh", "-ec", SHELL, "bench"]}


def options():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--engines", default="bolt,docker,kiri")
    parser.add_argument("--workloads", default="true,shell")
    parser.add_argument("--image", default="bolt-local:bench")
    parser.add_argument("--runs", type=int, default=100, help="launches per engine and workload")
    parser.add_argument("--warmups", type=int, default=5, help="extra launches after the functional probe")
    parser.add_argument("--parallel", type=int, default=1, help="maximum simultaneous launches per batch")
    parser.add_argument("--timeout", type=int, default=60, help="CLI timeout in seconds")
    parser.add_argument("--seed", type=int, default=42)
    parser.add_argument("--output", default="result.json")
    args = parser.parse_args()
    for field, choices in [("engines", DEFAULTS), ("workloads", WORKLOADS)]:
        names = [s.strip() for s in getattr(args, field).split(",")]
        if not set(names) <= choices.keys() or len(set(names)) != len(names):
            parser.error(f"--{field} must list unique names from {','.join(choices)}")
        setattr(args, field, names)
    if min(args.runs, args.parallel, args.timeout) < 1 or args.warmups < 0:
        parser.error("runs, parallelism and timeout must be positive, warmups nonnegative")
    if not args.image or args.image.startswith("-"):
        parser.error("expected an image name")
    return args


def describe(argv, timeout, tag=None):
    try:
        result = subprocess.run(argv, capture_output=True, timeout=timeout, stdin=subprocess.DEVNULL)
        if result.returncode:
            return f"exit {result.returncode}: {result.stderr[:800].decode(errors='replace').strip()}"
        msg = result.stdout.decode(errors="replace").strip()
        if tag is not None:
            return next((line for line in msg.splitlines() if tag in line.split()), None)
        return msg[:800]
    except (OSError, subprocess.TimeoutExpired) as exc:
        return str(exc)


def metadata(name, prefix, args):
    info = {"argv": prefix, "client": describe(prefix + ["--version"], args.timeout)}
    if name == "bolt":
        info["image"] = describe(prefix + ["images"], args.timeout, args.image)
    else:
        # Kiri publishes a Docker compatibility version as Server.Version.
        fmt = "{{.Server.Platform.Name}} {{range .Server.Components}}{{.Name}}={{.Version}} {{end}}"
        info["server"] = describe(prefix + ["version", "--format", fmt], args.timeout)
        fmt = "{{.Id}} {{json .RootFS.Layers}}"
        info["image"] = describe(prefix + ["image", "inspect", "--format", fmt, args.image], args.timeout)
    return info


class Runner:
    """Use one watchdog so timed waits don't include Popen.wait(timeout)'s polling delay."""

    def __init__(self, timeout):
        self.timeout = timeout
        self.pending = {}
        self.lock = threading.Lock()
        self.stop = threading.Event()
        threading.Thread(target=self.watch, daemon=True).start()

    def watch(self):
        while not self.stop.wait(0.1):
            with self.lock:
                for proc, deadline in self.pending.items():
                    if time.monotonic() > deadline:
                        proc.kill()

    def run(self, job):
        argv, expected = job
        start = time.perf_counter_ns()
        try:
            proc = subprocess.Popen(argv, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                                    stderr=subprocess.PIPE)
        except OSError as exc:
            return None, str(exc)
        deadline = time.monotonic() + self.timeout
        with self.lock:
            self.pending[proc] = deadline
        try:
            out, err = proc.communicate()
            elapsed = time.perf_counter_ns() - start
        finally:
            with self.lock:
                del self.pending[proc]
        if time.monotonic() > deadline:
            return None, "CLI timed out"
        if proc.returncode or out != expected:
            return None, f"exit {proc.returncode}, stdout={out[:100]!r}, stderr={err[-700:]!r}"
        return elapsed, None


def summary(batches):
    samples = sorted(ns for b in batches for ns in b["latencies_ns"])
    wall = sum(b["elapsed_ns"] for b in batches)
    return {"count": len(samples), "median_ms": statistics.median(samples) / 1e6,
            "p95_ms": samples[math.ceil(0.95 * len(samples)) - 1] / 1e6,
            "jobs_per_sec": len(samples) * 1e9 / wall}


def benchmark(args):
    rng = random.Random(args.seed)
    base = ["run", "--rm", "--network", "none", args.image]
    report = {
        "utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "host": {"kernel": platform.release(), "arch": platform.machine(),
                 "cpus": os.cpu_count(), "python": platform.python_version()},
        "options": vars(args), "argv_after_prefix": base, "commands": WORKLOADS,
        "nonce": os.urandom(6).hex(),
        "method": ("CLI spawn to return including captured output, --rm requested. This does not "
                   "time deferred daemon work. One untimed check per pair before warmups. Shuffled "
                   "engine/workload order within each round. p95 uses nearest rank. Throughput "
                   "counts successful jobs per second of measured batches, including scheduling. "
                   "A shell job receives one extra token and must return ok:<token> plus newline."),
        "engines": {}, "results": {}, "batches": []
    }
    pairs = [(e, w) for e in args.engines for w in args.workloads]
    for engine in args.engines:
        prefix = shlex.split(os.environ.get(engine.upper() + "_CMD", DEFAULTS[engine]))
        if not prefix:
            raise SystemExit(f"empty {engine.upper()}_CMD")
        report["engines"][engine] = metadata(engine, prefix, args)
        report["results"][engine] = {w: {"status": "pending"} for w in args.workloads}
    runner = Runner(args.timeout)
    pool = None
    if args.parallel > 1:
        from concurrent.futures import ThreadPoolExecutor
        pool = ThreadPoolExecutor(max_workers=args.parallel)
    try:
        for phase, count in (("probe", 1), ("warmup", args.warmups), ("sample", args.runs)):
            for first in range(0, count, args.parallel):
                tokens = [f"{report['nonce']}-{phase}-{i:08x}"
                          for i in range(first, min(count, first + args.parallel))]
                rng.shuffle(pairs)
                for engine, workload in pairs:
                    cell = report["results"][engine][workload]
                    if cell["status"] == "failed":
                        continue
                    argv = report["engines"][engine]["argv"] + base + WORKLOADS[workload]
                    jobs = [(argv + [t], f"ok:{t}\n".encode()) if workload == "shell"
                            else (argv, b"") for t in tokens]
                    start = time.perf_counter_ns()
                    values = list(pool.map(runner.run, jobs)) if pool else [runner.run(jobs[0])]
                    wall = time.perf_counter_ns() - start
                    failed = [err for _, err in values if err]
                    if failed:
                        cell.update(status="failed", phase=phase, first=first, errors=failed)
                        print(f"{engine} {workload} {phase} failed: {failed[0]}", file=sys.stderr, flush=True)
                    if phase == "sample":
                        report["batches"].append({"engine": engine, "workload": workload,
                            "first": first, "elapsed_ns": wall, "latencies_ns": [ns for ns, _ in values]})
    finally:
        if pool:
            pool.shutdown()
        runner.stop.set()
    ok = True
    for engine in args.engines:
        for workload, cell in report["results"][engine].items():
            if cell["status"] == "failed":
                ok = False
                continue
            batches = [b for b in report["batches"] if (b["engine"], b["workload"]) == (engine, workload)]
            cell.update(status="ok", **summary(batches))
            print(f"{engine:8} {workload:6} n={cell['count']}  median={cell['median_ms']:.3f} ms  "
                  f"p95={cell['p95_ms']:.3f} ms  {cell['jobs_per_sec']:.1f} jobs/s", flush=True)
    report["complete"] = ok
    return report


if __name__ == "__main__":
    config = options()
    result = benchmark(config)
    dest = Path(config.output)
    dest.parent.mkdir(parents=True, exist_ok=True)
    dest.write_text(json.dumps(result, indent=2) + "\n", encoding="utf-8")
    sys.exit(0 if result["complete"] else 1)
