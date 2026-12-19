# Bolt 0319958 on Linux ARM64

[Bolt source build 0319958](https://github.com/maqalaqil/bolt/commit/0319958e41a8ed380386e24abed46921056740e1) led **82/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **3/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **81/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

These changes are in the source build. The downloadable dev.25 packages still use the earlier cleanup policy. Counting rounds separately, Bolt led 499/504 against Kiri Lite and 504/504 against Docker. Several metrics share observations.

## The 14 previous losses

Of the 14 metrics that favored Kiri Lite in the [dev.25 pool](../0.3-dev.25/), Bolt now led **12/14** in the fixed pool and **11/14** in every round. 0 previously winning metrics tied or fell behind in the new pool.

The release and source pools ran on different VMs. The last column compares each new Bolt round with the Kiri Lite run on its own VM. Rows with a client count use sustained loads. API serial rows use the short test.

| Metric | dev.25 Bolt (ms) | New Bolt (ms) | New Kiri Lite (ms) | New Bolt leads |
| --- | ---: | ---: | ---: | ---: |
| No-op API serial p95 | 11.598 | 1.992 | 6.030 | 6/6 |
| No-op API serial p99 | 14.979 | 2.102 | 6.558 | 6/6 |
| Shell check API serial p95 | 10.997 | 2.264 | 6.558 | 6/6 |
| Shell check API serial p99 | 14.387 | 2.435 | 15.683 | 6/6 |
| No-op × 1 max | 102.416 | 6.178 | 15.980 | 5/6 |
| No-op × 2 max | 93.798 | 9.886 | 20.662 | 6/6 |
| No-op × 4 max | 108.599 | 15.679 | 81.648 | 6/6 |
| No-op × 8 max | 139.817 | 36.263 | 123.249 | 6/6 |
| Shell × 1 p99 | 8.767 | 3.417 | 7.028 | 6/6 |
| Shell × 1 max | 72.001 | 24.015 | 22.040 | 4/6 |
| Shell × 2 p99 | 28.038 | 5.457 | 13.559 | 6/6 |
| Shell × 2 max | 92.349 | 20.917 | 20.039 | 4/6 |
| Shell × 4 max | 142.316 | 22.268 | 153.726 | 6/6 |
| Shell × 8 max | 228.341 | 38.376 | 156.113 | 6/6 |



## Sustained single-client latency

In [bca5fa4](../bca5fa4/), the slowest single-client no-op was the only metric that favored Kiri Lite. Bolt lost it twice in six rounds, with peaks of 47.763 and 27.996 ms. An [intermediate build](../bda5598/) that waited for pressure before requesting directory syncs caused new shell spikes. It also failed an idle descriptor check and is excluded from the scores. [More frequent early syncs](../d1d0c5f/) reduced the spikes but still lost the single-client maximum in five rounds. These builds ran on separate hosts.

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **6.178 ms** for Bolt and **15.980 ms** for Kiri Lite. The p99 was 3.082 ms and 7.329 ms respectively. Of these jobs, 0 for Bolt and 17 for Kiri Lite took more than 10 ms. The table shows the slowest no-op per 1,200-job block alongside the whole round’s score.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 84/84 | 84/84 | 4.573 | 15.980 |
| Fixed 2 | 82/84 | 84/84 | 6.178 | 13.586 |
| Fixed 3 | 84/84 | 84/84 | 2.797 | 13.603 |
| Repeat 1 | 82/84 | 84/84 | 6.517 | 15.318 |
| Repeat 2 | 84/84 | 84/84 | 3.557 | 19.737 |
| Repeat 3 | 83/84 | 84/84 | 20.912 | 17.728 |

## Paired diagnostics

Bolt requests a parent directory sync at multiples of 256 removed mounts in short bursts, then at multiples of 48 under sustained pressure. A quiet drain resets the cadence. A forced drain can use up to 256 closing threads. Quiet drains and shutdown use up to 128. The mount queue still shrinks from 1,536 to 512 under pressure. Kept containers retain their writable layers.

On the same three VMs, 91 jobs took more than 10 ms with dev.25 and 0 with the source build, out of 21,600 jobs per build. Median end-to-end time was 1.697 ms for dev.25 and 1.658 ms for the source build. The p99 was **4.673 ms and 3.185 ms**, respectively. The maximum was 79.296 ms and 6.397 ms.

Three additional machines alternated the builds in six pairs of 1,200 timed no-ops, after five warmups per block. Each cell gives dev.25 / source in milliseconds. The 43,200 diagnostic jobs are excluded from competitive scores.

| Sample | Start median | Start p99 | Start max | Total median | Total p99 | Total max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| VM 1 | 0.261 / 0.265 | 1.153 / 0.970 | 16.234 / 2.632 | 1.670 / 1.617 | 4.586 / 3.081 | 75.983 / 6.073 |
| VM 2 | 0.257 / 0.264 | 1.152 / 0.992 | 9.332 / 2.380 | 1.689 / 1.665 | 4.664 / 3.201 | 79.296 / 5.180 |
| VM 3 | 0.264 / 0.272 | 1.102 / 0.982 | 8.398 / 2.667 | 1.729 / 1.694 | 4.765 / 3.227 | 76.889 / 6.397 |
| All | 0.260 / 0.267 | 1.143 / 0.984 | 16.234 / 2.667 | 1.697 / 1.658 | 4.673 / 3.185 | 79.296 / 6.397 |

## Longer uninterrupted jobs

The 6,400-job test ran twice per build on each of three hosts. Across 38,400 timed jobs per build, p99 was **5.029 ms on dev.25** and **4.964 ms on 0319958**. The source build had lower p99 in **3/6 pairs**. Overall maxima were 79.434 ms on dev.25 and 112.991 ms on the source build. The counts above 10 ms were 179 and 117, respectively.

After a second idle check each VM ran dev.25 first, then the source build, then reversed the order. Each block started a new daemon, ran five warmups and measured 6,400 complete no-ops with a single client. There were four seconds between blocks. The 76,800 jobs are excluded from the competition. The figures below are milliseconds. Each VM’s paired folder contains the raw timings in `long.json` and its second idle check in `long-preflight.json`.

| VM | Pair | CPU idle | dev.25 p99 | Source p99 | dev.25 max | Source max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1 | 99.69% | 5.143 | 5.210 | 53.158 | 90.863 |
| 1 | 2 | 99.69% | 5.705 | 5.037 | 71.006 | 39.462 |
| 2 | 1 | 99.73% | 4.728 | 5.079 | 79.434 | 27.215 |
| 2 | 2 | 99.73% | 4.898 | 5.075 | 59.133 | 23.235 |
| 3 | 1 | 99.53% | 4.948 | 4.728 | 62.176 | 112.991 |
| 3 | 2 | 99.53% | 4.828 | 4.762 | 55.156 | 32.796 |

### Local comparison with the previous source

Across six 6,400-job runs per build on the Mac-hosted Linux VM, pooled p99 was **4.033 ms** for 0319958, **3.884 ms** for bca5fa4 and **3.333 ms** for dev.25. The host was in use. The [local test](long-stream.txt) used all six build orders, with each build in each position twice. The eight-vCPU guest reported 99.92%–99.94% CPU idle before timing. The Mac host measured 80.74%–80.92% idle over the corresponding 30-second windows. The first order and its reverse came first. We then added two more mirrored sets to check for order effects. The [115,200 local timings](mac-times.json) are separate from the hosted comparison. Local cross-builds have different hashes from the hosted binaries.

| Build | Pooled p99 (ms) | Maximum (ms) | Jobs over 10 ms |
| --- | ---: | ---: | ---: |
| dev.25 | 3.333 | 106.186 | 179 |
| bca5fa4 | 3.884 | 884.740 | 185 |
| 0319958 | 4.033 | 128.819 | 219 |

All times below are in milliseconds.

| Order | Build | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | dev.25 | 903 | 0.813 | 1.870 | 3.080 | 74.490 |
| 2 | bca5fa4 | 914 | 0.796 | 1.795 | 3.571 | 107.063 |
| 3 | 0319958 | 890 | 0.807 | 2.139 | 3.727 | 37.326 |
| 4 | 0319958 | 911 | 0.803 | 2.089 | 3.628 | 32.940 |
| 5 | bca5fa4 | 921 | 0.788 | 2.100 | 3.609 | 34.921 |
| 6 | dev.25 | 896 | 0.808 | 1.896 | 3.242 | 55.889 |
| 7 | bca5fa4 | 921 | 0.794 | 2.148 | 3.680 | 38.401 |
| 8 | 0319958 | 902 | 0.815 | 2.117 | 3.873 | 40.669 |
| 9 | dev.25 | 909 | 0.798 | 1.858 | 3.407 | 93.922 |
| 10 | dev.25 | 852 | 0.844 | 1.951 | 3.797 | 106.186 |
| 11 | 0319958 | 843 | 0.872 | 2.288 | 3.837 | 42.682 |
| 12 | bca5fa4 | 849 | 0.876 | 2.331 | 3.912 | 35.594 |
| 13 | 0319958 | 858 | 0.840 | 2.223 | 4.266 | 44.089 |
| 14 | dev.25 | 913 | 0.793 | 1.843 | 3.112 | 73.542 |
| 15 | bca5fa4 | 902 | 0.806 | 2.155 | 4.001 | 36.976 |
| 16 | bca5fa4 | 765 | 0.821 | 2.269 | 4.753 | 884.740 |
| 17 | dev.25 | 886 | 0.818 | 1.886 | 3.186 | 61.992 |
| 18 | 0319958 | 811 | 0.820 | 1.981 | 8.658 | 128.819 |

## Measured binary

The [workflow](https://github.com/maqalaqil/bolt/blob/0319958e41a8ed380386e24abed46921056740e1/.github/workflows/idle-bench.yml) built [commit 0319958](https://github.com/maqalaqil/bolt/commit/0319958e41a8ed380386e24abed46921056740e1) from source on each runner. The version string still reads 0.3.0-dev.25. Check the executable digest to distinguish the builds.

- Source commit `0319958e41a8ed380386e24abed46921056740e1`
- Source executable SHA-256 `c7deb9c4e604cb40419da3df2bebeded11addd012480328eb1fbf423dd5875f1`
- Published dev.25 baseline executable SHA-256 `f3927a94ce5d29b902de88a1d1c3fee3b08c94e489d813be90930b63afb18db6`

[fixed](https://github.com/maqalaqil/bolt/actions/runs/50460837018) · [repeat](https://github.com/maqalaqil/bolt/actions/runs/50460840393) · [paired](https://github.com/maqalaqil/bolt/actions/runs/50460843356) · [Benchmark guide](../../docs/benchmarking.md) · [File hashes](SHA256SUMS)

## Scoring

The fixed pool combines three rounds with 140,400 jobs across nine fresh four-vCPU VMs. Three more rounds used nine fresh VMs without an image pin. Each round uses one short three-engine test and two sustained head-to-head tests. All engines use cached Alpine images with job networking disabled. Bolt runs rootless and both peers run as root. Time includes the container lifecycle and excludes image downloads, desktop startup and VM boot.

Higher throughput and lower latency win at full precision. Each peer has 44 short and 40 sustained comparisons. Omission checks pool two fixed rounds at a time. They reuse observations. Repeats stay outside the fixed pool.

| Sample | Kiri short | Kiri sustained | Kiri total | Docker short | Docker sustained | Docker total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 44/44 | 38/40 | 82/84 | 44/44 | 40/40 | 84/84 |
| Round 1 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 2 | 44/44 | 38/40 | 82/84 | 44/44 | 40/40 | 84/84 |
| Round 3 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Omit round 1 | 44/44 | 38/40 | 82/84 | 44/44 | 40/40 | 84/84 |
| Omit round 2 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Omit round 3 | 44/44 | 38/40 | 82/84 | 44/44 | 40/40 | 84/84 |

## All individual ties and losses

| Series | Round | Peer | Metric | Bolt | Peer value |
| --- | ---: | ---: | ---: | ---: | ---: |
| fixed | 2 | Kiri Lite | Sustained shell × 1 max_ms | 24.015 | 12.377 |
| fixed | 2 | Kiri Lite | Sustained shell × 2 max_ms | 20.917 | 20.039 |
| repeat | 1 | Kiri Lite | Sustained shell × 1 max_ms | 21.989 | 17.254 |
| repeat | 1 | Kiri Lite | Sustained shell × 2 max_ms | 20.830 | 18.514 |
| repeat | 3 | Kiri Lite | Sustained true × 1 max_ms | 20.912 | 17.728 |

## Runner details

Each VM had to be at least 95% CPU idle over 30 seconds before measurement. This cannot exclude later interference or contention on shared physical hardware. The VMs in a comparison use the same CPU for both competitors. The fixed series measured 99.33%–99.81% idle and the repeat series measured 96.15%–99.76%.

| Trial | Attempt | Image | Kernel | ARM part | Idle |
| --- | ---: | ---: | ---: | ---: | ---: |
| [fixed short 1](fixed/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.77% |
| [fixed short 2](fixed/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [fixed short 3](fixed/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.65% |
| [fixed kiri 1](fixed/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [fixed kiri 2](fixed/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.75% |
| [fixed kiri 3](fixed/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.81% |
| [fixed docker 1](fixed/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.80% |
| [fixed docker 2](fixed/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.66% |
| [fixed docker 3](fixed/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.33% |
| [repeat short 1](repeat/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.63% |
| [repeat short 2](repeat/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [repeat short 3](repeat/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [repeat kiri 1](repeat/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [repeat kiri 2](repeat/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.76% |
| [repeat kiri 3](repeat/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [repeat docker 1](repeat/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.76% |
| [repeat docker 2](repeat/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 96.15% |
| [repeat docker 3](repeat/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [paired phases 1](paired/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.60% |
| [paired phases 2](paired/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.55% |
| [paired phases 3](paired/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.60% |

## Verify locally

Run from the repository root. The second implementation reconstructs fixed-image metrics directly from the samples.

```sh
python3 -B results/0319958/verify.py
python3 -B results/0.3-dev.21/independent.py results/0319958/fixed
```

Use `--strict` with the first command to reject any tie or loss, including omission checks. For another run select `source` and `full` in the idle workflow at this revision. Set the runner image to `20261213.219.1` for the fixed series, then leave it blank for the repeat. Select `phases` separately for the paired diagnostic.
