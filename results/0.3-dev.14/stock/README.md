# Bolt, Kiri Lite and Docker on default LinuxKit

Bolt 0.3.0-dev.14 led **44/44** pooled comparisons against Kiri Lite 0.3.3 and **44/44** against Docker Engine 29.10.2. Three fresh guests completed **25,200 timed jobs** in total. Every guest contributed 2,800 jobs per engine. Bolt also led all 44 comparisons against each peer in every guest and every two-guest subset.

[Combined HTML](Bolt-benchmarks.html) · [Setup and executable hashes](setup.json) · [Unrounded comparisons](summary.json) · [Checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/8208459544e5534d4a26e087129bd52a7d829377)

## How stable were the results?

Each entry counts strict Bolt wins over one peer. The last three rows recompute the numbers after removing one whole guest. Those subsets overlap. They show sensitivity to a single guest and provide no independent replications.

| Sample | Start UTC | vs Kiri Lite | API | CLI | vs Docker | API | CLI |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 1](trial-1/Bolt-benchmarks.html) | 2026-12-15 16:02:44 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 2](trial-2/Bolt-benchmarks.html) | 2026-12-15 16:14:19 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 3](trial-3/Bolt-benchmarks.html) | 2026-12-15 16:20:14 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 1 | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 2 | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 3 | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |

## Every tie and loss

No ties or losses in these three guests, their pooled result or the two-guest subsets.

## Pooled latency and throughput

Each cell lists **Bolt / Kiri Lite / Docker** in that order. The serial rows pool 300 jobs per engine. Each fixed-client row pools 900 jobs per engine. Only fixed-client rows contribute to the throughput ranking.

| Command | Interface | Median (ms) | p95 (ms) | p99 (ms) | Jobs/s |
| --- | --- | ---: | ---: | ---: | ---: |
| No-op | API serial | 1.1018 / 2.1685 / 49.6010 | 1.3732 / 2.5525 / 58.6985 | 1.4952 / 2.7721 / 62.9918 | — |
| No-op | CLI serial | 1.0015 / 11.2939 / 59.3340 | 1.1980 / 13.1761 / 69.8924 | 1.3200 / 15.1870 / 74.0761 | — |
| No-op | API, 1 client | 0.8576 / 1.7004 / 49.3907 | 1.0841 / 2.3501 / 58.5206 | 3.3077 / 5.8795 / 62.4640 | 1,083.2 / 537.2 / 20.4 |
| No-op | API, 2 clients | 1.2256 / 2.6095 / 46.5366 | 1.6888 / 4.9093 / 59.1270 | 4.2467 / 7.8384 / 65.7547 | 1,520.0 / 678.8 / 42.1 |
| No-op | API, 4 clients | 2.1477 / 4.8764 / 50.3686 | 3.6254 / 10.3635 / 62.4324 | 6.0722 / 14.7425 / 75.3304 | 1,700.2 / 722.4 / 78.0 |
| No-op | API, 8 clients | 4.0382 / 11.2467 / 80.6456 | 7.3362 / 17.5190 / 102.0632 | 9.2173 / 26.2413 / 123.3129 | 1,800.4 / 648.0 / 95.4 |
| Shell check | API serial | 1.1554 / 2.1964 / 49.4669 | 1.3970 / 2.4511 / 58.7935 | 1.5297 / 2.6208 / 62.9751 | — |
| Shell check | CLI serial | 1.0897 / 11.3643 / 58.8451 | 1.3059 / 12.9465 / 71.4537 | 1.5096 / 13.9659 / 77.2472 | — |
| Shell check | API, 1 client | 0.9109 / 1.7635 / 49.7172 | 1.1783 / 2.3804 / 59.0252 | 2.9358 / 5.8721 / 62.8280 | 1,026.7 / 519.7 / 20.3 |
| Shell check | API, 2 clients | 1.2499 / 2.6110 / 47.5862 | 1.7746 / 4.3556 / 59.5205 | 4.5918 / 7.7694 / 71.3183 | 1,463.7 / 692.8 / 41.3 |
| Shell check | API, 4 clients | 2.4004 / 5.1027 / 49.7647 | 4.4755 / 9.6670 / 62.6405 | 6.4204 / 14.3218 / 69.7704 | 1,495.5 / 692.1 / 78.9 |
| Shell check | API, 8 clients | 4.2906 / 12.2685 / 82.2987 | 8.4391 / 22.0560 / 105.7485 | 10.0812 / 27.4355 / 122.0217 | 1,661.8 / 579.2 / 94.5 |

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
d=results/0.3-dev.14/stock
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_lead.py "$d"/trial-{1..3} --peer kiri --repeatability
python3 bench/check_lead.py "$d"/trial-{1..3} --peer docker --repeatability
python3 bench/native_report.py "$d"/trial-1 --combine "$d"/trial-{2,3} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' --output "$d"/Bolt-benchmarks.html
```
