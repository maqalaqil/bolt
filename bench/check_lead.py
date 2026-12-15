#!/usr/bin/env python3
"""Check whether Bolt strictly led every matched metric in a full native trial."""
import argparse
from pathlib import Path

if __package__:
    from .host_info import tunnel_policy
    from .native_report import LABELS, TITLES, combine, load
else:
    from host_info import tunnel_policy
    from native_report import LABELS, TITLES, combine, load


def comparisons(serial, rates, peer):
    """Yield the per-metric gaps without rounding or pooling client counts."""
    for work, title in TITLES.items():
        groups = [(f"{method} serial", rows[work]) for method, rows in serial.items()]
        for level in sorted({r["level"] for r in rates[work]}):
            groups.append((f"API clients={level}", [r for r in rates[work] if r["level"] == level]))
        for label, rows in groups:
            by_engine = {r["engine"]: r for r in rows}
            bolt, other = by_engine["bolt"], by_engine[peer]
            for key in ("median_ms", "p95_ms", "p99_ms", "jobs_per_sec"):
                if key == "jobs_per_sec" and "level" not in bolt:
                    continue
                a, b = bolt[key], other[key]
                ahead = a > b if key == "jobs_per_sec" else a < b
                yield f"{title} {label} {key}", a, b, ahead


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directories", type=Path, nargs="+")
    parser.add_argument("--peer", choices=("kiri", "docker"), default="kiri")
    args = parser.parse_args(argv)
    try:
        matrix, serial, rates, _, _ = combine([load(d) for d in args.directories])
    except (ValueError, OSError, KeyError, TypeError, IndexError) as error:
        parser.error(f"invalid trial ({error})")
    if args.peer not in matrix["engines"]:
        parser.error(f"{LABELS[args.peer]} did not run")
    if not {1, 2, 4, 8}.issubset(matrix["levels"]) or matrix["runs"] < 100 or matrix["repeats"] < 3:
        parser.error("need 1, 2, 4 and 8 clients, at least 100 runs and three repeats")
    rows = list(comparisons(serial, rates, args.peer))
    name = LABELS[args.peer]
    misses = 0
    for label, a, b, ahead in rows:
        if not ahead:
            misses += 1
            print(f"{'Tie' if a == b else 'Behind'}  {label}  Bolt {a}  {name} {b}")
    if policy := tunnel_policy(matrix["host"]):
        print(policy)
    print(f"Bolt led {len(rows) - misses}/{len(rows)} comparisons against {name} "
          f"on {matrix['host']['kernel']}.")
    return int(misses != 0)


if __name__ == "__main__":
    raise SystemExit(main())
