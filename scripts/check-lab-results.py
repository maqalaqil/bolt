"""Check a sanitized 14-environment release report without contacting the engine."""

import argparse
import json
import math
from pathlib import Path
import re
import sys


COUNT = 14


def unique_fields(pairs):
    result = dict(pairs)
    if len(result) != len(pairs):
        raise ValueError("duplicate JSON field")
    return result


def integer(value, expected):
    # In Python, False == 0 and True == 1.
    return type(value) is int and value == expected


def successful(sample):
    if not isinstance(sample, dict):
        return False
    seconds = sample.get("seconds")
    return (integer(sample.get("status"), 200) and integer(sample.get("curl"), 0)
            and sample.get("kind") == "valid-product"
            and type(seconds) in (float, int) and 0 <= seconds < math.inf)


def problems(report):
    if not isinstance(report, dict) or not isinstance(report.get("runs"), list):
        yield "missing runs"
        return
    for field in ("guest_sha256", "helper_sha256", "initrd_sha256"):
        digest = report.get(field)
        if not isinstance(digest, str) or not re.fullmatch("[0-9a-fA-F]{64}", digest):
            yield f"missing or invalid {field}"

    runs = report["runs"]
    seen = set()
    for row in runs:
        number = row.get("run") if isinstance(row, dict) else None
        if type(number) is not int or not 1 <= number <= COUNT or number in seen:
            yield "invalid or duplicate run number"
            continue
        seen.add(number)
        for flag in ("lab_healthy", "node_ready", "first_ready", "eventually_ready",
                     "verification", "clean"):
            if row.get(flag) is not True:
                yield f"run {number} failed or missing {flag}"
        pods = row.get("total_pods")
        if type(pods) is not int or pods < 1 or not integer(row.get("ready_pods"), pods):
            yield f"run {number} lacks a complete ready pod count"
        if not integer(row.get("controls_http_200"), 4):
            yield f"run {number} lacks four successful controls"
        samples = row.get("client_responses")
        if not isinstance(samples, list) or len(samples) < 2:
            yield f"run {number} needs first and follow-up responses"
        else:
            for index, sample in enumerate(samples):
                if not successful(sample):
                    stage = "first" if index == 0 else "follow-up"
                    yield f"run {number} failed or missing {stage} response"

    if len(seen) != COUNT or len(runs) != COUNT:
        yield f"expected one run each numbered 1 through {COUNT}"
    for key in ("clean_runs", "first_successes", "final_successes", "provisioned", "http_ok"):
        if not integer(report.get(key), COUNT):
            yield f"expected {COUNT} for {key}"
    if report.get("strict") is not True:
        yield "strict check did not pass"


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("report", type=Path, help="Sanitized aggregate JSON report")
    args = parser.parse_args()
    try:
        report = json.loads(args.report.read_text(encoding="utf-8"), object_pairs_hook=unique_fields)
    except (OSError, ValueError, RecursionError):
        parser.error("cannot read report or invalid JSON")
    errors = list(problems(report))
    if errors:
        print("\n".join(errors), file=sys.stderr)
        return 1
    print(f"Verified {COUNT} runs including first responses, follow-ups and cleanup flags.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
