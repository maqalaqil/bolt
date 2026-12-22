"""Validate a complete seven-day JSONL log from test-endurance.py offline."""
import argparse
from datetime import datetime, timezone
import json
from pathlib import Path
import re


WEEK = 7 * 24 * 3600
ARTIFACTS = ("guest.img", "initramfs", "vmlinuz", "bolt", "BoltGuest")


def require(ok, message):
    if not ok:
        raise ValueError(message)


def unique(pairs):
    obj = dict(pairs)
    require(len(obj) == len(pairs), "duplicate JSON field")
    return obj


def check(lines):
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
            hashes = row.get("sha256")
            for key in ARTIFACTS:
                digest = hashes.get(key) if isinstance(hashes, dict) else None
                require(isinstance(digest, str) and re.fullmatch("[a-f0-9]{64}", digest),
                        f"missing or invalid digest for {key}")
            previous = stamp
            continue

        require(stamp >= previous, "timestamps went backwards")
        number = row.get("probes")
        if event == "passed":
            require(elapsed >= seconds, "premature pass")
            require(type(number) is int and number == probes, "wrong final probe count")
            require(type(row.get("seconds")) is int and row["seconds"] == seconds,
                    "wrong final duration")
            passed = True
            continue

        require(event == "probe" and elapsed < seconds, "expected a single uninterrupted run")
        require(type(number) is int and number == probes + 1, "missing or duplicate probe")
        current, heartbeat, gap = row.get("elapsed"), row.get("count"), row.get("gap")
        minimum = interval if probes else 3
        require(type(gap) in (int, float) and minimum <= gap <= max(30, 2 * interval),
                "invalid observation gap")
        # Elapsed is truncated to seconds. Gap is the larger of monotonic
        # and wall-clock intervals rounded to hundredths of a second.
        require(type(current) is int and minimum <= current - elapsed <= gap + 1.01,
                "invalid elapsed time")
        wall = (stamp - previous).total_seconds()
        require(wall >= minimum - 1, "timestamps did not advance with probes")
        if probes:
            require(abs(max(wall, current - elapsed) - gap) <= 1.01,
                    "gap disagrees with timestamps")
        require(type(heartbeat) is int and heartbeat > count, "heartbeat stalled or reset")
        probes, elapsed, count, previous = number, current, heartbeat, stamp
    require(passed, "incomplete run")
    return probes


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("log", type=Path)
    args = parser.parse_args()
    try:
        with args.log.open(encoding="utf-8") as lines:
            total = check(lines)
    except (OSError, ValueError) as error:
        parser.exit(1, f"Invalid endurance evidence: {error}\n")
    print(f"Verified a complete endurance log with {total} probes.")
