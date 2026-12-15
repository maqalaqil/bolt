# Bolt on the original LinuxKit kernel

**Bolt led all 44 comparisons against Kiri Lite and all 44 against Docker across three combined trials with one guest boot option.** The same kernel with default settings scored 38/44 against Kiri and 44/44 against Docker. All six default losses were at p99.

[Combined tuned report](Bolt-benchmarks.html) · [Default report](stock/Bolt-benchmarks.html) · [Previous LinuxKit and Alpine results](../0.3-dev.6/)

## What changed

We used the same 6.12.76-linuxkit kernel binary throughout. The tuned guest adds one [boot option](../../docs/benchmarking.md#offline-linuxkit-guests), `fb_tunnels=initns`. This keeps automatic fallback tunnel interfaces in the initial network namespace. The same policy applied to Bolt, Kiri Lite and Docker. The kernel, CPU allocation, storage, image, executables and benchmark settings stayed fixed across the four runs.

An unprivileged probe in a fresh network namespace saw [loopback and nine tunnel devices by default](stock/guest.json). It saw [only loopback with the option enabled](offline-1/guest.json). Bolt still creates a separate network namespace and a fresh writable layer for each job. Mac build 3007 passes the option to its disposable guest. Existing Linux hosts, Lima VMs and Docker Desktop keep their own settings. Workloads that need the automatic tunnel devices should keep the default.

## All four trials

Each trial started in a fresh VM. We scheduled three tuned trials and a default control, in the order shown. The last row combines every sample from the three tuned trials. It adds no extra jobs. Of 33,600 measured jobs across all three engines, 25,200 ran with the boot option and 8,400 with defaults.

| Guest | Start on Dec 15, 2026 UTC | Timed jobs | Bolt wins vs Kiri Lite | Bolt wins vs Docker |
| --- | --- | ---: | ---: | ---: |
| [Tuned 1](offline-1/Bolt-benchmarks.html) | 10:10:42 | 8,400 | 43/44 | 44/44 |
| [Default](stock/Bolt-benchmarks.html) | 10:12:43 | 8,400 | 38/44 | 44/44 |
| [Tuned 2](offline-2/Bolt-benchmarks.html) | 10:14:24 | 8,400 | 44/44 | 44/44 |
| [Tuned 3](offline-3/Bolt-benchmarks.html) | 10:16:01 | 8,400 | 44/44 | 44/44 |
| [Tuned combined](Bolt-benchmarks.html) | All three trials | 25,200 | 44/44 | 44/44 |

The first tuned trial had one loss. With four clients running the shell check, Bolt recorded a p99 of 14.963 ms against Kiri’s 9.069 ms. Both subsequent trials led all 44 comparisons. Across all three trials this remained the closest p99 result, at 6.189 ms for Bolt and 8.594 ms for Kiri, a 28% reduction. Bolt’s pooled p99 was lower than Kiri’s in all 12 rows.

A win requires strictly lower latency or higher throughput using unrounded values. The 44 comparisons count median, p95 and p99 for four serial API and CLI rows and eight API rows at fixed client counts, plus throughput for those eight API rows. Each tuned serial row pools 300 jobs per engine. Each tuned fixed-client row pools 900. Percentiles use nearest rank, and throughput divides all jobs by the sum of measured block durations. The default control has fewer samples and serves as a reference. Host load and scheduling can still move p99 between trials.

## API p99 by client count

All values are milliseconds. Lower is better. The first column of timings shows [the prior 37/44 run](../0.3-dev.6/linuxkit/) for context. Compare each pair of engines within the same configuration.

| Workload · clients | Prior Bolt | Default Bolt | Default Kiri | Tuned Bolt | Tuned Kiri |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op · 1 | 5.915 | 1.887 | 5.371 | 1.689 | 2.598 |
| No-op · 2 | 9.513 | 7.818 | 6.833 | 2.890 | 9.528 |
| No-op · 4 | 12.393 | 12.429 | 11.748 | 8.464 | 15.905 |
| No-op · 8 | 16.672 | 16.795 | 14.764 | 6.751 | 14.972 |
| Shell check · 1 | 5.378 | 6.007 | 5.367 | 1.823 | 3.178 |
| Shell check · 2 | 10.337 | 11.032 | 6.955 | 3.724 | 9.040 |
| Shell check · 4 | 18.059 | 13.878 | 9.978 | 6.189 | 8.594 |
| Shell check · 8 | 19.090 | 16.352 | 16.457 | 7.411 | 14.562 |

## API throughput with the option enabled

Each rate includes nine measured blocks per engine. Higher is better.

| Workload · clients | Bolt jobs/s | Kiri Lite jobs/s | Docker jobs/s |
| --- | ---: | ---: | ---: |
| No-op · 1 | 1,316.9 | 580.6 | 19.5 |
| No-op · 2 | 1,524.1 | 629.2 | 35.3 |
| No-op · 4 | 1,930.9 | 733.7 | 67.4 |
| No-op · 8 | 2,329.9 | 777.9 | 87.7 |
| Shell check · 1 | 1,176.2 | 522.3 | 19.1 |
| Shell check · 2 | 1,504.3 | 638.7 | 38.1 |
| Shell check · 4 | 1,855.4 | 785.6 | 72.1 |
| Shell check · 8 | 2,227.4 | 775.4 | 89.3 |

## Measurement conditions

- Apple Virtualization on ARM64, four virtual CPUs, 2 GiB RAM, tmpfs storage and no external network. The SHA-256 of the LinuxKit kernel was `b173cdaca283c3534b0cba66be0f950e3ce2ccda2ca6e8e1db1b7b440461aed8`. We used the kernel’s default scheduler and RCU settings.
- The [packaged Bolt 0.3.0-dev.6 executable](offline-1/bolt.sha256) from [e365f08](https://github.com/maqalaqil/bolt/commit/e365f08e628df1021e9cea0a3d7f1d3dde98af2e) and Python 3.12.16 clients ran as an unprivileged guest user. Kiri Lite 0.3.3 and Docker 29.10.2 ran as guest root. Docker used classic overlay2 with bridge, firewall management, forwarding, masquerading and the userland proxy disabled.
- All engines used the same cached Alpine 3.22.8 layer with networking disabled. Each fresh job ran `/bin/true` or checked for a clean filesystem, wrote a unique token and verified it by reading it back. API timing covers create, start, wait and remove. CLI timing includes process startup and output capture with `--rm` requested. Both peers used the Docker CLI.
- Each serial trial measured 100 jobs per engine, workload and interface after five warmups. For each client count and workload, each engine ran three blocks of 100 measured jobs with five warmups per client per block. API order rotated and CLI order was shuffled.
- Measurements start inside a running guest. They exclude VM startup, the Mac interface, image pulls, builds, service readiness, durable storage and network traffic. They do not compare feature coverage or isolation strength.

## Verify the measurements

The raw samples and guest observations are in [tuned 1](offline-1/), [default](stock/), [tuned 2](offline-2/) and [tuned 3](offline-3/). Download the HTML files to open the interactive reports offline. Run the following from the repository root using Bash.

```bash
dir=results/0.3-dev.6-linuxkit
python3 bench/check_lead.py "$dir"/offline-{1,2,3} --peer kiri
python3 bench/check_lead.py "$dir"/offline-{1,2,3} --peer docker
python3 bench/native_report.py "$dir"/offline-1 --combine "$dir"/offline-{2,3} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' \
  --output "$dir"/Bolt-benchmarks.html
```

To check a single run, pass only its directory to [the checker](../../bench/check_lead.py). It prints every tie and loss, returning status 1 when any comparison falls short. Combining default and tuned results returns status 2. To repeat the experiment in your own dedicated guests, follow the [benchmark guide](../../docs/benchmarking.md) and run `RUNS=100 WARMUPS=5 REPEATS=3 LEVELS=1,2,4,8 bash bench/native.sh` in each one.
