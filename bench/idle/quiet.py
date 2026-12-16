"""Check actual aggregate CPU idle ticks before timing. Keep all attempted windows."""
import json
import platform
import os
from pathlib import Path
import time


def ticks():
    # guest and guest_nice are already included in user and nice.
    return list(map(int, Path("/proc/stat").read_text().splitlines()[0].split()[1:9]))


def idle(before, after):
    delta = [y - x for x, y in zip(before, after)]
    if len(delta) != 8 or min(delta) < 0 or not sum(delta):
        raise ValueError("invalid CPU counters")
    return delta[3] / sum(delta)


def main():
    windows = []
    for _ in range(6):
        start = time.monotonic()
        before = ticks()
        time.sleep(30)
        after = ticks()
        duration = time.monotonic() - start
        fraction = idle(before, after)
        windows.append(dict(before=before, after=after, seconds=duration, idle=fraction))
        print(f"Preflight CPU idle {fraction:.2%}", flush=True)
        if fraction >= 0.95:
            break
    else:
        raise SystemExit("No quiet window within three minutes")
    fields = ("CPU implementer", "CPU architecture", "CPU variant", "CPU part", "CPU revision", "model name")
    cpu = {}
    for line in Path("/proc/cpuinfo").read_text().splitlines():
        key, _, value = line.partition(":")
        if key.strip() in fields:
            cpu[key.strip()] = value.strip()
    record = dict(cpu=cpu, kernel=platform.release(), windows=windows, cpus=os.cpu_count(), run=os.environ["GITHUB_RUN_ID"],
                  attempt=os.environ["GITHUB_RUN_ATTEMPT"], commit=os.environ["GITHUB_SHA"],
                  build=os.environ["BUILD"], series=os.environ["SERIES"], trial=int(os.environ["TRIAL"]),
                  kernel_notes_sha256=os.environ["NOTES"], image=os.environ["ImageVersion"])
    Path("preflight.json").write_text(json.dumps(record, indent=2) + "\n")


if __name__ == "__main__":
    main()
