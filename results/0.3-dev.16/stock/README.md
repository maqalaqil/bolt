# Bolt, Kiri Lite and Docker on default LinuxKit

Bolt 0.3.0-dev.16 led **43/44** pooled comparisons against Kiri Lite 0.3.3 and **44/44** against Docker Engine 29.10.2. Three fresh guests completed **25,200 timed jobs** in total. Every guest contributed 2,800 jobs per engine. Each peer tied or led at least one comparison in the full set of checks below.

[Combined HTML](Bolt-benchmarks.html) · [Setup and executable hashes](setup.json) · [Unrounded comparisons](summary.json) · [Checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/3770c53cb721d05fd10309570f60404497b3430c)

## How stable were the results?

Each entry counts strict Bolt wins over one peer. The last three rows recompute the numbers after removing one whole guest. Those subsets overlap. They show sensitivity to a single guest and provide no independent replications.

| Sample | Start UTC | vs Kiri Lite | API | CLI | vs Docker | API | CLI |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | — | 43/44 | 37/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 1](trial-1/Bolt-benchmarks.html) | 2026-12-15 18:12:28 | 42/44 | 36/38 | 6/6 | 43/44 | 37/38 | 6/6 |
| [Trial 2](trial-2/Bolt-benchmarks.html) | 2026-12-15 18:25:49 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 3](trial-3/Bolt-benchmarks.html) | 2026-12-15 18:32:51 | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 1 | — | 44/44 | 38/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 2 | — | 43/44 | 37/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 3 | — | 43/44 | 37/38 | 6/6 | 44/44 | 38/38 | 6/6 |

## Every tie and loss

| Sample | Peer | Measurement | Outcome | Bolt | Peer value |
| --- | --- | --- | --- | ---: | ---: |
| Combined | Kiri Lite | Shell check API, 4 clients p99 (ms) | Loss | 43.631625 | 15.913791 |
| Trial 1 | Kiri Lite | Shell check API, 4 clients p95 (ms) | Loss | 12.681292 | 12.385458 |
| Trial 1 | Kiri Lite | Shell check API, 4 clients p99 (ms) | Loss | 124.074584 | 14.829625 |
| Omit trial 2 | Kiri Lite | Shell check API, 4 clients p99 (ms) | Loss | 83.461916 | 15.666125 |
| Omit trial 3 | Kiri Lite | Shell check API, 4 clients p99 (ms) | Loss | 83.461916 | 15.089167 |
| Trial 1 | Docker | Shell check API, 4 clients p99 (ms) | Loss | 124.074584 | 113.492792 |

## Pooled latency and throughput

Each cell lists **Bolt / Kiri Lite / Docker** in that order. The serial rows pool 300 jobs per engine. Each fixed-client row pools 900 jobs per engine. Only fixed-client rows contribute to the throughput ranking.

| Command | Interface | Median (ms) | p95 (ms) | p99 (ms) | Jobs/s |
| --- | --- | ---: | ---: | ---: | ---: |
| No-op | API serial | 1.4085 / 2.6429 / 56.8983 | 1.8840 / 3.4278 / 69.2598 | 2.3009 / 3.9303 / 77.1564 | — |
| No-op | CLI serial | 1.2622 / 13.6744 / 67.5799 | 1.6326 / 16.7821 / 80.5948 | 2.6273 / 19.6803 / 94.1157 | — |
| No-op | API, 1 client | 1.1893 / 2.3644 / 54.4833 | 1.5534 / 3.5124 / 65.2435 | 3.0122 / 6.2311 / 73.7717 | 802.4 / 391.5 / 18.2 |
| No-op | API, 2 clients | 1.8270 / 4.1964 / 57.9982 | 5.9328 / 17.2972 / 93.9314 | 9.2027 / 43.3100 / 155.9243 | 804.5 / 303.2 / 32.0 |
| No-op | API, 4 clients | 3.2370 / 7.4373 / 66.7501 | 6.4767 / 15.9923 / 178.4758 | 7.7433 / 21.2717 / 281.5472 | 1,111.1 / 451.0 / 47.8 |
| No-op | API, 8 clients | 5.6832 / 16.1433 / 108.7856 | 10.8945 / 30.7973 / 160.0294 | 15.0840 / 61.5700 / 225.8632 | 1,242.8 / 423.5 / 68.4 |
| Shell check | API serial | 1.4467 / 2.6443 / 54.5207 | 1.8725 / 3.1920 / 64.7410 | 2.8883 / 6.1202 / 74.4993 | — |
| Shell check | CLI serial | 1.3432 / 13.6978 / 67.6427 | 1.6168 / 17.3033 / 79.5053 | 2.4590 / 25.1247 / 90.1394 | — |
| Shell check | API, 1 client | 1.3951 / 2.6175 / 56.1932 | 1.9865 / 4.6141 / 69.1861 | 3.3207 / 6.2650 / 85.7201 | 688.5 / 345.5 / 17.7 |
| Shell check | API, 2 clients | 1.8677 / 3.9645 / 59.1792 | 4.9521 / 8.4738 / 96.4730 | 6.9404 / 11.2153 / 188.9710 | 858.6 / 426.3 / 30.3 |
| Shell check | API, 4 clients | 3.2385 / 7.4446 / 65.8125 | 7.5630 / 12.1428 / 88.3638 | 43.6316 / 15.9138 / 101.4454 | 801.1 / 490.2 / 58.9 |
| Shell check | API, 8 clients | 5.8599 / 15.3832 / 107.7389 | 10.5582 / 20.1191 / 141.0657 | 13.2890 / 22.3979 / 188.7589 | 1,237.1 / 495.4 / 70.9 |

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
d=results/0.3-dev.16/stock
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_lead.py "$d"/trial-{1..3} --peer kiri --repeatability
python3 bench/check_lead.py "$d"/trial-{1..3} --peer docker --repeatability
python3 bench/native_report.py "$d"/trial-1 --combine "$d"/trial-{2,3} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' --output "$d"/Bolt-benchmarks.html
```
