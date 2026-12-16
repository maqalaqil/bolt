# Bolt, Kiri Lite and Docker on default LinuxKit

Bolt 0.3.0-dev.21 led **38/44** pooled comparisons against Kiri Lite 0.3.3 and **44/44** against Docker Engine 29.10.2. Three fresh guests completed **25,200 timed jobs** in total. Every guest contributed 2,800 jobs per engine. Only the comparison with Docker had a clean lead in every trial, pooled result and two-guest subset.

[Combined HTML](Bolt-benchmarks.html) · [Setup and executable hashes](setup.json) · [Unrounded comparisons](summary.json) · [Checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/c8d0ea10df5e9c1997d4124af0097997a09b3a84)

## How stable were the results?

Each entry counts strict Bolt wins over one peer. The last three rows recompute the numbers after removing one whole guest. Those subsets overlap. They show sensitivity to a single guest and provide no independent replications.

| Sample | Start UTC | vs Kiri Lite | API | CLI | vs Docker | API | CLI |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | — | 38/44 | 32/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 1](trial-1/Bolt-benchmarks.html) | 2026-12-16 10:06:08 | 37/44 | 31/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 2](trial-2/Bolt-benchmarks.html) | 2026-12-16 10:29:58 | 41/44 | 35/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| [Trial 3](trial-3/Bolt-benchmarks.html) | 2026-12-16 10:40:38 | 38/44 | 32/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 1 | — | 40/44 | 34/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 2 | — | 38/44 | 32/38 | 6/6 | 44/44 | 38/38 | 6/6 |
| Omit trial 3 | — | 37/44 | 31/38 | 6/6 | 44/44 | 38/38 | 6/6 |

## Every tie and loss

| Sample | Peer | Measurement | Outcome | Bolt | Peer value |
| --- | --- | --- | --- | ---: | ---: |
| Combined | Kiri Lite | No-op API, 1 client p95 (ms) | Loss | 14.218167 | 13.950875 |
| Combined | Kiri Lite | No-op API, 1 client p99 (ms) | Loss | 33.483000 | 23.966583 |
| Combined | Kiri Lite | Shell check API serial p99 (ms) | Loss | 22.000333 | 21.712125 |
| Combined | Kiri Lite | Shell check API, 1 client p95 (ms) | Loss | 17.405375 | 13.980250 |
| Combined | Kiri Lite | Shell check API, 1 client p99 (ms) | Loss | 43.999250 | 18.067000 |
| Combined | Kiri Lite | Shell check API, 1 client jobs/s | Loss | 158.650336 | 166.960968 |
| Trial 1 | Kiri Lite | No-op API, 1 client p95 (ms) | Loss | 21.259417 | 17.643459 |
| Trial 1 | Kiri Lite | No-op API, 1 client p99 (ms) | Loss | 45.249625 | 22.810625 |
| Trial 1 | Kiri Lite | No-op API, 1 client jobs/s | Loss | 101.142338 | 108.703014 |
| Trial 1 | Kiri Lite | No-op API, 2 clients p99 (ms) | Loss | 55.137209 | 38.023250 |
| Trial 1 | Kiri Lite | Shell check API, 1 client p95 (ms) | Loss | 20.165666 | 16.565416 |
| Trial 1 | Kiri Lite | Shell check API, 1 client p99 (ms) | Loss | 62.353709 | 23.331458 |
| Trial 1 | Kiri Lite | Shell check API, 8 clients p99 (ms) | Loss | 129.813000 | 97.132209 |
| Trial 2 | Kiri Lite | No-op API, 2 clients p99 (ms) | Loss | 11.813083 | 11.779541 |
| Trial 2 | Kiri Lite | No-op API, 4 clients p95 (ms) | Loss | 15.176958 | 13.006750 |
| Trial 2 | Kiri Lite | No-op API, 4 clients p99 (ms) | Loss | 24.469042 | 21.659125 |
| Trial 3 | Kiri Lite | No-op API serial p99 (ms) | Loss | 7.578541 | 6.788500 |
| Trial 3 | Kiri Lite | No-op API, 1 client p99 (ms) | Loss | 35.797250 | 29.388542 |
| Trial 3 | Kiri Lite | Shell check API serial p99 (ms) | Loss | 22.000333 | 17.759000 |
| Trial 3 | Kiri Lite | Shell check API, 1 client p95 (ms) | Loss | 24.583041 | 11.943709 |
| Trial 3 | Kiri Lite | Shell check API, 1 client p99 (ms) | Loss | 44.624375 | 15.362084 |
| Trial 3 | Kiri Lite | Shell check API, 1 client jobs/s | Loss | 130.485329 | 168.254325 |
| Omit trial 1 | Kiri Lite | No-op API, 1 client p99 (ms) | Loss | 25.151791 | 24.508541 |
| Omit trial 1 | Kiri Lite | Shell check API, 1 client p95 (ms) | Loss | 13.105958 | 9.975208 |
| Omit trial 1 | Kiri Lite | Shell check API, 1 client p99 (ms) | Loss | 37.518375 | 13.642167 |
| Omit trial 1 | Kiri Lite | Shell check API, 1 client jobs/s | Loss | 196.877207 | 223.810461 |
| Omit trial 2 | Kiri Lite | No-op API, 1 client median (ms) | Loss | 5.045167 | 4.925604 |
| Omit trial 2 | Kiri Lite | No-op API, 1 client p95 (ms) | Loss | 17.429209 | 16.313583 |
| Omit trial 2 | Kiri Lite | No-op API, 1 client p99 (ms) | Loss | 44.129709 | 27.425167 |
| Omit trial 2 | Kiri Lite | Shell check API, 1 client p95 (ms) | Loss | 21.209000 | 15.199458 |
| Omit trial 2 | Kiri Lite | Shell check API, 1 client p99 (ms) | Loss | 50.716292 | 19.513000 |
| Omit trial 2 | Kiri Lite | Shell check API, 1 client jobs/s | Loss | 121.842825 | 133.551268 |
| Omit trial 3 | Kiri Lite | No-op API, 1 client median (ms) | Loss | 4.223458 | 3.440604 |
| Omit trial 3 | Kiri Lite | No-op API, 1 client p95 (ms) | Loss | 15.498166 | 14.185917 |
| Omit trial 3 | Kiri Lite | No-op API, 1 client p99 (ms) | Loss | 26.916584 | 21.212542 |
| Omit trial 3 | Kiri Lite | No-op API, 1 client jobs/s | Loss | 160.387878 | 160.868860 |
| Omit trial 3 | Kiri Lite | Shell check API, 1 client p95 (ms) | Loss | 15.114583 | 14.767875 |
| Omit trial 3 | Kiri Lite | Shell check API, 1 client p99 (ms) | Loss | 31.728666 | 19.513000 |
| Omit trial 3 | Kiri Lite | Shell check API, 8 clients p99 (ms) | Loss | 122.392708 | 95.857708 |

