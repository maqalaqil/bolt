# Benchmark results

Open the [dev.21 comparison](0.3-dev.21/) for 140,400 Linux ARM64 jobs against Kiri Lite and Docker. It includes [charts](0.3-dev.21/index.html), [host load samples](0.3-dev.21/host-load.csv), raw timings, a [verifier](0.3-dev.21/verify.py) and an [independent checker](0.3-dev.21/independent.py). The [previous dev.17 series](0.3-dev.17/) used the same workload and guest settings.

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
