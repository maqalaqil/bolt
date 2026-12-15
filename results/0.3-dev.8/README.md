# Bolt 0.3.0-dev.8 on tuned LinuxKit

The packaged ARM64 executable led **44 of 44 comparisons against Kiri Lite and 44 of 44 against Docker** in one fresh guest. This run covered 8,400 timed jobs across the three engines. It checks for regressions on the existing workloads after changes to output streaming and container cleanup. The [five-trial study](../0.3-dev.6-confirmation/) used a different executable. These samples stay separate.

[Full HTML report](Bolt-benchmarks.html) · [Environment and checksums](setup.json) · [Reproduction guide](../../docs/benchmarking.md)

| Timed work | Bolt 0.3.0-dev.8 | Kiri Lite 0.3.3 | Docker 29.10.2 |
| --- | ---: | ---: | ---: |
| Serial API no-op median | 1.002 ms | 2.144 ms | 52.581 ms |
| Serial API shell median | 1.033 ms | 2.167 ms | 52.638 ms |
| Eight clients, no-op jobs/s | 2,389.9 | 740.1 | 83.6 |
| Eight clients, shell jobs/s | 2,464.7 | 765.7 | 81.1 |

## Scope

The trial started at 2026-12-15T11:46:00Z. All three engines shared four virtual CPUs and 2 GiB RAM under Apple Virtualization on one Apple M4 Max. The LinuxKit 6.12.76 guest used `fb_tunnels=initns`, tmpfs and the same cached Alpine layer with networking disabled. Each job used a fresh container. The API timings include creation through removal acknowledgement. The CLI timings include process startup and output capture.

The 44 comparisons cover 12 medians, 12 p95 values, 12 p99 values and eight throughput rows. Several statistics come from the same observations. With 100 serial samples a single slow job can materially change the p99 ranking. This run cannot establish repeatability of dev.8 on its own.

This suite excludes Mac VM boot, foreground Docker attachment, services, builds and network traffic. See the [API tests](../../tests/api.rs) and [network tests](../../tests/network.rs) for functional coverage. Other kernel configurations produced [different rankings](../0.3-dev.6-linuxkit/stock/) with an earlier engine.

## Check the rankings

Run these commands from the repository root. The checker recomputes each comparison from the recorded measurements and reports ties and losses.

```bash
python3 bench/check_lead.py results/0.3-dev.8 --peer kiri
python3 bench/check_lead.py results/0.3-dev.8 --peer docker
```
