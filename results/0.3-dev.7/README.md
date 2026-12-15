# Bolt 0.3.0-dev.7 on tuned LinuxKit

This is one check of the packaged binary after adding container names, rename and list filters. It measured 8,400 fresh jobs across all three engines. Only the previous binary has a [five-trial confirmation](../0.3-dev.6-confirmation/). We kept their measurements separate.

[Full HTML report](Bolt-benchmarks.html) · [Guest and binary checksums](setup.json) · [Reproduction guide](../../docs/benchmarking.md)

| Peer | Median | p95 | p99 | Throughput | Bolt wins |
| --- | ---: | ---: | ---: | ---: | ---: |
| Kiri Lite | 12/12 | 12/12 | 12/12 | 8/8 | 44/44 |
| Docker | 12/12 | 12/12 | 12/12 | 8/8 | 44/44 |

## Matched measurements

| Timed work | Bolt 0.3.0-dev.7 | Kiri Lite 0.3.3 | Docker 29.10.2 |
| --- | ---: | ---: | ---: |
| Serial API no-op median | 0.937 ms | 2.017 ms | 48.558 ms |
| Serial API shell median | 0.967 ms | 2.040 ms | 49.582 ms |
| Eight clients, no-op jobs/s | 2,740.2 | 927.2 | 102.2 |
| Eight clients, shell jobs/s | 2,463.9 | 825.1 | 97.3 |

## How to interpret the result

The trial started at 2026-12-15T10:34:52Z. We used the same [guest settings and workloads](../0.3-dev.6-confirmation/#conditions-and-scope) as the earlier series with the new Bolt executable. LinuxKit 6.12.76 ran in Apple Virtualization on an Apple M4 Max, with four virtual CPUs, 2 GiB RAM, tmpfs and `fb_tunnels=initns` enabled for all engines. Every job used the same cached image with external networking disabled. The API measured create through removal acknowledgement. CLI measurements include process launch and output capture. The Docker CLI drove both peers. These tests exclude VM boot and service readiness.

The timed suite uses unnamed containers. The [API integration tests](../../tests/api.rs) check named jobs, filters, rename, exec and cleanup separately. A single trial cannot establish repeatability or isolate the cost of the new features. A p99 from a serial row of 100 samples depends on the second slowest job.

Run the following in the repository root to check the rankings against the raw samples. The checker prints every tie or loss and exits with status 1 if present.

```bash
python3 bench/check_lead.py results/0.3-dev.7 --peer kiri
python3 bench/check_lead.py results/0.3-dev.7 --peer docker
```
