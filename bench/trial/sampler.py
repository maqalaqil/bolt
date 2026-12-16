"""Print what the server, everything below it, the journal and the writeback
threads waited for, if it took over 8 ms. One JSON object per line."""
import json, os, sys, time

root = int(sys.argv[1])
since = {}


def read(path):
    try:
        with open(path) as file:
            return file.read()
    except OSError:
        return ""


def state(pid):
    text = read(f"/proc/{pid}/stat")
    return text.rsplit(")", 1)[1].split()[0] if text else ""


def stack(pid):
    return " < ".join(line.split()[1].split("+")[0] for line in read(f"/proc/{pid}/stack").splitlines())


def below(pid, depth=3):
    try:
        tasks = os.listdir(f"/proc/{pid}/task")
    except OSError:
        return
    for task in tasks:
        for child in read(f"/proc/{pid}/task/{task}/children").split():
            yield child
            if depth:
                yield from below(child, depth - 1)


def name(pid):
    return (read(f"/proc/{pid}/cmdline").replace("\0", " ") or read(f"/proc/{pid}/comm")).strip()[-40:]


kernel, checked = [], 0
last = time.monotonic()
while os.path.exists(f"/proc/{root}/stat"):
    now = time.monotonic()
    if now - last > 0.02:
        print(json.dumps(dict(at=last, ms=(now - last) * 1e3, who="SAMPLER itself did not run", stack="")), flush=True)
    if now - checked > 2:
        checked, kernel = now, [p for p in os.listdir("/proc") if p.isdigit() and read(f"/proc/{p}/comm").startswith(("jbd2", "kworker/u"))]
    live = set()
    mode = state(root)
    waits = stack(root) if mode == "S" else ""
    found = [(str(root), mode == "D" or bool(waits) and "poll" not in waits, "SERVER")]
    found += [(pid, state(pid) == "D", "below") for pid in below(root)] + [(pid, state(pid) == "D", "kernel") for pid in kernel]
    for pid, blocked, kind in found:
        if not blocked:
            continue
        live.add(pid)
        entry = since.setdefault(pid, dict(at=now, kind=kind, stack=None))
        if entry["stack"] is None and now - entry["at"] > 0.004:
            entry["stack"], entry["who"] = stack(pid), f"{kind} {pid} {name(pid)}"
    for pid in [pid for pid in since if pid not in live]:
        entry = since.pop(pid)
        if entry["stack"] is not None and now - entry["at"] > 0.008:
            print(json.dumps(dict(at=entry["at"], ms=(now - entry["at"]) * 1e3, who=entry["who"], stack=entry["stack"])), flush=True)
    last = now
    time.sleep(0.0005)
