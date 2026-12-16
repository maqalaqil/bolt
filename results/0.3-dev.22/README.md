# Bolt 0.3.0-dev.22 release benchmarks

The [dev.22 Linux ARM64 release](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.22) led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led on maximum latency for sustained single-client no-ops in **6/6 rounds**. It led all 84 comparisons in **6/6** rounds against Kiri Lite and **6/6** against Docker.

## Measured binary

Every scored runner downloaded the [Linux ARM64 archive](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.22/bolt-0.3.0-dev.22-linux-aarch64.tar.gz) from the published prerelease, checked its SHA-256 before extraction and recorded the executable digest. These measurements cover Linux CLI and API container lifecycles. Desktop or VM startup and image downloads are outside the timer.

- [Release commit](https://github.com/maqalaqil/bolt/commit/6afd07c4488c35e76276d97495026a1ea2ac3a03) · `6afd07c4488c35e76276d97495026a1ea2ac3a03`
- Archive SHA-256 · `da415f1a2e1f9172aa6988121773301f38912d8fa1e696728c42e9acb04f23a5`
- Executable SHA-256 · `5e8252f745ca7a46cca9b9e46e154a440767d1147ffdd82dee36451dce439988`

[Interactive comparisons](https://boltrun.dev/#benchmarks) · [Benchmark guide](../../docs/benchmarking.md) · [Checksums](SHA256SUMS)

## The previous Kiri lead

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **14.734 ms** for Bolt and **21.075 ms** for Kiri Lite. The p99 was 3.408 ms and 11.473 ms respectively. One Bolt job and 44 Kiri Lite jobs exceeded 10 ms in this workload. The [previous dev.21 series](../0.3-dev.21-idle/) measured 18.930 ms for Bolt and 17.935 ms for Kiri Lite on this maximum. The following table records the slowest job in each 1,200-job block, alongside each round’s overall score.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 84/84 | 84/84 | 3.123 | 15.451 |
| Fixed 2 | 84/84 | 84/84 | 14.734 | 16.003 |
| Fixed 3 | 84/84 | 84/84 | 5.430 | 21.075 |
| Repeat 1 | 84/84 | 84/84 | 3.735 | 12.947 |
| Repeat 2 | 84/84 | 84/84 | 3.812 | 12.640 |
| Repeat 3 | 84/84 | 84/84 | 4.048 | 16.250 |

## Fixed-image comparison

Nine fresh Ubuntu 22.04 ARM64 VMs ran 140,400 timed jobs. CPU idle time was 97.56%–99.73% over the 30 seconds before measurement. The image and kernel were fixed. Each round groups three independent VMs. Short tests compare all engines together. Sustained tests compare Bolt to each peer separately. Omitting one round reuses the other two rounds.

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

An independent series of 140,400 jobs ran on nine more VMs without pinning the image. CPU idle time was 99.65%–99.77%. We kept these scores separate to avoid pooling across runner versions. Every observation counts. Ties do not count as wins. Higher throughput and lower latency win.

Bolt led every comparison in all six rounds. Host activity can still cause latency spikes.

## Paired diagnostics

The [dev.22 policy](../../docs/api.md#standby-workers-for-sustained-offline-jobs) can prepare up to four single-use workers when repeated offline launches are costly and the fresh network contains only loopback. Each worker uses private namespaces. This reserve does not pace admission.

On the same three VMs, 10 jobs took more than 10 ms with dev.21 and 1 with dev.22, out of 21,600 jobs per release. Median end-to-end time was 2.311 ms for dev.21 and 1.330 ms for dev.22. The p99 was **3.326 ms and 3.311 ms**, respectively. The maximum was 12.407 ms and 12.160 ms. The diagnostic times include client and OS scheduling. They cannot identify the exact kernel cause of a particular stall.

Three additional VMs ran six pairs of 1,200-job blocks, alternating which release ran first. Each block started a fresh daemon with five warmups. The 43,200 diagnostic jobs do not contribute to the competitive scores. Times in milliseconds show dev.21 first, then dev.22. Total includes create, start, wait and removal. Start measures only that request.

| Pair | Start median | Start p99 | Start max | Total median | Total p99 | Total max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| VM 1 | 0.741 / 0.237 | 1.215 / 1.167 | 10.463 / 1.875 | 2.289 / 1.320 | 3.058 / 3.169 | 12.407 / 3.999 |
| VM 2 | 0.725 / 0.233 | 1.145 / 1.129 | 1.509 / 1.676 | 2.274 / 1.315 | 2.707 / 3.166 | 3.308 / 4.028 |
| VM 3 | 0.791 / 0.244 | 1.474 / 1.417 | 10.686 / 10.300 | 2.382 / 1.356 | 3.759 / 3.587 | 12.337 / 12.160 |
| All | 0.751 / 0.238 | 1.320 / 1.242 | 10.686 / 10.300 | 2.311 / 1.330 | 3.326 / 3.311 | 12.407 / 12.160 |

## Runner details

All trials ran on December 16, 2026. Each guest had four vCPUs. Bolt ran rootless, Kiri Lite and Docker ran as root. Every engine used a cached Alpine 3.22.8 image and disabled job networking. The idle check measures the guest before testing. The underlying hardware can be shared. Jobs rejected for an image mismatch stopped before benchmarking. Every completed trial is included.

GitHub Actions runs · [fixed](https://github.com/maqalaqil/bolt/actions/runs/49902690315) · [repeat](https://github.com/maqalaqil/bolt/actions/runs/49902695442) · [paired](https://github.com/maqalaqil/bolt/actions/runs/49902702446)

| Raw observations | Attempt | Runner image | Linux | CPU part | Idle |
| --- | ---: | ---: | ---: | ---: | ---: |
| [fixed short 1](fixed/stock/trial-1/) | 5 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 97.56% |
| [fixed short 2](fixed/stock/trial-2/) | 2 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [fixed short 3](fixed/stock/trial-3/) | 3 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.70% |
| [fixed kiri 1](fixed/stress/trial-1/) | 2 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.64% |
| [fixed kiri 2](fixed/stress/trial-2/) | 2 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [fixed kiri 3](fixed/stress/trial-3/) | 2 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.65% |
| [fixed docker 1](fixed/docker-stress/trial-1/) | 3 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.69% |
| [fixed docker 2](fixed/docker-stress/trial-2/) | 3 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.73% |
| [fixed docker 3](fixed/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.71% |
| [repeat short 1](repeat/stock/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [repeat short 2](repeat/stock/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.72% |
| [repeat short 3](repeat/stock/trial-3/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd49 | 99.69% |
| [repeat kiri 1](repeat/stress/trial-1/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd49 | 99.68% |
| [repeat kiri 2](repeat/stress/trial-2/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd49 | 99.68% |
| [repeat kiri 3](repeat/stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.67% |
| [repeat docker 1](repeat/docker-stress/trial-1/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd84 | 99.77% |
| [repeat docker 2](repeat/docker-stress/trial-2/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd49 | 99.66% |
| [repeat docker 3](repeat/docker-stress/trial-3/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.65% |
| [paired phases 1](paired/trial-1/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.65% |
| [paired phases 2](paired/trial-2/) | 1 | 20261213.219.1 | 6.8.0-1077-azure | 0xd49 | 99.00% |
| [paired phases 3](paired/trial-3/) | 1 | 20261207.214.1 | 6.8.0-1073-azure | 0xd49 | 99.31% |

## Verify locally

Run these commands from the repository root with Python 3.10 or later.

```sh
python3 -B results/0.3-dev.22/verify.py
python3 -B results/0.3-dev.21/independent.py results/0.3-dev.22/fixed
```

The first command checks hashes, build identity, CPU windows, workload coverage and results. Add `--strict` to reject even one tie or loss in either series or a fixed-image omission. The second command independently recomputes all 1,176 paired values for the fixed series. See the [workflow](../../.github/workflows/idle-bench.yml) for a fresh run. Use `dev.22` with `full` and the archive digest above, and set `image` to `20261213.219.1` for the fixed setup. Select `phases` to compare both released binaries. To verify a local copy of the download, pass `--archive PATH` to the first command.
