# Bolt 0.3.0-dev.5, Kiri Lite and Docker on ARM64

Bolt completed the most jobs per second at every client count and had the lowest median and p95 in all 12 latency comparisons. **Kiri Lite had lower p99 latency in five of the 12 comparisons.** These results cover fresh containers running two short commands on one Linux VM.

[Download the offline report](Bolt-benchmarks.html) for the full tables and individual samples. Raw results are available for the [no-op API](api.json), [shell API](api-shell.json), [CLI](cli.json) and [API throughput](throughput.json) tests.

## Fresh containers

The no-op runs `/bin/true`. The shell check verifies a clean starting filesystem, writes a unique value and checks that it can read that value back. Each serial result is the median of 100 jobs. Lower times are better.

| Serial test, median ms | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| API · no-op | 1.676 | 3.227 | 62.768 |
| API · shell verification | 1.688 | 3.255 | 60.874 |
| CLI · no-op | 1.475 | 15.801 | 76.242 |
| CLI · shell verification | 1.610 | 15.908 | 74.816 |

## Throughput

Each row combines three blocks of 100 jobs per engine. The client count is the number of simultaneous callers. Higher rates are better.

| API clients | Bolt jobs/s | Kiri Lite jobs/s | Docker jobs/s |
| --- | ---: | ---: | ---: |
| 1 · no-op | 621.4 | 353.8 | 16.7 |
| 2 · no-op | 818.9 | 406.8 | 29.7 |
| 4 · no-op | 899.9 | 480.4 | 54.1 |
| 8 · no-op | 1,118.8 | 442.1 | 57.6 |
| 1 · shell | 638.4 | 338.6 | 16.6 |
| 2 · shell | 786.1 | 409.0 | 32.6 |
| 4 · shell | 893.0 | 435.6 | 54.6 |
| 8 · shell | 1,018.4 | 314.7 | 47.6 |

## Slowest jobs

The p99 is the time within which 99% of measured jobs finished. Kiri Lite led the following five API comparisons. Bolt led the other seven, including both eight-client tests. With 300 jobs per engine per row, a few slow samples can change the ordering.

| Workload and clients, p99 ms | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| No-op, 1 | 7.424 | 6.156 | 78.629 |
| No-op, 2 | 11.829 | 9.598 | 126.000 |
| No-op, 4 | 17.409 | 13.746 | 99.633 |
| Shell, 1 | 7.252 | 6.465 | 77.495 |
| Shell, 2 | 11.204 | 9.670 | 94.515 |

## Test conditions

The trial began on December 15, 2026 at 09:02:48 UTC. All three engines and the Python 3.12.16 clients shared an offline ARM64 guest on Apple Virtualization with four virtual CPUs, 2 GiB of memory, Linux 6.12.76-linuxkit and tmpfs storage. The [Bolt executable digest](bolt.sha256) identifies the packaged Linux ARM64 binary built from [a3b1fab](https://github.com/maqalaqil/bolt/commit/a3b1fab8937e979cb396dbf791d6adb446da5357).

Bolt and the clients ran as an unprivileged guest account. Kiri Lite 0.3.3 and Docker 29.10.2 ran as guest root. Docker used classic overlay2 with bridge networking, firewall management, IP forwarding, masquerading and its userland proxy disabled. The Docker CLI drove both peers. Bolt used its own CLI.

All 8,400 timed jobs used the same cached Alpine 3.22.8 layer with networking disabled. Each engine ran 2,800 jobs. The API timer included create, start, wait and remove over a Unix socket. CLI timing included process startup and output capture with `--rm` requested. Five warmups preceded each serial test. Each client ran five warmups before each throughput block. The first engine rotated between API rounds and between throughput blocks. CLI order was shuffled.

The engines offer different features and isolation controls. This trial excludes VM boot, pulls, builds, durable storage, network traffic, service readiness and commands in existing containers. Host load and scheduling can affect results. Compare engines within this run. The [earlier RC2 trial](../0.2-rc.2/) ran separately.

## Reproduce the comparison

Follow the [native benchmark guide](../../docs/benchmarking.md) on a dedicated Linux host with the three engines available.

```bash
RUNS=100 WARMUPS=5 REPEATS=3 LEVELS=1,2,4,8 bash bench/native.sh
```

To check the saved measurements and rebuild the HTML from the repository root, run

```bash
python3 bench/native_report.py results/0.3-dev.5 --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage'
```
