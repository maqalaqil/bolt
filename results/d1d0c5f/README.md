# Bolt d1d0c5f on Linux ARM64

[Bolt source build d1d0c5f](https://github.com/maqalaqil/bolt/commit/d1d0c5f67e81ddf44385b10964159c8732fbeca0) led **83/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **1/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **83/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

These changes are in the source build. The downloadable dev.25 packages still use the earlier cleanup policy. Counting rounds separately, Bolt led 499/504 against Kiri Lite and 504/504 against Docker. Several metrics share observations.

## The 14 previous losses

Of the 14 metrics that favored Kiri Lite in the [dev.25 pool](../0.3-dev.25/), Bolt now led **13/14** in the fixed pool and **13/14** in every round. 0 previously winning metrics tied or fell behind in the new pool.

The release and source pools ran on different VMs. The last column compares each new Bolt round with the Kiri Lite run on its own VM. Rows with a client count use sustained loads. API serial rows use the short test.

| Metric | dev.25 Bolt (ms) | New Bolt (ms) | New Kiri Lite (ms) | New Bolt leads |
| --- | ---: | ---: | ---: | ---: |
| No-op API serial p95 | 11.598 | 2.101 | 7.229 | 6/6 |
| No-op API serial p99 | 14.979 | 2.255 | 12.153 | 6/6 |
| Shell check API serial p95 | 10.997 | 2.505 | 16.734 | 6/6 |
| Shell check API serial p99 | 14.387 | 2.756 | 20.478 | 6/6 |
| No-op × 1 max | 102.416 | 32.914 | 24.632 | 1/6 |
| No-op × 2 max | 93.798 | 6.832 | 23.621 | 6/6 |
| No-op × 4 max | 108.599 | 13.540 | 127.879 | 6/6 |
| No-op × 8 max | 139.817 | 23.721 | 139.817 | 6/6 |
| Shell × 1 p99 | 8.767 | 3.241 | 10.668 | 6/6 |
| Shell × 1 max | 72.001 | 4.841 | 21.884 | 6/6 |
| Shell × 2 p99 | 28.038 | 5.160 | 16.743 | 6/6 |
| Shell × 2 max | 92.349 | 9.028 | 28.307 | 6/6 |
| Shell × 4 max | 142.316 | 11.525 | 78.010 | 6/6 |
| Shell × 8 max | 228.341 | 30.183 | 126.873 | 6/6 |



## Sustained single-client latency

In [bca5fa4](../bca5fa4/), the slowest single-client no-op was the only metric that favored Kiri Lite. Bolt lost it twice in six rounds, with peaks of 47.763 and 27.996 ms. An [excluded intermediate build](../bda5598/) that waited for pressure before requesting directory syncs caused new shell spikes. Its measurements are archived. The experiment also failed one idle descriptor check. These builds ran on separate hosts.

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **32.914 ms** for Bolt and **24.632 ms** for Kiri Lite. The p99 was 3.172 ms and 10.419 ms respectively. Of these jobs, 4 for Bolt and 46 for Kiri Lite took more than 10 ms. The table shows the slowest no-op per 1,200-job block alongside the whole round’s score.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 83/84 | 84/84 | 32.914 | 24.632 |
| Fixed 2 | 83/84 | 84/84 | 20.554 | 18.123 |
| Fixed 3 | 84/84 | 84/84 | 6.344 | 14.267 |
| Repeat 1 | 83/84 | 84/84 | 28.703 | 17.862 |
| Repeat 2 | 83/84 | 84/84 | 18.543 | 15.709 |
| Repeat 3 | 83/84 | 84/84 | 21.535 | 16.836 |

## Paired diagnostics

Bolt requested directory syncs every eight removed mounts for the first 256, then at multiples of 48. A forced drain can use up to 256 closing threads. Quiet drains and shutdown use up to 128. The mount queue still shrinks from 1,536 to 512 under pressure. Kept containers retain their writable layers.

On the same three VMs, 100 jobs took more than 10 ms with dev.25 and 0 with the source build, out of 21,600 jobs per build. Median end-to-end time was 1.664 ms for dev.25 and 1.651 ms for the source build. The p99 was **4.827 ms and 3.138 ms**, respectively. The maximum was 277.856 ms and 5.158 ms.

Three additional machines alternated the builds in six pairs of 1,200 timed no-ops, after five warmups per block. Each cell gives dev.25 / source in milliseconds. The 43,200 diagnostic jobs are excluded from competitive scores.

| Sample | Start median | Start p99 | Start max | Total median | Total p99 | Total max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| VM 1 | 0.247 / 0.250 | 1.069 / 0.902 | 9.076 / 2.705 | 1.609 / 1.585 | 4.428 / 2.963 | 114.982 / 4.881 |
| VM 2 | 0.262 / 0.277 | 1.226 / 1.005 | 11.666 / 2.371 | 1.703 / 1.691 | 5.136 / 3.249 | 44.543 / 5.158 |
| VM 3 | 0.259 / 0.265 | 1.123 / 1.004 | 13.186 / 2.317 | 1.681 / 1.673 | 4.629 / 3.101 | 277.856 / 5.049 |
| All | 0.256 / 0.264 | 1.143 / 0.979 | 13.186 / 2.705 | 1.664 / 1.651 | 4.827 / 3.138 | 277.856 / 5.158 |

## Longer uninterrupted jobs

The 6,400-job test ran twice per build on each of three hosts. Across 38,400 timed jobs per build, p99 was **4.964 ms on dev.25** and **5.084 ms on d1d0c5f**. The source build had lower p99 in **2/6 pairs**. Overall maxima were 96.494 ms on dev.25 and 83.163 ms on the source build. The counts above 10 ms were 176 and 122, respectively.

After a second idle check each VM ran dev.25 first, then the source build, then reversed the order. Each block started a new daemon, ran five warmups and measured 6,400 complete no-ops with a single client. There were four seconds between blocks. The 76,800 jobs are excluded from the competition. The figures below are milliseconds. Each VM’s paired folder contains the raw timings in `long.json` and its second idle check in `long-preflight.json`.

| VM | Pair | CPU idle | dev.25 p99 | Source p99 | dev.25 max | Source max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1 | 99.72% | 4.765 | 4.889 | 54.505 | 29.203 |
| 1 | 2 | 99.72% | 4.598 | 4.439 | 66.614 | 32.894 |
| 2 | 1 | 99.73% | 5.443 | 5.753 | 49.137 | 27.047 |
| 2 | 2 | 99.73% | 5.247 | 5.130 | 96.494 | 83.163 |
| 3 | 1 | 99.72% | 4.547 | 4.830 | 54.457 | 32.217 |
| 3 | 2 | 99.72% | 4.983 | 5.384 | 53.517 | 23.187 |

### Local comparison with the previous source

On the local ARM64 Linux VM, the two p99 values were 3.598 and 3.392 ms for d1d0c5f, 3.904 and 3.991 ms for bca5fa4 and 3.344 and 3.233 ms for dev.25. This separate [local test](long-stream.txt) used an eight-vCPU Linux VM on a working Mac. The guest reported 99.93% idle CPU before the test. The Mac host measured 80.09% idle over the first 30 seconds of guest preflight. See [all 38,400 local timings](mac-times.json). Local cross-builds have different hashes from the hosted binaries. No local observations enter the scores above.

| Order | Build | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | dev.25 | 849 | 0.831 | 1.983 | 3.344 | 154.878 |
| 2 | bca5fa4 | 890 | 0.826 | 2.181 | 3.904 | 31.658 |
| 3 | d1d0c5f | 904 | 0.802 | 2.157 | 3.598 | 38.111 |
| 4 | d1d0c5f | 914 | 0.793 | 2.127 | 3.392 | 35.998 |
| 5 | bca5fa4 | 856 | 0.855 | 2.228 | 3.991 | 32.534 |
| 6 | dev.25 | 891 | 0.821 | 1.886 | 3.233 | 52.833 |

## Measured binary

The [workflow](https://github.com/maqalaqil/bolt/blob/d1d0c5f67e81ddf44385b10964159c8732fbeca0/.github/workflows/idle-bench.yml) built [commit d1d0c5f](https://github.com/maqalaqil/bolt/commit/d1d0c5f67e81ddf44385b10964159c8732fbeca0) from source on each runner. The version string still reads 0.3.0-dev.25. Check the executable digest to distinguish the builds.

- Source commit `d1d0c5f67e81ddf44385b10964159c8732fbeca0`
- Source executable SHA-256 `b25aae8a2a6f802c6722467b338ae2142402b543b7daf3fb58d7d34082b998eb`
- Published dev.25 baseline executable SHA-256 `f3927a94ce5d29b902de88a1d1c3fee3b08c94e489d813be90930b63afb18db6`

[fixed](https://github.com/maqalaqil/bolt/actions/runs/50460172207) · [repeat](https://github.com/maqalaqil/bolt/actions/runs/50460176071) · [paired](https://github.com/maqalaqil/bolt/actions/runs/50460179535) · [Benchmark guide](../../docs/benchmarking.md) · [File hashes](SHA256SUMS)

## Scoring

The fixed pool combines three rounds with 140,400 jobs across nine fresh four-vCPU VMs. Three more rounds used nine fresh VMs without an image pin. Each round uses one short three-engine test and two sustained head-to-head tests. All engines use cached Alpine images with job networking disabled. Bolt runs rootless and both peers run as root. Time includes the container lifecycle and excludes image downloads, desktop startup and VM boot.

Higher throughput and lower latency win at full precision. Each peer has 44 short and 40 sustained comparisons. Omission checks pool two fixed rounds at a time. They reuse observations. Repeats stay outside the fixed pool.

| Sample | Kiri short | Kiri sustained | Kiri total | Docker short | Docker sustained | Docker total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Round 1 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Round 2 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Round 3 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Omit round 1 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Omit round 2 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Omit round 3 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |

## All individual ties and losses

| Series | Round | Peer | Metric | Bolt | Peer value |
| --- | ---: | ---: | ---: | ---: | ---: |
| fixed | 1 | Kiri Lite | Sustained true × 1 max_ms | 32.914 | 24.632 |
| fixed | 2 | Kiri Lite | Sustained true × 1 max_ms | 20.554 | 18.123 |
| repeat | 1 | Kiri Lite | Sustained true × 1 max_ms | 28.703 | 17.862 |
| repeat | 2 | Kiri Lite | Sustained true × 1 max_ms | 18.543 | 15.709 |
| repeat | 3 | Kiri Lite | Sustained true × 1 max_ms | 21.535 | 16.836 |

## Runner details

Each VM had to be at least 95% CPU idle over 30 seconds before measurement. This cannot exclude later interference or contention on shared physical hardware. The VMs in a comparison use the same CPU for both competitors. The fixed series measured 99.32%–99.77% idle and the repeat series measured 99.30%–99.78%.

| Trial | Attempt | Image | Kernel | ARM part | Idle |
| --- | ---: | ---: | ---: | ---: | ---: |
| [fixed short 1](fixed/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [fixed short 2](fixed/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.75% |
| [fixed short 3](fixed/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [fixed kiri 1](fixed/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.32% |
| [fixed kiri 2](fixed/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [fixed kiri 3](fixed/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.77% |
| [fixed docker 1](fixed/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.75% |
| [fixed docker 2](fixed/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [fixed docker 3](fixed/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.69% |
| [repeat short 1](repeat/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [repeat short 2](repeat/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [repeat short 3](repeat/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.68% |
| [repeat kiri 1](repeat/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.78% |
| [repeat kiri 2](repeat/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.49% |
| [repeat kiri 3](repeat/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.56% |
| [repeat docker 1](repeat/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.30% |
| [repeat docker 2](repeat/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.77% |
| [repeat docker 3](repeat/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.69% |
| [paired phases 1](paired/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.53% |
| [paired phases 2](paired/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.45% |
| [paired phases 3](paired/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |

## Verify locally

Run from the repository root. The second implementation reconstructs fixed-image metrics directly from the samples.

```sh
python3 -B results/d1d0c5f/verify.py
python3 -B results/0.3-dev.21/independent.py results/d1d0c5f/fixed
```

Use `--strict` with the first command to reject any tie or loss, including omission checks. For another run select `source` and `full` in the idle workflow at this revision. Set the runner image to `20261213.219.1` for the fixed series, then leave it blank for the repeat. Select `phases` separately for the paired diagnostic.
