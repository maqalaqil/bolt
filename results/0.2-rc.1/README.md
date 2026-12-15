# Bolt 0.2.0-rc.1 · Apple Silicon Linux guest

[Open the standalone report](Bolt-benchmarks.html) after downloading it, or inspect the [single-client API](api.json), [shell API](api-shell.json), [CLI](cli.json), [concurrent API](throughput.json) and [pool](pool.json) data here.

Bolt had the lowest median and p95 latency in all four serial tests and the highest throughput for both jobs at all four API client counts. Kiri Lite had lower p99 latency in four of the eight concurrent comparisons. The engines provide different features and isolation controls. These figures describe cached, short jobs on this guest.

| Serial test, median ms | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| API · no-op | 1.282 | 2.596 | 54.821 |
| API · shell verification | 1.307 | 2.660 | 55.903 |
| CLI · no-op | 1.179 | 13.465 | 67.343 |
| CLI · shell verification | 1.250 | 13.578 | 66.359 |

| API clients | Bolt jobs/s | Kiri Lite jobs/s | Docker jobs/s |
| --- | ---: | ---: | ---: |
| 1 · no-op | 878.9 | 450.6 | 18.1 |
| 2 · no-op | 1,169.8 | 591.5 | 37.6 |
| 4 · no-op | 1,452.2 | 687.2 | 72.5 |
| 8 · no-op | 1,550.6 | 651.6 | 93.0 |
| 1 · shell | 815.8 | 424.2 | 17.9 |
| 2 · shell | 1,112.4 | 590.1 | 36.5 |
| 4 · shell | 1,253.7 | 632.2 | 72.0 |
| 8 · shell | 1,392.4 | 588.1 | 80.4 |

## What ran

The recorded run began on December 14, 2026 at 4:15 p.m. Pacific time (00:15 UTC on December 15). The guest used Apple Virtualization on an ARM64 Mac with four virtual CPUs, 2 GiB of RAM, Linux 6.12.76-linuxkit, Alpine 3.22.8 and Python 3.12.16. All engines and benchmark clients ran in the same offline Linux guest. The guest used tmpfs for the image stores and job state. This favors cached workloads and excludes durable storage performance.

The Bolt process ran as an unprivileged guest user. Docker 29.10.2 and Kiri Lite 0.3.3 ran as guest root. Docker used overlay2 with its containerd snapshotter, default bridge, forwarding, iptables and proxy disabled. Both peer CLIs used Docker 29.10.2. Bolt ran its own CLI. No engine used a prewarmed pool during these comparisons. All three received the same uncompressed Alpine layer and isolated networking. The [executable hash](bolt.sha256) matches the locally packaged ARM64 binary.

There were 8,400 measured launches excluding warmups. Each of the four serial tests used 100 jobs per engine. Each concurrent configuration used three blocks of 100 jobs per engine. The [measurement guide](../../docs/benchmarking.md) explains ordering, token verification, timing boundaries and percentile calculations. Virtualization, Python client scheduling and background host load affect the results. No image pulls, builds, application readiness, interactive sessions or VM boot times were measured. Do not divide the older x86-64 emulation timings by the ARM64 timings to estimate a software speedup.

## Separate pool experiment

Five rounds used eight single-use slots. Each round ran 200 no-ops or 100 five-millisecond sleeps per configuration. The table reports the median of the five whole-batch rates, including setup and replacement workers. The control used the earlier source at 8a166df, rebuilt for the same ARM64 target. Both builds used Rust 1.97.1, the musl target and the locked release profile.

| Pool configuration | No-op jobs/s | Five-millisecond sleep jobs/s |
| --- | ---: | ---: |
| 0.2.0-dev · serial | 1,324.9 | 132.6 |
| 0.2.0-rc.1 · serial | 1,350.9 | 130.8 |
| 0.2.0-rc.1 · four active jobs | 1,693.9 | 522.0 |

Parallel execution helped independent jobs, especially jobs that spend time waiting. The serial sleep rate was slightly lower on the candidate. Output can interleave in parallel mode. Keep the default serial dispatch for ordered jobs.

## Repeat

Start dedicated local engines on a supported Linux machine. From the project root, use the [native procedure](../../docs/benchmarking.md) with these settings. The guest label should describe the actual host used for a new run.

```bash
cargo build --locked --release
RUNS=100 WARMUPS=5 REPEATS=3 LEVELS=1,2,4,8 bash bench/native.sh
```

For the pool runs, import the same native Alpine layer as `test` in a private Bolt store and repeat the following commands five times. Omit the parallel option for the older build.

```bash
bolt pool --size 8 --runs 200 test /bin/true
bolt pool --size 8 --runs 100 test /bin/sleep 0.005
bolt pool --size 8 --parallel 4 --runs 200 test /bin/true
bolt pool --size 8 --parallel 4 --runs 100 test /bin/sleep 0.005
```
