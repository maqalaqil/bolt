# Bolt, Kiri Lite and Docker on default LinuxKit

Bolt 0.3.0-dev.13 led **44/44** pooled comparisons against Kiri Lite 0.3.3 and **44/44** against Docker Engine 29.10.2. Three fresh guests completed **25,200 timed jobs** in total. Every guest contributed 2,800 jobs per engine. Bolt also led all 44 comparisons against each peer in every guest and every two-guest subset.

[Combined HTML](Bolt-benchmarks.html) · [Setup and executable hashes](setup.json) · [Unrounded comparisons](summary.json) · [Checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/a731ffee09424828ae294e42c32b36b7d173daf0)

## How stable were the results?

Each entry counts strict Bolt wins over one peer. The last three rows recompute the numbers after removing one whole guest. Those subsets overlap. They show sensitivity to a single guest and provide no independent replications.

| Sample | Start UTC | vs Kiri Lite | API | CLI | vs Docker | API | CLI |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 1](trial-1/Bolt-benchmarks.html) | 2026-12-15 15:13:58 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 2](trial-2/Bolt-benchmarks.html) | 2026-12-15 15:15:43 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 3](trial-3/Bolt-benchmarks.html) | 2026-12-15 15:17:33 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 1 | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 2 | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 3 | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |

## Every tie and loss

No ties or losses in these three guests, their pooled result or the two-guest subsets.

## Pooled latency and throughput

Each cell lists **Bolt / Kiri Lite / Docker** in that order. The serial rows pool 300 jobs per engine. Each fixed-client row pools 900 jobs per engine. Only fixed-client rows contribute to the throughput ranking.

| Command | Interface | Median (ms) | p95 (ms) | p99 (ms) | Jobs/s |
| --- | --- | ---: | ---: | ---: | ---: |
| No-op | API serial | 1.1547 / 2.2270 / 50.7296 | 1.4143 / 2.6219 / 60.1494 | 1.6584 / 3.8169 / 67.5727 | — |
| No-op | CLI serial | 1.0425 / 11.6074 / 60.5738 | 1.2345 / 13.4534 / 71.4233 | 1.3055 / 14.7480 / 75.2851 | — |
| No-op | API, 1 client | 0.9822 / 1.9415 / 50.9992 | 1.3580 / 3.4733 / 60.4128 | 2.7979 / 6.5860 / 67.1979 | 952.9 / 461.9 / 19.7 |
| No-op | API, 2 clients | 1.3573 / 2.8692 / 48.9216 | 1.8715 / 6.1030 / 61.3750 | 4.8571 / 9.1898 / 67.3861 | 1,379.4 / 612.3 / 40.5 |
| No-op | API, 4 clients | 2.5070 / 5.4757 / 53.6061 | 4.3115 / 13.5087 / 72.7280 | 6.6792 / 17.8886 / 97.6540 | 1,473.4 / 592.7 / 71.5 |
| No-op | API, 8 clients | 4.1236 / 11.3810 / 85.3584 | 7.7124 / 17.9483 / 106.9580 | 9.1477 / 24.0240 / 116.0087 | 1,731.2 / 639.5 / 91.1 |
| Shell check | API serial | 1.2123 / 2.3071 / 50.2843 | 1.4756 / 2.6414 / 60.6157 | 1.6361 / 2.9677 / 65.0588 | — |
| Shell check | CLI serial | 1.1287 / 11.8034 / 61.0562 | 1.3344 / 13.6333 / 70.9673 | 1.4939 / 16.2270 / 76.5274 | — |
| Shell check | API, 1 client | 1.0000 / 2.0023 / 51.0031 | 1.5505 / 3.1499 / 61.6339 | 2.8842 / 6.1479 / 65.2650 | 915.0 / 442.0 / 19.6 |
| Shell check | API, 2 clients | 1.4556 / 2.9424 / 50.9063 | 2.1392 / 5.7229 / 63.4766 | 4.8149 / 7.8431 / 71.5010 | 1,264.6 / 618.9 / 39.0 |
| Shell check | API, 4 clients | 2.5903 / 5.5350 / 51.4956 | 5.0130 / 10.6123 / 62.8809 | 6.7175 / 15.9039 / 66.3524 | 1,413.4 / 629.0 / 76.6 |
| Shell check | API, 8 clients | 4.5230 / 12.7301 / 88.3722 | 8.3523 / 19.8280 / 113.8840 | 10.1028 / 30.0964 / 146.9907 | 1,596.0 / 571.2 / 86.4 |

## Method and reproduction

The same Apple M4 Max hosted three successive LinuxKit 6.12.76 ARM64 guests. Each had four virtual CPUs, 2 GiB RAM and tmpfs storage. All three used the default tunnel setting before and after the suite. A fresh network namespace had loopback and nine fallback tunnel interfaces. All engines used the same cached Alpine layer with external networking disabled. A non-root user drove the benchmark, using the Docker CLI for Docker and Kiri.

The commands were a no-op and a shell write and readback check. API timers span create, start, wait and removal acknowledgement over Unix sockets. The CLI includes process startup and captured output with removal requested. Serial API order rotates, and CLI order is shuffled using seed 42. At each client count the benchmark rotates the first engine across three blocks of 100 jobs, with five untimed warmups per worker per block. Clients issue the next job as soon as the previous one finishes. There is no extra cooldown between blocks.

The checker compares median, p95 and p99 for twelve matched rows, plus throughput for eight fixed-client rows. It uses unrounded observations, nearest-rank percentiles and total jobs divided by summed timed block durations. Lower times and higher rates win. Ties do not count as strict wins. The HTML first-place table credits tied leaders.

The clock excludes VM startup, image pulls, daemon startup and later resource reclamation. Internal preparation and cleanup may overlap later jobs. The engines provide different features. These short jobs on one host cannot establish general application performance or service readiness.

To repeat the measurements, follow the [native benchmark guide](../../../docs/benchmarking.md) in three fresh guests. Start Docker and Kiri before running the command in each guest.

```bash
RUNS=100 WARMUPS=5 REPEATS=3 LEVELS=1,2,4,8 bash bench/native.sh
```

To verify the published data from the repository root, use Bash. The strict checker exits with status 1 for a tie or loss in any included comparison.

```bash
d=results/0.3-dev.13/stock
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_lead.py "$d"/trial-{1..3} --peer kiri --repeatability
python3 bench/check_lead.py "$d"/trial-{1..3} --peer docker --repeatability
python3 bench/native_report.py "$d"/trial-1 --combine "$d"/trial-{2,3} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' --output "$d"/Bolt-benchmarks.html
```
