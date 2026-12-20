# Benchmark results

## Source build c9d92a9

Bolt source build c9d92a9 on Linux ARM64 led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2. Bolt led the same **84/84** metrics against Kiri Lite and **84/84** against Docker in all six rounds.

[Review the six rounds, two baselines and raw timings](./c9d92a9/)

## Source build e5494e1

The first change combined directory sync requests with mount cleanup. It led 502/504 comparisons against Kiri Lite and 504/504 against Docker. Kiri Lite had lower maximum latency in two cases in repeat round 2, the one-client no-op and two-client shell job. The later build also limits how many CPUs wake up together during mount cleanup. An earlier dispatch started late. It ran three additional rounds on nine more VMs. Bolt led 250/252 comparisons against Kiri Lite and 252/252 against Docker in those rounds. [All measurements](./e5494e1/)

## Release dev.27

The published dev.27 Linux ARM64 binary led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2. Bolt led the same **83/84** metrics against Kiri Lite and **84/84** against Docker in all six rounds.

[Per-round scores, raw samples and verification](./0.3-dev.27/)

## Source build 04fa30f

[Bolt source build 04fa30f](https://github.com/maqalaqil/bolt/commit/04fa30f7c61eb5d5666e6ccf393233a823bb64ac) led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **5/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **83/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

[Per-round scores and verification](./04fa30f/). The dev.25 downloads predate these source changes. See also the [earlier experiment with delayed directory syncs](./bda5598/).

## Source build bca5fa4

[Bolt source build bca5fa4](https://github.com/maqalaqil/bolt/commit/bca5fa43fb0b0d7e7ca9563f2f80b9c47bd31b10) led **83/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **4/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **83/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

[All 14 previous losses, per-round scores and verification](./bca5fa4/). These changes are in the source build. The downloadable dev.25 packages still use the earlier cleanup policy.

[Excluded worker pool experiment f0c14f8](./f0c14f8/) preserves the raw observations and the failed idle descriptor check.

## Source build 9afd6ac

[Bolt source build 9afd6ac](https://github.com/maqalaqil/bolt/commit/9afd6ac019c6b9956f7d8466019362cc2539a11a) led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **4/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **83/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

[All 14 previous losses, per-round scores and verification](./9afd6ac/). These changes are in the source build. The downloadable dev.25 packages still use the earlier cleanup policy.

## Source build 566c137

[Bolt source build 566c137](https://github.com/maqalaqil/bolt/commit/566c1375b45b989faeafb9511ba14eb1125cf975) led **83/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **4/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **82/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

[All 14 previous losses, per-round scores and verification](./566c137/). These changes are in the source build. The downloadable dev.25 packages still use the earlier cleanup policy.

[Earlier tuning run 183f395](./183f395/) led 79/84 fixed comparisons against Kiri Lite and 84/84 against Docker. Its measurements stay separate.

## Published dev.25

The [dev.25 Linux ARM64 release](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.25) led **70/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Across all six rounds, Bolt led on the same **67/84 metrics against Kiri Lite** and **84/84 against Docker**.

[See the six rounds and verification steps](0.3-dev.25/). Counting each round separately, Bolt led 433/504 comparisons against Kiri Lite and 504/504 against Docker. Several metrics use the same jobs.

## Published dev.22

The [dev.22 Linux ARM64 release](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.22) led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led on maximum latency for sustained single-client no-ops in **6/6 rounds**. It led all 84 comparisons in **6/6** rounds against Kiri Lite and **6/6** against Docker.

[All dev.22 results and verification steps](./0.3-dev.22/) cover 280,800 competitive jobs across 18 VMs and 43,200 separate diagnostic jobs on three more VMs. The report includes both release hashes, the CPU idle records and a direct comparison with dev.21.

## Source builds

[Source build 5409a6d](./5409a6d/) includes 280,800 competitive measurements on 18 fresh ARM64 VMs and 64,800 separate phase measurements on six VMs. Bolt led all 84 comparisons against each engine in **all six rounds**, including maximum latency for sustained single-client no-ops.

## Published dev.21

| Bolt dev.21 series | Timed jobs | What to compare |
| --- | ---: | --- |
| [Ubuntu ARM64, fixed image](0.3-dev.21-idle/) | 140,400 | Pooled scores, individual rounds and leave-one-out checks |
| [Ubuntu ARM64, two kernels](0.3-dev.21-idle/first/) | 140,400 | Individual trials from the initial hosted run |
| [LinuxKit on a busy Mac](0.3-dev.21/) | 140,400 | Earlier dev.21 results, [host load readings](0.3-dev.21/host-load.csv) and [offline charts](0.3-dev.21/index.html) |

Each series used the same published Linux ARM64 binary. The [benchmark guide](../docs/benchmarking.md) explains the workloads, idle checks and offline verification. Compare the [older dev.17 series](0.3-dev.17/) with LinuxKit only.

## Historical results for 0.1.0

See [the 0.2.0-dev trial](0.2-dev/) for the newer run and prewarmed job timings.

Open [Bolt-benchmarks.html](Bolt-benchmarks.html) locally for the complete comparison and expandable sample tables. The HTML contains no remote resources. The raw files preserve the measured order and full precision.

| File | Measurement |
| --- | --- |
| [api.json](api.json) | API create, start, wait and remove for /bin/true |
| [api-shell.json](api-shell.json) | The same API with an Alpine shell writing, reading and verifying a token |
| [cli.json](cli.json) | End-to-end CLI runs, including client startup, returned output and --rm |
| [native.json](native.json) | Separate, rootless, Bolt-only CLI measurements outside the emulated guest |
| [console.txt](console.txt) | Cleaned guest boot and comparison log with version and digest checks |

### Medians in milliseconds

| Workload | Bolt 0.1.0 | Kiri Lite 0.3.3 | Docker Engine 29.10.2 |
| --- | ---: | ---: | ---: |
| API · /bin/true | 43.45 | 106.58 | 1,722.10 |
| API · shell | 44.18 | 99.69 | 1,621.25 |
| CLI · /bin/true | 38.77 | 520.34 | 2,420.56 |
| CLI · shell | 43.29 | 528.32 | 2,561.47 |

The separate native Bolt-only CLI run took 3.01 ms for /bin/true and 3.19 ms for the shell job at the median across 200 samples each. The VM results use 20 measured samples per cell. All jobs completed successfully.

### Configuration

The VM reproduction uses QEMU 10.0.13 with software translation, two virtual CPUs, 2,304 MiB of RAM, a memory-backed root and an offline Debian Linux 6.12.117 kernel. Each engine loaded the same prebuilt, one-layer Alpine 3.22.8 filesystem. Each workload ran sequentially with no external network. The direct API test uses the same HTTP client code and v1.44 lifecycle requests for all three engines. It checks the exact layer digest. An API sample accepts a job only if wait reports exit code zero and deletion succeeds. Output capture is part of the CLI test. Each shell instance checks that its file is absent, writes a per-round token and checks the value it reads back.

The timings measure elapsed time until the client receives the final result. Internal cleanup may continue after the client returns. The three implementations provide different capabilities and resource controls, so these figures cannot establish equivalence of security or features. Docker and Kiri use a shared Docker CLI binary with separate daemon sockets. Bolt runs a job directly in CLI mode and uses its small single-client service in API mode. That distinction matters under emulation. Compare API rows for less client overhead.

The outer x86-64 Linux 6.18.64 host restricted AF_UNIX sockets. The native run used Bolt only, with the same static executable and layer. Never divide numbers from different machines or execution modes to derive a speedup. The guest timestamps and native timestamps use UTC.

Run `python3 bench/report.py` from the project root to recheck the bundled samples, compare their medians and nearest-rank p95 values to the stored summaries, verify the historical binary digest in the guest log, and regenerate the report. The script validates this specific trial. Use [the benchmark instructions](../README.md#repeat-the-benchmarks) to collect new samples.
