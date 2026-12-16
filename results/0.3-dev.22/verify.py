#!/usr/bin/env python3
"""Audit dev.22 release binaries, scored trials, preflights and separate phase measurements."""
import argparse
from hashlib import sha256
import json
import math
from pathlib import Path
import runpy
import statistics
import sys

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
sys.path.insert(0, str(ROOT))
from bench import check_sustained, native_report
from bench.idle.quiet import idle

prior = runpy.run_path(str(ROOT / "results/0.3-dev.21-idle/verify.py"))
require, read = prior["require"], prior["read"]
independent = runpy.run_path(str(ROOT / "results/0.3-dev.21/independent.py"))
FOLDERS, VERSIONS = prior["FOLDERS"], prior["VERSIONS"]
COMMIT = "6afd07c4488c35e76276d97495026a1ea2ac3a03"
VERSIONS = dict(VERSIONS, bolt="0.3.0-dev.22")
RUNS = {"fixed": "49902690315", "repeat": "49902695442", "paired": "49902702446"}
BINARY = "5e8252f745ca7a46cca9b9e46e154a440767d1147ffdd82dee36451dce439988"
ARCHIVE = "da415f1a2e1f9172aa6988121773301f38912d8fa1e696728c42e9acb04f23a5"
IMAGE = "20261213.219.1"
KERNEL = "6.8.0-1077-azure"
NOTES = "bab155f8b7ea5f8502038c0de0063f374bcd778577dea97c149126730887ae05"


def digest(path):
    return sha256(path.read_bytes()).hexdigest()


def preflight(path, group, series, i):
    p = read(path / "preflight.json")
    require(p["run"] == RUNS[group] and p["trial"] == i and p["series"] == series
            and p["build"] == "dev.22"
            and p["commit"] == COMMIT and p["cpus"] == 4 and p["cpu"]["CPU part"], path)
    require(1 <= len(p["windows"]) <= 6, path)
    for n, window in enumerate(p["windows"], 1):
        observed = idle(window["before"], window["after"])
        require(window["seconds"] >= 30 and observed == window["idle"]
                and (observed >= .95) == (n == len(p["windows"])), path)
    if group == "fixed":
        require(p["image"] == IMAGE and p["kernel"] == KERNEL
                and p["kernel_notes_sha256"] == NOTES, path)
    hashes = [line.split()[0] for line in (path / "bolt.sha256").read_text().splitlines()]
    require(len(hashes) == (2 if group == "paired" else 1), path)
    if series == "phases":
        require(hashes[0] == prior["RELEASE"], path)
    require(hashes[-1] == BINARY, path)
    return p, hashes[-1]


def diagnostic(path):
    data = read(path / "phases.json")
    require(data["fields_ns"] == ["total", "create", "start", "wait", "remove"], path)
    builds = ["dev.21", "dev.22"]
    plan = [(i, name) for i in range(6) for name in builds[::1 if i % 2 == 0 else -1]]
    require([(b["pair"], b["build"]) for b in data["blocks"]] == plan, path)
    result = {}
    for build in builds:
        samples = []
        for b in data["blocks"]:
            if b["build"] != build:
                continue
            require(len(b["warmups"]) == 5 and len(b["samples"]) == 1200, path)
            for row in b["warmups"] + b["samples"]:
                require(len(row) == 5 and all(type(n) is int and n > 0 for n in row)
                        and row[0] >= sum(row[1:]), path)
            samples.extend(b["samples"])
        result[build] = describe(samples)
    return result


def describe(samples):
    def stats(column):
        times = sorted(row[column] / 1e6 for row in samples)
        return dict(median=statistics.median(times), p99=times[math.ceil(len(times)*.99)-1],
                    maximum=max(times), over10=sum(t > 10 for t in times))
    return dict(total=stats(0), start=stats(2))


def trial(path, meta, binary, series):
    raw = read(path / "throughput.json")
    short = series == "short"
    engines = ["bolt", "docker", "kiri"] if short else ["bolt", series]
    independent["load_trial"](path, engines, short)
    host = raw["host"]
    require(host["kernel"] == meta["kernel"] and host["cpus"] == 4
            and host["arch"] == "aarch64" and raw["network"] == "none", path)
    for name in engines:
        e = raw["engines"][name]
        require(e["version"] == VERSIONS[name] and e["diff_ids"] == [prior["LAYER"]], path)
    order = []
    for i, level in enumerate(raw["levels"]):
        for j, work in enumerate(("true", "shell")):
            for r in range(raw["repeats"]):
                n = (i+j+r) % len(engines)
                order.extend((e, work, level, r) for e in engines[n:]+engines[:n])
    require(order == [(b["engine"], b["workload"], b["level"], b["repeat"]) for b in raw["blocks"]], path)
    for b in raw["blocks"]:
        times, ns = b["raw_ms"], b["elapsed_ns"]
        require(max(times)*1e6 <= ns+1 and sum(times)*1e6 <= b["level"]*ns+len(times), path)
        if not short:
            require(b["idle_ns"] >= 500_000_000 and b["bolt_idle"]["network_fds"] == 0
                    and b["bolt_idle"]["fds"] <= b["bolt_before"]["fds"] + 1, path)
    if short:
        native_report.load(path)
    else:
        setup = read(path / "setup.json")
        require(setup["source_commit"] == COMMIT and setup["bolt_sha256"] == binary
                and setup["host"] == host and setup["layer"] == prior["LAYER"]
                and setup["kernel_sha256"] == meta["kernel_notes_sha256"], path)
        check_sustained.read_guest(path, series)
    return raw["nonce"]


