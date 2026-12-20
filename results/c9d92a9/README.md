# Bolt c9d92a9 vs. Kiri Lite and Docker

Bolt source build c9d92a9 on Linux ARM64 led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2. Bolt led the same **84/84** metrics against Kiri Lite and **84/84** against Docker in all six rounds.

Counting rounds separately, Bolt led **504/504** against Kiri Lite and **504/504** against Docker. Bolt led every metric in **6/6** rounds against Kiri Lite and **6/6** against Docker. Several metrics use the same jobs.

| Sample | vs. Kiri Lite | vs. Docker |
| --- | ---: | ---: |
| Fixed pool | 84/84 | 84/84 |
| Fixed 1 | 84/84 | 84/84 |
| Fixed 2 | 84/84 | 84/84 |
| Fixed 3 | 84/84 | 84/84 |
| Repeat 1 | 84/84 | 84/84 |
| Repeat 2 | 84/84 | 84/84 |
| Repeat 3 | 84/84 | 84/84 |

[Interactive comparison](https://boltrun.dev/#benchmarks) · [Guide](../../docs/benchmarking.md#source-build-c9d92a9) · [Checksums](SHA256SUMS)

## Measured binary

All 24 VMs compiled [the same commit](https://github.com/maqalaqil/bolt/commit/c9d92a9801569207b65607f873a3c17844eaf7f8) for Linux ARM64 with the locked dependencies. The resulting binaries reported the development version 0.3.0-dev.27. The executable hash distinguishes this source build from the published [dev.27 archive](../0.3-dev.27/).

- Source commit · `c9d92a9801569207b65607f873a3c17844eaf7f8`
- Source executable SHA-256 · `611c687887eb0395c52a09537b08dd8654a683bf7872c379fd0c857e761125ea`
- Released dev.27 executable SHA-256 · `6ec526801b055bc771a6cd152ef88af37c741a9d56244e9b7ca3a675582be875`
- Released dev.25 executable SHA-256 · `f3927a94ce5d29b902de88a1d1c3fee3b08c94e489d813be90930b63afb18db6`

## What the scores measure

Each round used three Ubuntu 22.04 ARM64 VMs with four vCPUs each. One VM ran short trials with all three engines. The two others paired Bolt with one peer each for sustained traffic. Job networking was disabled and every engine used the same cached Alpine image. The timer includes the container lifecycle and excludes desktop startup and image pulls. Bolt ran rootless. Both peers ran as root.

Each peer has 44 short comparisons and 40 sustained comparisons per round. The short suite includes serial API and CLI calls plus concurrent API requests at 1, 2, 4 and 8 clients. The sustained suite uses the same four levels of concurrency with 1,200 jobs per block. Jobs are no-ops or shell commands that write and verify a unique token. The endpoint order rotates between blocks. A lead requires higher throughput or lower latency at full precision.

The first three rounds ran on a pinned image. Their pooled throughput divides total jobs by elapsed time. Pooled latency uses raw samples. We repeated the suite on another nine VMs without an image pin. These repeat rounds stay separate. All 280,800 timed jobs are retained. Omitting one fixed round checks sensitivity using the other two.

| Sample | vs. Kiri Lite | vs. Docker |
| --- | ---: | ---: |
| Omit fixed 1 | 84/84 | 84/84 |
| Omit fixed 2 | 84/84 | 84/84 |
| Omit fixed 3 | 84/84 | 84/84 |

## Pooled ties and losses

Bolt led every comparison in the fixed pool.

## All individual ties and losses

Bolt led all 84 comparisons against each peer in every round.

### Single-client latency

With one client, Bolt led on sustained shell p99 in **6/6 rounds**. Pooled p99 was **3.606 ms for Bolt** and **7.753 ms for Kiri Lite**. Values below are milliseconds.

| Round | Bolt shell p99 | Kiri shell p99 | Bolt no-op max | Kiri no-op max |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 3.375 | 6.794 | 4.195 | 14.946 |
| Fixed 2 | 3.670 | 7.540 | 4.922 | 18.874 |
| Fixed 3 | 3.757 | 8.731 | 4.568 | 21.108 |
| Repeat 1 | 4.046 | 13.850 | 5.179 | 419.762 |
| Repeat 2 | 3.015 | 5.434 | 3.526 | 17.342 |
| Repeat 3 | 2.951 | 5.320 | 4.024 | 14.013 |

We checked whether the 13 slowest shell jobs in each 1,200-job block occurred at the same position in a 64-job cycle. Each entry below is the highest count at any one position. The dev.27 runs come from the [earlier release tests](../0.3-dev.27/), so the machines differ. A repeating pattern by itself cannot identify its cause.

| Build | Fixed 1 | Fixed 2 | Fixed 3 | Repeat 1 | Repeat 2 | Repeat 3 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| dev.27 | 12 | 2 | 13 | 2 | 13 | 3 |
| c9d92a9 | 1 | 2 | 2 | 1 | 3 | 2 |

## The 14 previous losses

These are the metrics Kiri Lite won in the [dev.25 fixed pool](../0.3-dev.25/).

| Metric | c9d92a9 | Kiri Lite | Rounds led by Bolt |
| --- | ---: | ---: | ---: |
| No-op API serial p95 (ms) | 2.120 | 6.956 | 6/6 |
| No-op API serial p99 (ms) | 2.312 | 8.345 | 6/6 |
| Shell check API serial p95 (ms) | 2.444 | 14.934 | 6/6 |
| Shell check API serial p99 (ms) | 2.835 | 21.532 | 6/6 |
| Sustained no-op × 1 max (ms) | 4.922 | 21.108 | 6/6 |
| Sustained no-op × 2 max (ms) | 8.016 | 29.269 | 6/6 |
| Sustained no-op × 4 max (ms) | 14.037 | 83.683 | 6/6 |
| Sustained no-op × 8 max (ms) | 28.523 | 149.320 | 6/6 |
| Sustained shell × 1 p99 (ms) | 3.606 | 7.753 | 6/6 |
| Sustained shell × 1 max (ms) | 6.211 | 21.493 | 6/6 |
| Sustained shell × 2 p99 (ms) | 6.097 | 16.889 | 6/6 |
| Sustained shell × 2 max (ms) | 11.367 | 31.430 | 6/6 |
| Sustained shell × 4 max (ms) | 12.627 | 101.869 | 6/6 |
| Sustained shell × 8 max (ms) | 28.522 | 131.311 | 6/6 |

## Longer uninterrupted jobs

Three fresh VMs per reference ran the two builds in alternating order. Each VM first ran six pairs of 1,200 single-client no-ops, then two pairs of 6,400 jobs after another idle check. Every block used a fresh daemon and five untimed warmups. Each reference test has 21,600 short and 38,400 long observations per build. These 240,000 jobs do not contribute to the competitive scores.

### Matched with dev.27

Against dev.27, the source build had lower p99 in **6/6 pairs**. Across 38,400 timed jobs per build, p99 was **5.476 ms for dev.27** and **4.627 ms for c9d92a9**. At p99.9 the times were 17.656 ms and 26.267 ms, respectively. Jobs over 10 ms went from 114 to 176.

| VM | Pair | First build | dev.27 p99 (ms) | c9d92a9 p99 (ms) |
| --- | ---: | ---: | ---: | ---: |
| 1 | 1 | dev.27 | 5.277 | 3.765 |
| 1 | 2 | c9d92a9 | 4.945 | 4.069 |
| 2 | 1 | dev.27 | 5.372 | 4.378 |
| 2 | 2 | c9d92a9 | 4.790 | 4.089 |
| 3 | 1 | dev.27 | 6.030 | 5.132 |
| 3 | 2 | c9d92a9 | 6.464 | 5.272 |

| Block | Build | Median (ms) | p99 (ms) | p99.9 (ms) | Max (ms) | Jobs over 10 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 6,400 jobs | dev.27 | 1.865 | 5.476 | 17.656 | 106.328 | 114 |
| 6,400 jobs | c9d92a9 | 1.838 | 4.627 | 26.267 | 128.938 | 176 |
| 1,200 jobs | dev.27 | 1.856 | 3.684 | 4.951 | 168.792 | 11 |
| 1,200 jobs | c9d92a9 | 1.842 | 3.724 | 4.708 | 38.949 | 1 |

### Matched with dev.25

Against dev.25, the source build had lower p99 in **4/6 pairs**. Across 38,400 timed jobs per build, p99 was **4.788 ms for dev.25** and **4.159 ms for c9d92a9**. At p99.9 the times were 33.030 ms and 27.676 ms, respectively. Jobs over 10 ms went from 173 to 188.

| VM | Pair | First build | dev.25 p99 (ms) | c9d92a9 p99 (ms) |
| --- | ---: | ---: | ---: | ---: |
| 1 | 1 | dev.25 | 4.628 | 4.158 |
| 1 | 2 | c9d92a9 | 5.522 | 4.185 |
| 2 | 1 | dev.25 | 3.249 | 4.352 |
| 2 | 2 | c9d92a9 | 3.087 | 3.692 |
| 3 | 1 | dev.25 | 5.660 | 4.361 |
| 3 | 2 | c9d92a9 | 5.017 | 4.035 |

| Block | Build | Median (ms) | p99 (ms) | p99.9 (ms) | Max (ms) | Jobs over 10 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 6,400 jobs | dev.25 | 1.639 | 4.788 | 33.030 | 153.419 | 173 |
| 6,400 jobs | c9d92a9 | 1.634 | 4.159 | 27.676 | 112.765 | 188 |
| 1,200 jobs | dev.25 | 1.654 | 4.573 | 34.957 | 387.754 | 93 |
| 1,200 jobs | c9d92a9 | 1.624 | 3.363 | 4.477 | 12.213 | 1 |

## Runner details

Each runner required at least 95% idle CPU over the preceding 30 seconds. Across 30 accepted windows, guest CPU idle ranged from 99.48% to 99.82%. Physical hosts can be shared. The table shows each initial idle check. The second check on diagnostic VMs is in `long-preflight.json`.

[Fixed workflow](https://github.com/maqalaqil/bolt/actions/runs/50649110912) · [Repeat workflow](https://github.com/maqalaqil/bolt/actions/runs/50649120468) · [Paired workflow](https://github.com/maqalaqil/bolt/actions/runs/50649129854) · [Earlier workflow](https://github.com/maqalaqil/bolt/actions/runs/50649138711)

| Trial | Runner image | Kernel | ARM part | Initial CPU idle |
| --- | ---: | ---: | ---: | ---: |
| [fixed short 1](fixed/stock/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.61% |
| [fixed short 2](fixed/stock/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.53% |
| [fixed short 3](fixed/stock/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.82% |
| [fixed kiri 1](fixed/stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [fixed kiri 2](fixed/stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.60% |
| [fixed kiri 3](fixed/stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [fixed docker 1](fixed/docker-stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [fixed docker 2](fixed/docker-stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.82% |
| [fixed docker 3](fixed/docker-stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.78% |
| [repeat short 1](repeat/stock/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.76% |
| [repeat short 2](repeat/stock/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.68% |
| [repeat short 3](repeat/stock/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.78% |
| [repeat kiri 1](repeat/stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [repeat kiri 2](repeat/stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.66% |
| [repeat kiri 3](repeat/stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.75% |
| [repeat docker 1](repeat/docker-stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [repeat docker 2](repeat/docker-stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat docker 3](repeat/docker-stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.68% |
| [paired phases 1](paired/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.53% |
| [paired phases 2](paired/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [paired phases 3](paired/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [earlier phases 1](earlier/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.56% |
| [earlier phases 2](earlier/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.50% |
| [earlier phases 3](earlier/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |

## Verification

From the repository root, use Python 3.10 or later.

```sh
python3 -B results/c9d92a9/verify.py
python3 -B results/0.3-dev.21/independent.py results/c9d92a9/fixed
```

The first command checks hashes, CPU counters, rotations, raw samples and scores. Add `--strict` to reject ties and losses across all rounds, the fixed pool and the three omissions. The second command independently recalculates fixed-image comparisons. To repeat the experiment select `source` in the [workflow](../../.github/workflows/idle-bench.yml), run `full` once with image `20261213.219.1` and once without a pin, then run `phases` once per reference.
