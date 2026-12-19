# Bolt 9afd6ac on Linux ARM64

[Bolt source build 9afd6ac](https://github.com/maqalaqil/bolt/commit/9afd6ac019c6b9956f7d8466019362cc2539a11a) led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **4/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **83/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

These changes are in the source build. The downloadable dev.25 packages still use the earlier cleanup policy. Counting rounds separately, Bolt led 502/504 against Kiri Lite and 504/504 against Docker. Several metrics share observations.

## The 14 previous losses

Of the 14 metrics that favored Kiri Lite in the [dev.25 pool](../0.3-dev.25/), Bolt now led **14/14** in the fixed pool and **13/14** in every round. 0 previously winning metrics tied or fell behind in the new pool.

The release and source pools ran on different VMs. The last column compares each new Bolt round with the Kiri Lite run on its own VM. Rows with a client count use sustained loads. API serial rows use the short test.

| Metric | dev.25 Bolt (ms) | New Bolt (ms) | New Kiri Lite (ms) | New Bolt leads |
| --- | ---: | ---: | ---: | ---: |
| No-op API serial p95 | 11.598 | 2.206 | 6.833 | 6/6 |
| No-op API serial p99 | 14.979 | 2.387 | 8.338 | 6/6 |
| Shell check API serial p95 | 10.997 | 2.611 | 16.337 | 6/6 |
| Shell check API serial p99 | 14.387 | 2.760 | 20.405 | 6/6 |
| No-op × 1 max | 102.416 | 10.988 | 67.607 | 4/6 |
| No-op × 2 max | 93.798 | 6.541 | 25.443 | 6/6 |
| No-op × 4 max | 108.599 | 10.682 | 77.889 | 6/6 |
| No-op × 8 max | 139.817 | 20.784 | 121.824 | 6/6 |
| Shell × 1 p99 | 8.767 | 4.447 | 10.242 | 6/6 |
| Shell × 1 max | 72.001 | 6.893 | 32.125 | 6/6 |
| Shell × 2 p99 | 28.038 | 5.939 | 15.124 | 6/6 |
| Shell × 2 max | 92.349 | 9.243 | 21.110 | 6/6 |
| Shell × 4 max | 142.316 | 12.640 | 79.683 | 6/6 |
| Shell × 8 max | 228.341 | 28.090 | 123.381 | 6/6 |



## Sustained single-client latency

The last fixed-pool loss in [566c137](../566c137/) was the maximum one-client no-op time, 81.643 ms versus Kiri Lite’s 28.300 ms. That build and this one ran on separate hosts.

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **10.988 ms** for Bolt and **67.607 ms** for Kiri Lite. The p99 was 3.097 ms and 9.964 ms respectively. Of these jobs, 2 for Bolt and 36 for Kiri Lite took more than 10 ms. The table shows the slowest no-op per 1,200-job block alongside the whole round’s score.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 84/84 | 84/84 | 10.160 | 67.607 |
| Fixed 2 | 84/84 | 84/84 | 8.769 | 13.208 |
| Fixed 3 | 83/84 | 84/84 | 10.988 | 10.043 |
| Repeat 1 | 84/84 | 84/84 | 10.618 | 16.811 |
| Repeat 2 | 83/84 | 84/84 | 32.668 | 23.495 |
| Repeat 3 | 84/84 | 84/84 | 10.989 | 13.093 |

## Paired diagnostics

When a burst fills the mount queue, subsequent groups shrink from 1,536 to 512 mounts until a quiet gap. Bolt also asks for smaller journal commits and keeps cgroup removal in the helper across brief gaps. Kept containers retain their writable layers.

On the same three VMs, 97 jobs took more than 10 ms with dev.25 and 0 with the source build, out of 21,600 jobs per build. Median end-to-end time was 1.681 ms for dev.25 and 1.667 ms for the source build. The p99 was **4.655 ms and 3.260 ms**, respectively. The maximum was 211.686 ms and 6.340 ms.

Three additional machines alternated the builds in six pairs of 1,200 timed no-ops, after five warmups per block. Each cell gives dev.25 / source in milliseconds. The 43,200 diagnostic jobs are excluded from competitive scores.

| Sample | Start median | Start p99 | Start max | Total median | Total p99 | Total max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| VM 1 | 0.266 / 0.276 | 1.170 / 1.107 | 7.749 / 2.408 | 1.770 / 1.772 | 4.636 / 3.490 | 211.686 / 6.340 |
| VM 2 | 0.244 / 0.245 | 1.076 / 0.995 | 7.676 / 2.950 | 1.562 / 1.564 | 4.209 / 3.036 | 90.051 / 6.091 |
| VM 3 | 0.264 / 0.278 | 1.167 / 1.024 | 11.582 / 1.920 | 1.692 / 1.657 | 5.161 / 3.156 | 62.343 / 5.650 |
| All | 0.258 / 0.267 | 1.145 / 1.059 | 11.582 / 2.950 | 1.681 / 1.667 | 4.655 / 3.260 | 211.686 / 6.340 |

## Longer uninterrupted jobs

The 6,400-job test ran twice per build on each of three hosts. Across 38,400 timed jobs per build, p99 was **4.985 ms on dev.25** and **5.022 ms on 9afd6ac**. The source build had lower p99 in **2/6 pairs**. Overall maxima were 73.048 ms on dev.25 and 45.769 ms on the source build. The counts above 10 ms were 192 and 96, respectively.

After a second idle check each VM ran dev.25 first, then the source build, then reversed the order. Each block started a new daemon, ran five warmups and measured 6,400 complete no-ops with a single client. There were four seconds between blocks. The 76,800 jobs are excluded from the competition. The figures below are milliseconds. Each VM’s paired folder contains the raw timings in `long.json` and its second idle check in `long-preflight.json`.

| VM | Pair | CPU idle | dev.25 p99 | Source p99 | dev.25 max | Source max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1 | 99.40% | 4.341 | 4.993 | 73.048 | 38.158 |
| 1 | 2 | 99.40% | 4.798 | 4.967 | 70.725 | 21.693 |
| 2 | 1 | 99.74% | 4.401 | 5.045 | 62.345 | 21.659 |
| 2 | 2 | 99.74% | 4.736 | 4.406 | 67.622 | 22.212 |
| 3 | 1 | 99.71% | 5.162 | 5.448 | 56.721 | 45.769 |
| 3 | 2 | 99.71% | 5.807 | 5.224 | 72.870 | 24.174 |

### Local comparison with the previous source

On the local ARM64 Linux VM, the two p99 values were 4.032 and 3.980 ms for 9afd6ac, 6.500 and 6.002 ms for 566c137 and 3.352 and 3.061 ms for dev.25. This separate [local test](long-stream.txt) used an eight-vCPU Linux VM on a working Mac. The guest reported 99.95% idle CPU before the test. The Mac itself was in use. Local cross-builds have different hashes from the hosted binaries. No local observations enter the scores above.

| Order | Build | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | dev.25 | 898 | 0.827 | 1.668 | 3.352 | 81.446 |
| 2 | 566c137 | 801 | 0.812 | 2.313 | 6.500 | 113.599 |
| 3 | 9afd6ac | 906 | 0.813 | 2.003 | 4.032 | 31.288 |
| 4 | 9afd6ac | 910 | 0.808 | 1.931 | 3.980 | 33.974 |
| 5 | 566c137 | 795 | 0.840 | 2.398 | 6.002 | 55.535 |
| 6 | dev.25 | 924 | 0.804 | 1.654 | 3.061 | 122.769 |

## Measured binary

The [workflow](https://github.com/maqalaqil/bolt/blob/9afd6ac019c6b9956f7d8466019362cc2539a11a/.github/workflows/idle-bench.yml) built [commit 9afd6ac](https://github.com/maqalaqil/bolt/commit/9afd6ac019c6b9956f7d8466019362cc2539a11a) from source on each runner. The version string still reads 0.3.0-dev.25. Check the executable digest to distinguish the builds.

- Source commit `9afd6ac019c6b9956f7d8466019362cc2539a11a`
- Source executable SHA-256 `a88fd830ba339938ce355bea54bef138b3bf01cb67a6e7ad0e73ee12cddc9e49`
- Published dev.25 baseline executable SHA-256 `f3927a94ce5d29b902de88a1d1c3fee3b08c94e489d813be90930b63afb18db6`

[fixed](https://github.com/maqalaqil/bolt/actions/runs/50449703904) · [repeat](https://github.com/maqalaqil/bolt/actions/runs/50449707080) · [paired](https://github.com/maqalaqil/bolt/actions/runs/50449710608) · [Interactive chart](https://boltrun.dev/#benchmarks) · [Benchmark guide](../../docs/benchmarking.md) · [File hashes](SHA256SUMS)

## Scoring

The fixed pool combines three rounds with 140,400 jobs across nine fresh four-vCPU VMs. Three more rounds used nine fresh VMs without an image pin. Each round uses one short three-engine test and two sustained head-to-head tests. All engines use cached Alpine images with job networking disabled. Bolt runs rootless and both peers run as root. Time includes the container lifecycle and excludes image downloads, desktop startup and VM boot.

Higher throughput and lower latency win at full precision. Each peer has 44 short and 40 sustained comparisons. Omission checks pool two fixed rounds at a time. They reuse observations. Repeats stay outside the fixed pool.

| Sample | Kiri short | Kiri sustained | Kiri total | Docker short | Docker sustained | Docker total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 1 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 2 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 3 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Omit round 1 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Omit round 2 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Omit round 3 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |

## All individual ties and losses

| Series | Round | Peer | Metric | Bolt | Peer value |
| --- | ---: | ---: | ---: | ---: | ---: |
| fixed | 3 | Kiri Lite | Sustained true × 1 max_ms | 10.988 | 10.043 |
| repeat | 2 | Kiri Lite | Sustained true × 1 max_ms | 32.668 | 23.495 |

## Runner details

Each VM had to be at least 95% CPU idle over 30 seconds before measurement. This cannot exclude later interference or contention on shared physical hardware. The VMs in a comparison use the same CPU for both competitors. The fixed series measured 99.58%–99.77% idle and the repeat series measured 99.38%–99.80%.

| Trial | Attempt | Image | Kernel | ARM part | Idle |
| --- | ---: | ---: | ---: | ---: | ---: |
| [fixed short 1](fixed/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [fixed short 2](fixed/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.77% |
| [fixed short 3](fixed/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [fixed kiri 1](fixed/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [fixed kiri 2](fixed/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [fixed kiri 3](fixed/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [fixed docker 1](fixed/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.58% |
| [fixed docker 2](fixed/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.75% |
| [fixed docker 3](fixed/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [repeat short 1](repeat/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.38% |
| [repeat short 2](repeat/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [repeat short 3](repeat/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [repeat kiri 1](repeat/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [repeat kiri 2](repeat/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.80% |
| [repeat kiri 3](repeat/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.77% |
| [repeat docker 1](repeat/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.77% |
| [repeat docker 2](repeat/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.75% |
| [repeat docker 3](repeat/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [paired phases 1](paired/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.69% |
| [paired phases 2](paired/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.65% |
| [paired phases 3](paired/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.41% |

## Verify locally

Run from the repository root. The second implementation reconstructs fixed-image metrics directly from the samples.

```sh
python3 -B results/9afd6ac/verify.py
python3 -B results/0.3-dev.21/independent.py results/9afd6ac/fixed
```

Use `--strict` with the first command to reject any tie or loss, including omission checks. For another run select `source` and `full` in the idle workflow at this revision. Set the runner image to `20261213.219.1` for the fixed series, then leave it blank for the repeat. Select `phases` separately for the paired diagnostic.
