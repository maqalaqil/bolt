# Bolt 0.3.0-dev.13 on default LinuxKit

Bolt led **44 of 44 short-job comparisons against Kiri Lite** and **44 of 44 against Docker**. All three fresh guests produced the same scores, as did the pooled results and each two-guest subset. Each comparison uses lower latency or higher throughput as the winning direction. Ties count as no lead.

[Open the charts locally](index.html) · [Short jobs](stock/) · [Sustained runs vs Kiri](stress/) · [Single sustained run vs Docker](docker-stress/) · [Engine source](https://github.com/maqalaqil/bolt/commit/a731ffee09424828ae294e42c32b36b7d173daf0)

## Short jobs

Three ARM64 LinuxKit guests ran 25,200 timed jobs using Bolt, Kiri Lite 0.3.3 and Docker Engine 29.10.2. Each guest contributed 38 API and 6 CLI comparisons per peer. The commands were a no-op and a shell script that checks isolation, writes a unique token and verifies its contents.

| Eight simultaneous API clients | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| No-op p99 | 9.15 ms | 24.02 ms | 116.01 ms |
| No-op throughput | 1,731.2 jobs/s | 639.5 jobs/s | 91.1 jobs/s |
| Shell p99 | 10.10 ms | 30.10 ms | 146.99 ms |
| Shell throughput | 1,596.0 jobs/s | 571.2 jobs/s | 86.4 jobs/s |

The [full table](stock/#pooled-latency-and-throughput) includes one, two and four clients and serial timings. See the [guest settings](stock/setup.json) for trial IDs and the [trial folders](stock/) for raw observations.

## What changed under sustained load?

Each engine ran 1,200 consecutive jobs per block. Eight cases cover the two commands with one, two, four or eight clients. The table counts cases in which Bolt led that peer. The Docker run used a separate fresh guest and has no repeatability estimate.

| Sustained API load | Jobs/s | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: | ---: |
| vs Kiri Lite · three guests | 8/8 | 8/8 | 8/8 | 8/8 | 6/8 |
| vs Docker · one guest | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |

In the Kiri series, all three dev.13 guests and each two-guest subset led on throughput, median, p95 and p99 in all eight cases. The **slowest individual job** tells a different story. The pooled maximum was higher for Bolt in two no-op cases.

| Clients | Bolt maximum | Kiri maximum |
| ---: | ---: | ---: |
| 1 | 22.44 ms | 8.99 ms |
| 4 | 31.46 ms | 19.40 ms |

We ran dev.12 as a control in three more fresh guests, alternating the build order across pairs. Compared with those controls, dev.13 increased pooled throughput by **2.9% to 17.4%** and reduced pooled p99 by **4.9% to 55.5%** across the eight cases. The API now lets a prepared worker proceed while a predecessor is still starting. A cleanup helper keeps the last mount reference until the sender has closed its copy. Both changes were measured together. The [paired data](stress/details.md) includes individual regressions and each guest’s own Kiri timings.

## Scope and reproduction

These are **159,600 timed jobs on one Apple M4 Max**, including 115,200 in six sustained Kiri guests and 19,200 in the separate Docker guest. All ten guests had four virtual CPUs, 2 GiB of memory, tmpfs, the same cached Alpine layer and the default LinuxKit 6.12.76 network namespace settings. The counts include both engines in each sustained block pair and all three engines in the short trials.

The API clock spans create, start, wait and removal acknowledgement. Deferred resource cleanup can continue after acknowledgement and overlap later jobs. Timings exclude desktop startup, VM boot, network access and image downloads. The engines differ in features and isolation policy. Test your own workload on its intended hardware before using these numbers for capacity planning.

Use the [benchmark guide](../../docs/benchmarking.md) to repeat the measurements. To recalculate results offline, run the following commands from the source checkout with Python 3.9 or later and Bash.

```bash
d=results/0.3-dev.13
python3 -B "$d/verify.py"
for peer in kiri docker; do
  python3 bench/check_lead.py "$d"/stock/trial-{1,2,3} --peer "$peer" --repeatability
done
python3 bench/check_sustained.py --peer kiri "$d"/stress/pair-*/dev13
python3 bench/check_sustained.py --peer docker "$d"/docker-stress
```

The [verification script](verify.py) checks all three file manifests and compares the published scores with raw timings. Add `--strict` to either sustained check to make every tie or loss fail the command. The Kiri check then exits 1 because it includes maximum latency. Older results remain in the [dev.12](../0.3-dev.12/) and [dev.11](../0.3-dev.11/) directories.
