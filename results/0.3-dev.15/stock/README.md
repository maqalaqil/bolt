# Bolt, Kiri Lite and Docker on default LinuxKit

Bolt 0.3.0-dev.15 led **44/44** pooled comparisons against Kiri Lite 0.3.3 and **44/44** against Docker Engine 29.10.2. Three fresh guests completed **25,200 timed jobs** in total. Every guest contributed 2,800 jobs per engine. Bolt also led all 44 comparisons against each peer in every guest and every two-guest subset.

[Combined HTML](Bolt-benchmarks.html) · [Setup and executable hashes](setup.json) · [Unrounded comparisons](summary.json) · [Checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/8efd363007070ca088c064e4e12b41cc70ebd0ce)

## How stable were the results?

Each entry counts strict Bolt wins over one peer. The last three rows recompute the numbers after removing one whole guest. Those subsets overlap. They show sensitivity to a single guest and provide no independent replications.

| Sample | Start UTC | vs Kiri Lite | API | CLI | vs Docker | API | CLI |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 1](trial-1/Bolt-benchmarks.html) | 2026-12-15 17:06:59 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 2](trial-2/Bolt-benchmarks.html) | 2026-12-15 17:18:26 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 3](trial-3/Bolt-benchmarks.html) | 2026-12-15 17:24:31 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 1 | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 2 | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 3 | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |

## Every tie and loss

No ties or losses in these three guests, their pooled result or the two-guest subsets.

## Pooled latency and throughput

Each cell lists **Bolt / Kiri Lite / Docker** in that order. The serial rows pool 300 jobs per engine. Each fixed-client row pools 900 jobs per engine. Only fixed-client rows contribute to the throughput ranking.

| Command | Interface | Median (ms) | p95 (ms) | p99 (ms) | Jobs/s |
| --- | --- | ---: | ---: | ---: | ---: |
| No-op | API serial | 1.0878 / 2.1696 / 49.8338 | 1.4320 / 2.4853 / 61.3588 | 2.0699 / 4.0680 / 65.8808 | — |
| No-op | CLI serial | 1.0385 / 11.7935 / 62.7653 | 1.9226 / 21.8908 / 96.8380 | 2.1724 / 23.6870 / 112.2442 | — |
| No-op | API, 1 client | 0.9202 / 1.8073 / 52.4922 | 1.8046 / 3.4197 / 75.9167 | 3.3393 / 6.1473 / 99.5121 | 896.1 / 452.2 / 18.3 |
| No-op | API, 2 clients | 1.2808 / 2.6113 / 48.7493 | 2.1410 / 6.8731 / 66.7986 | 4.8623 / 10.6677 / 84.9422 | 1,366.6 / 601.5 / 39.9 |
| No-op | API, 4 clients | 2.4509 / 5.3257 / 50.5817 | 5.9172 / 13.8526 / 95.4943 | 7.3710 / 20.8501 / 107.5997 | 1,299.0 / 569.0 / 68.2 |
| No-op | API, 8 clients | 4.2985 / 11.2555 / 77.6951 | 9.3765 / 22.0662 / 172.1636 | 11.7450 / 27.3173 / 220.3678 | 1,547.9 / 594.4 / 81.7 |
| Shell check | API serial | 1.1528 / 2.2077 / 50.2786 | 1.4128 / 2.4716 / 61.0051 | 1.7242 / 3.0097 / 64.6883 | — |
| Shell check | CLI serial | 1.1248 / 11.9274 / 61.4291 | 2.1329 / 21.5998 / 94.5170 | 2.4395 / 24.4771 / 101.7773 | — |
| Shell check | API, 1 client | 0.9106 / 1.8088 / 49.7663 | 1.4166 / 2.5000 / 59.5939 | 3.2840 / 5.4440 / 65.1812 | 955.5 / 508.5 / 20.2 |
| Shell check | API, 2 clients | 1.2784 / 2.6751 / 49.2009 | 3.0211 / 7.3778 / 80.6873 | 5.1357 / 9.3797 / 89.9010 | 1,272.8 / 547.4 / 37.7 |
| Shell check | API, 4 clients | 2.6154 / 5.3000 / 49.9909 | 5.7798 / 12.1509 / 90.3330 | 8.5624 / 16.5432 / 102.2767 | 1,305.5 / 610.0 / 68.7 |
| Shell check | API, 8 clients | 4.5920 / 11.7657 / 79.4721 | 10.1450 / 24.2914 / 155.8961 | 12.8369 / 27.8936 / 178.4619 | 1,481.6 / 539.1 / 86.4 |

## Method and reproduction

The same Apple M4 Max hosted three fresh LinuxKit 6.12.76 ARM64 guests. Each had four virtual CPUs, 2 GiB RAM and tmpfs storage. The three-engine trials were interleaved with separate sustained tests in fresh guests. All three used the default tunnel setting before and after the suite. A fresh network namespace had loopback and nine fallback tunnel interfaces. All engines used the same cached Alpine layer with external networking disabled. A non-root user drove the benchmark, using the Docker CLI for Docker and Kiri.

The commands were a no-op and a shell write and readback check. API timers span create, start, wait and removal acknowledgement over Unix sockets. The CLI includes process startup and captured output with removal requested. Serial API order rotates, and CLI order is shuffled using seed 42. At each client count the benchmark rotates the first engine across three blocks of 100 jobs, with five untimed warmups per worker per block. Clients issue the next job as soon as the previous one finishes. There is no extra cooldown between blocks.

The checker compares median, p95 and p99 for twelve matched rows, plus throughput for eight fixed-client rows. It uses unrounded observations, nearest-rank percentiles and total jobs divided by summed timed block durations. Lower times and higher rates win. Ties do not count as strict wins. The HTML first-place table credits tied leaders.

The clock excludes VM startup, image pulls, daemon startup and later resource reclamation. Internal preparation and cleanup may overlap later jobs. The engines provide different features. These short jobs on one host cannot establish general application performance or service readiness.

To repeat the measurements, follow the [native benchmark guide](../../../docs/benchmarking.md) in three fresh guests. Start Docker and Kiri before running the command in each guest.

```bash
RUNS=100 WARMUPS=5 REPEATS=3 LEVELS=1,2,4,8 bash bench/native.sh
```

To verify the published data from the repository root, use Bash. The strict checker exits with status 1 for a tie or loss in any included comparison.

```bash
d=results/0.3-dev.15/stock
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_lead.py "$d"/trial-{1..3} --peer kiri --repeatability
python3 bench/check_lead.py "$d"/trial-{1..3} --peer docker --repeatability
python3 bench/native_report.py "$d"/trial-1 --combine "$d"/trial-{2,3} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' --output "$d"/Bolt-benchmarks.html
```
