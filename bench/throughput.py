#!/usr/bin/env python3
"""Measure concurrent create/start/wait/remove calls on local Unix sockets.

Each worker owns a persistent HTTP connection and handles one job at a time.
Only one engine runs at a time. Engines rotate first position across repeats.
Use 'none' for a socket to explicitly exclude that engine.
"""
import argparse
import json
import math
import os
import platform
import queue
import re
import statistics
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import closing
from pathlib import Path

if __package__:
    from .api_control import API, IMAGE, WORKLOADS, Engine
    from .throughput_report import render
else:
    from api_control import API, IMAGE, WORKLOADS, Engine
    from throughput_report import render


def options(argv):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bolt", default="/run/bolt.sock")
    parser.add_argument("--docker", default="/run/docker.sock")
    parser.add_argument("--kiri", default="/run/kiri/docker.sock")
    parser.add_argument("--runs", type=int, default=100, help="jobs per measured block")
    parser.add_argument("--warmups", type=int, default=1, help="per worker before every block")
    parser.add_argument("--repeats", type=int, default=3, help="blocks per engine, workload and level")
    parser.add_argument("--levels", help="comma-separated worker counts (default 1,2,4,8 up to runs)")
    parser.add_argument("--output", type=Path, default=Path("throughput.json"))
    args = parser.parse_args(argv)
    if args.runs < 1 or args.warmups < 0 or args.repeats < 1:
        parser.error("runs and repeats must be positive and warmups nonnegative")
    try:
        args.levels = ([int(x) for x in args.levels.split(",")] if args.levels is not None
                       else [n for n in (1, 2, 4, 8) if n <= args.runs])
    except ValueError:
        parser.error("expected comma-separated integer levels")
    if len(args.levels) != len(set(args.levels)) or not all(
            1 <= n <= min(64, args.runs) for n in args.levels):
        parser.error("each level must be unique and between 1 and min(64, runs)")
    args.sockets = {name: getattr(args, name) for name in ("bolt", "docker", "kiri")
                    if getattr(args, name) != "none"}
    if not args.sockets:
        parser.error("at least one socket is required")
    if args.output.suffix != ".json":
        parser.error("output must end in .json (a sibling .html report is also generated)")
    return args


def inspect(client, name):
    info = client.check(name)
    del info["raw_ms"]
    layers = info["diff_ids"]
    if not isinstance(layers, list) or not all(
            isinstance(layer, str) and re.fullmatch(r"sha256:[0-9a-f]{64}", layer)
            for layer in layers):
        raise RuntimeError(f"{name} returned invalid image layer digests")
    return info


def bodies(workload, nonce, count):
    job = {"Image": IMAGE, "HostConfig": {"NetworkMode": "none"}}
    requests = []
    for index in range(count):
        token = [f"{nonce}-{index:08x}"] if workload == "shell" else []
        requests.append(json.dumps(dict(job, Cmd=WORKLOADS[workload] + token)).encode())
    return requests


def measure(name, info, level, warmup, jobs):
    """Start all workers together, then refill each free lane until the batch drains."""
    ready_at = []
    start = threading.Barrier(level, action=lambda: ready_at.append(time.perf_counter_ns()))
    cancelled = threading.Event()
    pending = queue.SimpleQueue()
    for index in range(level, len(jobs)):
        pending.put(index)
    raw_ms = [None] * len(jobs)
    finished = [0] * level

    def worker(lane):
        try:
            with closing(Engine(info["socket"])) as client:
                if inspect(client, name) != info:
                    raise RuntimeError(f"{name} engine or image changed during benchmark")
                for body in warmup[lane::level]:
                    if cancelled.is_set():
                        return
                    client.sample_ms(body)
                # Thread startup, engine checks, warmups and serialization are untimed.
                start.wait()
                index = lane
                while not cancelled.is_set():
                    raw_ms[index] = client.sample_ms(jobs[index])
                    finished[lane] = time.perf_counter_ns()
                    try:
                        index = pending.get_nowait()
                    except queue.Empty:
                        return
        except threading.BrokenBarrierError:
            # Another worker failed before release. Its future carries the cause.
            return
        except BaseException:
            cancelled.set()
            start.abort()
            raise

    with ThreadPoolExecutor(max_workers=level) as pool:
        try:
            futures = [pool.submit(worker, lane) for lane in range(level)]
            for future in futures:
                future.result()
        except BaseException:
            cancelled.set()
            start.abort()
            raise
    if any(ms is None or ms <= 0 or not math.isfinite(ms) for ms in raw_ms):
        raise RuntimeError(f"{name} did not complete a valid batch")
    return {"elapsed_ns": max(finished) - ready_at[0], "raw_ms": raw_ms}


