# Single-client latency on Bolt source build 5409a6d

Source build [`5409a6d`](https://github.com/maqalaqil/bolt/commit/5409a6db272e59afa63ea83ff82c1bb899cde920) led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led all 84 comparisons against each engine in **all six rounds**, including maximum latency for sustained single-client no-ops.

These results cover the source commit above. The [downloadable dev.21 CLI](../0.3-dev.21-idle/) still has its original results. Both binaries print the same version string. The source binary's SHA-256 on the fixed image is `47762fd75c5a4e238f23963484ebfb1865f4a86c10bb5d4f5e47f380562626ba`.

[Interactive comparisons](https://boltrun.dev/#benchmarks) · [Benchmark guide](../../docs/benchmarking.md) · [Checksums](SHA256SUMS)

## The previous Kiri lead

In the fixed series, the slowest of 3,600 single-client no-ops took **6.858 ms** for Bolt and **60.743 ms** for Kiri Lite. The p99 was 3.219 ms and 11.512 ms respectively. No Bolt job and 57 Kiri jobs exceeded 10 ms. The previous dev.21 series measured 18.930 ms for Bolt and 17.935 ms for Kiri Lite on this maximum. The following table records the slowest job in each 1,200-job block, alongside each round’s overall score.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 84/84 | 84/84 | 6.858 | 60.743 |
| Fixed 2 | 84/84 | 84/84 | 3.367 | 13.994 |
| Fixed 3 | 84/84 | 84/84 | 3.852 | 23.845 |
| Repeat 1 | 84/84 | 84/84 | 3.397 | 23.059 |
| Repeat 2 | 84/84 | 84/84 | 4.212 | 19.738 |
| Repeat 3 | 84/84 | 84/84 | 3.290 | 21.212 |

## Fixed-image comparison

Nine fresh Ubuntu 22.04 ARM64 VMs ran 140,400 timed jobs. CPU idle time was 99.68%–99.75% over the 30 seconds before measurement. The image and kernel were fixed. Each round groups three independent VMs. Short tests compare all engines together. Sustained tests compare Bolt to each peer separately. Omitting one round reuses the other two rounds.

| Sample | Kiri short | Kiri sustained | Kiri total | Docker short | Docker sustained | Docker total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 1 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 2 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 3 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Omit round 1 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Omit round 2 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Omit round 3 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |

## Repeatability

A second series of 140,400 jobs ran on nine more VMs without pinning the image. CPU idle time was 99.17%–99.83%. We kept these scores separate to avoid pooling across runner versions. Higher throughput and lower latency win. Ties do not count as wins.

Bolt led every measured comparison in all six rounds. These observations do not guarantee a future sweep.

## Paired diagnostics

In the [initial dev.21 diagnostic](baseline/), three of the single-client jobs on the fixed image spent over nine milliseconds in the start request alone. On machines with only a loopback interface in a fresh offline namespace, the [new policy](../../docs/api.md#standby-workers-for-sustained-offline-jobs) can move setup into as many as four single-use workers. Each job retains its private namespaces. There is no admission delay for this reserve.

In a separate paired test with 21,600 jobs per build, nine jobs exceeded 10 ms on dev.21 and one did on the source build. Median end-to-end latency fell from 2.261 to 1.296 ms. **End-to-end p99 rose from 2.943 to 3.185 ms.** The maximum fell from 11.824 to 10.294 ms. The diagnostic times include client and OS scheduling. They cannot identify the exact kernel cause of a particular stall.

Each of three fresh VMs ran six block pairs, alternating which build ran first, with 1,200 timed jobs per build and pair. Each block started a new daemon, followed by five warmups. The table shows milliseconds with dev.21 first and the source build second. Totals include create, start, wait and removal. All 64,800 diagnostic jobs, including the 21,600 initial baseline observations, are separate from the competitive scores.

| Pair | Start median | Start p99 | Start max | Total median | Total p99 | Total max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| VM 1 | 0.614 / 0.213 | 1.010 / 0.879 | 1.324 / 1.485 | 1.998 / 1.195 | 2.521 / 2.758 | 10.944 / 4.048 |
| VM 2 | 0.757 / 0.234 | 1.275 / 1.203 | 9.531 / 1.726 | 2.318 / 1.328 | 2.863 / 3.193 | 11.242 / 4.273 |
| VM 3 | 0.746 / 0.232 | 1.227 / 1.226 | 10.085 / 8.311 | 2.334 / 1.321 | 3.144 / 3.403 | 11.824 / 10.294 |
| All | 0.721 / 0.226 | 1.194 / 1.136 | 10.085 / 8.311 | 2.261 / 1.296 | 2.943 / 3.185 | 11.824 / 10.294 |

## Runner details

All trials ran on December 16, 2026. Each guest had four vCPUs. Bolt ran rootless, Kiri Lite and Docker ran as root. Every engine used a cached Alpine 3.22.8 image and disabled job networking. The idle check measures the guest before testing. The underlying hardware can be shared. Jobs rejected for an image mismatch stopped before benchmarking. Every completed trial is included.

GitHub Actions runs · [fixed](https://github.com/maqalaqil/bolt/actions/runs/49836672865) · [repeat](https://github.com/maqalaqil/bolt/actions/runs/49836783798) · [paired](https://github.com/maqalaqil/bolt/actions/runs/49836666641) · [baseline](https://github.com/maqalaqil/bolt/actions/runs/49835919655)

| Raw observations | Attempt | Runner image | Linux | CPU part | Idle |
| --- | ---: | ---: | ---: | ---: | ---: |
| [fixed short 1](fixed/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [fixed short 2](fixed/stock/trial-2/) | 4 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [fixed short 3](fixed/stock/trial-3/) | 2 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [fixed kiri 1](fixed/stress/trial-1/) | 5 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.68% |
| [fixed kiri 2](fixed/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [fixed kiri 3](fixed/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [fixed docker 1](fixed/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.68% |
| [fixed docker 2](fixed/docker-stress/trial-2/) | 2 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.75% |
| [fixed docker 3](fixed/docker-stress/trial-3/) | 4 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [repeat short 1](repeat/stock/trial-1/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd84 | 99.80% |
| [repeat short 2](repeat/stock/trial-2/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd49 | 99.73% |
| [repeat short 3](repeat/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.74% |
| [repeat kiri 1](repeat/stress/trial-1/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd84 | 99.79% |
| [repeat kiri 2](repeat/stress/trial-2/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd49 | 99.73% |
| [repeat kiri 3](repeat/stress/trial-3/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd49 | 99.68% |
| [repeat docker 1](repeat/docker-stress/trial-1/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd49 | 99.17% |
| [repeat docker 2](repeat/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [repeat docker 3](repeat/docker-stress/trial-3/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd84 | 99.83% |
| [paired phases 1](paired/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [paired phases 2](paired/trial-2/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd49 | 99.72% |
| [paired phases 3](paired/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.75% |
| [baseline phases 1](baseline/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.41% |
| [baseline phases 2](baseline/trial-2/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd84 | 98.43% |
| [baseline phases 3](baseline/trial-3/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd84 | 98.36% |

## Verify locally

Run these commands from the repository root with Python 3.10 or later.

```sh
python3 -B results/5409a6d/verify.py
python3 -B results/0.3-dev.21/independent.py results/5409a6d/fixed
```

The first command checks hashes, build identity, CPU windows, workload coverage and results. Add `--strict` to reject even one tie or loss in either series or a fixed-image omission. The second command independently recomputes all 1,176 paired values for the fixed series. See the [workflow](../../.github/workflows/idle-bench.yml) for a fresh run. Use `source` with `full`, and set `image` to `20261213.219.1` for the fixed setup. The checkout determines which source is compiled.
