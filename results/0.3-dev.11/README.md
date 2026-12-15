# Bolt 0.3.0-dev.11 on tuned LinuxKit

The [ARM64 build from this commit](https://github.com/maqalaqil/bolt/commit/6aa028080aba8e03395cc89f6c4d511ab5eb86e7) led **44/44 against Kiri Lite and 44/44 against Docker** after pooling three guests on one Apple M4 Max.

The same binary on [LinuxKit defaults](stock/) led 43/44 against Kiri Lite and 44/44 against Docker. We kept the two configurations separate.

Bolt led every comparison in all three individual guests and in all three two-guest subsets. The kernel boot option `fb_tunnels=initns` applied to all three engines.

[Combined report](Bolt-benchmarks.html) · [Guest settings and checksums](setup.json) · [Reproduction guide](../../docs/benchmarking.md)

| Pooled results · 25,200 timed jobs | Bolt 0.3.0-dev.11 | Kiri Lite 0.3.3 | Docker 29.10.2 |
| --- | ---: | ---: | ---: |
| Serial API no-op median | 0.964 ms | 2.011 ms | 50.319 ms |
| Serial API shell median | 1.054 ms | 2.122 ms | 51.379 ms |
| Two clients, shell p99 | 2.3534 ms | 3.5623 ms | 72.9804 ms |
| Eight clients, no-op jobs/s | 2,354.7 | 796.8 | 87.7 |
| Eight clients, shell jobs/s | 2,383.3 | 685.0 | 89.6 |

## How much did the results vary?

Each guest measured 8,400 jobs across the three engines. The two-client shell p99 was the only comparison Kiri won in all three [default dev.10 guests](../0.3-dev.10/stock/). The table tracks it in each trial.

| Trial | Start UTC | Wins vs Kiri | Wins vs Docker | Bolt no-op jobs/s at eight clients | Bolt shell p99 at two clients (ms) | Kiri shell p99 at two clients (ms) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| [1](trial-1/Bolt-benchmarks.html) | 2026-12-15 13:57:39 | 44/44 | 44/44 | 2,194.7 | 2.6582 | 3.7967 |
| [2](trial-2/Bolt-benchmarks.html) | 2026-12-15 13:59:25 | 44/44 | 44/44 | 2,599.9 | 2.1409 | 3.4736 |
| [3](trial-3/Bolt-benchmarks.html) | 2026-12-15 14:01:09 | 44/44 | 44/44 | 2,305.4 | 2.1386 | 3.3234 |

We also pooled the observations again after omitting each guest in turn. These overlapping subsets share observations with each other and with the full result.

| Guest omitted | Wins vs Kiri | Wins vs Docker |
| --- | ---: | ---: |
| 1 | 44/44 | 44/44 |
| 2 | 44/44 | 44/44 |
| 3 | 44/44 | 44/44 |

## Ties and losses

Bolt led all 44 comparisons against each peer in the pooled data, in each individual guest and in every two-guest subset.

## Smallest relative p99 improvement against Kiri Lite

For each sample this table selects the smallest reduction across twelve p99 comparisons. The reduction is the difference between Kiri’s and Bolt’s p99 divided by Kiri’s p99. A negative value means Kiri finished sooner.

| Sample | Workload | Bolt p99 (ms) | Kiri p99 (ms) | Reduction |
| --- | --- | ---: | ---: | ---: |
| Combined | Shell check API, 4 clients | 6.2800 | 7.1508 | +12.2% |
| Trial 1 | Shell check API, 4 clients | 6.9582 | 8.3419 | +16.6% |
| Trial 2 | Shell check API, 4 clients | 5.8148 | 6.7895 | +14.4% |
| Trial 3 | Shell check API, 4 clients | 5.4238 | 7.1365 | +24.0% |

## Tail latency

The table shows pooled p99 in milliseconds. Serial rows contain 300 jobs per engine. Fixed-client API rows contain 900 jobs per engine. A few slow jobs can change the p99 ranking.

| Workload and interface | Bolt | Kiri Lite | Docker | Trial wins vs Kiri |
| --- | ---: | ---: | ---: | ---: |
| No-op · API serial | 1.7904 | 3.8685 | 68.0644 | 3/3 |
| No-op · CLI serial | 1.5695 | 17.9115 | 93.4406 | 3/3 |
| No-op · API, 1 client | 1.5666 | 2.5583 | 66.4440 | 3/3 |
| No-op · API, 2 clients | 2.2693 | 3.9848 | 76.3135 | 3/3 |
| No-op · API, 4 clients | 4.5428 | 13.5132 | 82.2905 | 3/3 |
| No-op · API, 8 clients | 6.3280 | 13.8310 | 140.9529 | 3/3 |
| Shell check · API serial | 2.5059 | 5.3830 | 83.2664 | 3/3 |
| Shell check · CLI serial | 1.6438 | 18.3925 | 84.7288 | 3/3 |
| Shell check · API, 1 client | 1.6377 | 2.6868 | 69.8198 | 3/3 |
| Shell check · API, 2 clients | 2.3534 | 3.5623 | 72.9804 | 3/3 |
| Shell check · API, 4 clients | 6.2800 | 7.1508 | 71.1300 | 3/3 |
| Shell check · API, 8 clients | 5.6753 | 36.1519 | 147.4110 | 3/3 |

## API throughput

Values are completed jobs per second. Each workload and client count used three blocks of 100 timed jobs per engine in each trial. Each worker ran five warmups per block.

| Workload | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| No-op · API, 1 client | 1,324.4 | 594.4 | 19.9 |
| No-op · API, 2 clients | 1,851.2 | 838.3 | 40.3 |
| No-op · API, 4 clients | 2,083.3 | 794.9 | 73.1 |
| No-op · API, 8 clients | 2,354.7 | 796.8 | 87.7 |
| Shell check · API, 1 client | 1,174.3 | 551.2 | 19.8 |
| Shell check · API, 2 clients | 1,884.9 | 846.1 | 41.2 |
| Shell check · API, 4 clients | 1,846.3 | 821.7 | 74.9 |
| Shell check · API, 8 clients | 2,383.3 | 685.0 | 89.6 |

## Additional tests

The following results use different schedules. They do not change the 44 comparisons above.

- [Five default-kernel guests](head-to-head/) timed only Bolt and Kiri. Bolt led 43/44 across 28,000 jobs. Kiri led on eight-client no-op p99.
- An [instrumented check](diagnostic/) measured the eight-client shell workload with a 500 ms pause between blocks. Bolt led on p99 in all 12 paired rounds.
- In 1,200-job blocks, Bolt led Kiri on throughput in all eight workloads on both settings. Kiri led on p99 in all eight with [LinuxKit defaults](stress/). Bolt led on p99 in all eight with the [tuned kernel](tuned-stress/). Each sustained test used one guest.

## Scope and method

- All engines ran in the same four-vCPU ARM64 guest with 2 GiB RAM, tmpfs and the same cached Alpine layer. The kernel used [`fb_tunnels=initns`](../../docs/benchmarking.md#offline-linuxkit-guests). A fresh network namespace in each guest contained only loopback.
- The guest start order was default 1, default 2, default 3, tuned 1, tuned 2, tuned 3. Host load could vary between guests.
- Each timed job requested a fresh container with networking disabled. The no-op ran `/bin/true`. The shell check confirmed the file was absent, wrote a unique token and verified the readback. The API timer spans creation through removal acknowledgement. The CLI timer includes process startup and output capture. Cleanup after acknowledgement can affect later samples. This test does not measure the time to reclaim every kernel resource after the last job. It excludes VM startup, image downloads, live port forwarding and long-running applications.
- The checker compares median, p95 and p99 latency across 12 rows and throughput across eight rows. Lower latency and higher throughput win. Pooled percentiles use all raw observations for the same row. Scores count comparisons that share observations. Three guest boots on one host do not establish statistical significance or a universal ranking.

## Recompute the comparison

Run these commands from the repository root in Bash with [trial 1](trial-1/), [trial 2](trial-2/) and [trial 3](trial-3/). The strict checker exits with status 1 if any metric ties or trails in any sample, including the two-guest subsets.

```bash
dir=results/0.3-dev.11
python3 bench/check_lead.py "$dir"/trial-{1,2,3} --peer kiri --repeatability
python3 bench/check_lead.py "$dir"/trial-{1,2,3} --peer docker --repeatability
python3 bench/native_report.py "$dir"/trial-1 --combine "$dir"/trial-{2,3} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' \
  --output "$dir"/Bolt-benchmarks.html
```