## Pooled latency and throughput

Each cell lists **Bolt / Kiri Lite / Docker** in that order. The serial rows pool 300 jobs per engine. Each fixed-client row pools 900 jobs per engine. Only fixed-client rows contribute to the throughput ranking.

| Command | Interface | Median (ms) | p95 (ms) | p99 (ms) | Jobs/s |
| --- | --- | ---: | ---: | ---: | ---: |
| No-op | API serial | 2.2229 / 3.5720 / 67.1306 | 6.4278 / 8.0958 / 118.1077 | 13.4485 / 25.6775 / 329.0175 | — |
| No-op | CLI serial | 1.8273 / 17.1526 / 79.9848 | 7.7528 / 71.9985 / 214.2277 | 23.2584 / 135.8970 / 319.0732 | — |
| No-op | API, 1 client | 3.1709 / 3.7902 / 72.1904 | 14.2182 / 13.9509 / 182.0090 | 33.4830 / 23.9666 / 321.5630 | 177.1 / 162.2 / 10.8 |
| No-op | API, 2 clients | 4.5707 / 6.6256 / 95.9565 | 16.2320 / 24.2997 / 213.5508 | 26.0350 / 31.9830 / 358.0995 | 293.8 / 199.3 / 17.9 |
| No-op | API, 4 clients | 5.0770 / 8.7609 / 80.9289 | 20.6901 / 31.8031 / 220.5295 | 31.2575 / 44.6163 / 382.6970 | 558.4 / 338.2 / 38.6 |
| No-op | API, 8 clients | 8.1820 / 17.0276 / 138.3961 | 16.1320 / 33.5875 / 342.0121 | 30.1676 / 82.7957 / 509.3361 | 837.9 / 388.0 / 47.1 |
| Shell check | API serial | 2.3164 / 3.5771 / 66.3409 | 5.7575 / 9.2442 / 129.6624 | 22.0003 / 21.7121 / 237.5290 | — |
| Shell check | CLI serial | 1.9120 / 16.9279 / 82.0668 | 8.5740 / 69.1460 / 203.2782 | 19.3636 / 98.4597 / 327.1283 | — |
| Shell check | API, 1 client | 3.3085 / 4.0419 / 74.0664 | 17.4054 / 13.9802 / 168.6451 | 43.9993 / 18.0670 / 283.2949 | 158.7 / 167.0 / 11.2 |
| Shell check | API, 2 clients | 3.5005 / 7.8705 / 83.7325 | 19.9907 / 40.0390 / 196.9382 | 29.3834 / 57.8161 / 285.9915 | 294.5 / 156.0 / 18.8 |
| Shell check | API, 4 clients | 5.4176 / 9.1490 / 71.1364 | 14.2330 / 25.9005 / 135.9485 | 24.8515 / 115.4174 / 209.3209 | 606.1 / 303.7 / 50.4 |
| Shell check | API, 8 clients | 13.8410 / 29.1852 / 238.9806 | 58.3810 / 92.4320 / 594.4300 | 99.9959 / 203.6342 / 801.1168 | 383.5 / 178.1 / 28.5 |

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
d=results/0.3-dev.21/stock
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_lead.py "$d"/trial-{1..3} --peer kiri --repeatability
python3 bench/check_lead.py "$d"/trial-{1..3} --peer docker --repeatability
python3 bench/native_report.py "$d"/trial-1 --combine "$d"/trial-{2,3} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' --output "$d"/Bolt-benchmarks.html
```
