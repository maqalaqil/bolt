# Bolt 0.2.0-dev · 14 December 2026

Open [the offline HTML report](Bolt-benchmarks.html) locally for the individual timings and p95 values. Recompute the summaries and regenerate both reports with `python3 bench/report.py` at the repository root.

## Three-engine trial under QEMU software emulation

Median elapsed time in milliseconds, 20 successes per cell after three warmups. Each engine used the same preloaded Alpine 3.22.8 filesystem, disabled external networking and ran one job at a time. A shell job checks for a clean filesystem, writes and reads a unique token, then verifies it.

| Workload | Bolt | Kiri Lite 0.3.3 | Docker Engine 29.10.2 |
| --- | ---: | ---: | ---: |
| [API · /bin/true](api.json) | 57.33 | 133.95 | 2,240.80 |
| [API · shell](api-shell.json) | 66.27 | 153.00 | 2,516.80 |
| [CLI · /bin/true](cli.json) | 45.81 | 636.63 | 2,792.99 |
| [CLI · shell](cli.json) | 50.63 | 588.07 | 2,750.02 |

The API trial rotates engine order. The same Python HTTP client issues create, start, wait and remove over a private Unix socket. The CLI trial shuffles launch order and includes process startup and output capture. Docker and Kiri use Docker CLI 29.10.2. Bolt runs the command directly. No Bolt pool was used for these comparisons.

The [guest log](console.txt) records versions and SHA-256 digests. This [emulated VM](../../bench/vm/README.md) used two virtual CPUs, 2,304 MiB of memory, Linux 6.12.117 and QEMU TCG. Emulation can skew relative performance, particularly CLI startup. All three engines took longer on this run than in the [previous experiment](../README.md). Host load was uncontrolled. Use repeated, paired native trials before drawing conclusions about regressions or production speed.

## Separate native Linux trial

The x86-64 host ran Linux 6.18.64. Its Unix socket restrictions prevented a native three-engine trial. Timings across these two environments are incommensurate.

| Bolt only | Statistic | Time |
| --- | --- | ---: |
| [CLI · /bin/true](native.json) | Median of 200 | 3.119 ms |
| [CLI · shell](native.json) | Median of 200 | 3.293 ms |
| [Pool · dispatch to observed exec](pool.json) | Median of 200 | 0.333 ms |
| [Pool · batch including preparation and refill](pool.json) | Mean per job | 2.892 ms |

The batch completed 200 of 200 jobs in 578.48 ms, or 345.7 jobs/s. The four slots hold prepared, single-use workers and jobs execute sequentially. Dispatch timing omits preparation. The pool output contains aggregate statistics. The CLI data contains the individual samples. See [pool timing definitions](../../docs/pool.md).

## Reproduction

The measured Rust sources have Git tree ID `1d97fef6e6a91ff34c674eedf8427da76b7a9719` for the src directory, before the subsequent API input-validation and image-error handling change. The same musl executable ran in both environments. See [the project instructions](../../README.md#repeat-the-benchmarks) for a native three-engine comparison on a suitable Linux machine.

For the pool trial, import the same uncompressed Alpine filesystem as bolt-local:bench, then run the following from the project root.

```bash
target/x86_64-unknown-linux-musl/release/bolt pool --size 4 --runs 200 bolt-local:bench /bin/true
```
