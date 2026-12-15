# Bolt 0.3.0-dev.6 vs Kiri Lite and Docker

**Bolt led all 44 comparisons against each peer across three combined trials on the Alpine kernel bundled with Bolt.** The result depended on the kernel. Kiri Lite won seven p99 comparisons in a separate run on LinuxKit. Bolt beat Docker in every measured row on both kernels.

[Combined Alpine report](Bolt-benchmarks.html) · [LinuxKit report](linuxkit/Bolt-benchmarks.html) · [Earlier comparison](../0.3-dev.5/)

## Results by trial

Each trial ran 8,400 timed jobs on a fresh ARM64 VM, with all three engines in the same guest. A strict win requires a lower latency or a higher rate than the named peer, using unrounded numbers. The 44 comparisons comprise 12 medians, 12 p95s, 12 p99s and eight API throughput measurements. Each link opens an offline HTML report when downloaded.

| Guest kernel | Start on Dec 15, 2026 UTC | Timed jobs | Wins vs Kiri Lite | Wins vs Docker |
| --- | --- | ---: | ---: | ---: |
| [Alpine 1](alpine-1/Bolt-benchmarks.html) | 09:43:10 | 8,400 | 42/44 | 44/44 |
| [Alpine 2](alpine-2/Bolt-benchmarks.html) | 09:46:36 | 8,400 | 44/44 | 44/44 |
| [Alpine 3](alpine-3/Bolt-benchmarks.html) | 09:48:17 | 8,400 | 44/44 | 44/44 |
| [LinuxKit](linuxkit/Bolt-benchmarks.html) | 09:44:48 | 8,400 | 37/44 | 44/44 |
| [Alpine combined](Bolt-benchmarks.html) | All three trials | 25,200 | 44/44 | 44/44 |

The first Alpine trial recorded seven consecutive no-op jobs above 8 ms in one two-client block. Bolt lost p95 and p99 for that row. Bolt won all 44 comparisons in each of the two repeats. On LinuxKit it won all medians, all p95 measurements, five of 12 p99 measurements and all throughput comparisons.

## The five earlier p99 gaps

Each number is the time in milliseconds within which 99% of jobs finished. These rows use the API with a fixed number of clients. Compare Bolt with Kiri within the same trial. The previous Bolt results are historical context.

| Workload · clients | Previous Bolt on LinuxKit | Bolt on LinuxKit | Kiri on LinuxKit | Bolt on Alpine | Kiri on Alpine |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op · 1 | 7.424 | 5.915 | 5.167 | 1.187 | 2.586 |
| No-op · 2 | 11.829 | 9.513 | 8.014 | 4.562 | 7.225 |
| No-op · 4 | 17.409 | 12.393 | 12.917 | 6.271 | 8.570 |
| Shell check · 1 | 7.252 | 5.378 | 5.097 | 1.352 | 2.055 |
| Shell check · 2 | 11.204 | 10.337 | 7.178 | 2.722 | 12.630 |

The API now waits for an individual process to signal exit before reaping it when a process descriptor is available. It avoids draining idle log pipes and waits for the startup pipe to close before reading the result. A job still creates fresh namespaces and a private writable layer. There is no reuse of a previous container.

## Throughput on Alpine

Each row combines nine measured blocks per engine. Higher rates are better.

| Workload · clients | Bolt jobs/s | Kiri Lite jobs/s | Docker jobs/s |
| --- | ---: | ---: | ---: |
| No-op · 1 | 1,350.0 | 551.3 | 23.4 |
| No-op · 2 | 1,496.2 | 674.5 | 47.3 |
| No-op · 4 | 1,640.3 | 756.8 | 59.6 |
| No-op · 8 | 2,389.3 | 793.3 | 77.0 |
| Shell check · 1 | 1,226.2 | 589.5 | 25.1 |
| Shell check · 2 | 1,461.9 | 522.5 | 40.4 |
| Shell check · 4 | 2,042.0 | 769.7 | 71.2 |
| Shell check · 8 | 2,057.3 | 711.6 | 78.7 |

## What changed with the engine alone

We also ran dev.5 and dev.6 side by side in a separate fresh VM on each kernel. The two servers shared the cached image. Each row used six alternating blocks of 125 jobs per version, with five warmups per client per block. These 24,000 jobs are separate from the three-engine rankings. See the raw samples for [Alpine](paired-alpine.json) and [LinuxKit](paired-linuxkit.json).

