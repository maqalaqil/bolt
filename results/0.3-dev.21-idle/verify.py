#!/usr/bin/env python3
"""Verify the two hosted ARM64 series offline. --strict also rejects ties and losses."""
import argparse
from hashlib import sha256
import json
from pathlib import Path
import sys

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1]))
from bench import check_lead, check_sustained, native_report, throughput
from bench.idle.quiet import idle

RELEASE = "16bc2020b8e0ade52e7d60e3d60377bb69f6f84aead7786ea7db8591dc256ddc"
LAYER = "sha256:2ba6e0c6091bbf5f0d106ec673cfd4cd0fa5911f75f632ea149b3a81e4dad65d"
VERSIONS = {"bolt": "0.3.0-dev.21", "docker": "29.10.2", "kiri": "0.3.3"}
FOLDERS = {"short": "stock", "kiri": "stress", "docker": "docker-stress"}
FIRST = ("49808917129", "3804cba797cfd7667924b2b66936fc4a9fac7f87")
PINNED = ("49809180221", "8db589295b37f0fadfa79fb5a033dacd160aace3")


def read(path):
    return json.loads(path.read_text())


def require(ok, why):
    if not ok:
        raise ValueError(why)


def validate(path, series, number, run):
    meta = read(path / "preflight.json")
    require((meta["run"], meta["commit"]) == run and meta["series"] == series
            and meta["trial"] == number and meta["build"] == "dev.21", path)
    require(1 <= len(meta["windows"]) <= 6, path)
    for i, window in enumerate(meta["windows"], 1):
        fraction = idle(window["before"], window["after"])
        require(fraction == window["idle"] and window["seconds"] >= 30
                and (fraction >= .95) == (i == len(meta["windows"])), path)
    require((path / "bolt.sha256").read_text().split()[0] == RELEASE, path)
    raw = read(path / "throughput.json")
    short = series == "short"
    engines = ["bolt", "docker", "kiri"] if short else ["bolt", series]
    host = raw["host"]
    require(host["arch"] == "aarch64" and host["cpus"] == meta["cpus"] == 4, path)
    if run == PINNED:
        require(meta["image"] == "20261213.219.1" and meta["kernel"] == host["kernel"]
                and meta["kernel_notes_sha256"] == "bab155f8b7ea5f8502038c0de0063f374bcd778577dea97c149126730887ae05",
                path)
    require(raw["selected"] == engines and raw["complete"] is True and raw["network"] == "none"
            and raw["runs"] == (100 if short else 1200) and raw["repeats"] == (3 if short else 1)
            and raw["levels"] == [1, 2, 4, 8] and raw["warmups_per_worker"] == 5, path)
    for name in engines:
        info = raw["engines"][name]
        require(info["version"] == VERSIONS[name] and info["diff_ids"] == [LAYER], path)
    order = []
    for i, n in enumerate(raw["levels"]):
        for j, work in enumerate(("true", "shell")):
            for r in range(raw["repeats"]):
                first = (i + j + r) % len(engines)
                order.extend((e, work, n, r) for e in engines[first:] + engines[:first])
    require(order == [(b["engine"], b["workload"], b["level"], b["repeat"]) for b in raw["blocks"]], path)
    for block in raw["blocks"]:
        ns = block["elapsed_ns"]
        times = block["raw_ms"]
        require(max(times) * 1e6 <= ns + 1 and sum(times) * 1e6 <= block["level"] * ns + len(times), path)
        if not short:
            require(block["idle_ns"] >= 500_000_000 and block["bolt_idle"]["network_fds"] == 0, path)
    if short:
        native_report.load(path)
    else:
        setup = read(path / "setup.json")
        require(setup["kernel_sha256"] == meta["kernel_notes_sha256"] and setup["layer"] == LAYER
                and setup["bolt_sha256"] == RELEASE, path)
        check_sustained.read_guest(path, series)
    return raw["nonce"], host


def sustained(paths, peer):
    result = {}
    for label, blocks in check_sustained.samples(paths, peer):
        ids = [i for i in range(1, 4) if label == "Combined" or label == f"Guest {i}"
               or (label.startswith("Omit") and label != f"Omit guest {i}")]
        rows = [dict(command=w, clients=n, metric=m, bolt=a, peer=b, bolt_ahead=won)
                for w, n, m, a, b, won in check_sustained.comparisons(blocks, peer)]
        metrics = {}
        for name in ("bolt", peer):
            metrics[name] = {}
            for w, n in check_sustained.CELLS:
                selected = [group[name, w, n] for group in blocks]
                values = throughput.summary(selected)
                del values["block_jobs_per_sec"]
                values["elapsed_ns"] = sum(b["elapsed_ns"] for b in selected)
                values["max_ms"] = max(max(b["raw_ms"]) for b in selected)
                metrics[name][f"{w}-{n}"] = values
        leads = {m: sum(r["bolt_ahead"] for r in rows if r["metric"] == m) for m in check_sustained.METRICS}
        ties = {m: sum(r["bolt"] == r["peer"] for r in rows if r["metric"] == m) for m in check_sustained.METRICS}
        result[label] = dict(included_guests=ids, metrics=metrics, comparisons=rows, strict_leads=leads, ties=ties)
    return dict(peer=peer, total_timed_jobs=57600, jobs_per_engine=28800, samples=result)


