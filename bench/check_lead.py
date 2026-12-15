#!/usr/bin/env python3
"""Check whether Bolt strictly led every matched metric in a full native trial."""
import argparse
from pathlib import Path

if __package__:
    from .host_info import tunnel_policy
    from .native_report import LABELS, TITLES, combine, comparisons, load
else:
    from host_info import tunnel_policy
    from native_report import LABELS, TITLES, combine, comparisons, load


def repeatability(trials, peer):
    """Keep whole trials together when checking sensitivity to any one guest."""
    if len(trials) < 3:
        raise ValueError("need at least three trials to omit one at a time")
    combined = combine(trials)  # Validate all settings and unique trial IDs first.

    def score(trial):
        return list(comparisons(trial[1], trial[2], peer))

    yield "Combined", score(combined)
    for i, trial in enumerate(trials):
        yield f"Trial {i + 1}", score(trial)
    for i in range(len(trials)):
        yield f"Omit trial {i + 1}", score(combine(trials[:i] + trials[i + 1:]))


def show_repeatability(cases):
    def count(items):
        return f"{sum(row[-1] for row in items)}/{len(items)}"

    failed = False
    for title, rows in cases:
        api = [r for r in rows if " API " in r[0]]
        cli = [r for r in rows if " CLI " in r[0]]
        print(f"{title:16} {count(rows):7} API {count(api):7} CLI {count(cli)}")
        for label, a, b, ahead in rows:
            if not ahead:
                print(f"  {'Tie' if a == b else 'Behind'}  {label}  Bolt {a}  peer {b}")
                failed = True
    return int(failed)


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directories", type=Path, nargs="+")
    parser.add_argument("--peer", choices=("kiri", "docker"), default="kiri")
    parser.add_argument("--repeatability", action="store_true",
                        help="require a clean lead individually, pooled and with each trial omitted")
    args = parser.parse_args(argv)
    try:
        trials = [load(d) for d in args.directories]
        matrix, serial, rates, _, _ = combine(trials)
    except (ValueError, OSError, KeyError, TypeError, IndexError) as error:
        parser.error(f"invalid trial ({error})")
    if args.peer not in matrix["engines"]:
        parser.error(f"{LABELS[args.peer]} did not run")
    if not {1, 2, 4, 8}.issubset(matrix["levels"]) or matrix["runs"] < 100 or matrix["repeats"] < 3:
        parser.error("need 1, 2, 4 and 8 clients, at least 100 runs and three repeats")
    name = LABELS[args.peer]
    if args.repeatability:
        if len(trials) < 3:
            parser.error("need at least three trials for --repeatability")
        print(f"Bolt wins against {name} on {matrix['host']['kernel']}")
        if policy := tunnel_policy(matrix["host"]):
            print(policy)
        return show_repeatability(repeatability(trials, args.peer))
    rows = list(comparisons(serial, rates, args.peer))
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
