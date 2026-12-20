# Bolt e5494e1 vs. Kiri Lite and Docker

Bolt source build e5494e1 on Linux ARM64 led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2. Bolt led the same **82/84** metrics against Kiri Lite and **84/84** against Docker in all six rounds.

Counting rounds separately, Bolt led **502/504** against Kiri Lite and **504/504** against Docker. Bolt led every metric in **5/6** rounds against Kiri Lite and **6/6** against Docker. Several metrics use the same jobs.

| Sample | vs. Kiri Lite | vs. Docker |
| --- | ---: | ---: |
| Fixed pool | 84/84 | 84/84 |
| Fixed 1 | 84/84 | 84/84 |
| Fixed 2 | 84/84 | 84/84 |
| Fixed 3 | 84/84 | 84/84 |
| Repeat 1 | 84/84 | 84/84 |
| Repeat 2 | 82/84 | 84/84 |
| Repeat 3 | 84/84 | 84/84 |

[Interactive comparison](https://boltrun.dev/#benchmarks) · [Guide](../../docs/benchmarking.md#source-build-e5494e1) · [Checksums](SHA256SUMS)

## Measured binary

All 33 VMs compiled [the same commit](https://github.com/maqalaqil/bolt/commit/e5494e13f4451c12391a9ffa8d20f5305784cb55) for Linux ARM64 with the locked dependencies. The resulting binaries reported the development version 0.3.0-dev.27. The executable hash distinguishes this source build from the published [dev.27 archive](../0.3-dev.27/).

- Source commit · `e5494e13f4451c12391a9ffa8d20f5305784cb55`
- Source executable SHA-256 · `a0ae1414227fcbe88df06ef7f668e2712def490fc4ca21ea63437cd2aed54f2a`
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

| Round | Peer | Metric | Bolt | Peer value |
| --- | ---: | ---: | ---: | ---: |
| Repeat 2 | Kiri Lite | Sustained no-op × 1 max (ms) | 29.825700 | 14.893347 |
| Repeat 2 | Kiri Lite | Sustained shell × 2 max (ms) | 22.516526 | 16.625698 |

### Single-client latency

With one client, Bolt led on sustained shell p99 in **6/6 rounds**. Pooled p99 was **2.872 ms for Bolt** and **8.323 ms for Kiri Lite**. Values below are milliseconds.

| Round | Bolt shell p99 | Kiri shell p99 | Bolt no-op max | Kiri no-op max |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 2.418 | 8.462 | 4.251 | 19.647 |
| Fixed 2 | 2.497 | 8.714 | 6.449 | 12.786 |
| Fixed 3 | 3.509 | 6.400 | 4.430 | 51.101 |
| Repeat 1 | 3.967 | 7.602 | 4.664 | 48.788 |
| Repeat 2 | 2.183 | 8.996 | 29.826 | 14.893 |
| Repeat 3 | 4.497 | 7.329 | 4.374 | 17.027 |

We checked whether the 13 slowest shell jobs in each 1,200-job block occurred at the same position in a 64-job cycle. Each entry below is the highest count at any one position. The dev.27 runs come from the [earlier release tests](../0.3-dev.27/), so the machines differ. A repeating pattern by itself cannot identify its cause.

| Build | Fixed 1 | Fixed 2 | Fixed 3 | Repeat 1 | Repeat 2 | Repeat 3 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| dev.27 | 12 | 2 | 13 | 2 | 13 | 3 |
| e5494e1 | 2 | 2 | 6 | 5 | 2 | 2 |

## The 14 previous losses

These are the metrics Kiri Lite won in the [dev.25 fixed pool](../0.3-dev.25/).

| Metric | e5494e1 | Kiri Lite | Rounds led by Bolt |
| --- | ---: | ---: | ---: |
| No-op API serial p95 (ms) | 2.016 | 6.463 | 6/6 |
| No-op API serial p99 (ms) | 2.203 | 12.469 | 6/6 |
| Shell check API serial p95 (ms) | 2.238 | 11.385 | 6/6 |
| Shell check API serial p99 (ms) | 2.377 | 17.908 | 6/6 |
| Sustained no-op × 1 max (ms) | 6.449 | 51.101 | 5/6 |
| Sustained no-op × 2 max (ms) | 6.042 | 58.181 | 6/6 |
| Sustained no-op × 4 max (ms) | 10.563 | 92.931 | 6/6 |
| Sustained no-op × 8 max (ms) | 23.706 | 114.148 | 6/6 |
| Sustained shell × 1 p99 (ms) | 2.872 | 8.323 | 6/6 |
| Sustained shell × 1 max (ms) | 13.848 | 15.167 | 6/6 |
| Sustained shell × 2 p99 (ms) | 5.134 | 27.278 | 6/6 |
| Sustained shell × 2 max (ms) | 12.426 | 161.636 | 5/6 |
| Sustained shell × 4 max (ms) | 16.947 | 263.306 | 6/6 |
| Sustained shell × 8 max (ms) | 27.622 | 120.592 | 6/6 |

## Longer uninterrupted jobs

Three fresh VMs per reference ran the two builds in alternating order. Each VM first ran six pairs of 1,200 single-client no-ops, then two pairs of 6,400 jobs after another idle check. Every block used a fresh daemon and five untimed warmups. Each reference test has 21,600 short and 38,400 long observations per build. These 240,000 jobs do not contribute to the competitive scores.

### Matched with dev.27

Against dev.27, the source build had lower p99 in **4/6 pairs**. Across 38,400 timed jobs per build, p99 was **5.010 ms for dev.27** and **4.896 ms for e5494e1**. At p99.9 the times were 18.734 ms and 18.412 ms, respectively. Jobs over 10 ms went from 121 to 126.

| VM | Pair | First build | dev.27 p99 (ms) | e5494e1 p99 (ms) |
| --- | ---: | ---: | ---: | ---: |
| 1 | 1 | dev.27 | 4.775 | 4.735 |
| 1 | 2 | e5494e1 | 4.634 | 4.884 |
| 2 | 1 | dev.27 | 4.502 | 4.556 |
| 2 | 2 | e5494e1 | 4.702 | 4.330 |
| 3 | 1 | dev.27 | 5.615 | 5.216 |
| 3 | 2 | e5494e1 | 5.563 | 5.244 |

| Block | Build | Median (ms) | p99 (ms) | p99.9 (ms) | Max (ms) | Jobs over 10 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 6,400 jobs | dev.27 | 1.761 | 5.010 | 18.734 | 162.962 | 121 |
| 6,400 jobs | e5494e1 | 1.711 | 4.896 | 18.412 | 115.980 | 126 |
| 1,200 jobs | dev.27 | 1.768 | 3.330 | 4.185 | 121.581 | 5 |
| 1,200 jobs | e5494e1 | 1.758 | 3.377 | 4.548 | 6.044 | 0 |

### Matched with dev.25

Against dev.25, the source build had lower p99 in **2/6 pairs**. Across 38,400 timed jobs per build, p99 was **4.687 ms for dev.25** and **4.711 ms for e5494e1**. At p99.9 the times were 30.912 ms and 21.520 ms, respectively. Jobs over 10 ms went from 164 to 126.

| VM | Pair | First build | dev.25 p99 (ms) | e5494e1 p99 (ms) |
| --- | ---: | ---: | ---: | ---: |
| 1 | 1 | dev.25 | 4.936 | 5.023 |
| 1 | 2 | e5494e1 | 5.096 | 4.612 |
| 2 | 1 | dev.25 | 4.834 | 4.802 |
| 2 | 2 | e5494e1 | 4.843 | 5.106 |
| 3 | 1 | dev.25 | 3.505 | 3.715 |
| 3 | 2 | e5494e1 | 3.510 | 4.267 |

| Block | Build | Median (ms) | p99 (ms) | p99.9 (ms) | Max (ms) | Jobs over 10 ms |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 6,400 jobs | dev.25 | 1.627 | 4.687 | 30.912 | 79.603 | 164 |
| 6,400 jobs | e5494e1 | 1.618 | 4.711 | 21.520 | 101.140 | 126 |
| 1,200 jobs | dev.25 | 1.561 | 4.318 | 44.275 | 67.833 | 111 |
| 1,200 jobs | e5494e1 | 1.564 | 3.145 | 4.334 | 9.165 | 0 |

## Delayed additional check

The first repeat dispatch stayed queued with no assigned jobs. We dispatched a replacement on the same commit before the first one started. The original eventually ran too. These extra nine VMs tested 140,400 more jobs. These timings stay separate so each build has the same six-round comparison. The verification script checks both dispatches.

| Additional round | vs. Kiri Lite | vs. Docker |
| --- | ---: | ---: |
| 1 | 84/84 | 84/84 |
| 2 | 82/84 | 84/84 |
| 3 | 84/84 | 84/84 |

| Additional round | Peer | Metric | Bolt | Peer value |
| --- | ---: | ---: | ---: | ---: |
| 2 | Kiri Lite | Sustained no-op × 1 max (ms) | 52.628 | 14.974 |
| 2 | Kiri Lite | Sustained shell × 1 max (ms) | 13.672 | 13.129 |

## Runner details

Each runner required at least 95% idle CPU over the preceding 30 seconds. Across 39 accepted windows, guest CPU idle ranged from 99.34% to 99.82%. Physical hosts can be shared. The table shows each initial idle check. The second check on diagnostic VMs is in `long-preflight.json`.

[Extra workflow](https://github.com/maqalaqil/bolt/actions/runs/50647921127) · [Fixed workflow](https://github.com/maqalaqil/bolt/actions/runs/50647918637) · [Repeat workflow](https://github.com/maqalaqil/bolt/actions/runs/50648871875) · [Paired workflow](https://github.com/maqalaqil/bolt/actions/runs/50647923857) · [Earlier workflow](https://github.com/maqalaqil/bolt/actions/runs/50647926474)

| Trial | Runner image | Kernel | ARM part | Initial CPU idle |
| --- | ---: | ---: | ---: | ---: |
| [fixed short 1](fixed/stock/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.62% |
| [fixed short 2](fixed/stock/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.81% |
| [fixed short 3](fixed/stock/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.61% |
| [fixed kiri 1](fixed/stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.48% |
| [fixed kiri 2](fixed/stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.78% |
| [fixed kiri 3](fixed/stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [fixed docker 1](fixed/docker-stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.80% |
| [fixed docker 2](fixed/docker-stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.55% |
| [fixed docker 3](fixed/docker-stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.62% |
| [repeat short 1](repeat/stock/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.77% |
| [repeat short 2](repeat/stock/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.61% |
| [repeat short 3](repeat/stock/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat kiri 1](repeat/stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat kiri 2](repeat/stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.82% |
| [repeat kiri 3](repeat/stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [repeat docker 1](repeat/docker-stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat docker 2](repeat/docker-stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [repeat docker 3](repeat/docker-stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.60% |
| [paired phases 1](paired/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.43% |
| [paired phases 2](paired/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.48% |
| [paired phases 3](paired/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.60% |
| [earlier phases 1](earlier/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.51% |
| [earlier phases 2](earlier/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [earlier phases 3](earlier/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.54% |
| [extra/stock/trial-1](extra/stock/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.62% |
| [extra/stock/trial-2](extra/stock/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [extra/stock/trial-3](extra/stock/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.66% |
| [extra/stress/trial-1](extra/stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.63% |
| [extra/stress/trial-2](extra/stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [extra/stress/trial-3](extra/stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [extra/docker-stress/trial-1](extra/docker-stress/trial-1/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [extra/docker-stress/trial-2](extra/docker-stress/trial-2/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [extra/docker-stress/trial-3](extra/docker-stress/trial-3/) | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.69% |

## Verification

From the repository root, use Python 3.10 or later.

```sh
python3 -B results/e5494e1/verify.py
python3 -B results/0.3-dev.21/independent.py results/e5494e1/fixed
```

The first command checks hashes, CPU counters, rotations, raw samples and scores. Add `--strict` to reject ties and losses across all rounds, the fixed pool and the three omissions. The second command independently recalculates fixed-image comparisons. To repeat the experiment select `source` in the [workflow](../../.github/workflows/idle-bench.yml), run `full` once with image `20261213.219.1` and once without a pin, then run `phases` once per reference.
