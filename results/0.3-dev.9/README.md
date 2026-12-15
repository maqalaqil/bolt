# Bolt 0.3.0-dev.9 on tuned LinuxKit

Bolt’s ARM64 build from [b589970](https://github.com/maqalaqil/bolt/commit/b58997036870282fc51630f1ed64c9ec959e5c78) led **44/44 against Kiri Lite and 44/44 against Docker** across three fresh Linux guests. The test set covers short jobs on one Apple M4 Max. It measures process and container lifecycle overhead. It does not measure interactive typing, service shutdown time, network traffic or desktop VM startup.

[Combined report](Bolt-benchmarks.html) · [Guest configuration and checksums](setup.json) · [Reproduction guide](../../docs/benchmarking.md)

| Pooled results · 25,200 jobs | Bolt 0.3.0-dev.9 | Kiri Lite 0.3.3 | Docker 29.10.2 |
| --- | ---: | ---: | ---: |
| Serial API no-op median | 0.907 ms | 1.927 ms | 50.090 ms |
| Serial API shell median | 0.990 ms | 2.046 ms | 50.061 ms |
| Eight clients, no-op jobs/s | 1,749.5 | 329.5 | 62.9 |
| Eight clients, shell jobs/s | 2,645.7 | 942.2 | 100.1 |

## How much did the results vary?

We chose three trials before running this executable. Each trial booted a fresh guest and measured 8,400 jobs across three engines. All three trials are included. The last two columns track shell p99 with four concurrent clients.

| Trial | Start UTC on Dec 15, 2026 | Wins vs Kiri | Wins vs Docker | Bolt no-op jobs/s at 8 clients | Bolt shell p99 at 4 clients (ms) | Kiri shell p99 at 4 clients (ms) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| [1](trial-1/Bolt-benchmarks.html) | 12:28:30 | 44/44 | 44/44 | 2,724.5 | 3.420 | 6.494 |
| [2](trial-2/Bolt-benchmarks.html) | 12:30:10 | 44/44 | 44/44 | 2,637.9 | 3.349 | 6.155 |
| [3](trial-3/Bolt-benchmarks.html) | 12:31:51 | 44/44 | 44/44 | 1,032.4 | 4.353 | 7.673 |

The largest variation came from the eight-client no-op test. In the third guest, throughput fell for all three engines and Bolt’s p99 rose to 35.643 ms. The measurements do not establish a cause. We retained each block and calculated pooled throughput from the total number of jobs divided by their combined elapsed time.

| Eight-client no-op | Bolt jobs/s | Kiri jobs/s | Docker jobs/s | Bolt p99 (ms) | Kiri p99 (ms) | Docker p99 (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Trial 1 | 2,724.5 | 889.6 | 96.1 | 5.139 | 13.562 | 114.017 |
| Trial 2 | 2,637.9 | 853.8 | 100.8 | 5.695 | 16.268 | 108.074 |
| Trial 3 | 1,032.4 | 146.9 | 36.5 | 35.643 | 125.403 | 653.577 |

We also removed each guest’s observations in turn and recomputed the comparisons using the other two guests. These subsets overlap, so they do not count as new trials.

| Guest omitted | Wins vs Kiri | Wins vs Docker |
| --- | ---: | ---: |
| 1 | 44/44 | 44/44 |
| 2 | 44/44 | 44/44 |
| 3 | 44/44 | 44/44 |

All 44 rankings held against both peers in each guest and every two-guest subset.

An [earlier executable](initial-build/) scored 43/44 against Kiri and 44/44 against Docker. It predates terminal fixes and has a different binary checksum. We retained all 8,400 observations from that run separately.

## Tail latency

Each value is the pooled p99 in milliseconds. A serial row has 300 observations per engine. Each fixed-client API row has 900 per engine. A single slow job can move an individual trial’s serial p99.

| Workload and interface | Bolt | Kiri Lite | Docker | Trial wins vs Kiri |
| --- | ---: | ---: | ---: | ---: |
| No-op · API serial | 1.572 | 3.229 | 75.597 | 3/3 |
| No-op · CLI serial | 1.441 | 16.978 | 77.424 | 3/3 |
| No-op · 1 client | 1.430 | 2.208 | 63.743 | 3/3 |
| No-op · 2 clients | 1.986 | 3.983 | 66.766 | 3/3 |
| No-op · 4 clients | 3.528 | 7.231 | 73.708 | 3/3 |
| No-op · 8 clients | 23.952 | 101.494 | 541.167 | 3/3 |
| Shell check · API serial | 1.751 | 3.221 | 66.843 | 3/3 |
| Shell check · CLI serial | 1.496 | 19.648 | 78.595 | 3/3 |
| Shell check · 1 client | 1.674 | 2.550 | 62.854 | 3/3 |
| Shell check · 2 clients | 2.076 | 3.501 | 63.381 | 3/3 |
| Shell check · 4 clients | 3.600 | 7.506 | 77.188 | 3/3 |
| Shell check · 8 clients | 5.769 | 11.104 | 106.480 | 3/3 |

## API throughput

Values are completed jobs per second, with one, two, four or eight clients. Each fixed-client test used three blocks of 100 jobs after five warmups per worker per block in each trial.

| Workload | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| No-op · 1 client | 1,400.2 | 669.8 | 20.4 |
| No-op · 2 clients | 2,180.5 | 898.4 | 42.7 |
| No-op · 4 clients | 2,394.0 | 929.0 | 77.5 |
| No-op · 8 clients | 1,749.5 | 329.5 | 62.9 |
| Shell check · 1 client | 1,315.0 | 610.4 | 20.6 |
| Shell check · 2 clients | 2,017.3 | 890.0 | 42.3 |
| Shell check · 4 clients | 2,187.5 | 821.3 | 73.2 |
| Shell check · 8 clients | 2,645.7 | 942.2 | 100.1 |

## Scope and method

- All engines shared a four-vCPU ARM64 guest with 2 GiB RAM, tmpfs and the same cached Alpine layer. The LinuxKit 6.12.76 kernel ran with [`fb_tunnels=initns`](../../docs/benchmarking.md#offline-linuxkit-guests). The probe found only loopback in a fresh network namespace in each guest.
- Each job created a fresh container. The no-op ran `/bin/true`. The shell job checked that a file was absent, wrote a unique token and verified the readback. API timing includes creation through removal acknowledgement. CLI timing includes process startup and output capture.
- The strict checker compares median, p95 and p99 latency across 12 rows plus throughput across eight rows. Lower latency or higher throughput wins. Several metrics share observations. The score counts comparisons and does not estimate statistical significance.
- The kernel can change the ranking. See the [earlier default LinuxKit control](../0.3-dev.6-linuxkit/stock/) and [five-trial study](../0.3-dev.6-confirmation/) of dev.6. These are different builds. None of those measurements enter this result.

## Recompute the comparison

From the repository root in Bash, use the raw data for [trial 1](trial-1/), [trial 2](trial-2/) and [trial 3](trial-3/). The strict checker returns status 1 if any trial, pooled result or two-guest subset has a tie or loss.

```bash
dir=results/0.3-dev.9
python3 bench/check_lead.py "$dir"/trial-{1,2,3} --peer kiri --repeatability
python3 bench/check_lead.py "$dir"/trial-{1,2,3} --peer docker --repeatability
python3 bench/native_report.py "$dir"/trial-1 --combine "$dir"/trial-{2,3} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' \
  --output "$dir"/Bolt-benchmarks.html
```
