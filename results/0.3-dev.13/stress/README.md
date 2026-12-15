# Sustained API load on default LinuxKit

We measured **115,200 timed jobs in 6 guests**, including 57,600 jobs in dev.12 control guests. Bolt dev.13 led Kiri Lite 0.3.3 on **8/8 p99** comparisons, **8/8 throughput** comparisons and **8/8 median** comparisons. Against dev.12, dev.13 had lower p99 in 8/8 rows, higher throughput in 8/8 and lower median latency in 8/8.

We tested [0.3.0-dev.12](https://github.com/maqalaqil/bolt/commit/18a0ee37b814409b1afd7b33b9df7fc0d2ac3ff3) and [0.3.0-dev.13](https://github.com/maqalaqil/bolt/commit/a731ffee09424828ae294e42c32b36b7d173daf0) in separate guests. Each guest measured one Bolt build and Kiri Lite. Each pair used two fresh guests. We ran dev.12 first in pairs 1 and 3 and dev.13 first in pair 2. Each build has its own Kiri control in the same guest. All six guests count.

[All comparisons and exceptions](details.md) · [Machine-readable results](summary.json) · [Checksums](SHA256SUMS)

## Pooled comparisons

Each column counts strict leads across two commands at four client counts. Higher jobs per second and lower latency win. Max is the slowest observed job. Ties count as no lead.

| Comparison | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| dev.12 vs Kiri | 8/8 | 8/8 | 8/8 | 7/8 | 3/8 |
| dev.13 vs Kiri | 8/8 | 8/8 | 8/8 | 8/8 | 6/8 |
| dev.13 vs dev.12 | 8/8 | 8/8 | 8/8 | 8/8 | 5/8 |
| Kiri in dev.13 vs dev.12 guests | 4/8 | 4/8 | 4/8 | 4/8 | 2/8 |

The last row compares Kiri with itself in the two groups of guests. It gives context for host and scheduling variation. A change between guest groups cannot be attributed solely to the Bolt implementation.

## Dev.13 and Kiri in the same guests

Each cell gives **Bolt / Kiri** for 3,600 jobs per engine. The detailed report includes the matching dev.12 figures.

| Command | Clients | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 1,080.1 / 455.6 | 0.7351 / 2.0151 | 1.8030 / 3.2127 | 2.8718 / 5.8173 | 22.4398 / 8.9931 |
| No-op | 2 | 1,246.6 / 601.4 | 1.5168 / 2.9768 | 2.7493 / 6.4099 | 3.8999 / 8.0747 | 9.2594 / 10.2872 |
| No-op | 4 | 1,284.6 / 675.2 | 2.9991 / 5.3591 | 4.8117 / 10.0626 | 6.5852 / 11.5734 | 31.4642 / 19.3959 |
| No-op | 8 | 1,308.3 / 688.9 | 6.2092 / 10.8313 | 7.9368 / 16.7366 | 9.7576 / 19.4861 | 13.9521 / 40.9463 |
| Shell | 1 | 1,141.7 / 419.3 | 0.7499 / 2.0243 | 1.6910 / 4.3362 | 2.4059 / 6.2910 | 6.5409 / 23.9036 |
| Shell | 2 | 1,214.3 / 570.8 | 1.4896 / 3.0984 | 2.8098 / 6.6521 | 4.0078 / 8.4952 | 56.4367 / 63.5679 |
| Shell | 4 | 1,293.1 / 661.1 | 3.0094 / 5.3137 | 4.8206 / 10.0915 | 6.4588 / 12.1380 | 10.8248 / 43.0613 |
| Shell | 8 | 1,319.4 / 685.1 | 6.1267 / 10.9734 | 7.8320 / 15.8625 | 9.2742 / 16.9538 | 11.5830 / 21.8455 |

## Dev.13 compared with dev.12

The percentages show the change from dev.12 to dev.13. For throughput a positive change is better. For times a negative change is better. The last column counts pairs in which dev.13 had lower p99 than dev.12.

| Command | Clients | dev.12 p99 (ms) | dev.13 p99 (ms) | Jobs/s | Median | p95 | p99 | Pairs with lower p99 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 3.0202 | 2.8718 | +2.9% | -3.6% | -3.3% | -4.9% | 2/3 |
| No-op | 2 | 8.7679 | 3.8999 | +14.5% | -5.3% | -13.8% | -55.5% | 3/3 |
| No-op | 4 | 11.7090 | 6.5852 | +10.8% | -8.4% | -10.2% | -43.8% | 3/3 |
| No-op | 8 | 16.6205 | 9.7576 | +11.9% | -7.6% | -17.0% | -41.3% | 3/3 |
| Shell | 1 | 3.7240 | 2.4059 | +17.4% | -11.4% | -13.0% | -35.4% | 3/3 |
| Shell | 2 | 7.6347 | 4.0078 | +10.8% | -6.4% | -11.2% | -47.5% | 2/3 |
| Shell | 4 | 11.1680 | 6.4588 | +11.5% | -8.1% | -7.8% | -42.2% | 3/3 |
| Shell | 8 | 15.0328 | 9.2742 | +10.8% | -8.7% | -14.8% | -38.3% | 3/3 |

## Does one guest pair change the ranking?

Each row counts dev.13 wins against Kiri in its own guests. The omission rows recalculate the statistics after removing a whole pair. These subsets reuse observations and add no independent trials.

| Sample | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Pooled | 8/8 | 8/8 | 8/8 | 8/8 | 6/8 |
| Pair 1 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Pair 2 | 8/8 | 8/8 | 8/8 | 8/8 | 6/8 |
| Pair 3 | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |
| Omit pair 1 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Omit pair 2 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Omit pair 3 | 8/8 | 8/8 | 8/8 | 8/8 | 5/8 |

## Guest order and raw observations

Each link opens the raw samples and block durations for a guest. The same directory contains setup hashes, a summary and an offline HTML report.

| Pair | First build | dev.12 start UTC | dev.13 start UTC |
| --- | --- | --- | --- |
| 1 | dev.12 | [2026-12-15 15:19:20](pair-1/dev12/throughput.json) | [2026-12-15 15:19:57](pair-1/dev13/throughput.json) |
| 2 | dev.13 | [2026-12-15 15:21:08](pair-2/dev12/throughput.json) | [2026-12-15 15:20:32](pair-2/dev13/throughput.json) |
| 3 | dev.12 | [2026-12-15 15:21:46](pair-3/dev12/throughput.json) | [2026-12-15 15:22:26](pair-3/dev13/throughput.json) |

## Scope and method

- Each guest ran stock LinuxKit 6.12.76 on an Apple M4 Max with four ARM64 virtual CPUs, 2 GiB RAM and tmpfs. A fresh network namespace had loopback and nine fallback tunnel devices. The image was the same cached Alpine layer. Kiri Lite and Bolt were the only timed engines.
- At each client count the driver ran one block of 1,200 jobs per engine and command, after five warmups per worker. Engines rotated first position across commands and levels. Each worker issued a new request when the preceding job finished. A pause of at least 500 ms followed each block. The Docker daemon remained running throughout. The API driver excluded Docker from the timed schedule.
- Timing spans create, start, wait and removal acknowledgement over a Unix socket. It excludes the pause, image pulls, VM startup and any later resource reclamation. Deferred cleanup can still affect later requests. These figures describe sustained blocks of short jobs with external networking disabled.
- The pooled p95 and p99 use nearest rank across all matched observations. The median uses the middle value or the mean of the middle pair. Throughput divides completed jobs by the sum of timed block durations. The checker uses unrounded numbers.
- See the [measurement wrapper](guest_measure.py), [benchmark driver](../../../bench/throughput.py) and [reproduction notes](../../0.3-dev.11/stress/#measurement-and-verification). The number of guest pairs limits generalization. The comparisons share observations and do not establish statistical significance.
