# Bolt 183f395 on Linux ARM64

[Bolt source build 183f395](https://github.com/maqalaqil/bolt/commit/183f395719a6928d0064cc72c32e68eab5e40cee) led **79/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led all 84 comparisons in all six rounds against Docker. Kiri Lite led at least two comparisons in each round. It led on the same **78/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

These changes are in the source build. The downloadable dev.25 packages still use the earlier cleanup policy. Counting rounds separately, Bolt led 481/504 against Kiri Lite and 504/504 against Docker. Several metrics share observations.

## The 14 previous losses

Of the 14 metrics that favored Kiri Lite in the [dev.25 pool](../0.3-dev.25/), Bolt now led **9/14** in the fixed pool and **8/14** in every round. Bolt kept its lead on all 70 metrics it won in the dev.25 pool.

The release and source pools ran on different VMs. The last column compares each new Bolt round with the Kiri Lite run on its own VM. Rows with a client count use sustained loads. API serial rows use the short test.

| Metric | dev.25 Bolt (ms) | New Bolt (ms) | New Kiri Lite (ms) | New Bolt leads |
| --- | ---: | ---: | ---: | ---: |
| No-op API serial p95 | 11.598 | 11.066 | 7.993 | 0/6 |
| No-op API serial p99 | 14.979 | 15.102 | 12.492 | 0/6 |
| Shell check API serial p95 | 10.997 | 11.270 | 8.857 | 1/6 |
| Shell check API serial p99 | 14.387 | 15.582 | 13.940 | 2/6 |
| No-op × 1 max | 102.416 | 6.147 | 21.136 | 5/6 |
| No-op × 2 max | 93.798 | 11.946 | 30.889 | 6/6 |
| No-op × 4 max | 108.599 | 16.384 | 78.076 | 6/6 |
| No-op × 8 max | 139.817 | 27.849 | 119.837 | 6/6 |
| Shell × 1 p99 | 8.767 | 3.009 | 5.787 | 6/6 |
| Shell × 1 max | 72.001 | 18.807 | 18.643 | 5/6 |
| Shell × 2 p99 | 28.038 | 7.523 | 14.671 | 6/6 |
| Shell × 2 max | 92.349 | 16.746 | 39.252 | 6/6 |
| Shell × 4 max | 142.316 | 21.113 | 71.740 | 6/6 |
| Shell × 8 max | 228.341 | 34.570 | 120.533 | 6/6 |



## Sustained single-client latency

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **6.147 ms** for Bolt and **21.136 ms** for Kiri Lite. The p99 was 2.838 ms and 5.478 ms respectively. Of these jobs, 0 for Bolt and 11 for Kiri Lite took more than 10 ms. The table shows the slowest no-op per 1,200-job block alongside the whole round’s score.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 79/84 | 84/84 | 6.147 | 21.136 |
| Fixed 2 | 80/84 | 84/84 | 3.437 | 13.762 |
| Fixed 3 | 81/84 | 84/84 | 4.778 | 18.874 |
| Repeat 1 | 82/84 | 84/84 | 18.486 | 19.847 |
| Repeat 2 | 79/84 | 84/84 | 27.216 | 19.731 |
| Repeat 3 | 80/84 | 84/84 | 6.214 | 29.101 |

## Paired diagnostics

Bolt waits for a quiet gap before closing detached mounts in groups. File deletion starts immediately. The helper also drains at a time or resource limit, so uninterrupted workloads can still stall. Single-use offline workers can stay ready across short pauses on loopback-only kernels. The writable layer for kept containers remains on disk.

On the same three VMs, 105 jobs took more than 10 ms with dev.25 and 0 with the source build, out of 21,600 jobs per build. Median end-to-end time was 1.740 ms for dev.25 and 1.738 ms for the source build. The p99 was **4.847 ms and 3.152 ms**, respectively. The maximum was 197.620 ms and 6.866 ms.

Three additional machines alternated the builds in six pairs of 1,200 timed no-ops, after five warmups per block. Each cell gives dev.25 / source in milliseconds. The 43,200 diagnostic jobs are excluded from competitive scores.

| Sample | Start median | Start p99 | Start max | Total median | Total p99 | Total max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| VM 1 | 0.271 / 0.265 | 1.151 / 1.087 | 12.892 / 4.482 | 1.755 / 1.764 | 4.762 / 3.214 | 55.756 / 6.866 |
| VM 2 | 0.264 / 0.257 | 1.126 / 1.009 | 8.159 / 2.241 | 1.692 / 1.670 | 4.671 / 3.105 | 197.620 / 6.190 |
| VM 3 | 0.271 / 0.267 | 1.191 / 1.084 | 7.141 / 2.260 | 1.767 / 1.774 | 4.988 / 3.139 | 188.307 / 4.695 |
| All | 0.269 / 0.263 | 1.167 / 1.060 | 12.892 / 4.482 | 1.740 / 1.738 | 4.847 / 3.152 | 197.620 / 6.866 |

## Measured binary

The [workflow](https://github.com/maqalaqil/bolt/blob/183f395719a6928d0064cc72c32e68eab5e40cee/.github/workflows/idle-bench.yml) built [commit 183f395](https://github.com/maqalaqil/bolt/commit/183f395719a6928d0064cc72c32e68eab5e40cee) from source on each runner. The version string still reads 0.3.0-dev.25. Check the executable digest to distinguish the builds.

- Source commit `183f395719a6928d0064cc72c32e68eab5e40cee`
- Source executable SHA-256 `55890294a1b370f699cb418390083f60d9259c653337447128f9d25aa26229e1`
- Published dev.25 baseline executable SHA-256 `f3927a94ce5d29b902de88a1d1c3fee3b08c94e489d813be90930b63afb18db6`

[fixed](https://github.com/maqalaqil/bolt/actions/runs/50444237348) · [repeat](https://github.com/maqalaqil/bolt/actions/runs/50444240540) · [paired](https://github.com/maqalaqil/bolt/actions/runs/50444243746) · [Benchmark guide](../../docs/benchmarking.md) · [File hashes](SHA256SUMS)

## Scoring

The fixed pool combines three rounds with 140,400 jobs across nine fresh four-vCPU VMs. Three more rounds used nine fresh VMs without an image pin. Each round uses one short three-engine test and two sustained head-to-head tests. All engines use cached Alpine images with job networking disabled. Bolt runs rootless and both peers run as root. Time includes the container lifecycle and excludes image downloads, desktop startup and VM boot.

Higher throughput and lower latency win at full precision. Each peer has 44 short and 40 sustained comparisons. Omission checks pool two fixed rounds at a time. They reuse observations. Repeats stay outside the fixed pool.

| Sample | Kiri short | Kiri sustained | Kiri total | Docker short | Docker sustained | Docker total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 40/44 | 39/40 | 79/84 | 44/44 | 40/40 | 84/84 |
| Round 1 | 40/44 | 39/40 | 79/84 | 44/44 | 40/40 | 84/84 |
| Round 2 | 40/44 | 40/40 | 80/84 | 44/44 | 40/40 | 84/84 |
| Round 3 | 41/44 | 40/40 | 81/84 | 44/44 | 40/40 | 84/84 |
| Omit round 1 | 41/44 | 40/40 | 81/84 | 44/44 | 40/40 | 84/84 |
| Omit round 2 | 41/44 | 39/40 | 80/84 | 44/44 | 40/40 | 84/84 |
| Omit round 3 | 40/44 | 39/40 | 79/84 | 44/44 | 40/40 | 84/84 |

## All individual ties and losses

| Series | Round | Peer | Metric | Bolt | Peer value |
| --- | ---: | ---: | ---: | ---: | ---: |
| fixed | 1 | Kiri Lite | No-op API serial p95_ms | 11.381 | 8.126 |
| fixed | 1 | Kiri Lite | No-op API serial p99_ms | 14.892 | 12.828 |
| fixed | 1 | Kiri Lite | Shell check API serial p95_ms | 11.270 | 11.018 |
| fixed | 1 | Kiri Lite | Shell check API serial p99_ms | 15.582 | 11.757 |
| fixed | 1 | Kiri Lite | Single-client shell maximum (ms) | 18.807 | 16.340 |
| fixed | 2 | Kiri Lite | No-op API serial p95_ms | 10.438 | 6.356 |
| fixed | 2 | Kiri Lite | No-op API serial p99_ms | 16.618 | 6.613 |
| fixed | 2 | Kiri Lite | Shell check API serial p95_ms | 11.322 | 7.074 |
| fixed | 2 | Kiri Lite | Shell check API serial p99_ms | 16.015 | 8.031 |
| fixed | 3 | Kiri Lite | No-op API serial p95_ms | 11.825 | 8.820 |
| fixed | 3 | Kiri Lite | No-op API serial p99_ms | 13.671 | 11.589 |
| fixed | 3 | Kiri Lite | Shell check API serial p95_ms | 10.722 | 7.828 |
| repeat | 1 | Kiri Lite | No-op API serial p95_ms | 10.378 | 8.066 |
| repeat | 1 | Kiri Lite | No-op API serial p99_ms | 12.277 | 10.847 |
| repeat | 2 | Kiri Lite | No-op API serial p95_ms | 10.942 | 6.459 |
| repeat | 2 | Kiri Lite | No-op API serial p99_ms | 16.638 | 7.020 |
| repeat | 2 | Kiri Lite | Shell check API serial p95_ms | 13.080 | 6.989 |
| repeat | 2 | Kiri Lite | Shell check API serial p99_ms | 16.262 | 7.217 |
| repeat | 2 | Kiri Lite | Single-client no-op maximum (ms) | 27.216 | 19.731 |
| repeat | 3 | Kiri Lite | No-op API serial p95_ms | 11.839 | 6.332 |
| repeat | 3 | Kiri Lite | No-op API serial p99_ms | 14.789 | 6.681 |
| repeat | 3 | Kiri Lite | Shell check API serial p95_ms | 10.953 | 7.059 |
| repeat | 3 | Kiri Lite | Shell check API serial p99_ms | 13.747 | 7.481 |

## Runner details

Each VM had to be at least 95% CPU idle over 30 seconds before measurement. This cannot exclude later interference or contention on shared physical hardware. Each pair ran on the same VM. The fixed series measured 99.64%–99.80% idle and the repeat series measured 99.62%–99.78%.

| Trial | Attempt | Image | Kernel | ARM part | Idle |
| --- | ---: | ---: | ---: | ---: | ---: |
| [fixed short 1](fixed/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.64% |
| [fixed short 2](fixed/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [fixed short 3](fixed/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.66% |
| [fixed kiri 1](fixed/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [fixed kiri 2](fixed/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [fixed kiri 3](fixed/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.75% |
| [fixed docker 1](fixed/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [fixed docker 2](fixed/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.80% |
| [fixed docker 3](fixed/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat short 1](repeat/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [repeat short 2](repeat/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [repeat short 3](repeat/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.76% |
| [repeat kiri 1](repeat/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.78% |
| [repeat kiri 2](repeat/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [repeat kiri 3](repeat/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.62% |
| [repeat docker 1](repeat/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [repeat docker 2](repeat/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [repeat docker 3](repeat/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [paired phases 1](paired/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.52% |
| [paired phases 2](paired/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [paired phases 3](paired/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.75% |

## Verify locally

Run from the repository root. The second implementation reconstructs fixed-image metrics directly from the samples.

```sh
python3 -B results/183f395/verify.py
python3 -B results/0.3-dev.21/independent.py results/183f395/fixed
```

Use `--strict` with the first command to reject any tie or loss, including omission checks. For another run select `source` and `full` in the idle workflow at this revision. Set the runner image to `20261213.219.1` for the fixed series, then leave it blank for the repeat. Select `phases` separately for the paired diagnostic.
