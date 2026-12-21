#!/usr/bin/env python3
"""Observe a single offline service for a week in a private Mac engine.

Writes JSON lines to stdout. A short rehearsal can exercise the probe but
cannot qualify a build. No socket grant, host port or existing store is used.
"""
import argparse
from datetime import datetime, timezone
import hashlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import tempfile
import time

WEEK = 7 * 24 * 3600


def record(event, **values):
    print(json.dumps(dict(event=event, utc=datetime.now(timezone.utc).isoformat(), **values)), flush=True)


def require(value, message):
    if not value:
        raise RuntimeError(message)


def monitor(app, seconds, interval):
    resources = app / "Contents" / "Resources"
    cli = resources / "bin" / "bolt"
    require(cli.is_file() and shutil.which("docker"), "Need an app bundle and Docker CLI")
    work = Path(tempfile.mkdtemp(prefix="bolt-endurance.", dir="/private/tmp"))
    store = work / "vm"
    (work / "config").mkdir()
    env = dict(os.environ, BOLT_ENGINE_DIR=str(store), DOCKER_CONFIG=str(work / "config"),
               DOCKER_HOST="unix://" + str(store / "docker.sock"))
    env.pop("DOCKER_CONTEXT", None)

    def run(*args):
        return subprocess.check_output(args, text=True, timeout=60, env=env).strip()

    def engine(*args):
        return run(cli, "engine", *args)

    def status():
        data = json.loads(engine("status", "--json"))
        require(data["dockerHost"] == env["DOCKER_HOST"] and not data["apiSocketAllowed"],
                "Wrong engine or unexpected socket grant")
        return data

    def docker(*args):
        return run("docker", "--host", env["DOCKER_HOST"], *args)

    def stop(*_):
        raise InterruptedError("Endurance test interrupted")

    signal.signal(signal.SIGTERM, stop)
    try:
        artifacts = {}
        for file in [resources / "guest.img", resources / "initramfs", resources / "vmlinuz",
                     cli, app / "Contents/MacOS/BoltGuest"]:
            digest = hashlib.sha256()
            with file.open("rb") as src:
                for chunk in iter(lambda: src.read(1024 * 1024), b""):
                    digest.update(chunk)
            artifacts[file.name] = digest.hexdigest()
        record("starting", store=str(store), seconds=seconds, interval=interval, sha256=artifacts)
        engine("set", "--cpus", "1", "--memory", "1", "--disk", "4")
        engine("start")
        first = status()
        require(first["state"] == "running" and not docker("ps", "-aq"), "Expected an empty engine")
        cid = docker("run", "-d", "--pull", "never", "--network", "none", "--restart", "no",
                     "--name", "heartbeat", "-v", "heartbeat:/data", "alpine:demo", "sh", "-ec",
                     "n=0; while :; do n=$((n+1)); echo $n >/data/next; "
                     "mv /data/next /data/count; sleep 2; done")
        def process_identity():
            item = json.loads(docker("inspect", cid))[0]
            state = item["State"]
            require(item["Id"] == cid and state["Running"] and not state["Restarting"]
                    and not state["Paused"] and item["RestartCount"] == 0,
                    "Container stopped, restarted, paused or changed identity")
            require(state["Pid"] > 0 and state["StartedAt"], "Missing process information")
            return state["Pid"], state["StartedAt"]

        identity = process_identity()
        start = last = time.monotonic()
        wall = time.time()
        previous = 0
        probes = 0
        while True:
            time.sleep(interval if probes else 3)
            current = status()
            require(current["state"] == "running" and current["pid"] == first["pid"], "VM changed")
            require(process_identity() == identity, "Container process changed")
            count = int(docker("exec", cid, "cat", "/data/count"))
            require(count > previous, "Heartbeat stalled or reset")
            now, stamp = time.monotonic(), time.time()
            gap = max(now - last, stamp - wall)
            require(gap <= max(30, interval * 2), f"Observation gap of {gap:.1f}s")
            probes += 1
            record("probe", elapsed=int(now - start), count=count, probes=probes, gap=round(gap, 2))
            if now - start >= seconds:
                break
            last, wall, previous = now, stamp, count
        docker("rm", "-f", cid)
        docker("volume", "rm", "heartbeat")
        require(not docker("ps", "-aq") and not docker("volume", "ls", "-q"), "Cleanup failed")
    finally:
        # Keep the VM disk for diagnosis if a clean stop cannot be verified.
        engine("stop")
        require(json.loads(engine("status", "--json"))["state"] == "stopped", "Still running")
        shutil.rmtree(work)
    record("passed" if seconds >= WEEK else "rehearsal", seconds=seconds, probes=probes)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("app", type=Path)
    parser.add_argument("--seconds", type=int, default=WEEK)
    parser.add_argument("--interval", type=int, default=60)
    args = parser.parse_args()
    if args.seconds < 1 or not 3 <= args.interval <= 60:
        parser.error("Use positive seconds and a probe interval of 3 to 60 seconds")
    try:
        monitor(args.app.resolve(strict=True), args.seconds, args.interval)
    except (Exception, KeyboardInterrupt) as exc:
        record("failed", reason=str(exc))
        raise