On LinuxKit, dev.6 lowered p99 for all five workloads where Kiri had led in the earlier report. On Alpine, dev.6 lowered p99 in five of eight rows. Both kernels saw slightly higher p99 at eight clients. The large difference between the guest kernels was also present in dev.5. The API change alone does not explain the Alpine result.

| API p99 in ms · clients | Alpine dev.5 | Alpine dev.6 | LinuxKit dev.5 | LinuxKit dev.6 |
| --- | ---: | ---: | ---: | ---: |
| No-op · 1 | 0.982 | 0.967 | 7.612 | 6.627 |
| No-op · 2 | 1.489 | 1.476 | 11.278 | 10.969 |
| No-op · 4 | 2.517 | 2.844 | 20.652 | 17.370 |
| No-op · 8 | 5.211 | 5.295 | 18.399 | 18.819 |
| Shell check · 1 | 1.111 | 1.035 | 6.673 | 6.528 |
| Shell check · 2 | 2.102 | 1.457 | 12.010 | 11.259 |
| Shell check · 4 | 3.209 | 3.023 | 15.230 | 14.773 |
| Shell check · 8 | 5.259 | 5.325 | 18.038 | 18.180 |

## Measurement details

The guest ran on Apple Virtualization with four virtual CPUs, 2 GiB RAM, tmpfs storage and no external network. The same packaged [Bolt executable](alpine-1/bolt.sha256) from [e365f08](https://github.com/maqalaqil/bolt/commit/e365f08e628df1021e9cea0a3d7f1d3dde98af2e) ran in every trial. The Python 3.12.16 clients and Bolt ran as an unprivileged guest account. Docker 29.10.2 and Kiri Lite 0.3.3 ran as guest root. Docker used classic overlay2 with its bridge, firewall management, forwarding, masquerading and userland proxy disabled.

- **Alpine** used the stock 6.12.115-0-virt kernel and initramfs from the [Mac app build](../../macos/package.sh). This measures Linux engine calls inside an already running VM. The desktop editor boots a fresh, smaller VM for each script.
- **LinuxKit** used the same 6.12.76-linuxkit kernel as the [previous trial](../0.3-dev.5/). We used the default kernel scheduling and RCU settings for both configurations. Differences between builds and runs can reflect changes in kernel behavior, host load and scheduling.
- Every engine used the same cached Alpine 3.22.8 layer and disabled networking. Each job ran either `/bin/true` or a shell command that checked for a clean filesystem, wrote a unique token and read it back. API timing covered create, start, wait and remove. CLI timing included process startup and output capture with `--rm` requested. Docker CLI drove both peers.
- Each trial measured 100 serial jobs per engine, interface and workload after five warmups. Each API client count used three blocks of 100 jobs per engine with five warmups per client per block. First position rotated in the API tests. CLI order was shuffled.
- We ran LinuxKit once as a direct comparison with the previous report. After seeing the two-client stall in the first Alpine trial, we scheduled two further full Alpine trials. The combined distribution includes every sample from all three trials. Each serial row has 300 samples per engine, and each fixed-client row has 900. Rates divide total jobs by total measured time. Individual p99 values use nearest rank. No results were discarded.
- These measurements exclude image pulls, builds, VM startup, application readiness, durable storage and network I/O. They do not measure isolation strength, feature compatibility or long-running services.

## Reproduce and verify

Use the [native benchmark guide](../../docs/benchmarking.md) to run the suite on a dedicated Linux VM. Repeat on fresh guests with the same configuration to assess variability.

```bash
RUNS=100 WARMUPS=5 REPEATS=3 LEVELS=1,2,4,8 bash bench/native.sh
```

Raw samples and executable digests are in [Alpine 1](alpine-1/), [Alpine 2](alpine-2/), [Alpine 3](alpine-3/) and [LinuxKit](linuxkit/). To verify the strict comparisons and rebuild the combined report, run from the repository root.

```bash
dir=results/0.3-dev.6
python3 bench/check_lead.py "$dir"/alpine-{1,2,3} --peer kiri
python3 bench/check_lead.py "$dir"/alpine-{1,2,3} --peer docker
python3 bench/native_report.py "$dir"/alpine-1 --combine "$dir"/alpine-{2,3} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' \
  --output "$dir"/Bolt-benchmarks.html
```

The [strict checker](../../bench/check_lead.py) prints every loss and tie. Run it on each directory separately to check each trial. On LinuxKit it returns status 1 against Kiri Lite and lists the seven slower p99 results.
