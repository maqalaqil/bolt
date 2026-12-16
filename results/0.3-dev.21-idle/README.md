# Bolt dev.21 on idle Ubuntu ARM64 runners

Bolt led **83/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2. Across the three individual rounds, Bolt led on the same **83/84** metrics against Kiri Lite and **84/84** against Docker.

We ran the [published Linux ARM64 CLI](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.21/bolt-0.3.0-dev.21-linux-aarch64.tar.gz) on December 16, 2026. The [fixed-image run](https://github.com/maqalaqil/bolt/actions/runs/49809180221) used nine separate four-vCPU Ubuntu 22.04 ARM64 VMs with Linux 6.8.0-1077-azure. Each VM ran a single trial. CPU idle time in the 30 seconds before timing ranged from 99.05% to 99.72%. The preflight measures activity inside each VM. GitHub can share the underlying hardware and load can change during a test.

[Interactive charts](https://boltrun.dev/#benchmarks) · [Short jobs](stock/) · [Sustained vs. Kiri](stress/) · [Sustained vs. Docker](docker-stress/) · [First series](first/)

## The 11 previous Kiri wins

Kiri Lite led 11 comparisons on the busy Mac. Bolt led **all 11 in each of the six Ubuntu rounds**. The dev.21 executable was identical in both environments. CPU, kernel, storage and background activity differed. The results do not isolate the effect of any one change. Compare the [original LinuxKit series](../0.3-dev.21/).

| Test | Bolt LinuxKit | Kiri LinuxKit | Bolt Ubuntu | Kiri Ubuntu | Ubuntu rounds Bolt led |
| --- | ---: | ---: | ---: | ---: | ---: |
| Short · No-op API × 1 p95 (ms) | 14.218 | 13.951 | 2.679 | 6.027 | 3/3 |
| Short · No-op API × 1 p99 (ms) | 33.483 | 23.967 | 2.960 | 6.268 | 3/3 |
| Short · Shell check API serial p99 (ms) | 22.000 | 21.712 | 3.653 | 7.909 | 3/3 |
| Short · Shell check API × 1 p95 (ms) | 17.405 | 13.980 | 3.011 | 6.911 | 3/3 |
| Short · Shell check API × 1 p99 (ms) | 43.999 | 18.067 | 3.141 | 7.346 | 3/3 |
| Short · Shell check API × 1 (jobs/s) | 158.650 | 166.961 | 391.955 | 175.369 | 3/3 |
| Sustained · No-op API × 4 max (ms) | 125.673 | 121.133 | 9.605 | 77.507 | 3/3 |
| Sustained · No-op API × 8 p95 (ms) | 58.082 | 31.220 | 12.283 | 85.321 | 3/3 |
| Sustained · No-op API × 8 p99 (ms) | 120.152 | 57.309 | 14.239 | 97.899 | 3/3 |
| Sustained · No-op API × 8 max (ms) | 265.867 | 109.126 | 17.359 | 118.657 | 3/3 |
| Sustained · Shell check API × 4 max (ms) | 131.365 | 64.626 | 9.082 | 71.546 | 3/3 |

A maximum is the slowest observation in a workload. Each sustained row covers 3,600 timed jobs per engine. Higher throughput and lower latency win. Scores use the full precision of the raw observations.

## Repeatability

One round combines three different VMs. The short series compares all three engines together. Each sustained series measures Bolt and one peer. The last three rows pool the two rounds left after omitting one whole round. These checks reuse the original observations.

| Sample | Kiri short | Kiri sustained | Kiri total | Docker short | Docker sustained | Docker total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Round 1 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 2 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 3 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Omit round 1 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Omit round 2 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Omit round 3 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |

## Pooled ties and losses

| Peer | Test | Bolt | Peer value |
| --- | ---: | ---: | ---: |
| Kiri Lite | Sustained · No-op API × 1 max (ms) | 18.9299 | 17.9352 |

Kiri Lite led the maximum latency comparison for sustained single-client no-ops. Of 3,600 jobs per engine, Bolt’s two slowest took 18.930 ms and 3.889 ms. Kiri’s slowest took 17.935 ms. One Bolt job and 34 Kiri jobs exceeded 10 ms. The pooled p99 was 2.668 ms for Bolt and 9.505 ms for Kiri. Removing round 3 changes the winner on the maximum. The full series retains that round.

## How much did the timings vary?

Eight-client short jobs show how much absolute performance varied even within the same runner image.

| Workload | Bolt | Kiri Lite | Docker | Bolt range by round |
| --- | ---: | ---: | ---: | ---: |
| No-op jobs/s | 873.031 | 148.988 | 33.776 | 815.004–930.861 |
| No-op p99 (ms) | 15.407 | 91.610 | 283.993 | 13.452–16.786 |
| Shell check jobs/s | 876.755 | 106.561 | 33.233 | 851.249–909.333 |
| Shell check p99 (ms) | 15.013 | 105.943 | 313.257 | 14.232–15.613 |

| VM | Run attempt | Kernel | Runner image | Matrix start UTC | CPU idle before test |
| --- | ---: | ---: | ---: | ---: | ---: |
| [short 1](stock/trial-1/) | 1 | 6.8.0-1077-azure | 20261213.219.1 | 13:36:54Z | 99.72% |
| [short 2](stock/trial-2/) | 3 | 6.8.0-1077-azure | 20261213.219.1 | 14:00:12Z | 99.71% |
| [short 3](stock/trial-3/) | 1 | 6.8.0-1077-azure | 20261213.219.1 | 13:36:50Z | 99.63% |
| [kiri 1](stress/trial-1/) | 1 | 6.8.0-1077-azure | 20261213.219.1 | 13:36:02Z | 99.71% |
| [kiri 2](stress/trial-2/) | 3 | 6.8.0-1077-azure | 20261213.219.1 | 13:59:26Z | 99.67% |
| [kiri 3](stress/trial-3/) | 2 | 6.8.0-1077-azure | 20261213.219.1 | 13:47:47Z | 99.65% |
| [docker 1](docker-stress/trial-1/) | 1 | 6.8.0-1077-azure | 20261213.219.1 | 13:36:01Z | 99.70% |
| [docker 2](docker-stress/trial-2/) | 3 | 6.8.0-1077-azure | 20261213.219.1 | 13:59:24Z | 99.66% |
| [docker 3](docker-stress/trial-3/) | 2 | 6.8.0-1077-azure | 20261213.219.1 | 13:47:53Z | 99.05% |

## First series on two kernel revisions

The [first nine VMs](first/) ran 140,400 additional jobs during a runner image rollout. Their scores are reported separately. All 18 timed trials are included. A runner that failed the image check stopped before starting a benchmark.

| Round | vs. Kiri Lite | vs. Docker |
| --- | ---: | ---: |
| 1 | 84/84 | 84/84 |
| 2 | 84/84 | 84/84 |
| 3 | 84/84 | 84/84 |

## Method and verification

Each series measured 25,200 short jobs and two sets of 57,600 sustained jobs. All used the same cached Alpine 3.22.8 layer and disabled job networking. Bolt ran rootless. Kiri Lite and Docker ran as root. Each API job created, started, waited for and removed a container. The serial CLI measurements include client startup. Throughput uses the ratio of total jobs to total measured block time. Latency percentiles use nearest ranks. Warmups and image imports are excluded. These tests measure lifecycle costs. They do not predict throughput of long-running applications.

The executable SHA-256 was `16bc2020b8e0ade52e7d60e3d60377bb69f6f84aead7786ea7db8591dc256ddc`. See the [benchmark guide](../../docs/benchmarking.md) and [launcher](../../bench/idle/run.sh). Each trial includes its full preflight window and raw observations. Run from the repository root with Python 3.10 or later.

```bash
python3 -B results/0.3-dev.21-idle/verify.py
python3 -B results/0.3-dev.21/independent.py results/0.3-dev.21-idle
```

The verifier checks both series. Add `--strict` to reject any tie or loss. The independent script recalculates all 1,176 paired comparisons in the fixed-image series directly from the raw samples.
