# Bolt 566c137 on Linux ARM64

[Bolt source build 566c137](https://github.com/maqalaqil/bolt/commit/566c1375b45b989faeafb9511ba14eb1125cf975) led **83/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **4/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **82/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

These changes are in the source build. The downloadable dev.25 packages still use the earlier cleanup policy. Counting rounds separately, Bolt led 501/504 against Kiri Lite and 504/504 against Docker. Several metrics share observations.

## The 14 previous losses

Of the 14 metrics that favored Kiri Lite in the [dev.25 pool](../0.3-dev.25/), Bolt now led **13/14** in the fixed pool and **12/14** in every round. Bolt kept its lead on all 70 metrics it won in the dev.25 pool.

The release and source pools ran on different VMs. The last column compares each new Bolt round with the Kiri Lite run on its own VM. Rows with a client count use sustained loads. API serial rows use the short test.

| Metric | dev.25 Bolt (ms) | New Bolt (ms) | New Kiri Lite (ms) | New Bolt leads |
| --- | ---: | ---: | ---: | ---: |
| No-op API serial p95 | 11.598 | 2.066 | 6.728 | 6/6 |
| No-op API serial p99 | 14.979 | 2.233 | 11.478 | 6/6 |
| Shell check API serial p95 | 10.997 | 2.238 | 14.466 | 6/6 |
| Shell check API serial p99 | 14.387 | 2.485 | 18.662 | 6/6 |
| No-op × 1 max | 102.416 | 81.643 | 28.300 | 4/6 |
| No-op × 2 max | 93.798 | 8.954 | 20.978 | 6/6 |
| No-op × 4 max | 108.599 | 14.376 | 72.651 | 6/6 |
| No-op × 8 max | 139.817 | 23.185 | 129.146 | 6/6 |
| Shell × 1 p99 | 8.767 | 4.834 | 11.042 | 6/6 |
| Shell × 1 max | 72.001 | 6.968 | 21.088 | 5/6 |
| Shell × 2 p99 | 28.038 | 6.159 | 15.943 | 6/6 |
| Shell × 2 max | 92.349 | 10.967 | 32.819 | 6/6 |
| Shell × 4 max | 142.316 | 14.284 | 69.688 | 6/6 |
| Shell × 8 max | 228.341 | 28.695 | 130.783 | 6/6 |



## Sustained single-client latency

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **81.643 ms** for Bolt and **28.300 ms** for Kiri Lite. The p99 was 2.970 ms and 10.078 ms respectively. Of these jobs, 5 for Bolt and 39 for Kiri Lite took more than 10 ms. The table shows the slowest no-op per 1,200-job block alongside the whole round’s score.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 84/84 | 84/84 | 3.340 | 20.260 |
| Fixed 2 | 84/84 | 84/84 | 27.789 | 28.300 |
| Fixed 3 | 82/84 | 84/84 | 81.643 | 13.369 |
| Repeat 1 | 84/84 | 84/84 | 4.755 | 22.490 |
| Repeat 2 | 83/84 | 84/84 | 28.446 | 16.781 |
| Repeat 3 | 84/84 | 84/84 | 11.217 | 39.608 |

## Paired diagnostics

Bolt waits for a quiet gap before closing detached mounts in groups. File deletion starts immediately. The helper also drains at a time or resource limit, so uninterrupted workloads can still stall. Single-use offline workers can stay ready across short pauses on loopback-only kernels. The writable layer for kept containers remains on disk.

On the same three VMs, 90 jobs took more than 10 ms with dev.25 and 0 with the source build, out of 21,600 jobs per build. Median end-to-end time was 1.827 ms for dev.25 and 1.835 ms for the source build. The p99 was **5.033 ms and 3.454 ms**, respectively. The maximum was 364.655 ms and 6.529 ms.

Three additional machines alternated the builds in six pairs of 1,200 timed no-ops, after five warmups per block. Each cell gives dev.25 / source in milliseconds. The 43,200 diagnostic jobs are excluded from competitive scores.

| Sample | Start median | Start p99 | Start max | Total median | Total p99 | Total max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| VM 1 | 0.254 / 0.250 | 1.101 / 1.022 | 4.116 / 2.052 | 1.668 / 1.685 | 4.884 / 3.060 | 76.209 / 4.787 |
| VM 2 | 0.278 / 0.270 | 1.210 / 1.167 | 7.768 / 2.656 | 1.814 / 1.807 | 5.033 / 3.449 | 364.655 / 6.529 |
| VM 3 | 0.294 / 0.300 | 1.231 / 1.231 | 6.842 / 2.293 | 1.988 / 2.016 | 5.112 / 3.666 | 165.084 / 5.319 |
| All | 0.276 / 0.273 | 1.196 / 1.158 | 7.768 / 2.656 | 1.827 / 1.835 | 5.033 / 3.454 | 364.655 / 6.529 |

## Development checks and limits

The first attempt, [13a7520](https://github.com/maqalaqil/bolt/commit/13a7520), left extra descriptors open in 10 of 192 post-block checks. Its Linux cgroup integration test also failed. We excluded that build from release claims. Its [fixed run](https://github.com/maqalaqil/bolt/actions/runs/50443229562), [repeat](https://github.com/maqalaqil/bolt/actions/runs/50443233527) and [paired test](https://github.com/maqalaqil/bolt/actions/runs/50443237284) are separate from this score.

[183f395](../183f395/) cleared the descriptor checks and led 79/84 against Kiri Lite and 84/84 against Docker in its fixed pool. The remaining Kiri Lite leads included four serial API latency comparisons. Those results are archived with their own verifier. The final build adapts worker expiry to gaps between offline starts and requests smaller directory syncs, with only one sync at a time per helper.

### Longer uninterrupted jobs

A separate local stress check ran two 6,400-job no-op blocks per build, reversing order for the second pair. The eight-vCPU Linux ARM64 development VM reported 99.92% idle CPU over 30 seconds before testing. The locally cross-compiled executable had a different digest from the hosted build. This diagnostic compares the same source revision with the released dev.25 binary. It is outside the 84 comparisons and does not measure Kiri Lite or Docker.

| Order | Build | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1 | dev.25 | 806 | 0.901 | 2.051 | 3.638 | 63.937 |
| 2 | Source | 739 | 0.885 | 2.624 | 6.621 | 125.534 |
| 3 | Source | 675 | 0.960 | 3.241 | 8.015 | 112.851 |
| 4 | dev.25 | 729 | 0.890 | 2.494 | 5.769 | 165.671 |

The source build had a higher p99 in both pairs. Continuous streams can reach the cleanup cap repeatedly. A win over a 1,200-job block cannot rule out stalls under longer loads. The [local diagnostic log](long-stream.txt) records the summary and the three slowest jobs in each block. The local executable SHA-256 was `09d38b1c0817a1002918508710e4f01f77fc1c5ea55cc23417be4b9d1ee5b944`.

## Measured binary

The [workflow](https://github.com/maqalaqil/bolt/blob/566c1375b45b989faeafb9511ba14eb1125cf975/.github/workflows/idle-bench.yml) built [commit 566c137](https://github.com/maqalaqil/bolt/commit/566c1375b45b989faeafb9511ba14eb1125cf975) from source on each runner. The version string still reads 0.3.0-dev.25. Check the executable digest to distinguish the builds.

- Source commit `566c1375b45b989faeafb9511ba14eb1125cf975`
- Source executable SHA-256 `b13832ccf3583b409c4cfe0bb901d2b713a5865c3de6088fb31bf345d5ac0df6`
- Published dev.25 baseline executable SHA-256 `f3927a94ce5d29b902de88a1d1c3fee3b08c94e489d813be90930b63afb18db6`

[fixed](https://github.com/maqalaqil/bolt/actions/runs/50445181601) · [repeat](https://github.com/maqalaqil/bolt/actions/runs/50445184791) · [paired](https://github.com/maqalaqil/bolt/actions/runs/50445188293) · [Interactive chart](https://boltrun.dev/#benchmarks) · [Benchmark guide](../../docs/benchmarking.md) · [File hashes](SHA256SUMS)

## Scoring

The fixed pool combines three rounds with 140,400 jobs across nine fresh four-vCPU VMs. Three more rounds used nine fresh VMs without an image pin. Each round uses one short three-engine test and two sustained head-to-head tests. All engines use cached Alpine images with job networking disabled. Bolt runs rootless and both peers run as root. Time includes the container lifecycle and excludes image downloads, desktop startup and VM boot.

Higher throughput and lower latency win at full precision. Each peer has 44 short and 40 sustained comparisons. Omission checks pool two fixed rounds at a time. They reuse observations. Repeats stay outside the fixed pool.

| Sample | Kiri short | Kiri sustained | Kiri total | Docker short | Docker sustained | Docker total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Round 1 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 2 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 3 | 44/44 | 38/40 | 82/84 | 44/44 | 40/40 | 84/84 |
| Omit round 1 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Omit round 2 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Omit round 3 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |

## All individual ties and losses

| Series | Round | Peer | Metric | Bolt | Peer value |
| --- | ---: | ---: | ---: | ---: | ---: |
| fixed | 3 | Kiri Lite | Single-client no-op maximum (ms) | 81.643 | 13.369 |
| fixed | 3 | Kiri Lite | Single-client shell maximum (ms) | 6.968 | 6.308 |
| repeat | 2 | Kiri Lite | Single-client no-op maximum (ms) | 28.446 | 16.781 |

## Runner details

Each VM had to be at least 95% CPU idle over 30 seconds before measurement. This cannot exclude later interference or contention on shared physical hardware. Each pair ran on the same VM. The fixed series measured 99.57%–99.77% idle and the repeat series measured 99.21%–99.76%.

| Trial | Attempt | Image | Kernel | ARM part | Idle |
| --- | ---: | ---: | ---: | ---: | ---: |
| [fixed short 1](fixed/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.57% |
| [fixed short 2](fixed/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [fixed short 3](fixed/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [fixed kiri 1](fixed/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.77% |
| [fixed kiri 2](fixed/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [fixed kiri 3](fixed/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [fixed docker 1](fixed/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.59% |
| [fixed docker 2](fixed/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.75% |
| [fixed docker 3](fixed/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [repeat short 1](repeat/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.21% |
| [repeat short 2](repeat/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.76% |
| [repeat short 3](repeat/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.62% |
| [repeat kiri 1](repeat/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.28% |
| [repeat kiri 2](repeat/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.50% |
| [repeat kiri 3](repeat/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat docker 1](repeat/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.66% |
| [repeat docker 2](repeat/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat docker 3](repeat/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [paired phases 1](paired/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.60% |
| [paired phases 2](paired/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.76% |
| [paired phases 3](paired/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.69% |

## Verify locally

Run from the repository root. The second implementation reconstructs fixed-image metrics directly from the samples.

```sh
python3 -B results/566c137/verify.py
python3 -B results/0.3-dev.21/independent.py results/566c137/fixed
```

Use `--strict` with the first command to reject any tie or loss, including omission checks. For another run select `source` and `full` in the idle workflow at this revision. Set the runner image to `20261213.219.1` for the fixed series, then leave it blank for the repeat. Select `phases` separately for the paired diagnostic.
