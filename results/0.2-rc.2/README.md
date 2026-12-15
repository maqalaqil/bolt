# Bolt 0.2.0-rc.2 on Apple Silicon

[Open the offline report](Bolt-benchmarks.html) for the latency percentiles and individual samples. The raw data covers the [no-op API](api.json), [shell API](api-shell.json), [CLI](cli.json) and [concurrent API](throughput.json).

Bolt recorded the lowest median, p95 and p99 latency in all four serial tests and all eight concurrent API comparisons. It also completed the most jobs per second at each client count. Bolt peaked at **801.3 no-ops/s with four clients** and **836.7 shell checks/s with eight clients**. The Mac had other workloads running, so these are results for this guest and trial.

| Serial test, median ms | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| API · no-op | 1.770 | 3.546 | 66.972 |
| API · shell verification | 1.671 | 3.067 | 62.383 |
| CLI · no-op | 1.749 | 19.224 | 86.642 |
| CLI · shell verification | 1.864 | 19.018 | 85.742 |

| API clients | Bolt jobs/s | Kiri Lite jobs/s | Docker jobs/s |
| --- | ---: | ---: | ---: |
| 1 · no-op | 597.3 | 260.5 | 13.5 |
| 2 · no-op | 740.6 | 299.3 | 24.0 |
| 4 · no-op | 801.3 | 277.3 | 27.9 |
| 8 · no-op | 745.5 | 359.5 | 36.8 |
| 1 · shell | 448.7 | 250.8 | 13.7 |
| 2 · shell | 561.7 | 333.3 | 22.2 |
| 4 · shell | 504.4 | 310.3 | 32.0 |
| 8 · shell | 836.7 | 369.9 | 34.4 |

## Test conditions

All three engines and the clients shared one offline ARM64 Linux guest on Apple Virtualization with four virtual CPUs, 2 GiB of RAM, Linux 6.12.76-linuxkit and Python 3.12.16. The run began on December 14, 2026 at 6:17 PM Pacific time. Bolt ran as an unprivileged guest user. The [recorded SHA-256](bolt.sha256) identifies the local ARM64 executable used by the Mac app. The packaged Linux archives use a separate build with remapped source paths, so their executable digests can differ.

Docker 29.10.2 and Kiri Lite 0.3.3 ran as guest root. Docker used classic overlay2 with its bridge, firewall management, forwarding and proxy disabled. Both peers used the Docker CLI. Bolt used its own CLI.

All 8,400 measured jobs used the same cached Alpine 3.22.8 layer, isolated networking and fresh containers. Each serial test used 100 jobs per engine after five warmups. Each concurrent row used three blocks of 100 jobs per engine, with five warmups per client before each block. The API timer covered create, start, wait and remove. CLI timing included client startup and output capture.

The guest stored images and job state on tmpfs. The engines have different features and isolation controls. These two short jobs do not measure image builds, pulls, durable storage, service readiness or prewarmed pool dispatch. The Mac also ran another virtual machine during part of this trial. Host scheduling can affect the rankings, especially at the tail. Compare engines within this run. Cross-release speedups would require controlled, paired trials. See the [benchmark guide](../../docs/benchmarking.md) for the method and prerequisites.

```bash
RUNS=100 WARMUPS=5 REPEATS=3 LEVELS=1,2,4,8 bash bench/native.sh
```
