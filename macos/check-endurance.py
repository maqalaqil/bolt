"""Check a seven-day JSONL log from test-endurance.py without contacting the VM."""
import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path
import re
import time


WEEK = 7 * 24 * 3600
ARTIFACTS = (
    "Resources/guest.img", "Resources/initramfs", "Resources/vmlinuz",
    "Resources/bin/bolt", "MacOS/BoltGuest",
)


def require(ok, message):
    if not ok:
        raise ValueError(message)


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "duplicate JSON field")
    return obj


def verify_artifacts(hashes, app):
    for relative in ARTIFACTS:
        key = Path(relative).name
        digest = hashes.get(key) if isinstance(hashes, dict) else None
        require(isinstance(digest, str) and re.fullmatch("[a-f0-9]{64}", digest),
                f"missing or invalid digest for {key}")
        if app is not None:
            path = app / "Contents" / relative
            require(path.is_file() and path.stat().st_size, f"missing or empty {key}")
            actual = hashlib.sha256()
            with path.open("rb") as src:
                for chunk in iter(lambda: src.read(1024 * 1024), b""):
                    actual.update(chunk)
            require(actual.hexdigest() == digest, f"digest mismatch for {key}")


def check(lines, *, app=None, progress=False, now=None):
    probes = elapsed = count = 0
    previous = None
    passed = False
    for line in lines:
        require(not passed, "unexpected data after pass")
        try:
            row = json.loads(line, object_pairs_hook=unique)
            stamp = datetime.fromisoformat(row["utc"])
        except (ValueError, KeyError, TypeError, RecursionError):
            raise ValueError("invalid record or timestamp") from None
        require(stamp.utcoffset() == timezone.utc.utcoffset(None), "expected UTC timestamp")
        event = row.get("event")
        if previous is None:
            require(event == "starting", "missing start")
            seconds, interval = row.get("seconds"), row.get("interval")
            require(type(seconds) is int and seconds >= WEEK, "requires at least seven days")
            require(type(interval) is int and 3 <= interval <= 60, "invalid interval")
            verify_artifacts(row.get("sha256"), app)
            max_gap = max(30, 2 * interval)
            start = previous = stamp
            continue

        require(stamp >= previous, "timestamps went backwards")
        number = row.get("probes")
        if event == "passed":
            require(elapsed >= seconds, "premature pass")
            require((previous - start).total_seconds() >= seconds,
                    "probe timestamps do not cover the requested duration")
            require(type(number) is int and number == probes, "wrong final probe count")
            require(type(row.get("seconds")) is int and row["seconds"] == seconds,
                    "wrong final duration")
            previous = stamp
            passed = True
            continue

        require(event == "probe" and elapsed < seconds, "expected a single uninterrupted run")
        require(type(number) is int and number == probes + 1, "missing or duplicate probe")
        current, heartbeat, gap = row.get("elapsed"), row.get("count"), row.get("gap")
        minimum = interval if probes else 3
        require(type(gap) in (int, float) and minimum <= gap <= max_gap,
                "invalid observation gap")
        # Elapsed is truncated to seconds. Gap is the larger of monotonic
        # and wall-clock intervals rounded to hundredths of a second.
        require(type(current) is int and minimum <= current - elapsed <= gap + 1.01,
                "invalid elapsed time")
        wall = (stamp - previous).total_seconds()
        require(wall >= minimum - 1, "timestamps did not advance with probes")
        if probes:
            require(wall <= max_gap, "observation gap exceeds limit")
            require(abs(max(wall, current - elapsed) - gap) <= 1.01,
                    "gap disagrees with timestamps")
        require(type(heartbeat) is int and heartbeat > count, "heartbeat stalled or reset")
        probes, elapsed, count, previous = number, current, heartbeat, stamp
    require(probes, "missing probes")
    # Read the clock after reaching EOF. A new probe can arrive during hashing.
    age = ((now or datetime.now(timezone.utc)) - previous).total_seconds()
    require(age >= 0, "timestamp in the future")
    if progress:
        require(not passed, "run finished, rerun without --progress")
        require(age <= max_gap, "stale last probe")
    else:
        require(passed, "incomplete run")
    return probes


def watch(log, app, *, pause=time.sleep, emit=print):
    """Observe only the log. A final pass always goes through the strict check."""
    last = 0
    previous = []
    while True:
        with log.open(encoding="utf-8") as source:
            lines = source.readlines()
        # A read can overlap the writer flushing its last JSON record.
        if lines and not lines[-1].endswith("\n"):
            pause(1)
            with log.open(encoding="utf-8") as source:
                lines = source.readlines()
        require(lines[:len(previous)] == previous, "log truncated or replaced")
        previous = lines
        end = json.loads(lines[-1], object_pairs_hook=unique) if lines else {}
        require(isinstance(end, dict), "invalid last record")
        require(end.get("event") != "failed", "test reported failure")
        done = end.get("event") == "passed"
        # Hash the bundle at the start and end, not every minute.
        total = check(lines, app=app if done or not last else None, progress=not done)
        if done:
            return total
        if total != last:
            emit(f"{end['utc']}  {total} probes, {end['elapsed']} seconds observed")
            last = total
        pause(60)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    parser.add_argument("--app", type=Path, help="compare all five starting hashes with this app bundle")
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--watch", action="store_true",
                      help="after the first probe, check every minute until a verified pass or error")
    mode.add_argument("--progress", action="store_true",
                      help="check a fresh partial run only, without certifying completion")
    args = parser.parse_args()
    try:
        if args.watch:
            total = watch(args.log, args.app, emit=lambda line: print(line, flush=True))
        else:
            with args.log.open(encoding="utf-8") as lines:
                total = check(lines, app=args.app, progress=args.progress)
    except (OSError, ValueError) as error:
        parser.exit(1, f"Invalid endurance evidence: {error}\n")
    if args.progress:
        print(f"In progress with {total} valid probes. A seven-day pass is still pending.")
    else:
        print(f"Verified a complete endurance log with {total} probes.")
    if args.app:
        print("All five runtime digests match the supplied app.")
