# Bolt 0.3.0-dev.10 on tuned LinuxKit

The [ARM64 build from this commit](https://github.com/maqalaqil/bolt/commit/b201ea7cfdb6a1f635aec444d1716f014604d63a) led **44/44 against Kiri Lite and 44/44 against Docker** after pooling three fresh Linux guests. The test set covers short jobs on one Apple M4 Max. It measures process and container lifecycle overhead. It does not measure interactive sessions, volume mounts, event delivery, published ports or desktop VM startup.

With [LinuxKit defaults](stock/), the same binary led **38/44 against Kiri Lite and 44/44 against Docker**. Both series used the same workload, images and resources. We ran the three tuned trials first and the three default trials second. Host load could vary between trials. The two configurations are reported separately.

[Combined report](Bolt-benchmarks.html) · [Guest configuration and checksums](setup.json) · [Reproduction guide](../../docs/benchmarking.md)

| Pooled results · 25,200 jobs | Bolt 0.3.0-dev.10 | Kiri Lite 0.3.3 | Docker 29.10.2 |
| --- | ---: | ---: | ---: |
| Serial API no-op median | 1.146 ms | 2.359 ms | 56.495 ms |
| Serial API shell median | 1.211 ms | 2.450 ms | 55.372 ms |
| Eight clients, no-op jobs/s | 2,336.9 | 750.4 | 84.1 |
| Eight clients, shell jobs/s | 2,060.0 | 718.5 | 80.0 |

## How much did the results vary?

We set the trial count for this configuration to three before starting its first guest. Each trial booted a fresh guest and measured 8,400 jobs across three engines. All three trials are included. We tracked the four-client shell p99 because it varied across earlier builds.

| Trial | Start UTC on Dec 15, 2026 | Wins vs Kiri | Wins vs Docker | Bolt no-op jobs/s at 8 clients | Bolt shell p99 at 4 clients (ms) | Kiri shell p99 at 4 clients (ms) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| [1](trial-1/Bolt-benchmarks.html) | 12:55:53 | 44/44 | 44/44 | 2,345.8 | 3.444 | 6.316 |
| [2](trial-2/Bolt-benchmarks.html) | 12:57:54 | 44/44 | 44/44 | 2,295.0 | 7.478 | 8.412 |
| [3](trial-3/Bolt-benchmarks.html) | 12:59:47 | 44/44 | 44/44 | 2,371.3 | 3.410 | 6.213 |

Across guests, Bolt completed between 2,295.0 and 2,371.3 no-op jobs/s at eight clients. Absolute rates depend on host load.

We also removed each guest’s observations in turn and recomputed the comparisons using the other two guests. These subsets overlap, so they do not count as new trials.

| Guest omitted | Wins vs Kiri | Wins vs Docker |
| --- | ---: | ---: |
| 1 | 44/44 | 44/44 |
| 2 | 44/44 | 44/44 |
| 3 | 44/44 | 44/44 |

All 44 rankings held against both peers in each guest and every two-guest subset.

## Lowest relative p99 reduction against Kiri Lite

For each sample, the table selects the smallest relative latency reduction against Kiri Lite across the twelve p99 comparisons. Positive values mean Bolt finished sooner. A negative value means Kiri finished sooner. The calculation uses unrounded times and divides the difference by Kiri’s p99.

| Sample | Workload | Bolt p99 (ms) | Kiri p99 (ms) | Reduction |
| --- | --- | ---: | ---: | ---: |
| Combined | Shell check API, 4 clients | 5.2926 | 7.5997 | +30.4% |
| 1 | No-op API, 2 clients | 2.1798 | 3.4946 | +37.6% |
| 2 | Shell check API, 4 clients | 7.4780 | 8.4119 | +11.1% |
| 3 | No-op API, 2 clients | 3.1010 | 4.0453 | +23.3% |

## Tail latency

Each value is the pooled p99 in milliseconds. A serial row has 300 observations per engine. Each fixed-client API row has 900 per engine. A single slow job can move an individual trial’s serial p99.

| Workload and interface | Bolt | Kiri Lite | Docker | Trial wins vs Kiri |
| --- | ---: | ---: | ---: | ---: |
| No-op · API serial | 4.458 | 11.380 | 141.243 | 3/3 |
| No-op · CLI serial | 2.605 | 33.342 | 109.148 | 3/3 |
| No-op · 1 client | 1.704 | 4.009 | 69.166 | 3/3 |
| No-op · 2 clients | 2.497 | 4.030 | 87.257 | 3/3 |
| No-op · 4 clients | 8.611 | 13.666 | 112.867 | 3/3 |
| No-op · 8 clients | 7.044 | 18.216 | 136.126 | 3/3 |
| Shell check · API serial | 2.784 | 5.481 | 98.611 | 3/3 |
| Shell check · CLI serial | 3.223 | 35.955 | 134.438 | 3/3 |
| Shell check · 1 client | 1.914 | 7.734 | 71.831 | 3/3 |
| Shell check · 2 clients | 5.443 | 14.033 | 77.531 | 3/3 |
| Shell check · 4 clients | 5.293 | 7.600 | 81.160 | 3/3 |
| Shell check · 8 clients | 6.868 | 14.137 | 153.252 | 3/3 |

## API throughput

Values are completed jobs per second, with one, two, four or eight clients. Each fixed-client test used three blocks of 100 jobs after five warmups per worker per block in each trial.

| Workload | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| No-op · 1 client | 1,156.2 | 528.2 | 18.9 |
| No-op · 2 clients | 1,845.4 | 792.9 | 38.3 |
| No-op · 4 clients | 1,683.6 | 710.5 | 67.2 |
| No-op · 8 clients | 2,336.9 | 750.4 | 84.1 |
| Shell check · 1 client | 1,000.8 | 407.4 | 18.8 |
| Shell check · 2 clients | 1,481.9 | 612.6 | 39.2 |
| Shell check · 4 clients | 1,981.5 | 801.2 | 71.8 |
| Shell check · 8 clients | 2,060.0 | 718.5 | 80.0 |

## Scope and method

- All engines shared a four-vCPU ARM64 guest with 2 GiB RAM, tmpfs and the same cached Alpine layer. The LinuxKit 6.12.76 kernel ran with [`fb_tunnels=initns`](../../docs/benchmarking.md#offline-linuxkit-guests). The probe found only loopback in a fresh network namespace in each guest.
- Each job created a fresh container. The no-op ran `/bin/true`. The shell job checked that a file was absent, wrote a unique token and verified the readback. API timing includes creation through removal acknowledgement. CLI timing includes process startup and output capture.
- The strict checker compares median, p95 and p99 latency across 12 rows plus throughput across eight rows. Lower latency or higher throughput wins.
- Benchmarks on one host do not establish a universal ranking. A guest boot is the unit of repetition. The 44 comparisons share observations, and three guests do not establish statistical significance.

## Recompute the comparison

From the repository root in Bash, use the raw data for [trial 1](trial-1/), [trial 2](trial-2/) and [trial 3](trial-3/). The strict checker returns status 1 if any trial, pooled result or two-guest subset has a tie or loss.

```bash
dir=results/0.3-dev.10
python3 bench/check_lead.py "$dir"/trial-{1,2,3} --peer kiri --repeatability
python3 bench/check_lead.py "$dir"/trial-{1,2,3} --peer docker --repeatability
python3 bench/native_report.py "$dir"/trial-1 --combine "$dir"/trial-{2,3} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' \
  --output "$dir"/Bolt-benchmarks.html
```