def compute(here):
    report = {}
    nonces = set()
    for group in RUNS:
        info = report[group] = {"machines": []}
        phases = group == "paired"
        if phases:
            info["diagnostics"] = []
        else:
            info["scores"] = {"kiri": [0]*3, "docker": [0]*3}
            info["target"] = []
        for series, sub in ({"phases": ""} if phases else FOLDERS).items():
            paths = []
            for i in range(1, 4):
                path = here / group / sub / f"trial-{i}"
                p, binary = preflight(path, group, series, i)
                info["machines"].append(dict(series=series, trial=i, kernel=p["kernel"], image=p["image"],
                    cpu=p["cpu"], idle=p["windows"][-1]["idle"], binary=binary, attempt=p["attempt"]))
                if phases:
                    info["diagnostics"].append(diagnostic(path))
                    continue
                nonce = trial(path, p, binary, series)
                require(nonce and nonce not in nonces, path)
                nonces.add(nonce)
                paths.append(path)
                if series == "kiri":
                    rows = read(path / "throughput.json")["blocks"]
                    info["target"].append({b["engine"]: max(b["raw_ms"]) for b in rows
                                           if b["level"] == 1 and b["workload"] == "true"})
            if phases:
                continue
            for peer, scores in prior["scores"](series, paths).items():
                info["scores"][peer] = [a+b for a, b in zip(info["scores"][peer], scores)]
            if group == "fixed":
                setup = read(here / group / sub / "setup.json")
                require(setup["bolt_sha256"] == binary and setup["source_commit"] == COMMIT
                        and setup["versions"] == VERSIONS and setup["layer"] == prior["LAYER"]
                        and all(read(p / "throughput.json")["host"] == setup["host"] for p in paths), sub)
                calc = prior["short_jobs"](paths) if series == "short" else prior["sustained"](paths, series)
                require(calc == read(here / group / sub / "summary.json"), sub)
        if group == "fixed":
            machines = info["machines"]
            require(all(m["cpu"] == machines[0]["cpu"] and m["binary"] == machines[0]["binary"]
                        for m in machines), "fixed hosts or binaries differ")
    paired = {}
    for build in ("dev.21", "dev.22"):
        observations = [sample for path in sorted((here / "paired").glob("trial-*/phases.json"))
                        for block in read(path)["blocks"] if block["build"] == build
                        for sample in block["samples"]]
        require(len(observations) == 21600, "incomplete paired diagnostics")
        paired[build] = describe(observations)
    report["paired"]["pooled"] = paired
    return report


def verify(args):
    inventory = sorted(f"{digest(p)}  {p.relative_to(HERE)}" for p in HERE.rglob("*")
                       if p.is_file() and p != HERE / "SHA256SUMS" and "__pycache__" not in p.parts)
    require(inventory == sorted((HERE / "SHA256SUMS").read_text().splitlines()), "checksum or file set changed")
    if args.archive:
        import tarfile
        require(digest(args.archive) == ARCHIVE, "archive digest mismatch")
        with tarfile.open(args.archive, "r:gz") as tar:
            with tar.extractfile("bolt-0.3.0-dev.22-linux-aarch64/bolt") as binary:
                require(sha256(binary.read()).hexdigest() == BINARY, "engine digest mismatch")
        print("Verified published archive and extracted executable.")
    summary = compute(HERE)
    require(summary == read(HERE / "review.json"), "review mismatch")
    clean = True
    for group in ("fixed", "repeat"):
        print(group, summary[group]["scores"])
        clean &= all(n == 84 for scores in summary[group]["scores"].values() for n in scores)
    for series, sub in FOLDERS.items():
        report = read(HERE / "fixed" / sub / "summary.json")
        for samples in (report["peers"].values() if series == "short" else [report["samples"]]):
            clean &= all(row["bolt_ahead"] for item in samples.values() for row in item["comparisons"])
    print("Verified 280,800 scored jobs and 43,200 separate diagnostic jobs.")
    return clean


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--strict", action="store_true", help="also reject any tied or lost comparison")
    parser.add_argument("--archive", type=Path, help="also verify the published Linux ARM64 tarball and engine")
    args = parser.parse_args()
    sys.exit(int(not verify(args) and args.strict))
