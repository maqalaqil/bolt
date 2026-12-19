# Bolt 0.3.0-dev.25 release benchmarks

The [dev.25 Linux ARM64 release](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.25) led **70/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led all 84 metrics against Docker in **6/6 rounds**. Against Kiri Lite, Bolt won between 70 and 75 comparisons per round. Kiri Lite had a lower maximum latency for sustained single-client no-ops in **6/6 rounds**.

## Measured binary

Every scored runner downloaded the [Linux ARM64 archive](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.25/bolt-0.3.0-dev.25-linux-aarch64.tar.gz) from the published prerelease, checked its SHA-256 before extraction and recorded the executable digest. These measurements cover Linux CLI and API container lifecycles. Desktop or VM startup and image downloads are outside the timer.

- [Release commit](https://github.com/maqalaqil/bolt/commit/77f663529bb36a1e75d9054d881908f1b95fdef0) · `77f663529bb36a1e75d9054d881908f1b95fdef0`
- [Benchmark workflow](https://github.com/maqalaqil/bolt/commit/d61ceb6db5d35af5faafbb77f0960fa14173c076) · `d61ceb6db5d35af5faafbb77f0960fa14173c076`
- Archive SHA-256 · `8ffd3473176de56df7ddee31a33fed33c74bd4addcffebc947638c8ff9839646`
- Executable SHA-256 · `f3927a94ce5d29b902de88a1d1c3fee3b08c94e489d813be90930b63afb18db6`

[Interactive comparisons](https://boltrun.dev/#benchmarks) · [Benchmark guide](../../docs/benchmarking.md) · [Checksums](SHA256SUMS)

## Sustained single-client latency

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **102.416 ms** for Bolt and **17.369 ms** for Kiri Lite. The p99 was 3.986 ms and 6.432 ms respectively. Of these jobs, 19 for Bolt and 12 for Kiri Lite took more than 10 ms. The following table records the slowest job in each 1,200-job block, alongside each round’s overall score.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 71/84 | 84/84 | 57.114 | 15.000 |
| Fixed 2 | 71/84 | 84/84 | 57.231 | 17.369 |
| Fixed 3 | 70/84 | 84/84 | 102.416 | 15.253 |
| Repeat 1 | 72/84 | 84/84 | 72.166 | 18.996 |
| Repeat 2 | 74/84 | 84/84 | 31.079 | 17.651 |
| Repeat 3 | 75/84 | 84/84 | 46.325 | 16.281 |

### Compared with dev.22

The [dev.22 fixed-image run](../0.3-dev.22/) measured the same sustained single-client no-op on the same Ubuntu image. These were separate VMs on different days. The difference describes the observed runs and cannot identify the cause.

| Bolt release | Median (ms) | p99 (ms) | Maximum (ms) | Jobs/s |
| --- | ---: | ---: | ---: | ---: |
| dev.22 | 1.358 | 3.408 | 14.734 | 564.15 |
| dev.25 | 1.700 | 3.986 | 102.416 | 510.65 |

## Fixed-image comparison

Nine fresh Ubuntu 22.04 ARM64 VMs ran 140,400 timed jobs. CPU idle time was 97.89%–99.68% over the 30 seconds before measurement. The image and kernel were fixed. Eight VMs used ARM part `0xd49`. The first sustained Docker VM used `0xd84`. Each pair of engines ran on the same VM. The main scores retain all VMs. When grouped by CPU, Bolt led **40/40** sustained Docker comparisons on `0xd49` and **40/40** on `0xd84`. The “Omit round 1” row uses only `0xd49` VMs. Each round groups three independent VMs. Short tests compare all engines together. Sustained tests compare Bolt to each peer separately. Omitting one round reuses the other two rounds.

| Sample | Kiri short | Kiri sustained | Kiri total | Docker short | Docker sustained | Docker total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 40/44 | 30/40 | 70/84 | 44/44 | 40/40 | 84/84 |
| Round 1 | 40/44 | 31/40 | 71/84 | 44/44 | 40/40 | 84/84 |
| Round 2 | 40/44 | 31/40 | 71/84 | 44/44 | 40/40 | 84/84 |
| Round 3 | 40/44 | 30/40 | 70/84 | 44/44 | 40/40 | 84/84 |
| Omit round 1 | 40/44 | 30/40 | 70/84 | 44/44 | 40/40 | 84/84 |
| Omit round 2 | 40/44 | 30/40 | 70/84 | 44/44 | 40/40 | 84/84 |
| Omit round 3 | 40/44 | 31/40 | 71/84 | 44/44 | 40/40 | 84/84 |

## Repeatability

An independent series of 140,400 jobs ran on nine more VMs without pinning the image. CPU idle time was 99.63%–99.78%. We kept these scores separate to avoid pooling across runner versions. Across all six rounds, Bolt led on the same **67/84** metrics against Kiri Lite and **84/84** against Docker. The table below lists individual ties and losses. Latency is in milliseconds and throughput is in jobs per second. Every observation counts. Ties do not count as wins. Higher throughput and lower latency win.

| Series | Round | Peer | Metric | Bolt | Peer value |
| --- | ---: | ---: | ---: | ---: | ---: |
| fixed | 1 | Kiri Lite | No-op API serial p95_ms | 11.598 | 5.815 |
| fixed | 1 | Kiri Lite | No-op API serial p99_ms | 18.357 | 6.255 |
| fixed | 1 | Kiri Lite | Shell check API serial p95_ms | 10.018 | 6.219 |
| fixed | 1 | Kiri Lite | Shell check API serial p99_ms | 14.387 | 6.674 |
| fixed | 1 | Kiri Lite | Sustained true × 1 max_ms | 57.114 | 15.000 |
| fixed | 1 | Kiri Lite | Sustained true × 2 max_ms | 93.798 | 34.303 |
| fixed | 1 | Kiri Lite | Sustained true × 4 max_ms | 80.375 | 73.942 |
| fixed | 1 | Kiri Lite | Sustained shell × 1 p99_ms | 8.767 | 6.015 |
| fixed | 1 | Kiri Lite | Sustained shell × 1 max_ms | 72.001 | 19.340 |
| fixed | 1 | Kiri Lite | Sustained shell × 2 p99_ms | 29.866 | 12.548 |
| fixed | 1 | Kiri Lite | Sustained shell × 2 max_ms | 77.589 | 17.757 |
| fixed | 1 | Kiri Lite | Sustained shell × 4 max_ms | 80.680 | 71.279 |
| fixed | 1 | Kiri Lite | Sustained shell × 8 max_ms | 141.973 | 115.364 |
| fixed | 2 | Kiri Lite | No-op API serial p95_ms | 10.317 | 7.125 |
| fixed | 2 | Kiri Lite | No-op API serial p99_ms | 13.202 | 7.464 |
| fixed | 2 | Kiri Lite | Shell check API serial p95_ms | 10.313 | 7.396 |
| fixed | 2 | Kiri Lite | Shell check API serial p99_ms | 12.038 | 7.701 |
| fixed | 2 | Kiri Lite | Sustained true × 1 max_ms | 57.231 | 17.369 |
| fixed | 2 | Kiri Lite | Sustained true × 2 max_ms | 71.585 | 15.723 |
| fixed | 2 | Kiri Lite | Sustained true × 8 max_ms | 127.978 | 118.188 |
| fixed | 2 | Kiri Lite | Sustained shell × 1 p99_ms | 9.947 | 6.079 |
| fixed | 2 | Kiri Lite | Sustained shell × 1 max_ms | 50.228 | 20.408 |
| fixed | 2 | Kiri Lite | Sustained shell × 2 p99_ms | 22.955 | 13.632 |
| fixed | 2 | Kiri Lite | Sustained shell × 2 max_ms | 71.541 | 17.900 |
| fixed | 2 | Kiri Lite | Sustained shell × 4 max_ms | 142.316 | 72.207 |
| fixed | 2 | Kiri Lite | Sustained shell × 8 max_ms | 119.224 | 117.969 |
| fixed | 3 | Kiri Lite | No-op API serial p95_ms | 12.545 | 7.121 |
| fixed | 3 | Kiri Lite | No-op API serial p99_ms | 13.301 | 10.282 |
| fixed | 3 | Kiri Lite | Shell check API serial p95_ms | 11.542 | 10.564 |
| fixed | 3 | Kiri Lite | Shell check API serial p99_ms | 16.746 | 11.377 |
| fixed | 3 | Kiri Lite | Sustained true × 1 max_ms | 102.416 | 15.253 |
| fixed | 3 | Kiri Lite | Sustained true × 2 max_ms | 54.574 | 18.967 |
| fixed | 3 | Kiri Lite | Sustained true × 4 max_ms | 108.599 | 68.922 |
| fixed | 3 | Kiri Lite | Sustained true × 8 max_ms | 139.817 | 121.070 |
| fixed | 3 | Kiri Lite | Sustained shell × 1 max_ms | 47.070 | 18.270 |
| fixed | 3 | Kiri Lite | Sustained shell × 2 p99_ms | 25.244 | 15.264 |
| fixed | 3 | Kiri Lite | Sustained shell × 2 max_ms | 92.349 | 17.905 |
| fixed | 3 | Kiri Lite | Sustained shell × 4 max_ms | 103.407 | 65.354 |
| fixed | 3 | Kiri Lite | Sustained shell × 8 p99_ms | 122.969 | 106.758 |
| fixed | 3 | Kiri Lite | Sustained shell × 8 max_ms | 228.341 | 114.884 |
| repeat | 1 | Kiri Lite | No-op API serial p95_ms | 11.054 | 6.223 |
| repeat | 1 | Kiri Lite | No-op API serial p99_ms | 16.427 | 6.339 |
| repeat | 1 | Kiri Lite | Shell check API serial p95_ms | 11.448 | 6.669 |
| repeat | 1 | Kiri Lite | Shell check API serial p99_ms | 14.769 | 6.882 |
| repeat | 1 | Kiri Lite | Sustained true × 1 p99_ms | 5.169 | 5.118 |
| repeat | 1 | Kiri Lite | Sustained true × 1 max_ms | 72.166 | 18.996 |
| repeat | 1 | Kiri Lite | Sustained true × 2 max_ms | 47.511 | 24.780 |
| repeat | 1 | Kiri Lite | Sustained shell × 1 max_ms | 89.435 | 11.859 |
| repeat | 1 | Kiri Lite | Sustained shell × 2 p99_ms | 23.455 | 10.776 |
| repeat | 1 | Kiri Lite | Sustained shell × 2 max_ms | 123.756 | 16.582 |
| repeat | 1 | Kiri Lite | Sustained shell × 4 max_ms | 120.299 | 66.337 |
| repeat | 1 | Kiri Lite | Sustained shell × 8 max_ms | 129.163 | 111.397 |
| repeat | 2 | Kiri Lite | No-op API serial p95_ms | 9.583 | 4.276 |
| repeat | 2 | Kiri Lite | No-op API serial p99_ms | 12.259 | 9.194 |
| repeat | 2 | Kiri Lite | Shell check API serial p95_ms | 11.770 | 6.869 |
| repeat | 2 | Kiri Lite | Shell check API serial p99_ms | 13.220 | 10.172 |
| repeat | 2 | Kiri Lite | Sustained true × 1 max_ms | 31.079 | 17.651 |
| repeat | 2 | Kiri Lite | Sustained true × 2 max_ms | 59.254 | 20.919 |
| repeat | 2 | Kiri Lite | Sustained true × 8 max_ms | 132.430 | 125.335 |
| repeat | 2 | Kiri Lite | Sustained shell × 1 max_ms | 60.660 | 15.271 |
| repeat | 2 | Kiri Lite | Sustained shell × 2 p99_ms | 32.187 | 23.828 |
| repeat | 2 | Kiri Lite | Sustained shell × 4 max_ms | 87.640 | 68.436 |
| repeat | 3 | Kiri Lite | No-op API serial p99_ms | 11.643 | 11.513 |
| repeat | 3 | Kiri Lite | Sustained true × 1 max_ms | 46.325 | 16.281 |
| repeat | 3 | Kiri Lite | Sustained true × 2 p99_ms | 10.113 | 9.518 |
| repeat | 3 | Kiri Lite | Sustained true × 2 max_ms | 33.272 | 11.813 |
| repeat | 3 | Kiri Lite | Sustained shell × 1 max_ms | 43.766 | 17.445 |
| repeat | 3 | Kiri Lite | Sustained shell × 2 p99_ms | 23.000 | 14.641 |
| repeat | 3 | Kiri Lite | Sustained shell × 2 max_ms | 100.955 | 19.693 |
| repeat | 3 | Kiri Lite | Sustained shell × 4 max_ms | 90.125 | 71.738 |
| repeat | 3 | Kiri Lite | Sustained shell × 8 max_ms | 149.831 | 117.890 |

## Paired diagnostics

The [dev.25 policy](../../docs/api.md#standby-workers-for-sustained-offline-jobs) can prepare up to four single-use workers when repeated offline launches are costly and the fresh network contains only loopback. Each worker uses private namespaces. This reserve does not pace admission.

On the same three VMs, 4 jobs took more than 10 ms with dev.21 and 108 with dev.25, out of 21,600 jobs per release. Median end-to-end time was 2.002 ms for dev.21 and 1.555 ms for dev.25. The p99 was **2.966 ms and 4.670 ms**, respectively. The maximum was 11.920 ms and 162.586 ms. For 105 of the 108 dev.25 jobs over 10 ms, the longest request was `wait`. That request waits for container completion, so its duration can include process execution as well as delays returning the status. The diagnostic times include client and OS scheduling. They cannot identify the exact kernel cause of a particular stall.

Three additional VMs ran six pairs of 1,200-job blocks, alternating which release ran first. Each block started a fresh daemon with five warmups. The 43,200 diagnostic jobs do not contribute to the competitive scores. Times in milliseconds show dev.21 first, then dev.25. Total includes create, start, wait and removal. Start measures only that request.

| Pair | Start median | Start p99 | Start max | Total median | Total p99 | Total max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| VM 1 | 0.765 / 0.289 | 1.192 / 1.328 | 10.359 / 21.845 | 2.330 / 1.890 | 3.083 / 5.175 | 11.920 / 88.863 |
| VM 2 | 0.390 / 0.108 | 0.845 / 0.808 | 3.000 / 5.975 | 1.337 / 0.960 | 1.872 / 3.210 | 8.573 / 162.586 |
| VM 3 | 0.618 / 0.249 | 1.018 / 1.228 | 1.485 / 13.183 | 2.006 / 1.599 | 2.496 / 5.039 | 4.448 / 76.450 |
| All | 0.619 / 0.233 | 1.087 / 1.178 | 10.359 / 21.845 | 2.002 / 1.555 | 2.966 / 4.670 | 11.920 / 162.586 |

## Runner details

All trials ran on December 18, 2026 Pacific time (December 19 UTC). Each guest had four vCPUs. Bolt ran rootless, Kiri Lite and Docker ran as root. Every engine used a cached Alpine 3.22.8 image and disabled job networking. The idle check measures the guest before testing. The underlying hardware can be shared. Runners with a mismatched image stop before benchmarking in the fixed series. Every completed trial is included. The Kiri Lite VMs for fixed rounds 1 and 3 started in the same UTC second. Both had distinct trial IDs and raw samples. The verifier checks for duplicate IDs and repeated observations independently of the start time.

GitHub Actions runs · [fixed](https://github.com/maqalaqil/bolt/actions/runs/50441030700) · [repeat](https://github.com/maqalaqil/bolt/actions/runs/50440871321) · [paired](https://github.com/maqalaqil/bolt/actions/runs/50440875402)

| Raw observations | Attempt | Runner image | Linux | CPU part | Idle |
| --- | ---: | ---: | ---: | ---: | ---: |
| [fixed short 1](fixed/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.63% |
| [fixed short 2](fixed/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.65% |
| [fixed short 3](fixed/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.68% |
| [fixed kiri 1](fixed/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.62% |
| [fixed kiri 2](fixed/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [fixed kiri 3](fixed/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.64% |
| [fixed docker 1](fixed/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 97.89% |
| [fixed docker 2](fixed/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [fixed docker 3](fixed/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [repeat short 1](repeat/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.69% |
| [repeat short 2](repeat/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.76% |
| [repeat short 3](repeat/stock/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.63% |
| [repeat kiri 1](repeat/stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [repeat kiri 2](repeat/stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.65% |
| [repeat kiri 3](repeat/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.68% |
| [repeat docker 1](repeat/docker-stress/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 99.78% |
| [repeat docker 2](repeat/docker-stress/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.66% |
| [repeat docker 3](repeat/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [paired phases 1](paired/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.32% |
| [paired phases 2](paired/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd84 | 98.35% |
| [paired phases 3](paired/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 98.13% |

## Verify locally

Run these commands from the repository root with Python 3.10 or later.

```sh
python3 -B results/0.3-dev.25/verify.py
python3 -B results/0.3-dev.21/independent.py results/0.3-dev.25/fixed
```

The first command checks hashes, build identity, CPU windows, workload coverage and results. Add `--strict` to reject even one tie or loss in either series or a fixed-image omission. The second command independently recomputes all 1,176 paired values for the fixed series. See the [workflow](../../.github/workflows/idle-bench.yml) for a fresh run. Use `dev.25` with `full` and the archive digest above, and set `image` to `20261213.219.1` for the fixed setup. Select `phases` to compare both released binaries. To verify a local copy of the download, pass `--archive PATH` to the first command.