def summary(blocks):
    samples = sorted(ms for b in blocks for ms in b["raw_ms"])
    wall = sum(b["elapsed_ns"] for b in blocks)
    count = len(samples)
    return {
        "count": count, "jobs_per_sec": count * 1e9 / wall,
        "median_ms": statistics.median(samples),
        "p95_ms": samples[math.ceil(count * .95) - 1],
        "p99_ms": samples[math.ceil(count * .99) - 1],
        "block_jobs_per_sec": [len(b["raw_ms"]) * 1e9 / b["elapsed_ns"] for b in blocks],
    }


def benchmark(args, report):
    names = list(args.sockets)
    engines = report["engines"]
    blocks = report["blocks"]
    for name, path in args.sockets.items():
        with closing(Engine(path)) as client:
            engines[name] = inspect(client, name)
    if len({tuple(info["diff_ids"]) for info in engines.values()}) != 1:
        raise RuntimeError("refusing to compare different root filesystems")

    for phase, level in enumerate(args.levels):
        for idx, workload in enumerate(WORKLOADS):
            for repeat in range(args.repeats):
                nonce = f"{report['nonce']}-{level}-{repeat}"
                warmup = bodies(workload, nonce + "-warmup", args.warmups * level)
                jobs = bodies(workload, nonce, args.runs)
                first = (phase + idx + repeat) % len(names)
                for name in names[first:] + names[:first]:
                    key = dict(engine=name, workload=workload, level=level, repeat=repeat)
                    report["active"] = key
                    result = measure(name, engines[name], level, warmup, jobs)
                    blocks.append(dict(key, **result))
                    del report["active"]
    for name, info in engines.items():
        with closing(Engine(info["socket"])) as client:
            if inspect(client, name) != info:
                raise RuntimeError(f"{name} engine or image changed during benchmark")

    groups = {}
    for b in blocks:
        groups.setdefault((b["level"], b["workload"], b["engine"]), []).append(b)
    for (level, workload, engine), group in groups.items():
        stats = summary(group)
        report["results"].append(dict(level=level, workload=workload, engine=engine, **stats))
        print(f"{workload:5} clients={level:2} {engine:7} n={stats['count']}  "
              f"{stats['jobs_per_sec']:8.1f} jobs/s  median={stats['median_ms']:.3f} ms  "
              f"p95={stats['p95_ms']:.3f} ms  p99={stats['p99_ms']:.3f} ms")
    report["complete"] = True


def main(argv=None):
    args = options(argv)
    report = {
        "complete": False, "utc": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime()),
        "host": {"kernel": platform.release(), "arch": platform.machine(),
                 "cpus": os.cpu_count(), "python": platform.python_version()},
        "api": API, "image": IMAGE, "network": "none", "workloads": WORKLOADS,
        "nonce": os.urandom(6).hex(), "levels": args.levels, "runs": args.runs,
        "warmups_per_worker": args.warmups, "repeats": args.repeats,
        "method": ("Closed-loop create/start/wait/remove over Unix sockets, one engine per "
                   "block. Jobs/s = total successes divided by summed block wall time. "
                   "Per-job latency includes HTTP and reconnects. Nearest-rank p95 and p99."),
        "selected": list(args.sockets), "engines": {}, "blocks": [], "results": [],
    }
    try:
        benchmark(args, report)
    except BaseException as exc:
        report["error"] = f"{type(exc).__name__}: {exc}"
        raise
    finally:
        args.output.parent.mkdir(parents=True, exist_ok=True)
        args.output.write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        args.output.with_suffix(".html").write_text(render(report), encoding="utf-8")


if __name__ == "__main__":
    main()
