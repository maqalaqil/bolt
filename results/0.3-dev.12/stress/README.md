# Sustained API load on default LinuxKit

We measured **115,200 timed jobs in 6 guests**, including 57,600 jobs in dev.11 control guests. Bolt dev.12 led Kiri Lite 0.3.3 on **5/8 p99** comparisons, **8/8 throughput** comparisons and **8/8 median** comparisons. Against dev.11, dev.12 had lower p99 in 8/8 rows, higher throughput in 5/8 and lower median latency in 4/8.

We tested [0.3.0-dev.11](https://github.com/maqalaqil/bolt/commit/6aa028080aba8e03395cc89f6c4d511ab5eb86e7) and [0.3.0-dev.12](https://github.com/maqalaqil/bolt/commit/18a0ee37b814409b1afd7b33b9df7fc0d2ac3ff3) in separate guests. Each guest measured one Bolt build and Kiri Lite. A pair joins the two guest runs by their scheduled position. The Kiri measurements stay with the corresponding Bolt build.

[All comparisons and exceptions](details.md) · [Machine-readable results](summary.json) · [Checksums](SHA256SUMS)

## Pooled comparisons

Each column counts strict leads across two commands at four client counts. Higher jobs per second and lower latency win. Max is the slowest observed job. Ties count as no lead.

| Comparison | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| dev.11 vs Kiri | 8/8 | 8/8 | 7/8 | 2/8 | 7/8 |
| dev.12 vs Kiri | 8/8 | 8/8 | 8/8 | 5/8 | 6/8 |
| dev.12 vs dev.11 | 5/8 | 4/8 | 7/8 | 8/8 | 6/8 |
| Kiri in dev.12 vs dev.11 guests | 8/8 | 8/8 | 7/8 | 7/8 | 4/8 |

The last row compares Kiri with itself in the two groups of guests. It gives context for host and scheduling variation. A change between guest groups cannot be attributed solely to the Bolt implementation.

## Dev.12 and Kiri in the same guests

Each cell gives **Bolt / Kiri** for 3,600 jobs per engine. The detailed report includes the matching dev.11 figures.

| Command | Clients | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 1,038.7 / 440.6 | 0.7749 / 2.0696 | 1.8824 / 3.3752 | 3.0332 / 5.8857 | 12.7910 / 13.4702 |
| No-op | 2 | 1,122.0 / 596.2 | 1.5998 / 3.0589 | 2.9615 / 6.2939 | 7.0376 / 7.8453 | 15.2152 / 9.3444 |
| No-op | 4 | 1,140.1 / 639.9 | 3.2654 / 5.5683 | 5.3530 / 10.5349 | 13.7386 / 12.8299 | 35.6903 / 54.0659 |
| No-op | 8 | 1,145.2 / 612.2 | 6.6788 / 12.3541 | 12.8534 / 17.8186 | 18.1860 / 20.1683 | 26.7995 / 36.0363 |
| Shell | 1 | 1,028.5 / 381.3 | 0.7784 / 2.2376 | 1.7900 / 4.4840 | 3.2114 / 6.2714 | 12.7668 / 192.1472 |
| Shell | 2 | 1,108.8 / 568.2 | 1.5969 / 3.1574 | 3.1374 / 6.5930 | 8.2987 / 7.9307 | 14.1936 / 64.0924 |
| Shell | 4 | 1,148.5 / 630.3 | 3.2664 / 5.8056 | 5.7422 / 10.3881 | 11.3738 / 11.4812 | 15.3270 / 17.7960 |
| Shell | 8 | 1,153.6 / 595.0 | 6.6338 / 13.0095 | 10.2198 / 17.7051 | 18.8168 / 18.7878 | 40.3467 / 30.1950 |

## Dev.12 compared with dev.11

The percentages show the change from dev.11 to dev.12. For throughput a positive change is better. For times a negative change is better. The last column counts pairs in which dev.12 had lower p99 than dev.11.

| Command | Clients | dev.11 p99 (ms) | dev.12 p99 (ms) | Jobs/s | Median | p95 | p99 | Pairs with lower p99 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 6.8736 | 3.0332 | +41.4% | -33.3% | -6.3% | -55.9% | 3/3 |
| No-op | 2 | 11.9073 | 7.0376 | +12.9% | -4.0% | -3.6% | -40.9% | 3/3 |
| No-op | 4 | 15.8346 | 13.7386 | +7.5% | +9.3% | -53.1% | -13.2% | 3/3 |
| No-op | 8 | 25.1190 | 18.1860 | -1.8% | +26.8% | -31.6% | -27.6% | 3/3 |
| Shell | 1 | 7.2130 | 3.2114 | +48.6% | -36.8% | -13.8% | -55.5% | 3/3 |
| Shell | 2 | 11.2005 | 8.2987 | +13.0% | -7.0% | +0.8% | -25.9% | 3/3 |
| Shell | 4 | 14.6749 | 11.3738 | -1.5% | +19.6% | -37.8% | -22.5% | 3/3 |
| Shell | 8 | 22.9044 | 18.8168 | -6.3% | +33.0% | -42.1% | -17.8% | 2/3 |

## Does one guest pair change the ranking?

Each row counts dev.12 wins against Kiri in its own guests. The omission rows recalculate the statistics after removing a whole pair. These subsets reuse observations and add no independent trials.

| Sample | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Pooled | 8/8 | 8/8 | 8/8 | 5/8 | 6/8 |
| Pair 1 | 8/8 | 8/8 | 8/8 | 5/8 | 2/8 |
| Pair 2 | 8/8 | 8/8 | 8/8 | 5/8 | 1/8 |
| Pair 3 | 8/8 | 8/8 | 8/8 | 4/8 | 4/8 |
| Omit pair 1 | 8/8 | 8/8 | 8/8 | 6/8 | 5/8 |
| Omit pair 2 | 8/8 | 8/8 | 8/8 | 5/8 | 5/8 |
| Omit pair 3 | 8/8 | 8/8 | 8/8 | 4/8 | 3/8 |

## Guest order and raw observations

Each link opens the raw samples and block durations for a guest. The same directory contains setup hashes, a summary and an offline HTML report.

| Pair | First build | dev.11 start UTC | dev.12 start UTC |
| --- | --- | --- | --- |
| 1 | dev.11 | [2026-12-15 14:51:09](pair-1/dev11/throughput.json) | [2026-12-15 14:51:48](pair-1/dev12/throughput.json) |
| 2 | dev.12 | [2026-12-15 14:53:07](pair-2/dev11/throughput.json) | [2026-12-15 14:52:28](pair-2/dev12/throughput.json) |
| 3 | dev.11 | [2026-12-15 14:53:53](pair-3/dev11/throughput.json) | [2026-12-15 14:54:37](pair-3/dev12/throughput.json) |

## Scope and method

- Each guest ran stock LinuxKit 6.12.76 on an Apple M4 Max with four ARM64 virtual CPUs, 2 GiB RAM and tmpfs. A fresh network namespace had loopback and nine fallback tunnel devices. The image was the same cached Alpine layer. Kiri Lite and Bolt were the only timed engines.
- At each client count the driver ran one block of 1,200 jobs per engine and command, after five warmups per worker. Engines rotated first position across commands and levels. Each worker issued a new request when the preceding job finished. A pause of at least 500 ms followed each block.
- Timing spans create, start, wait and removal acknowledgement over a Unix socket. It excludes the pause, image pulls, VM startup and any later resource reclamation. Deferred cleanup can still affect later requests. These figures describe sustained blocks of short jobs with external networking disabled.
- The pooled p95 and p99 use nearest rank across all matched observations. The median uses the middle value or the mean of the middle pair. Throughput divides completed jobs by the sum of timed block durations. The checker uses unrounded numbers.
- See the [measurement wrapper](../../0.3-dev.11/stress/guest_measure.py), [benchmark driver](../../../bench/throughput.py) and [reproduction notes](../../0.3-dev.11/stress/#measurement-and-verification). The number of guest pairs limits generalization. The comparisons share observations and do not establish statistical significance.