def short_jobs(paths):
    trials = [native_report.load(path) for path in paths]
    peers = {}
    for peer in ("kiri", "docker"):
        peers[peer] = {}
        for label, values in check_lead.repeatability(trials, peer):
            rows = [dict(metric=k, bolt=a, peer=b, bolt_ahead=won) for k, a, b, won in values]
            peers[peer][label] = dict(wins=sum(v[-1] for v in values), total=44, comparisons=rows)
    return dict(total_timed_jobs=25200, jobs_per_engine=8400, peers=peers)


def scores(series, paths):
    if series == "short":
        trials = [native_report.load(p) for p in paths]
        return {peer: [sum(row[-1] for row in native_report.comparisons(t[1], t[2], peer))
                       for t in trials] for peer in ("kiri", "docker")}
    return {series: [sum(row[-1] for row in check_sustained.comparisons(
        [check_sustained.read_guest(p, series)[3]], series)) for p in paths]}


def review():
    info = {"first": {"kiri": [0]*3, "docker": [0]*3}}
    fractions = []
    for series, folder in FOLDERS.items():
        for i in range(1, 4):
            trial = HERE / "first" / folder / f"trial-{i}"
            for peer, wins in scores(series, [trial]).items():
                info["first"][peer][i-1] += wins[0]
            preflight = read(HERE / folder / f"trial-{i}" / "preflight.json")
            fractions.append(preflight["windows"][-1]["idle"] * 100)
    info.update(kernel=preflight["kernel"], idleMin=min(fractions), idleMax=max(fractions))
    return info


def verify():
    expected = (HERE / "SHA256SUMS").read_text().splitlines()
    actual = sorted(f"{sha256(p.read_bytes()).hexdigest()}  {p.relative_to(HERE)}"
                    for p in HERE.rglob("*") if p.is_file() and p != HERE / "SHA256SUMS"
                    and "__pycache__" not in p.parts)
    require(actual == sorted(expected), "file list or checksum mismatch")
    nonces = set()
    cpu = read(HERE / "stock/trial-1/preflight.json")["cpu"]
    require(cpu.get("CPU part"), "CPU model not recorded")
    clean = True
    for root, run in [(HERE / "first", FIRST), (HERE, PINNED)]:
        totals = {peer: [0, 0, 0] for peer in ("kiri", "docker")}
        environment = None
        for series, folder in FOLDERS.items():
            paths = [root / folder / f"trial-{i}" for i in (1, 2, 3)]
            for i, path in enumerate(paths, 1):
                nonce, host = validate(path, series, i, run)
                require(nonce and nonce not in nonces, "missing or repeated trial identifier")
                nonces.add(nonce)
                if run == PINNED:
                    require(read(path / "preflight.json")["cpu"] == cpu, "CPU details changed")
                    environment = environment or host
                    require(host == environment, "host metadata changed")
            for peer, counts in scores(series, paths).items():
                totals[peer] = [a + b for a, b in zip(totals[peer], counts)]
            if run == PINNED:
                setup = read(root / folder / "setup.json")
                require(setup["bolt_sha256"] == RELEASE and setup["versions"] == VERSIONS
                        and setup["host"] == environment, "incorrect group metadata")
                report = short_jobs(paths) if series == "short" else sustained(paths, series)
                require(report == read(root / folder / "summary.json"), "incorrect scores")
                for samples in (report["peers"].values() if series == "short" else [report["samples"]]):
                    clean &= all(row["bolt_ahead"] for item in samples.values() for row in item["comparisons"])
        print(run[0], "individual scores out of 84", totals)
        clean &= all(score == 84 for values in totals.values() for score in values)
    require(read(HERE / "review.json") == review(), "incorrect website summary")
    print("Verified 280,800 measured jobs on 18 fresh runners.")
    return clean


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--strict", action="store_true", help="also fail on any tie or loss")
    args = parser.parse_args()
    sys.exit(int(not verify() and args.strict))
