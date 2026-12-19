# Bolt 04fa30f on Linux ARM64

[Bolt source build 04fa30f](https://github.com/maqalaqil/bolt/commit/04fa30f7c61eb5d5666e6ccf393233a823bb64ac) led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **5/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **83/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

The dev.25 downloads predate these source changes. Counting rounds separately, Bolt led 503/504 against Kiri Lite and 504/504 against Docker. Several metrics share observations.

## The 14 previous losses

Of the 14 metrics that favored Kiri Lite in the [dev.25 pool](../0.3-dev.25/), Bolt now led **14/14** in the fixed pool and **13/14** in every round. Bolt kept its lead on the remaining 70 metrics in the fixed pool.

The release and source pools ran on different VMs. The last column compares each new Bolt round with the Kiri Lite run on its own VM. Rows with a client count use sustained loads. API serial rows use the short test.

| Metric | dev.25 Bolt (ms) | New Bolt (ms) | New Kiri Lite (ms) | New Bolt leads |
| --- | ---: | ---: | ---: | ---: |
| No-op API serial p95 | 11.598 | 2.155 | 7.517 | 6/6 |
| No-op API serial p99 | 14.979 | 2.512 | 12.449 | 6/6 |
| Shell check API serial p95 | 10.997 | 2.392 | 16.123 | 6/6 |
| Shell check API serial p99 | 14.387 | 2.558 | 19.808 | 6/6 |
| No-op × 1 max | 102.416 | 26.154 | 55.505 | 6/6 |
| No-op × 2 max | 93.798 | 6.979 | 22.521 | 6/6 |
| No-op × 4 max | 108.599 | 11.342 | 71.898 | 6/6 |
| No-op × 8 max | 139.817 | 24.818 | 121.977 | 6/6 |
| Shell × 1 p99 | 8.767 | 3.288 | 6.628 | 5/6 |
| Shell × 1 max | 72.001 | 7.711 | 13.034 | 6/6 |
| Shell × 2 p99 | 28.038 | 5.892 | 11.979 | 6/6 |
| Shell × 2 max | 92.349 | 8.556 | 21.067 | 6/6 |
| Shell × 4 max | 142.316 | 14.014 | 83.340 | 6/6 |
| Shell × 8 max | 228.341 | 21.501 | 136.371 | 6/6 |



## Sustained single-client latency

In [bca5fa4](../bca5fa4/), the slowest single-client no-op was the only metric that favored Kiri Lite. Bolt lost it twice in six rounds, with peaks of 47.763 and 27.996 ms. An [intermediate build](../bda5598/) that waited for pressure before requesting directory syncs caused new shell spikes. It also failed an idle descriptor check and is excluded from the scores. [More frequent early syncs](../d1d0c5f/) reduced the spikes but still lost the single-client maximum in five rounds. With [longer initial intervals](../0319958/), single-client and two-client shell jobs stalled around sync boundaries. These builds ran on separate hosts.

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **26.154 ms** for Bolt and **55.505 ms** for Kiri Lite. The p99 was 3.012 ms and 8.782 ms respectively. Of these jobs, 2 for Bolt and 29 for Kiri Lite took more than 10 ms. The table shows the slowest no-op per 1,200-job block alongside the whole round’s score.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 84/84 | 84/84 | 2.800 | 22.232 |
| Fixed 2 | 83/84 | 84/84 | 13.260 | 20.608 |
| Fixed 3 | 84/84 | 84/84 | 26.154 | 55.505 |
| Repeat 1 | 84/84 | 84/84 | 3.243 | 14.462 |
| Repeat 2 | 84/84 | 84/84 | 4.054 | 19.545 |
| Repeat 3 | 84/84 | 84/84 | 17.088 | 17.356 |

### Single-client shell p99

In [fixed round 2](fixed/stress/trial-2/throughput.json), Kiri Lite led on single-client shell p99, 5.522 ms against 6.021 ms for Bolt. The 14 slowest Bolt shell jobs were numbers 60, 124, 188, 252, 316, 380, 444, 508, 636, 700, 764, 828, 1020, 1084 after warm-up. Each fell one job after a multiple of 64 when the five warm-ups are included. That pattern matches the directory sync interval. The benchmark does not trace kernel writeback, so it cannot establish causation.

## Paired diagnostics

Bolt requests a directory sync every 64 discarded mounts, half the removal queue capacity. During sustained traffic, groups shrink from 1,536 to 512 mounts. Up to 256 threads close mounts during forced drains. Quiet drains and shutdown use up to 128. Kept containers retain their writable layers.

On the same three VMs, 98 jobs took more than 10 ms with dev.25 and 0 with the source build, out of 21,600 jobs per build. Median end-to-end time was 1.846 ms for dev.25 and 1.817 ms for the source build. The p99 was **5.175 ms and 3.590 ms**, respectively. The maximum was 120.802 ms and 6.031 ms.

Three additional machines alternated the builds in six pairs of 1,200 timed no-ops, after five warmups per block. Each cell gives dev.25 / source in milliseconds. The 43,200 diagnostic jobs are excluded from competitive scores.

| Sample | Start median | Start p99 | Start max | Total median | Total p99 | Total max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| VM 1 | 0.303 / 0.319 | 1.339 / 1.250 | 7.708 / 3.466 | 1.993 / 1.979 | 5.517 / 3.907 | 120.802 / 6.031 |
| VM 2 | 0.270 / 0.277 | 1.165 / 1.019 | 6.462 / 2.352 | 1.704 / 1.672 | 4.590 / 3.171 | 48.154 / 4.426 |
| VM 3 | 0.277 / 0.282 | 1.165 / 1.153 | 12.346 / 3.713 | 1.831 / 1.791 | 5.182 / 3.510 | 67.507 / 5.503 |
| All | 0.284 / 0.293 | 1.240 / 1.166 | 12.346 / 3.713 | 1.846 / 1.817 | 5.175 / 3.590 | 120.802 / 6.031 |

## Longer uninterrupted jobs

The 6,400-job test ran twice per build on each of three hosts. Across 38,400 timed jobs per build, p99 was **5.704 ms on dev.25** and **6.004 ms on 04fa30f**. The source build had lower p99 in **1/6 pairs**. Overall maxima were 84.456 ms on dev.25 and 96.510 ms on the source build. The counts above 10 ms were 179 and 127, respectively.

After a second idle check each VM ran dev.25 first, then the source build, then reversed the order. Each block started a new daemon, ran five warmups and measured 6,400 complete no-ops with a single client. There were four seconds between blocks. The 76,800 jobs are excluded from the competition. The figures below are milliseconds. Each VM’s paired folder contains the raw timings in `long.json` and its second idle check in `long-preflight.json`.

| VM | Pair | CPU idle | dev.25 p99 | Source p99 | dev.25 max | Source max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1 | 99.72% | 6.593 | 6.594 | 55.656 | 38.518 |
| 1 | 2 | 99.72% | 6.206 | 6.730 | 54.049 | 26.641 |
| 2 | 1 | 99.68% | 5.322 | 5.804 | 42.329 | 38.015 |
| 2 | 2 | 99.68% | 5.772 | 5.421 | 70.279 | 96.510 |
| 3 | 1 | 99.77% | 5.074 | 5.461 | 84.456 | 93.579 |
| 3 | 2 | 99.77% | 4.966 | 5.392 | 34.751 | 32.886 |

### Local comparison with the previous source

Across six 6,400-job runs per build on the Mac-hosted Linux VM, pooled p99 was **3.863 ms** for 04fa30f, **3.989 ms** for bca5fa4 and **3.335 ms** for dev.25. The host was in use. The [local test](long-stream.txt) used all six build orders, with each build in each position twice. The eight-vCPU guest reported 99.92%–99.94% CPU idle before timing. The Mac host measured 79.31%–80.14% idle over the corresponding 30-second windows. The three pairs used different starting builds, with the reverse order for the second pass in each pair. The [115,200 local timings](mac-times.json) are separate from the hosted comparison. Local cross-builds have different hashes from the hosted binaries.

| Build | Pooled p99 (ms) | Maximum (ms) | Jobs over 10 ms |
| --- | ---: | ---: | ---: |
| dev.25 | 3.335 | 83.013 | 176 |
| bca5fa4 | 3.989 | 715.975 | 190 |
| 04fa30f | 3.863 | 43.130 | 189 |

All times below are in milliseconds.

| Order | Build | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | dev.25 | 897 | 0.815 | 1.888 | 3.171 | 60.451 |
| 2 | bca5fa4 | 925 | 0.791 | 2.119 | 3.667 | 39.568 |
| 3 | 04fa30f | 877 | 0.819 | 2.172 | 3.889 | 43.130 |
| 4 | 04fa30f | 912 | 0.798 | 2.117 | 3.614 | 32.804 |
| 5 | bca5fa4 | 914 | 0.785 | 2.161 | 4.040 | 32.973 |
| 6 | dev.25 | 923 | 0.786 | 1.840 | 3.338 | 51.289 |
| 7 | bca5fa4 | 911 | 0.795 | 2.150 | 3.996 | 38.596 |
| 8 | 04fa30f | 861 | 0.834 | 2.226 | 4.043 | 35.857 |
| 9 | dev.25 | 903 | 0.811 | 1.844 | 3.427 | 47.226 |
| 10 | dev.25 | 906 | 0.801 | 1.895 | 3.030 | 54.026 |
| 11 | 04fa30f | 893 | 0.820 | 2.200 | 3.719 | 33.362 |
| 12 | bca5fa4 | 914 | 0.800 | 2.112 | 3.671 | 34.254 |
| 13 | 04fa30f | 871 | 0.825 | 2.199 | 4.023 | 30.609 |
| 14 | dev.25 | 893 | 0.803 | 1.878 | 3.442 | 71.504 |
| 15 | bca5fa4 | 799 | 0.829 | 2.152 | 4.070 | 715.975 |
| 16 | bca5fa4 | 857 | 0.811 | 2.297 | 4.372 | 87.678 |
| 17 | dev.25 | 891 | 0.797 | 1.857 | 3.456 | 83.013 |
| 18 | 04fa30f | 901 | 0.805 | 2.132 | 4.108 | 37.056 |

## Measured binary

The [workflow](https://github.com/maqalaqil/bolt/blob/04fa30f7c61eb5d5666e6ccf393233a823bb64ac/.github/workflows/idle-bench.yml) built [commit 04fa30f](https://github.com/maqalaqil/bolt/commit/04fa30f7c61eb5d5666e6ccf393233a823bb64ac) from source on each runner. The version string still reads 0.3.0-dev.25. Check the executable digest to distinguish the builds.

- Source commit `04fa30f7c61eb5d5666e6ccf393233a823bb64ac`
- Source executable SHA-256 `3dbd1d56d4647debf2c73689d7600fefa1302303de9b1d63d091eeef49ffb409`
- Published dev.25 baseline executable SHA-256 `f3927a94ce5d29b902de88a1d1c3fee3b08c94e489d813be90930b63afb18db6`

[fixed](https://github.com/maqalaqil/bolt/actions/runs/50461596550) · [repeat](https://github.com/maqalaqil/bolt/actions/runs/50461600170) · [paired](https://github.com/maqalaqil/bolt/actions/runs/50461604030) · [Interactive chart](https://boltrun.dev/#benchmarks) · [Benchmark guide](../../docs/benchmarking.md) · [File hashes](SHA256SUMS)

## Scoring

The fixed pool combines three rounds with 140,400 jobs across nine fresh four-vCPU VMs. Three more rounds used nine fresh VMs without an image pin. Each round uses one short three-engine test and two sustained head-to-head tests. All engines use cached Alpine images with job networking disabled. Bolt runs rootless and both peers run as root. Time includes the container lifecycle and excludes image downloads, desktop startup and VM boot.

Higher throughput and lower latency win at full precision. Each peer has 44 short and 40 sustained comparisons. Omission checks pool two fixed rounds at a time. They reuse observations. Repeats stay outside the fixed pool.

| Sample | Kiri short | Kiri sustained | Kiri total | Docker short | Docker sustained | Docker total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 1 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 2 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Round 3 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Omit round 1 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Omit round 2 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Omit round 3 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |

## All individual ties and losses

| Series | Round | Peer | Metric | Bolt | Peer value |
| --- | ---: | ---: | ---: | ---: | ---: |
| fixed | 2 | Kiri Lite | Sustained shell × 1 p99_ms | 6.021 | 5.522 |

## Runner details

Each VM had to be at least 95% CPU idle over 30 seconds before measurement. This cannot exclude later interference or contention on shared physical hardware. The VMs in a comparison use the same CPU for both competitors. The fixed series measured 99.70%–99.83% idle and the repeat series measured 99.66%–99.77%.

| Trial | Attempt | Image | Kernel | ARM part | Idle |
| --- | ---: | ---: | ---: | ---: | ---: |
| [fixed short 1](fixed/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [fixed short 2](fixed/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [fixed short 3](fixed/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [fixed kiri 1](fixed/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.83% |
| [fixed kiri 2](fixed/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [fixed kiri 3](fixed/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [fixed docker 1](fixed/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [fixed docker 2](fixed/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [fixed docker 3](fixed/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [repeat short 1](repeat/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat short 2](repeat/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat short 3](repeat/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat kiri 1](repeat/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat kiri 2](repeat/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.66% |
| [repeat kiri 3](repeat/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.77% |
| [repeat docker 1](repeat/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat docker 2](repeat/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.77% |
| [repeat docker 3](repeat/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.75% |
| [paired phases 1](paired/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.41% |
| [paired phases 2](paired/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.49% |
| [paired phases 3](paired/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.59% |

## Verify locally

Run from the repository root. The second implementation reconstructs fixed-image metrics directly from the samples.

```sh
python3 -B results/04fa30f/verify.py
python3 -B results/0.3-dev.21/independent.py results/04fa30f/fixed
```

Use `--strict` with the first command to reject any tie or loss, including omission checks. For another run select `source` and `full` in the idle workflow at this revision. Set the runner image to `20261213.219.1` for the fixed series, then leave it blank for the repeat. Select `phases` separately for the paired diagnostic.
