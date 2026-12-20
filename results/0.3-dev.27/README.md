# Bolt dev.27 vs. Kiri Lite and Docker

The published dev.27 Linux ARM64 binary led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2. Bolt led the same **83/84** metrics against Kiri Lite and **84/84** against Docker in all six rounds.

Counting rounds separately, Bolt led **503/504** against Kiri Lite and **504/504** against Docker. Bolt led every metric in **5/6** rounds against Kiri Lite and **6/6** against Docker. Several metrics use the same jobs.

| Sample | vs. Kiri Lite | vs. Docker |
| --- | ---: | ---: |
| Fixed pool | 84/84 | 84/84 |
| Fixed 1 | 83/84 | 84/84 |
| Fixed 2 | 84/84 | 84/84 |
| Fixed 3 | 84/84 | 84/84 |
| Repeat 1 | 84/84 | 84/84 |
| Repeat 2 | 84/84 | 84/84 |
| Repeat 3 | 84/84 | 84/84 |

[Explore the chart](https://boltrun.dev/#benchmarks) · [Method](../../docs/benchmarking.md#release-dev27) · [Checksums](SHA256SUMS)

## Measured binary

Every guest fetched the [published ARM64 CLI archive](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.27/bolt-0.3.0-dev.27-linux-aarch64.tar.gz), checked its digest before extraction and recorded the executable hash. The benchmark workflow runs from a later commit so that it can select the release.

- [Release commit](https://github.com/maqalaqil/bolt/commit/5ba9a66e4ef37f7b838946cb2f98805bea190ce9) · `5ba9a66e4ef37f7b838946cb2f98805bea190ce9`
- [Workflow commit](https://github.com/maqalaqil/bolt/commit/bd1e84d2f365c7a1075e21903f3e2daaf7e7dda5) · `bd1e84d2f365c7a1075e21903f3e2daaf7e7dda5`
- Archive SHA-256 · `d6e00d6a44cbe1c17e9eb3e9848978c943bc090ef8dd7b9d205be316696eca6d`
- Executable SHA-256 · `6ec526801b055bc771a6cd152ef88af37c741a9d56244e9b7ca3a675582be875`

## What the scores measure

On December 20, 2026, each of six rounds used three fresh Ubuntu 22.04 ARM64 VMs with four vCPUs each. One VM ran short trials with all three engines. Two other VMs ran sustained workloads, pairing Bolt with one peer each. Bolt ran rootless. Kiri Lite and Docker ran as root. Jobs used a cached Alpine image and disabled networking. The timer covers the container lifecycle and excludes image pulls and desktop or VM startup.

The short suite has 44 comparisons per peer. It tests serial API and CLI jobs, plus API jobs at 1, 2, 4 and 8 clients. The sustained suite has 40 comparisons per peer across the same concurrency levels. Each engine runs no-ops and shell jobs that write and verify a unique token. The order rotates between blocks. We count strictly higher throughput or lower latency as a lead, using original precision. Throughput uses total jobs divided by elapsed time. Pooled p95, p99 and maxima use the raw latencies. Each sustained block contains 1,200 jobs after warmups.

The fixed pool includes the first three rounds. The three repeat rounds used unpinned runner images and remain separate. The first group and the repeat group each include 140,400 timed jobs. Recalculating the fixed pool after omitting each round checks sensitivity without adding observations.

| Sample | vs. Kiri Lite | vs. Docker |
| --- | ---: | ---: |
| Omit fixed 1 | 84/84 | 84/84 |
| Omit fixed 2 | 84/84 | 84/84 |
| Omit fixed 3 | 84/84 | 84/84 |

## Pooled ties and losses

Bolt led every comparison in the fixed pool.

## All individual ties and losses

| Round | Peer | Metric | Bolt | Peer value |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | Kiri Lite | Sustained shell × 1 p99 (ms) | 6.035366 | 5.273488 |

### Single-client latency

The table compares sustained shell p99 and the slowest single no-op against Kiri Lite, in milliseconds. A maximum represents one job.

| Round | Bolt shell p99 | Kiri shell p99 | Bolt no-op max | Kiri no-op max |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 6.035 | 5.273 | 4.690 | 15.127 |
| Fixed 2 | 2.901 | 5.520 | 3.711 | 12.134 |
| Fixed 3 | 5.493 | 15.458 | 48.443 | 52.581 |
| Repeat 1 | 2.889 | 5.629 | 4.057 | 17.784 |
| Repeat 2 | 6.656 | 8.693 | 7.599 | 11.785 |
| Repeat 3 | 2.466 | 8.619 | 6.036 | 17.140 |

Single-client shell p99 under sustained load was 6.035 ms for Bolt versus 5.273 ms for Kiri Lite in fixed round 1. Bolt led that metric in the other five rounds. Pooling the three fixed rounds gives 4.101 ms for Bolt and 11.874 ms for Kiri Lite.

In the [first fixed block](fixed/stress/trial-1/throughput.json), 12 of the 13 Bolt shell jobs at or above p99 occurred at the same position in a repeating 64-job pattern. Their one-based positions, including the one exception, were 60, 124, 188, 252, 316, 380, 445, 508, 572, 636, 764, 1084, 1148. The [cleanup code](https://github.com/maqalaqil/bolt/blob/5ba9a66e4ef37f7b838946cb2f98805bea190ce9/src/api/reclaim.rs#L222) schedules a directory sync every 64 removals. The timing pattern suggests a follow-up experiment. It does not establish what caused the delay.

## The 14 previous losses

These were the metrics Kiri Lite won in the [dev.25 fixed pool](../0.3-dev.25/). Times are in milliseconds.

| Metric | dev.27 | Kiri Lite | Rounds led by Bolt |
| --- | ---: | ---: | ---: |
| No-op API serial p95 (ms) | 2.768 | 8.750 | 6/6 |
| No-op API serial p99 (ms) | 3.640 | 17.487 | 6/6 |
| Shell check API serial p95 (ms) | 2.614 | 16.205 | 6/6 |
| Shell check API serial p99 (ms) | 3.454 | 21.142 | 6/6 |
| Sustained no-op × 1 max (ms) | 48.443 | 52.581 | 6/6 |
| Sustained no-op × 2 max (ms) | 6.091 | 42.191 | 6/6 |
| Sustained no-op × 4 max (ms) | 11.380 | 83.666 | 6/6 |
| Sustained no-op × 8 max (ms) | 24.840 | 135.769 | 6/6 |
| Sustained shell × 1 p99 (ms) | 4.101 | 11.874 | 5/6 |
| Sustained shell × 1 max (ms) | 8.724 | 31.905 | 6/6 |
| Sustained shell × 2 p99 (ms) | 6.549 | 15.906 | 6/6 |
| Sustained shell × 2 max (ms) | 10.292 | 23.976 | 6/6 |
| Sustained shell × 4 max (ms) | 13.503 | 74.115 | 6/6 |
| Sustained shell × 8 max (ms) | 26.929 | 177.739 | 6/6 |

## Longer uninterrupted jobs

Three separate VMs alternated dev.25 and dev.27. Each pair had two blocks of 6,400 no-op jobs with the same host and a fresh daemon per block. Each block excluded five warmups. Across 38,400 timed jobs per build, p99 was **4.715 ms on dev.25** and **4.795 ms on dev.27**. Dev.27 had lower p99 in **3/6 pairs**. This separate diagnostic compares Bolt releases only.

| VM | Pair | First build | dev.25 p99 (ms) | dev.27 p99 (ms) |
| --- | ---: | ---: | ---: | ---: |
| 1 | 1 | dev.25 | 4.578 | 4.631 |
| 1 | 2 | dev.27 | 5.312 | 5.100 |
| 2 | 1 | dev.25 | 3.611 | 4.444 |
| 2 | 2 | dev.27 | 3.627 | 4.744 |
| 3 | 1 | dev.25 | 5.090 | 4.793 |
| 3 | 2 | dev.27 | 5.212 | 4.934 |

| Build | Median (ms) | p99 (ms) | Max (ms) | Jobs over 10 ms |
| --- | ---: | ---: | ---: | ---: |
| dev.25 | 1.482 | 4.715 | 93.154 | 176 |
| dev.27 | 1.506 | 4.795 | 126.338 | 151 |

The same VMs first ran six pairs of 1,200 jobs, giving 21,600 jobs per release. The phase timers include client and scheduling overhead. The 120,000 diagnostic jobs are separate from the competitive scores.

| Build | Median (ms) | p99 (ms) | Max (ms) | Jobs over 10 ms |
| --- | ---: | ---: | ---: | ---: |
| dev.25 | 1.488 | 4.319 | 1261.408 | 110 |
| dev.27 | 1.482 | 2.951 | 9.168 | 0 |

## Runner details

The guest CPU had to be at least 95% idle for 30 seconds immediately before timing. The longer diagnostics repeated the check. Across all 24 accepted windows, idle CPU ranged from 98.74% to 99.78%. Host sharing and later activity can still affect latency. Every measurement is included.

[Fixed workflow](https://github.com/maqalaqil/bolt/actions/runs/50643332156) · [Repeat workflow](https://github.com/maqalaqil/bolt/actions/runs/50643343973) · [Paired workflow](https://github.com/maqalaqil/bolt/actions/runs/50643346502)

| Trial | Runner image | Kernel | ARM part | Initial CPU idle |
| --- | ---: | ---: | ---: | ---: |
| [fixed short 1](fixed/stock/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.66% |
| [fixed short 2](fixed/stock/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.25% |
| [fixed short 3](fixed/stock/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.28% |
| [fixed kiri 1](fixed/stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.76% |
| [fixed kiri 2](fixed/stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [fixed kiri 3](fixed/stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.69% |
| [fixed docker 1](fixed/docker-stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.68% |
| [fixed docker 2](fixed/docker-stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [fixed docker 3](fixed/docker-stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [repeat short 1](repeat/stock/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.64% |
| [repeat short 2](repeat/stock/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.68% |
| [repeat short 3](repeat/stock/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.69% |
| [repeat kiri 1](repeat/stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [repeat kiri 2](repeat/stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [repeat kiri 3](repeat/stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.78% |
| [repeat docker 1](repeat/docker-stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [repeat docker 2](repeat/docker-stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [repeat docker 3](repeat/docker-stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.28% |
| [paired phases 1](paired/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.38% |
| [paired phases 2](paired/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 98.74% |
| [paired phases 3](paired/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.32% |

## Verification

Run from the repository root with Python 3.10 or later.

```sh
python3 -B results/0.3-dev.27/verify.py
python3 -B results/0.3-dev.21/independent.py results/0.3-dev.27/fixed
```

The first command verifies the files, binary identities, idle gates, raw jobs, rotations, per-round scores and diagnostic timings. Supply `--archive PATH` to check the downloaded Linux ARM64 release too. Add `--strict` to fail on any tie or loss, including omission checks. The independent calculator reads the original fixed-round samples without importing Bolt's benchmark code.
