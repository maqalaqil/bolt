# Bolt, Kiri Lite and Docker on default LinuxKit

Bolt 0.3.0-dev.17 led **44/44** pooled comparisons against Kiri Lite 0.3.3 and **44/44** against Docker Engine 29.10.2. Three fresh guests completed **25,200 timed jobs** in total. Every guest contributed 2,800 jobs per engine. Bolt also led all 44 comparisons against each peer in every guest and every two-guest subset.

[Combined HTML](Bolt-benchmarks.html) · [Setup and executable hashes](setup.json) · [Unrounded comparisons](summary.json) · [Checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/8df714a7eced9b55c4661c3f708013360c318a38)

## How stable were the results?

Each entry counts strict Bolt wins over one peer. The last three rows recompute the numbers after removing one whole guest. Those subsets overlap. They show sensitivity to a single guest and provide no independent replications.

| Sample | Start UTC | vs Kiri Lite | API | CLI | vs Docker | API | CLI |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 1](trial-1/Bolt-benchmarks.html) | 2026-12-15 19:23:24 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 2](trial-2/Bolt-benchmarks.html) | 2026-12-15 19:35:10 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 3](trial-3/Bolt-benchmarks.html) | 2026-12-15 19:41:16 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 1 | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 2 | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 3 | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |

## Every tie and loss

No ties or losses in these three guests, their pooled result or the two-guest subsets.

## Pooled latency and throughput

Each cell lists **Bolt / Kiri Lite / Docker** in that order. The serial rows pool 300 jobs per engine. Each fixed-client row pools 900 jobs per engine. Only fixed-client rows contribute to the throughput ranking.

| Command | Interface | Median (ms) | p95 (ms) | p99 (ms) | Jobs/s |
| --- | --- | ---: | ---: | ---: | ---: |
| No-op | API serial | 1.1389 / 2.1997 / 50.5361 | 1.4365 / 2.5776 / 60.1047 | 1.7490 / 2.9252 / 65.2136 | — |
| No-op | CLI serial | 1.0405 / 11.6633 / 60.6763 | 1.3185 / 14.4132 / 71.4173 | 1.5861 / 17.8327 / 77.9623 | — |
| No-op | API, 1 client | 0.9992 / 2.0186 / 50.9923 | 1.3474 / 3.2270 / 61.1996 | 3.3298 / 6.5541 / 66.8413 | 934.6 / 452.9 / 19.6 |
| No-op | API, 2 clients | 1.5202 / 3.2829 / 51.1713 | 2.2375 / 7.1519 / 64.9214 | 4.9804 / 10.1392 / 72.4093 | 1,241.9 / 553.1 / 38.7 |
| No-op | API, 4 clients | 2.6036 / 6.0250 / 58.5366 | 5.1144 / 11.0155 / 76.5956 | 7.5500 / 16.0476 / 94.6610 | 1,388.6 / 599.8 / 67.0 |
| No-op | API, 8 clients | 4.5570 / 12.3878 / 91.9238 | 8.5736 / 18.9320 / 116.7916 | 9.8125 / 24.8827 / 126.9878 | 1,547.1 / 592.8 / 84.5 |
| Shell check | API serial | 1.1856 / 2.2497 / 50.9128 | 1.4713 / 2.6434 / 61.0016 | 1.5710 / 2.7778 / 65.7592 | — |
| Shell check | CLI serial | 1.1105 / 11.6914 / 60.5036 | 1.3995 / 14.2368 / 73.5543 | 1.6280 / 18.3740 / 83.0293 | — |
| Shell check | API, 1 client | 0.9953 / 1.9645 / 51.8393 | 1.3060 / 3.2912 / 63.6626 | 3.4690 / 7.1848 / 72.2486 | 943.2 / 445.4 / 19.4 |
| Shell check | API, 2 clients | 1.5497 / 3.2893 / 51.9617 | 2.1950 / 6.4156 / 66.1592 | 4.6670 / 7.9929 / 73.8255 | 1,224.6 / 558.8 / 38.2 |
| Shell check | API, 4 clients | 2.9420 / 6.3921 / 58.5969 | 5.5644 / 10.6344 / 74.5789 | 7.6322 / 15.1764 / 81.4055 | 1,244.4 / 570.7 / 66.8 |
| Shell check | API, 8 clients | 4.8920 / 13.2666 / 96.4306 | 9.0646 / 19.9803 / 125.1698 | 11.7073 / 25.3466 / 176.3910 | 1,489.3 / 561.2 / 79.6 |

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
d=results/0.3-dev.17/stock
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_lead.py "$d"/trial-{1..3} --peer kiri --repeatability
python3 bench/check_lead.py "$d"/trial-{1..3} --peer docker --repeatability
python3 bench/native_report.py "$d"/trial-1 --combine "$d"/trial-{2,3} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' --output "$d"/Bolt-benchmarks.html
```
