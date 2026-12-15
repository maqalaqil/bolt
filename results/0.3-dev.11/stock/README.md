# Bolt 0.3.0-dev.11 on LinuxKit defaults

The [ARM64 build from this commit](https://github.com/maqalaqil/bolt/commit/6aa028080aba8e03395cc89f6c4d511ab5eb86e7) led **43/44 against Kiri Lite and 44/44 against Docker** after pooling three guests on one Apple M4 Max.

The same binary on [tuned LinuxKit](../) led 44/44 against Kiri Lite and 44/44 against Docker. We kept the two configurations separate.

Kiri led on eight-client shell p99 at **23.11 ms** against **28.32 ms** for Bolt. The slowdown was concentrated in the last of three shell blocks at eight clients in guest 2. The pooled result includes all nine blocks.

[Combined report](Bolt-benchmarks.html) · [Guest settings and checksums](setup.json) · [Reproduction guide](../../../docs/benchmarking.md)

| Pooled results · 25,200 timed jobs | Bolt 0.3.0-dev.11 | Kiri Lite 0.3.3 | Docker 29.10.2 |
| --- | ---: | ---: | ---: |
| Serial API no-op median | 1.206 ms | 2.311 ms | 52.588 ms |
| Serial API shell median | 1.305 ms | 2.415 ms | 54.224 ms |
| Two clients, shell p99 | 4.7188 ms | 15.2943 ms | 102.6146 ms |
| Eight clients, no-op jobs/s | 1,657.4 | 562.2 | 79.3 |
| Eight clients, shell jobs/s | 1,422.3 | 601.4 | 78.7 |

## How much did the results vary?

Each guest measured 8,400 jobs across the three engines. The two-client shell p99 was the only comparison Kiri won in all three [default dev.10 guests](../../0.3-dev.10/stock/). The table tracks it in each trial.

| Trial | Start UTC | Wins vs Kiri | Wins vs Docker | Bolt no-op jobs/s at eight clients | Bolt shell p99 at two clients (ms) | Kiri shell p99 at two clients (ms) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| [1](trial-1/Bolt-benchmarks.html) | 2026-12-15 13:51:27 | 44/44 | 44/44 | 1,769.7 | 4.8606 | 9.8748 |
| [2](trial-2/Bolt-benchmarks.html) | 2026-12-15 13:53:51 | 42/44 | 44/44 | 1,579.0 | 4.2657 | 20.6161 |
| [3](trial-3/Bolt-benchmarks.html) | 2026-12-15 13:55:45 | 44/44 | 44/44 | 1,634.9 | 4.9027 | 14.8291 |

We also pooled the observations again after omitting each guest in turn. These overlapping subsets share observations with each other and with the full result.

| Guest omitted | Wins vs Kiri | Wins vs Docker |
| --- | ---: | ---: |
| 1 | 43/44 | 44/44 |
| 2 | 44/44 | 44/44 |
| 3 | 43/44 | 44/44 |

## Ties and losses

This table lists every tie and loss in the pooled score, each guest and the two-guest subsets. Scores use the unrounded measurements.

| Sample | Peer | Metric | Outcome | Bolt | Peer value |
| --- | --- | --- | --- | ---: | ---: |
| Combined | Kiri Lite | Shell check API, 8 clients p99 (ms) | Loss | 28.321500 | 23.108208 |
| Trial 2 | Kiri Lite | Shell check API, 8 clients p95 (ms) | Loss | 26.790250 | 17.478084 |
| Trial 2 | Kiri Lite | Shell check API, 8 clients p99 (ms) | Loss | 31.562334 | 23.008875 |
| Omit trial 1 | Kiri Lite | Shell check API, 8 clients p99 (ms) | Loss | 29.019750 | 21.779333 |
| Omit trial 3 | Kiri Lite | Shell check API, 8 clients p99 (ms) | Loss | 29.019750 | 23.699541 |

## Smallest relative p99 improvement against Kiri Lite

For each sample this table selects the smallest reduction across twelve p99 comparisons. The reduction is the difference between Kiri’s and Bolt’s p99 divided by Kiri’s p99. A negative value means Kiri finished sooner.

| Sample | Workload | Bolt p99 (ms) | Kiri p99 (ms) | Reduction |
| --- | --- | ---: | ---: | ---: |
| Combined | Shell check API, 8 clients | 28.3215 | 23.1082 | -22.6% |
| Trial 1 | Shell check API, 4 clients | 15.3790 | 26.2345 | +41.4% |
| Trial 2 | Shell check API, 8 clients | 31.5623 | 23.0089 | -37.2% |
| Trial 3 | Shell check API, 4 clients | 12.0307 | 16.5253 | +27.2% |

## Tail latency

The table shows pooled p99 in milliseconds. Serial rows contain 300 jobs per engine. Fixed-client API rows contain 900 jobs per engine. A few slow jobs can change the p99 ranking.

| Workload and interface | Bolt | Kiri Lite | Docker | Trial wins vs Kiri |
| --- | ---: | ---: | ---: | ---: |
| No-op · API serial | 2.1728 | 3.9647 | 74.7715 | 3/3 |
| No-op · CLI serial | 2.2353 | 24.8744 | 107.8659 | 3/3 |
| No-op · API, 1 client | 7.5595 | 12.1362 | 258.9178 | 3/3 |
| No-op · API, 2 clients | 5.7815 | 9.8656 | 178.3270 | 3/3 |
| No-op · API, 4 clients | 7.5424 | 41.0814 | 229.8224 | 3/3 |
| No-op · API, 8 clients | 10.0738 | 30.6379 | 213.3550 | 3/3 |
| Shell check · API serial | 12.8578 | 29.9479 | 247.4796 | 3/3 |
| Shell check · CLI serial | 2.5552 | 20.8523 | 102.2960 | 3/3 |
| Shell check · API, 1 client | 3.5805 | 5.5681 | 122.5675 | 3/3 |
| Shell check · API, 2 clients | 4.7188 | 15.2943 | 102.6146 | 3/3 |
| Shell check · API, 4 clients | 12.4356 | 21.3383 | 95.8405 | 3/3 |
| Shell check · API, 8 clients | 28.3215 | 23.1082 | 174.5437 | 2/3 |

## API throughput

Values are completed jobs per second. Each workload and client count used three blocks of 100 timed jobs per engine in each trial. Each worker ran five warmups per block.

| Workload | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| No-op · API, 1 client | 578.1 | 281.3 | 15.2 |
| No-op · API, 2 clients | 1,014.5 | 517.8 | 33.7 |
| No-op · API, 4 clients | 1,219.0 | 425.5 | 51.6 |
| No-op · API, 8 clients | 1,657.4 | 562.2 | 79.3 |
| Shell check · API, 1 client | 888.2 | 505.7 | 18.5 |
| Shell check · API, 2 clients | 1,152.9 | 465.9 | 35.5 |
| Shell check · API, 4 clients | 1,190.8 | 528.9 | 66.0 |
| Shell check · API, 8 clients | 1,422.3 | 601.4 | 78.7 |

## Additional tests

The following results use different schedules. They do not change the 44 comparisons above.

- [Five default-kernel guests](../head-to-head/) timed only Bolt and Kiri. Bolt led 43/44 across 28,000 jobs. Kiri led on eight-client no-op p99.
- An [instrumented check](../diagnostic/) measured the eight-client shell workload with a 500 ms pause between blocks. Bolt led on p99 in all 12 paired rounds.
- In 1,200-job blocks, Bolt led Kiri on throughput in all eight workloads on both settings. Kiri led on p99 in all eight with [LinuxKit defaults](../stress/). Bolt led on p99 in all eight with the [tuned kernel](../tuned-stress/). Each sustained test used one guest.

## Scope and method

- All engines ran in the same four-vCPU ARM64 guest with 2 GiB RAM, tmpfs and the same cached Alpine layer. The boot arguments left the tunnel policy at its default. A fresh network namespace in each guest contained loopback and nine fallback tunnel interfaces.
- The guest start order was default 1, default 2, default 3, tuned 1, tuned 2, tuned 3. Host load could vary between guests.
- Each timed job requested a fresh container with networking disabled. The no-op ran `/bin/true`. The shell check confirmed the file was absent, wrote a unique token and verified the readback. The API timer spans creation through removal acknowledgement. The CLI timer includes process startup and output capture. Cleanup after acknowledgement can affect later samples. This test does not measure the time to reclaim every kernel resource after the last job. It excludes VM startup, image downloads, live port forwarding and long-running applications.
- The checker compares median, p95 and p99 latency across 12 rows and throughput across eight rows. Lower latency and higher throughput win. Pooled percentiles use all raw observations for the same row. Scores count comparisons that share observations. Three guest boots on one host do not establish statistical significance or a universal ranking.

## Recompute the comparison

Run these commands from the repository root in Bash with [trial 1](trial-1/), [trial 2](trial-2/) and [trial 3](trial-3/). The strict checker exits with status 1 if any metric ties or trails in any sample, including the two-guest subsets.

```bash
dir=results/0.3-dev.11/stock
python3 bench/check_lead.py "$dir"/trial-{1,2,3} --peer kiri --repeatability
python3 bench/check_lead.py "$dir"/trial-{1,2,3} --peer docker --repeatability
python3 bench/native_report.py "$dir"/trial-1 --combine "$dir"/trial-{2,3} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' \
  --output "$dir"/Bolt-benchmarks.html
```
