# Bolt bca5fa4 on Linux ARM64

[Bolt source build bca5fa4](https://github.com/maqalaqil/bolt/commit/bca5fa43fb0b0d7e7ca9563f2f80b9c47bd31b10) led **83/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **4/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **83/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

These changes are in the source build. The downloadable dev.25 packages still use the earlier cleanup policy. Counting rounds separately, Bolt led 502/504 against Kiri Lite and 504/504 against Docker. Several metrics share observations.

## The 14 previous losses

Of the 14 metrics that favored Kiri Lite in the [dev.25 pool](../0.3-dev.25/), Bolt now led **13/14** in the fixed pool and **13/14** in every round. Bolt also kept its lead on the 70 other metrics in the fixed pool.

The release and source pools ran on different VMs. The last column compares each new Bolt round with the Kiri Lite run on its own VM. Rows with a client count use sustained loads. API serial rows use the short test.

| Metric | dev.25 Bolt (ms) | New Bolt (ms) | New Kiri Lite (ms) | New Bolt leads |
| --- | ---: | ---: | ---: | ---: |
| No-op API serial p95 | 11.598 | 2.006 | 5.980 | 6/6 |
| No-op API serial p99 | 14.979 | 2.163 | 9.427 | 6/6 |
| Shell check API serial p95 | 10.997 | 2.217 | 6.794 | 6/6 |
| Shell check API serial p99 | 14.387 | 2.465 | 14.945 | 6/6 |
| No-op × 1 max | 102.416 | 47.763 | 26.216 | 4/6 |
| No-op × 2 max | 93.798 | 6.906 | 21.902 | 6/6 |
| No-op × 4 max | 108.599 | 13.085 | 79.104 | 6/6 |
| No-op × 8 max | 139.817 | 23.304 | 231.573 | 6/6 |
| Shell × 1 p99 | 8.767 | 4.231 | 10.459 | 6/6 |
| Shell × 1 max | 72.001 | 6.484 | 22.327 | 6/6 |
| Shell × 2 p99 | 28.038 | 6.354 | 14.764 | 6/6 |
| Shell × 2 max | 92.349 | 12.095 | 26.528 | 6/6 |
| Shell × 4 max | 142.316 | 13.798 | 75.152 | 6/6 |
| Shell × 8 max | 228.341 | 32.010 | 122.325 | 6/6 |



## Sustained single-client latency

The last fixed-pool loss in [566c137](../566c137/) was the maximum one-client no-op time, 81.643 ms versus Kiri Lite’s 28.300 ms. The [first pass](../9afd6ac/) and the [larger worker pool experiment](../f0c14f8/) are also archived. The latter failed a descriptor check and regressed shell latency. We excluded it and restored the smaller pool. These builds ran on separate hosts.

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **47.763 ms** for Bolt and **26.216 ms** for Kiri Lite. The p99 was 3.184 ms and 9.683 ms respectively. Of these jobs, 2 for Bolt and 28 for Kiri Lite took more than 10 ms. The table shows the slowest no-op per 1,200-job block alongside the whole round’s score.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 83/84 | 84/84 | 47.763 | 26.216 |
| Fixed 2 | 83/84 | 84/84 | 27.996 | 17.314 |
| Fixed 3 | 84/84 | 84/84 | 3.653 | 18.151 |
| Repeat 1 | 84/84 | 84/84 | 7.085 | 11.639 |
| Repeat 2 | 84/84 | 84/84 | 10.595 | 17.306 |
| Repeat 3 | 84/84 | 84/84 | 7.624 | 20.967 |

## Paired diagnostics

When a burst fills the mount queue, subsequent groups shrink from 1,536 to 512 mounts until a quiet gap. The first drain and quiet drains use up to 128 closing threads. Only a subsequent forced drain can use up to 256. The worker reserve is limited to 12 single-use workers, with at most eight preparations in flight. Kept containers retain their writable layers.

On the same three VMs, 109 jobs took more than 10 ms with dev.25 and 0 with the source build, out of 21,600 jobs per build. Median end-to-end time was 1.648 ms for dev.25 and 1.601 ms for the source build. The p99 was **4.574 ms and 3.115 ms**, respectively. The maximum was 212.627 ms and 5.120 ms.

Three additional machines alternated the builds in six pairs of 1,200 timed no-ops, after five warmups per block. Each cell gives dev.25 / source in milliseconds. The 43,200 diagnostic jobs are excluded from competitive scores.

| Sample | Start median | Start p99 | Start max | Total median | Total p99 | Total max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| VM 1 | 0.262 / 0.263 | 1.176 / 1.026 | 8.409 / 2.132 | 1.665 / 1.604 | 4.646 / 3.137 | 67.518 / 5.120 |
| VM 2 | 0.270 / 0.274 | 1.195 / 0.977 | 10.672 / 2.670 | 1.703 / 1.637 | 4.873 / 3.164 | 212.627 / 4.769 |
| VM 3 | 0.243 / 0.253 | 1.004 / 0.909 | 4.635 / 2.185 | 1.569 / 1.558 | 4.067 / 2.974 | 105.464 / 4.436 |
| All | 0.259 / 0.264 | 1.108 / 0.973 | 10.672 / 2.670 | 1.648 / 1.601 | 4.574 / 3.115 | 212.627 / 5.120 |

## Longer uninterrupted jobs

The 6,400-job test ran twice per build on each of three hosts. Across 38,400 timed jobs per build, p99 was **5.204 ms on dev.25** and **4.853 ms on bca5fa4**. The source build had lower p99 in **6/6 hosted pairs**. On the local Mac’s Linux VM, it improved on 566c137 in both runs but remained slower at p99 than the published dev.25 binary. Overall maxima were 91.999 ms on dev.25 and 56.756 ms on the source build. The counts above 10 ms were 170 and 123, respectively.

After a second idle check each VM ran dev.25 first, then the source build, then reversed the order. Each block started a new daemon, ran five warmups and measured 6,400 complete no-ops with a single client. There were four seconds between blocks. The 76,800 jobs are excluded from the competition. The figures below are milliseconds. Each VM’s paired folder contains the raw timings in `long.json` and its second idle check in `long-preflight.json`.

| VM | Pair | CPU idle | dev.25 p99 | Source p99 | dev.25 max | Source max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1 | 99.75% | 4.986 | 4.765 | 38.910 | 30.536 |
| 1 | 2 | 99.75% | 5.634 | 4.884 | 87.958 | 43.980 |
| 2 | 1 | 99.65% | 5.440 | 4.853 | 39.186 | 27.033 |
| 2 | 2 | 99.65% | 5.498 | 5.472 | 91.999 | 23.548 |
| 3 | 1 | 99.74% | 4.715 | 4.476 | 56.442 | 42.785 |
| 3 | 2 | 99.74% | 4.694 | 4.621 | 55.186 | 56.756 |

### Local comparison with the previous source

On the local ARM64 Linux VM, the two p99 values were 3.599 and 3.531 ms for bca5fa4, 6.104 and 6.429 ms for 566c137 and 3.098 and 3.013 ms for dev.25. This separate [local test](long-stream.txt) used an eight-vCPU Linux VM on a working Mac. The guest reported 99.93% idle CPU before the test. The Mac itself was in use. Local cross-builds have different hashes from the hosted binaries. No local observations enter the scores above.

| Order | Build | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | dev.25 | 903 | 0.802 | 1.732 | 3.098 | 138.147 |
| 2 | 566c137 | 810 | 0.809 | 2.354 | 6.104 | 68.065 |
| 3 | bca5fa4 | 942 | 0.797 | 1.917 | 3.599 | 35.262 |
| 4 | bca5fa4 | 942 | 0.795 | 1.933 | 3.531 | 33.411 |
| 5 | 566c137 | 783 | 0.810 | 2.587 | 6.429 | 151.601 |
| 6 | dev.25 | 942 | 0.792 | 1.677 | 3.013 | 56.149 |

## Measured binary

The [workflow](https://github.com/maqalaqil/bolt/blob/bca5fa43fb0b0d7e7ca9563f2f80b9c47bd31b10/.github/workflows/idle-bench.yml) built [commit bca5fa4](https://github.com/maqalaqil/bolt/commit/bca5fa43fb0b0d7e7ca9563f2f80b9c47bd31b10) from source on each runner. The version string still reads 0.3.0-dev.25. Check the executable digest to distinguish the builds.

- Source commit `bca5fa43fb0b0d7e7ca9563f2f80b9c47bd31b10`
- Source executable SHA-256 `a069819292d36c253987e5329f393684630a10b174f5f38babcdfd3f76ea6aac`
- Published dev.25 baseline executable SHA-256 `f3927a94ce5d29b902de88a1d1c3fee3b08c94e489d813be90930b63afb18db6`

[fixed](https://github.com/maqalaqil/bolt/actions/runs/50451169872) · [repeat](https://github.com/maqalaqil/bolt/actions/runs/50451173280) · [paired](https://github.com/maqalaqil/bolt/actions/runs/50451176455) · [Interactive chart](https://boltrun.dev/#benchmarks) · [Benchmark guide](../../docs/benchmarking.md) · [File hashes](SHA256SUMS)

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
| fixed | 1 | Kiri Lite | Sustained true × 1 max_ms | 47.763 | 26.216 |
| fixed | 2 | Kiri Lite | Sustained true × 1 max_ms | 27.996 | 17.314 |

## Runner details

Each VM had to be at least 95% CPU idle over 30 seconds before measurement. This cannot exclude later interference or contention on shared physical hardware. The VMs in a comparison use the same CPU for both competitors. The fixed series measured 99.66%–99.78% idle and the repeat series measured 99.61%–99.77%.

| Trial | Attempt | Image | Kernel | ARM part | Idle |
| --- | ---: | ---: | ---: | ---: | ---: |
| [fixed short 1](fixed/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.78% |
| [fixed short 2](fixed/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.66% |
| [fixed short 3](fixed/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [fixed kiri 1](fixed/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.76% |
| [fixed kiri 2](fixed/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [fixed kiri 3](fixed/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.76% |
| [fixed docker 1](fixed/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.77% |
| [fixed docker 2](fixed/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [fixed docker 3](fixed/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat short 1](repeat/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.76% |
| [repeat short 2](repeat/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.77% |
| [repeat short 3](repeat/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [repeat kiri 1](repeat/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [repeat kiri 2](repeat/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.76% |
| [repeat kiri 3](repeat/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.77% |
| [repeat docker 1](repeat/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.63% |
| [repeat docker 2](repeat/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.61% |
| [repeat docker 3](repeat/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [paired phases 1](paired/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.40% |
| [paired phases 2](paired/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.62% |
| [paired phases 3](paired/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.66% |

## Verify locally

Run from the repository root. The second implementation reconstructs fixed-image metrics directly from the samples.

```sh
python3 -B results/bca5fa4/verify.py
python3 -B results/0.3-dev.21/independent.py results/bca5fa4/fixed
```

Use `--strict` with the first command to reject any tie or loss, including omission checks. For another run select `source` and `full` in the idle workflow at this revision. Set the runner image to `20261213.219.1` for the fixed series, then leave it blank for the repeat. Select `phases` separately for the paired diagnostic.
