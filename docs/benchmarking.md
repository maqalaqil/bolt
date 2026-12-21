# Measuring concurrent API performance

The native benchmark compares complete container lifecycles on a single Linux host. It records throughput, median, p95 and p99 latency for both a no-op and a shell job that checks that the target file is absent, writes a unique token, reads it back and verifies the value.

For a source build, the idle benchmark workflow’s separate `phases` run alternates the selected build with a checksum-verified ARM64 release on each host. The default reference is dev.27. Select dev.25 to reproduce the earlier baseline. This diagnostic times individual API requests. It does not affect the Kiri or Docker scores. Release comparisons below retain their original baselines.

## Source build c9d92a9

Releases from dev.28 through dev.30 include these optimizations. The timings below come from source commit `c9d92a9` before packaging. The [dev.30 Mac lab checks](../results/0.3-dev.30/) measure application readiness and cleanup separately. The [published dev.27 binary](#release-dev27) has separate results.

Bolt source build c9d92a9 on Linux ARM64 led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2. Bolt led the same **84/84** metrics against Kiri Lite and **84/84** against Docker in all six rounds.

Counting rounds separately, Bolt led **504/504** against Kiri Lite and **504/504** against Docker. Bolt led every metric in **6/6** rounds against Kiri Lite and **6/6** against Docker. Several metrics use the same jobs.

| Sample | vs. Kiri Lite | vs. Docker |
| --- | ---: | ---: |
| Fixed pool | 84/84 | 84/84 |
| Fixed 1 | 84/84 | 84/84 |
| Fixed 2 | 84/84 | 84/84 |
| Fixed 3 | 84/84 | 84/84 |
| Repeat 1 | 84/84 | 84/84 |
| Repeat 2 | 84/84 | 84/84 |
| Repeat 3 | 84/84 | 84/84 |

With one client, Bolt led on sustained shell p99 in **6/6 rounds**. Pooled p99 was **3.606 ms for Bolt** and **7.753 ms for Kiri Lite**. The six rounds ran on 18 fresh Ubuntu ARM64 VMs with 280,800 timed container jobs. Six more VMs compared Bolt builds. All 30 accepted 30-second windows measured at least 99.48% guest CPU idle before testing. Load can change during a run.

### Single-client latency

| Round | Bolt shell p99 | Kiri shell p99 | Bolt no-op max | Kiri no-op max |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 3.375 | 6.794 | 4.195 | 14.946 |
| Fixed 2 | 3.670 | 7.540 | 4.922 | 18.874 |
| Fixed 3 | 3.757 | 8.731 | 4.568 | 21.108 |
| Repeat 1 | 4.046 | 13.850 | 5.179 | 419.762 |
| Repeat 2 | 3.015 | 5.434 | 3.526 | 17.342 |
| Repeat 3 | 2.951 | 5.320 | 4.024 | 14.013 |

All times are in milliseconds. The maximum is the slowest single job in a 1,200-job block. Among the 13 slowest shell jobs per block, as many as 13 fell in the same position in a 64-job cycle on dev.27. For c9d92a9 the largest count was 3. The builds ran on different machines.

### Longer uninterrupted jobs

Against dev.27, the source build had lower p99 in **6/6 pairs**. Across 38,400 timed jobs per build, p99 was **5.476 ms for dev.27** and **4.627 ms for c9d92a9**. At p99.9 the times were 17.656 ms and 26.267 ms, respectively. Jobs over 10 ms went from 114 to 176.

Against dev.25, the source build had lower p99 in **4/6 pairs**. Across 38,400 timed jobs per build, p99 was **4.788 ms for dev.25** and **4.159 ms for c9d92a9**. At p99.9 the times were 33.030 ms and 27.676 ms, respectively. Jobs over 10 ms went from 173 to 188. Each reference used three different VMs. Compare within each matched test. The two diagnostics are separate from the Docker and Kiri scores.

[Raw results and verification](../results/c9d92a9/) · [All ties and losses](../results/c9d92a9/README.md#all-individual-ties-and-losses) · [Published dev.27 results](../results/0.3-dev.27/)

## Source build e5494e1

The first change combined directory sync requests with mount cleanup. It led 502/504 comparisons against Kiri Lite and 504/504 against Docker. Kiri Lite had lower maximum latency in two cases in repeat round 2, the one-client no-op and two-client shell job. The later build also limits how many CPUs wake up together during mount cleanup.

An earlier dispatch started late. It ran three additional rounds on nine more VMs. Bolt led 250/252 comparisons against Kiri Lite and 252/252 against Docker in those rounds. [First build and additional rounds](../results/e5494e1/#delayed-additional-check)

## Cleanup after dev.27

The source build combines directory sync hints with mount cleanup. After 128 discarded layers it requests a sync only if no prior sync or mount drain holds the writeback lock. A drain resets the counter when it acquires the lock. The closing threads request Linux batch scheduling so foreground jobs can run first. When the kernel allows at least four CPUs, the helper asks to keep its mount closers on one of them. This limits the number of CPUs that wake together after a journal commit. A refused scheduling hint leaves the original CPU set in place. The API, running containers and file deletion threads keep their original CPU access. These changes apply to discarded layers. Retained layers and the record writer keep their existing persistence rules.

## Release dev.27

The published dev.27 Linux ARM64 binary led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2. Bolt led the same **83/84** metrics against Kiri Lite and **84/84** against Docker in all six rounds.

Counting rounds separately, Bolt led **503/504** against Kiri Lite and **504/504** against Docker. Bolt led every metric in **5/6** rounds against Kiri Lite and **6/6** against Docker. Several metrics use the same jobs.

| Sample | vs. Kiri Lite | vs. Docker |
| --- | ---: | ---: |
| Fixed pool | 84/84 | 84/84 |
| Fixed 1 | 83/84 | 84/84 |
| Fixed 2 | 84/84 | 84/84 |
| Fixed 3 | 84/84 | 84/84 |
| Repeat 1 | 84/84 | 84/84 |
| Repeat 2 | 84/84 | 84/84 |
| Repeat 3 | 84/84 | 84/84 |

The first three rounds used a fixed Ubuntu ARM64 image. The next three used fresh VMs without an image pin. We kept all 280,800 timed competitive jobs. The 21 VMs, including three separate diagnostic hosts, recorded 98.74% to 99.78% CPU idle across the 24 accepted 30-second checks. A quiet guest before a run cannot guarantee a quiet physical host throughout it.

Single-client shell p99 under sustained load was 6.035 ms for Bolt versus 5.273 ms for Kiri Lite in fixed round 1. Bolt led that metric in the other five rounds. Pooling the three fixed rounds gives 4.101 ms for Bolt and 11.874 ms for Kiri Lite.

| Round | Bolt shell p99 | Kiri shell p99 | Bolt no-op max | Kiri no-op max |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 6.035 | 5.273 | 4.690 | 15.127 |
| Fixed 2 | 2.901 | 5.520 | 3.711 | 12.134 |
| Fixed 3 | 5.493 | 15.458 | 48.443 | 52.581 |
| Repeat 1 | 2.889 | 5.629 | 4.057 | 17.784 |
| Repeat 2 | 6.656 | 8.693 | 7.599 | 11.785 |
| Repeat 3 | 2.466 | 8.619 | 6.036 | 17.140 |

The table shows sustained single-client timings in milliseconds against Kiri Lite. For a separate 6,400-job test, we reversed the order of the two releases on each of three hosts. Across 38,400 timed jobs per build, p99 was **4.715 ms on dev.25** and **4.795 ms on dev.27**. Dev.27 had lower p99 in **3/6 pairs**. This separate diagnostic compares Bolt releases only. Jobs over 10 ms fell from 176 to 151.

[All samples and verification](../results/0.3-dev.27/) · [Individual ties and losses](../results/0.3-dev.27/README.md#all-individual-ties-and-losses) · [Reproduce on fresh runners](#repeat-on-fresh-arm64-runners)

## Source build 04fa30f

[Bolt source build 04fa30f](https://github.com/maqalaqil/bolt/commit/04fa30f7c61eb5d5666e6ccf393233a823bb64ac) led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **5/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **83/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

The dev.25 downloads predate these source changes. Of the 14 metrics that favored Kiri Lite in the [dev.25 pool](../results/0.3-dev.25/), Bolt now led **14/14** in the fixed pool and **13/14** in every round. Bolt kept its lead on the remaining 70 metrics in the fixed pool. Counting rounds separately, Bolt led 503/504 against Kiri Lite and 504/504 against Docker. Several metrics share observations.

Bolt requests a directory sync every 64 discarded mounts, half the removal queue capacity. During sustained traffic, groups shrink from 1,536 to 512 mounts. Up to 256 threads close mounts during forced drains. Quiet drains and shutdown use up to 128. Kept containers retain their writable layers.

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **26.154 ms** for Bolt and **55.505 ms** for Kiri Lite. The p99 was 3.012 ms and 8.782 ms respectively.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 84/84 | 84/84 | 2.800 | 22.232 |
| Fixed 2 | 83/84 | 84/84 | 13.260 | 20.608 |
| Fixed 3 | 84/84 | 84/84 | 26.154 | 55.505 |
| Repeat 1 | 84/84 | 84/84 | 3.243 | 14.462 |
| Repeat 2 | 84/84 | 84/84 | 4.054 | 19.545 |
| Repeat 3 | 84/84 | 84/84 | 17.088 | 17.356 |

The single-client no-op maximum favored Bolt in all six rounds. In fixed round 2, the single-client shell p99 favored Kiri Lite by 0.499 ms. The [sample positions](../results/04fa30f/README.md#single-client-shell-p99) line up with the 64-removal sync interval.

In a separate diagnostic on three additional VMs, 98 jobs took more than 10 ms with dev.25 and 0 with the source build, out of 21,600 jobs per build. Median end-to-end time was 1.846 ms for dev.25 and 1.817 ms for the source build. The p99 was **5.175 ms and 3.590 ms**, respectively. The maximum was 120.802 ms and 6.031 ms. The diagnostic runs are separate from the 280,800 timed competitive jobs. All 21 VMs passed a 30-second CPU idle check of at least 95%.

The 6,400-job test ran twice per build on each of three hosts. Across 38,400 timed jobs per build, p99 was **5.704 ms on dev.25** and **6.004 ms on 04fa30f**. The source build had lower p99 in **1/6 pairs**. Jobs over 10 ms fell from 179 to 127.

Across six 6,400-job runs per build on the Mac-hosted Linux VM, pooled p99 was **3.863 ms** for 04fa30f, **3.989 ms** for bca5fa4 and **3.335 ms** for dev.25. The guest was above 99.9% idle, while the Mac host was 79.31%–80.14% idle. These local measurements compare Bolt builds only.

[Check all 14 previously lost metrics, every round and the raw data](../results/04fa30f/). The [delayed sync experiment](../results/bda5598/) introduced new shell latency spikes. It failed one descriptor check and is excluded. The [more frequent early syncs](../results/d1d0c5f/) and [longer initial intervals](../results/0319958/) have separate six-round reports.

```sh
python3 -B results/04fa30f/verify.py
python3 -B results/0.3-dev.21/independent.py results/04fa30f/fixed
```

## Source build bca5fa4

[Bolt source build bca5fa4](https://github.com/maqalaqil/bolt/commit/bca5fa43fb0b0d7e7ca9563f2f80b9c47bd31b10) led **83/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **4/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **83/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

These changes are in the source build. The downloadable dev.25 packages still use the earlier cleanup policy. Of the 14 metrics that favored Kiri Lite in the [dev.25 pool](../results/0.3-dev.25/), Bolt now led **13/14** in the fixed pool and **13/14** in every round. Bolt also kept its lead on the 70 other metrics in the fixed pool. Counting rounds separately, Bolt led 502/504 against Kiri Lite and 504/504 against Docker. Several metrics share observations.

When a burst fills the mount queue, subsequent groups shrink from 1,536 to 512 mounts until a quiet gap. The first drain and quiet drains use up to 128 closing threads. Only a subsequent forced drain can use up to 256. The worker reserve is limited to 12 single-use workers, with at most eight preparations in flight. Kept containers retain their writable layers.

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **47.763 ms** for Bolt and **26.216 ms** for Kiri Lite. The p99 was 3.184 ms and 9.683 ms respectively.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 83/84 | 84/84 | 47.763 | 26.216 |
| Fixed 2 | 83/84 | 84/84 | 27.996 | 17.314 |
| Fixed 3 | 84/84 | 84/84 | 3.653 | 18.151 |
| Repeat 1 | 84/84 | 84/84 | 7.085 | 11.639 |
| Repeat 2 | 84/84 | 84/84 | 10.595 | 17.306 |
| Repeat 3 | 84/84 | 84/84 | 7.624 | 20.967 |

On the same three VMs, 109 jobs took more than 10 ms with dev.25 and 0 with the source build, out of 21,600 jobs per build. Median end-to-end time was 1.648 ms for dev.25 and 1.601 ms for the source build. The p99 was **4.574 ms and 3.115 ms**, respectively. The maximum was 212.627 ms and 5.120 ms. The diagnostic runs are separate from the 280,800 timed competitive jobs. All 21 VMs passed a 30-second CPU idle check of at least 95%. The 6,400-job test ran twice per build on each of three hosts. Across 38,400 timed jobs per build, p99 was **5.204 ms on dev.25** and **4.853 ms on bca5fa4**. The source build had lower p99 in **6/6 hosted pairs**. On the local Mac’s Linux VM, it improved on 566c137 in both runs but remained slower at p99 than the published dev.25 binary. On the local ARM64 Linux VM, the two p99 values were 3.599 and 3.531 ms for bca5fa4, 6.104 and 6.429 ms for 566c137 and 3.098 and 3.013 ms for dev.25.

[Check all 14 previously lost metrics, every round and the raw data](../results/bca5fa4/).

```sh
python3 -B results/bca5fa4/verify.py
python3 -B results/0.3-dev.21/independent.py results/bca5fa4/fixed
```

### Why the maximum still varies

The earlier 9afd6ac build led every pooled comparison but lost two individual maximums. Its 1,200-job runs used the same initial cleanup policy as bca5fa4. A different maximum on a fresh host does not establish a consistent win. We also tested a larger worker pool. It failed one of 192 idle descriptor checks, so we [excluded that experiment](../results/f0c14f8/) and kept the 12-worker limit.

## Source build 9afd6ac

[Bolt source build 9afd6ac](https://github.com/maqalaqil/bolt/commit/9afd6ac019c6b9956f7d8466019362cc2539a11a) led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **4/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **83/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

These changes are in the source build. The downloadable dev.25 packages still use the earlier cleanup policy. Of the 14 metrics that favored Kiri Lite in the [dev.25 pool](../results/0.3-dev.25/), Bolt now led **14/14** in the fixed pool and **13/14** in every round. 0 previously winning metrics tied or fell behind in the new pool. Counting rounds separately, Bolt led 502/504 against Kiri Lite and 504/504 against Docker. Several metrics share observations.

When a burst fills the mount queue, subsequent groups shrink from 1,536 to 512 mounts until a quiet gap. Bolt also asks for smaller journal commits and keeps cgroup removal in the helper across brief gaps. Kept containers retain their writable layers.

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **10.988 ms** for Bolt and **67.607 ms** for Kiri Lite. The p99 was 3.097 ms and 9.964 ms respectively.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 84/84 | 84/84 | 10.160 | 67.607 |
| Fixed 2 | 84/84 | 84/84 | 8.769 | 13.208 |
| Fixed 3 | 83/84 | 84/84 | 10.988 | 10.043 |
| Repeat 1 | 84/84 | 84/84 | 10.618 | 16.811 |
| Repeat 2 | 83/84 | 84/84 | 32.668 | 23.495 |
| Repeat 3 | 84/84 | 84/84 | 10.989 | 13.093 |

On the same three VMs, 97 jobs took more than 10 ms with dev.25 and 0 with the source build, out of 21,600 jobs per build. Median end-to-end time was 1.681 ms for dev.25 and 1.667 ms for the source build. The p99 was **4.655 ms and 3.260 ms**, respectively. The maximum was 211.686 ms and 6.340 ms. The diagnostic runs are separate from the 280,800 timed competitive jobs. All 21 VMs passed a 30-second CPU idle check of at least 95%. The 6,400-job test ran twice per build on each of three hosts. Across 38,400 timed jobs per build, p99 was **4.985 ms on dev.25** and **5.022 ms on 9afd6ac**. The source build had lower p99 in **2/6 pairs**. On the local ARM64 Linux VM, the two p99 values were 4.032 and 3.980 ms for 9afd6ac, 6.500 and 6.002 ms for 566c137 and 3.352 and 3.061 ms for dev.25.

[Check all 14 previously lost metrics, every round and the raw data](../results/9afd6ac/).

```sh
python3 -B results/9afd6ac/verify.py
python3 -B results/0.3-dev.21/independent.py results/9afd6ac/fixed
```

## Source build 566c137

[Bolt source build 566c137](https://github.com/maqalaqil/bolt/commit/566c1375b45b989faeafb9511ba14eb1125cf975) led **83/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led every comparison in **4/6 rounds** against Kiri Lite and **6/6** against Docker. It led on the same **82/84 metrics against Kiri Lite** and **84/84 against Docker** in all six rounds.

These changes are in the source build. The downloadable dev.25 packages still use the earlier cleanup policy. Of the 14 metrics that favored Kiri Lite in the [dev.25 pool](../results/0.3-dev.25/), Bolt now led **13/14** in the fixed pool and **12/14** in every round. Bolt kept its lead on all 70 metrics it won in the dev.25 pool. Counting rounds separately, Bolt led 501/504 against Kiri Lite and 504/504 against Docker. Several metrics share observations.

Bolt waits for a quiet gap before closing detached mounts in groups. File deletion starts immediately. The helper also drains at a time or resource limit, so uninterrupted workloads can still stall. Single-use offline workers can stay ready across short pauses on loopback-only kernels. The writable layer for kept containers remains on disk.

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **81.643 ms** for Bolt and **28.300 ms** for Kiri Lite. The p99 was 2.970 ms and 10.078 ms respectively.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 84/84 | 84/84 | 3.340 | 20.260 |
| Fixed 2 | 84/84 | 84/84 | 27.789 | 28.300 |
| Fixed 3 | 82/84 | 84/84 | 81.643 | 13.369 |
| Repeat 1 | 84/84 | 84/84 | 4.755 | 22.490 |
| Repeat 2 | 83/84 | 84/84 | 28.446 | 16.781 |
| Repeat 3 | 84/84 | 84/84 | 11.217 | 39.608 |

On the same three VMs, 90 jobs took more than 10 ms with dev.25 and 0 with the source build, out of 21,600 jobs per build. Median end-to-end time was 1.827 ms for dev.25 and 1.835 ms for the source build. The p99 was **5.033 ms and 3.454 ms**, respectively. The maximum was 364.655 ms and 6.529 ms. The diagnostic runs are separate from the 280,800 timed competitive jobs. All 21 VMs passed a 30-second CPU idle check of at least 95%. A long continuous stream can cross multiple cleanup limits. These tests measure blocks of up to 1,200 jobs at a time. In a separate [longer local stress check](../results/566c137/README.md#longer-uninterrupted-jobs), the source build had higher p99 latency than dev.25 in both 6,400-job pairs.

[Check all 14 previously lost metrics, every round and the raw data](../results/566c137/).

```sh
python3 -B results/566c137/verify.py
python3 -B results/0.3-dev.21/independent.py results/566c137/fixed
```

## Published dev.25 results

The [dev.25 Linux ARM64 release](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.25) led **70/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Across all six rounds, Bolt led on the same **67/84 metrics against Kiri Lite** and **84/84 against Docker**.

The fixed-image series pooled 140,400 timed jobs on nine fresh Ubuntu ARM64 VMs. Eight used ARM part `0xd49` and the first sustained Docker VM used `0xd84`. The engines in each comparison shared a VM. Bolt led 40/40 sustained Docker comparisons on `0xd49` and 40/40 on `0xd84`. Three additional rounds measured 140,400 jobs on nine new VMs without pinning the image. We kept the second series separate. Counting each round separately, Bolt led 433/504 comparisons against Kiri Lite and 504/504 against Docker. Several metrics use the same jobs.

### Fixed-image wins by metric

| Metric | vs. Kiri Lite | vs. Docker |
| --- | ---: | ---: |
| Throughput | 16/16 | 16/16 |
| Median latency | 20/20 | 20/20 |
| p95 latency | 18/20 | 20/20 |
| p99 latency | 16/20 | 20/20 |
| Maximum latency | 0/8 | 8/8 |

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **102.416 ms** for Bolt and **17.369 ms** for Kiri Lite. The p99 was 3.986 ms and 6.432 ms respectively. The 18 comparison VMs recorded 97.89% to 99.78% idle CPU in the 30 seconds before measurement. Each used four vCPUs, cached Alpine 3.22.8 and disabled job networking. Physical hosts may be shared. Each engine ran 100 jobs per short block and 1,200 per sustained block. Only sustained blocks contribute maximum latency scores. [Networking tests](networking.md#speed-of-outbound-connections) cover different workloads.

### Where Kiri Lite led

Kiri Lite led on **six metrics in every round**. In short jobs, it led on serial no-op API p99. In sustained jobs, it led on maximum no-op latency at one and two clients, maximum shell latency at one and four clients, and shell p99 with two clients. Another 11 rankings changed between rounds. Bolt won all 16 throughput comparisons and all 20 median latency comparisons against Kiri Lite in every round.

In the pooled sustained no-op test with one client, 19 of 3,600 Bolt jobs exceeded 10 ms, compared with 12 Kiri Lite jobs. The [dev.22 run](../results/0.3-dev.22/) recorded one such Bolt job on the same Ubuntu image. These runs used different machines on different days.

### Six individual rounds

Each row groups one short-job VM and two sustained VMs. The last two columns show the slowest single-client no-op out of 1,200 per engine in the sustained Kiri Lite test.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 71/84 | 84/84 | 57.114 | 15.000 |
| Fixed 2 | 71/84 | 84/84 | 57.231 | 17.369 |
| Fixed 3 | 70/84 | 84/84 | 102.416 | 15.253 |
| Repeat 1 | 72/84 | 84/84 | 72.166 | 18.996 |
| Repeat 2 | 74/84 | 84/84 | 31.079 | 17.651 |
| Repeat 3 | 75/84 | 84/84 | 46.325 | 16.281 |

### Separate diagnostic runs

On the same three VMs, 4 jobs took more than 10 ms with dev.21 and 108 with dev.25, out of 21,600 jobs per release. Median end-to-end time was 2.002 ms for dev.21 and 1.555 ms for dev.25. The p99 was **2.966 ms and 4.670 ms**, respectively. The maximum was 11.920 ms and 162.586 ms. Of 108 dev.25 jobs that exceeded 10 ms in this diagnostic, 105 spent the most time in the `wait` request. This includes time spent waiting for the process to exit. The phase timings alone cannot identify the cause. The 43,200 diagnostic jobs on three other VMs do not count toward the scores.

### Verify dev.25

Download the [published Linux ARM64 archive](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.25/bolt-0.3.0-dev.25-linux-aarch64.tar.gz) to the repository root. The verifier checks both SHA-256 digests, every idle window, and the results. The second command independently recalculates the fixed-image comparisons.

```sh
python3 -B results/0.3-dev.25/verify.py --archive bolt-0.3.0-dev.25-linux-aarch64.tar.gz
python3 -B results/0.3-dev.21/independent.py results/0.3-dev.25/fixed
```

[Full report and raw observations](../results/0.3-dev.25/) · [Interactive charts](https://boltrun.dev/#benchmarks)

## Published dev.22 results

The [dev.22 Linux ARM64 release](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.22) led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led on maximum latency for sustained single-client no-ops in **6/6 rounds**. It led all 84 comparisons in **6/6** rounds against Kiri Lite and **6/6** against Docker.

The two series cover 280,800 timed jobs on 18 fresh Ubuntu ARM64 VMs. Each VM had to report at least 95% idle CPU for a 30-second window before measurement. These tests cover container lifecycles with cached images and networking disabled. Containers on an outbound network are slower than with Docker when they exchange short messages with the host's own address or with a nearby machine. [Read the measured cost](networking.md#speed-of-outbound-connections). Host load, kernel version and workload can change the ranking. The first three rounds use one runner image. The other three allow the runner image to vary and stay separate from the pooled results. The [release report](../results/0.3-dev.22/) includes the binary hash, raw observations and every round.

In the fixed series, the slowest of 3,600 sustained single-client no-ops per engine took **14.734 ms** for Bolt and **21.075 ms** for Kiri Lite. The p99 was 3.408 ms and 11.473 ms respectively.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 84/84 | 84/84 | 3.123 | 15.451 |
| Fixed 2 | 84/84 | 84/84 | 14.734 | 16.003 |
| Fixed 3 | 84/84 | 84/84 | 5.430 | 21.075 |
| Repeat 1 | 84/84 | 84/84 | 3.735 | 12.947 |
| Repeat 2 | 84/84 | 84/84 | 3.812 | 12.640 |
| Repeat 3 | 84/84 | 84/84 | 4.048 | 16.250 |

Bolt led every measured comparison in all six rounds. These observations do not guarantee a future sweep.

### Comparing dev.22 with dev.21

The [standby worker policy](api.md#standby-workers-for-sustained-offline-jobs) prepares up to four single-use workers for eligible offline jobs when repeated setup is expensive. Three additional VMs measured both released binaries in alternating order. On the same three VMs, 10 jobs took more than 10 ms with dev.21 and 1 with dev.22, out of 21,600 jobs per release. Median end-to-end time was 2.311 ms for dev.21 and 1.330 ms for dev.22. The p99 was **3.326 ms and 3.311 ms**, respectively. The maximum was 12.407 ms and 12.160 ms. See the [paired diagnostics](../results/0.3-dev.22/README.md#paired-diagnostics) for start and total times. These jobs are separate from the competitive scores.

### Verify the released binary

Download the [Linux ARM64 archive](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.22/bolt-0.3.0-dev.22-linux-aarch64.tar.gz) to the repository root. The first command checks the archive and executable against the hashes recorded by the runners. The second recomputes the fixed series independently.

```sh
python3 -B results/0.3-dev.22/verify.py --archive bolt-0.3.0-dev.22-linux-aarch64.tar.gz
python3 -B results/0.3-dev.21/independent.py results/0.3-dev.22/fixed
```

## Source build 5409a6d

Source build [`5409a6d`](https://github.com/maqalaqil/bolt/commit/5409a6db272e59afa63ea83ff82c1bb899cde920) led **84/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2 on the fixed Ubuntu ARM64 image. Bolt led all 84 comparisons against each engine in **all six rounds**, including maximum latency for sustained single-client no-ops. The [full report](../results/5409a6d/) includes raw timings, CPU idle records and all six rounds. This build uses the [four-worker reserve](api.md#standby-workers-for-sustained-offline-jobs) for costly loopback-only launches. The dev.21 downloads predate the change. The dev.22 packages include it. The figures in this section refer to the earlier source build.

In the fixed series, the slowest of 3,600 single-client no-ops took **6.858 ms** for Bolt and **60.743 ms** for Kiri Lite. The p99 was 3.219 ms and 11.512 ms respectively.

| Series | vs. Kiri Lite | vs. Docker | Bolt maximum (ms) | Kiri Lite maximum (ms) |
| --- | ---: | ---: | ---: | ---: |
| Fixed 1 | 84/84 | 84/84 | 6.858 | 60.743 |
| Fixed 2 | 84/84 | 84/84 | 3.367 | 13.994 |
| Fixed 3 | 84/84 | 84/84 | 3.852 | 23.845 |
| Repeat 1 | 84/84 | 84/84 | 3.397 | 23.059 |
| Repeat 2 | 84/84 | 84/84 | 4.212 | 19.738 |
| Repeat 3 | 84/84 | 84/84 | 3.290 | 21.212 |

The fixed rounds used a fixed Ubuntu 22.04 ARM64 image. The repeat series used nine other VMs without a fixed image. Each series measured 140,400 jobs. Each row above gives the maximum in a sustained 1,200-job single-client no-op block per engine and counts wins across the complete 84-metric suite. Each maximum depends on one observation and may change between runs.

In a separate paired test with 21,600 jobs per build, nine jobs exceeded 10 ms on dev.21 and one did on the source build. Median end-to-end latency fell from 2.261 to 1.296 ms. **End-to-end p99 rose from 2.943 to 3.185 ms.** These measurements include scheduling and use [separate instrumented requests](../results/5409a6d/README.md#paired-diagnostics).

Run the two checks from the repository root. Adding `--strict` to the first also requires a clean sweep, including the omission checks.

```sh
python3 -B results/5409a6d/verify.py
python3 -B results/0.3-dev.21/independent.py results/5409a6d/fixed
```

## Published dev.21 results

Bolt led **83/84** pooled comparisons against Kiri Lite 0.3.3 and **84/84** against Docker Engine 29.10.2. Across the three individual rounds, Bolt led on the same **83/84** metrics against Kiri Lite and **84/84** against Docker.

We ran the [published Linux ARM64 CLI](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.21/bolt-0.3.0-dev.21-linux-aarch64.tar.gz) on December 16, 2026. The [fixed-image run](https://github.com/maqalaqil/bolt/actions/runs/49809180221) used nine separate four-vCPU Ubuntu 22.04 ARM64 VMs with Linux 6.8.0-1077-azure. Each VM ran a single trial. CPU idle time in the 30 seconds before timing ranged from 99.05% to 99.72%. The preflight measures activity inside each VM. GitHub can share the underlying hardware and load can change during a test.

| Sample | Kiri short | Kiri sustained | Kiri total | Docker short | Docker sustained | Docker total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Round 1 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 2 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |
| Round 3 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Omit round 1 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Omit round 2 | 44/44 | 39/40 | 83/84 | 44/44 | 40/40 | 84/84 |
| Omit round 3 | 44/44 | 40/40 | 84/84 | 44/44 | 40/40 | 84/84 |

### Rechecking the earlier losses

The slowest of 3,600 sustained single-client no-ops took 18.930 ms for Bolt and 17.935 ms for Kiri Lite. Of those 3,600 jobs, one Bolt job and 34 Kiri jobs exceeded 10 ms. At p99 the same workload took 2.668 ms for Bolt and 9.505 ms for Kiri Lite. The [individual runs](../results/0.3-dev.21-idle/stress/) include the outlier.

An [initial nine-VM series](../results/0.3-dev.21-idle/first/) measured 140,400 additional jobs on two Ubuntu kernel revisions. We report its individual results separately.

| Round | vs. Kiri Lite | vs. Docker |
| --- | ---: | ---: |
| 1 | 84/84 | 84/84 |
| 2 | 84/84 | 84/84 |
| 3 | 84/84 | 84/84 |

Verify both hosted series and independently recompute the fixed-image comparisons from the repository root.

```bash
python3 -B results/0.3-dev.21-idle/verify.py
python3 -B results/0.3-dev.21/independent.py results/0.3-dev.21-idle
```

### Earlier LinuxKit run

The [previous dev.21 series](../results/0.3-dev.21/) ran 140,400 jobs on a busy Apple M4 Max. The three short trials and six sustained trials used LinuxKit 6.12.76, four virtual CPUs, 2 GiB of RAM and tmpfs. Bolt led 73/84 against Kiri Lite and 84/84 against Docker. It led 55/84 against Kiri in every round. The [host samples](../results/0.3-dev.21/host-load.csv) show how much background load varied. See the [interactive results](https://boltrun.dev/benchmarks/) for both environments.

## Repeat on fresh ARM64 runners

Use the [Idle ARM64 comparison workflow](../.github/workflows/idle-bench.yml) on master. It runs only on manual dispatch. Choose `dev.27` and supply the [published archive digest](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.27/bolt-0.3.0-dev.27-linux-aarch64.tar.gz.sha256) in `archive_sha256` (the 64 hex digits only). The runner verifies the download before extraction, checks the version and records the binary digest. Choose `dev.21`, `dev.22` or `dev.25` for earlier releases or `source` to compile the selected commit. Choose `smoke` to exercise all three paths with small samples. Only `full` runs three trials of each series, with one disposable Ubuntu VM for each of the nine trials. Each VM runs only its assigned series. Trial numbers group independent runners for comparison. During an Ubuntu image rollout, set the optional `image` input to the exact `ImageVersion` from a smoke artifact. A mismatch stops that job before setup. Retry the failed jobs to obtain matching runners. Never replace a completed trial because of its score.

For a separate diagnostic, select `phases`. It uses three fresh VMs to time create, start, wait and remove separately for single-client no-ops. Each VM runs six blocks per build with a fresh daemon, five warmups and 1,200 timed jobs per block. For `source`, choose dev.27 or dev.25 as the reference. Selecting `dev.27` as the build always compares it with dev.25. Selecting `dev.22` or `dev.25` compares against dev.21. Each pair reverses the previous order. For source builds and dev.27 the workflow then checks for another 30 seconds at 95% CPU idle or higher and saves the check in `long-preflight.json`. Two more pairs run 6,400 uninterrupted jobs per block with a fresh daemon, five warmups and four seconds of rest between blocks. Their raw timings go in `long.json`. The `phases.json` artifact records each observation in nanoseconds. This includes client and scheduling time. It cannot attribute a stall to a specific kernel operation. These instrumented jobs never contribute to the published comparison scores.

The [preflight](../bench/idle/quiet.py) reads aggregate CPU counters after setup. It requires at least 95% idle time in a 30-second window, counting I/O wait and stolen CPU time as non-idle. It saves all windows and stops after six unsuccessful attempts. This measures guest activity before timing. The physical host may be shared and activity can change during a trial. Compare results only within matching environments.

Each artifact includes the preflight record, executable digest and raw JSON timings. Keep every completed full trial, including outliers. The [runner script](../bench/idle/run.sh) starts privileged peer daemons in a disposable hosted VM. Use the workflow to run it. Never run it on a workstation or a shared Docker host.

## Measure your own machine

`bolt bench` times container starts on the machine it runs on. It needs no image, network access or running server and works from a temporary store that it deletes afterwards.

```bash
bolt bench
bolt bench --runs 300 --network bridge
bolt bench --compare /run/docker.sock
```

| Row | What one run covers |
| --- | --- |
| `bolt run` | The whole command, from starting the `bolt` program until it has exited. |
| `Bolt … API` | Create, start, wait and remove over one Unix socket, against a server that `bolt bench` starts and stops. Only measured with `--network none`. |
| Another engine's API | The same four requests to the engine at `--compare SOCKET`. Repeat the option for several engines. |

Runs are sequential. The first five runs are untimed warmups (`--warmups N`), then every sample counts (100 unless you set `--runs N`). The engines take turns going first. The median averages the two middle samples and p95 and p99 use nearest rank, as in the reports below. If one job fails, the command exits with status 125 and prints no result. `--json` prints one line with every sample and the load average before the test.

Every engine runs the same image layer, a static program of under 200 bytes that exits at once. Times with a real image are higher for every engine. Comparing `bolt run` with an API row would be unfair because only the first includes program startup. `--compare` loads that image into the other engine under a unique `bolt-bench:` name and removes it at the end. If the test is interrupted, remove the image yourself.

Use this for a quick look. Published claims need the full comparison below, with concurrent clients, a second workload and repeated trials.

## Measuring sustained traffic

From dev.12, a stream of eligible offline jobs can trigger [single-use standby workers](api.md#standby-workers-for-sustained-offline-jobs). Record the daemon options, kernel setting, limits, clients, warmups, block order and pauses. Include the setup and cleanup that overlap each timed block. Report the job rate alongside the latency percentiles because pacing may reduce throughput. A fast response to removal can precede final kernel cleanup.

To compare versions, run each binary in a fresh guest with the same peer and input layer, alternate the order between pairs and keep every completed trial. Compare a 1,200-job uninterrupted block with short bursts separately. For a control on a manually managed server use `bolt serve --socket PATH --no-standby`. This leaves the burst network policy enabled. The native script runs its own default server.

## Run the full comparison

Use a dedicated Linux x86-64 or arm64 test machine with the [runtime prerequisites](../README.md#linux-quick-start), Python 3.9+, Bash, curl, gzip and GNU coreutils. Start Docker and Kiri Lite locally and install the Docker CLI. Point both socket paths at dedicated test engines. Unix sockets can be forwarded, so confirm that the daemons and client run on the same host.

```bash
cargo build --locked --release
DOCKER_SOCKET=/run/docker.sock KIRI_SOCKET=/run/kiri/docker.sock bash bench/native.sh
```

The script verifies the pinned Alpine archive, starts Bolt with a temporary image store and loads the same layer into each selected engine. It leaves the benchmark image tagged `bolt-local:bench` on Docker and Kiri. An existing tag with a different image ID stops the script. Set `BOLT_FIXTURE` to the matching Alpine minirootfs tar.gz to run offline. Use `BOLT_BIN` to select a different Bolt executable.

To omit a peer, explicitly set its socket to `none`. A missing selected socket is an error. A Bolt-only smoke test needs no Docker CLI.

```bash
DOCKER_SOCKET=none KIRI_SOCKET=none RUNS=8 WARMUPS=1 REPEATS=1 LEVELS=1,2,4 bash bench/native.sh
```

The script writes a new directory named `bolt-native-<UTC timestamp>`. Set `RESULT_DIR` to choose an unused path. Open `Bolt-benchmarks.html` offline to compare API and CLI latency, peak throughput and results at each client count. Expand the individual times to inspect the samples. Set `BENCH_ENVIRONMENT` when launching the script to label the environment, for example `BENCH_ENVIRONMENT='Apple Virtualization guest'`.

The separate `throughput.html` shows the range of block rates. Its companion `throughput.json` contains every measured API matrix latency, block duration, workload, engine version, layer digest and the order in which the blocks ran. Keep the executable digest in `bolt.sha256` with the results.

The files `api.json` and `api-shell.json` contain separate single-client trials. The CLI trial in `cli.json` includes process startup and output capture. The concurrent API report excludes CLI startup and does not attach to the command's output.

To regenerate the combined report from a completed run, use the following command. It checks host metadata, image layers, job counts and the reported statistics against the raw samples. Use the same code version that collected the measurements.

```bash
python3 bench/native_report.py /path/to/results --environment 'Apple Virtualization guest'
```

## Bursts and sustained load

For kernels with fallback tunnels, the API server can [delay network reclamation](api.md#offline-network-cleanup). The normal timer ends at removal acknowledgement. Linux can still be reclaiming resources after that response, including during the next block. A 100-job block describes a short burst. To check the effect of the queue filling, also run an uninterrupted block of at least 1,200 jobs at each client count. Record p99, the slowest job and throughput separately. Let each engine settle between blocks in a separate control run to check for interference. Keep the normal rotating comparison unchanged.

## Offline LinuxKit guests

In a dedicated VM for offline jobs, a kernel with built-in tunnel drivers can create extra interfaces such as `gre0` and `tunl0` for each network namespace. Creating and retiring those interfaces adds work even when a command never sends a packet. The [Linux kernel option](https://github.com/torvalds/linux/blob/v6.12/Documentation/admin-guide/kernel-parameters.txt#L1427-L1430) `fb_tunnels=initns` restricts automatic fallback tunnels to the initial namespace. This setting applies to every engine in the VM. Each Bolt job still gets its own network namespace.

For a LinuxKit image you control, append `fb_tunnels=initns` to the existing [`kernel.cmdline`](https://github.com/linuxkit/linuxkit/blob/master/docs/yaml.md#kernel) and boot the new guest. Keep the existing console, root disk and init arguments. Remove the option and boot a fresh guest to revert. Keep the default for workloads that rely on automatically created tunnels in child namespaces. No runtime privileges or changes to the Mac host are needed. The Bolt desktop helper passes the option automatically to its own disposable guest.

In the running Linux guest, check the effective policy and the interfaces of a fresh namespace as the same unprivileged account that runs Bolt.

```bash
cat /proc/sys/net/core/fb_tunnels_only_for_init_net
unshare -Urn cat /proc/net/dev
```

With the option enabled the value should be `1`. On the tested LinuxKit guest only `lo` appeared. The [kernel documentation](https://github.com/torvalds/linux/blob/v6.12/Documentation/admin-guide/sysctl/net.rst#L333-L349) explains values 0, 1 and 2. The value describes a policy. Which devices actually appear also depends on loaded drivers.

The benchmark reads this setting before each test phase. Reports preserve unavailable values as `null` and display the setting when recorded. The combined report rejects trials with different recorded policies. Compare a default guest and a tuned guest separately, using identical images, engine binaries, resources and run counts. VM boot time is excluded.

## Check for a strict lead

Run these checks against a completed report directory. They only read saved samples. Use the same directory for both commands.

```bash
python3 bench/check_lead.py /path/to/results --peer kiri
python3 bench/check_lead.py /path/to/results --peer docker
```

The default suite has 44 comparisons per peer. It measures median, p95 and p99 for four serial API and CLI rows and eight API rows at fixed client counts. The eight fixed-client rows also measure throughput. The check compares unrounded values at each client count, including any extra levels. It prints every loss and tie. Exit status 0 means Bolt led every comparison in that trial, 1 means at least one result tied or trailed, and 2 means the input was missing, invalid or too small. The check expects the named peer, both workloads, at least 100 runs, three repeats and levels 1, 2, 4 and 8.

At 100 serial samples, p99 is the second slowest job. At 300 samples, it is the fourth slowest. Repeat trials and keep all results. A single pass does not predict the winner on another host. Record the kernel release and configuration alongside CPU and memory, even when the container image stays the same. A VM kernel change can affect how long the engine waits for Linux to create and retire network namespaces.

To combine independent runs on one configuration, pass every directory to the checker. Save the combined HTML separately so each trial remains available.

```bash
python3 bench/check_lead.py trial1 trial2 trial3 --peer kiri
python3 bench/native_report.py trial1 --combine trial2 trial3 --output combined.html
```

The report pools individual latencies for each matched row. It adds the durations of all measured blocks before computing jobs per second. It rejects duplicate trial IDs and changes to the recorded host, engine versions, Bolt digest, images or run settings. Keep VM resources, storage and kernel options identical as well. Inspect the individual reports for intermittent stalls that can disappear from a pooled p99.

### Check repeatability before publishing

Decide the trial count and machine configuration in advance. Start a fresh guest for each trial and retain the raw logs, including slow trials. Keep exploratory runs separate from subsequent confirmation runs. To check five new trials, run the following from Bash.

```bash
python3 bench/check_lead.py trial-{1,2,3,4,5} --peer kiri --repeatability
python3 bench/check_lead.py trial-{1,2,3,4,5} --peer docker --repeatability
```

This mode requires at least three matching trials. It prints the combined score, every individual score and the score after omitting each whole trial in turn. Each omission recomputes percentiles and rates from the remaining samples. Exit 1 flags any tie or loss anywhere, even if the combined result is a clean sweep. Exit 2 means the input is invalid or insufficient. The regular checker without this flag still checks only the pooled result.

The 38 API comparisons include ten rows of latency measurements and eight fixed-client rates. The six CLI comparisons cover latency for two commands. The Docker CLI drives both peers and Bolt uses its own CLI. The 44 comparisons share samples, so they are correlated. Omitting a trial tests dependence on a single run. This does not establish statistical significance or repeatability across machines. Publish results with the exact binary, guest settings, number of trials, workload, client count and any exceptions.

### Recalculate the earlier LinuxKit results

For published sustained runs, point the [offline checker](../bench/check_sustained.py) at each guest directory for a single Bolt build. These directories contain the settings and raw observations. Run this from the source checkout with Bash.

```bash
python3 -B bench/check_sustained.py --peer kiri results/0.3-dev.21/stress/trial-*
python3 -B bench/check_sustained.py --peer docker results/0.3-dev.21/docker-stress/trial-*
python3 -B results/0.3-dev.21/verify.py
python3 -B results/0.3-dev.21/independent.py
```

The dev.21 verifier also checks the engine version and image layer recorded in each guest. It reconstructs the expected order of all measured throughput blocks and checks it against the raw records.

The [independent checker](../results/0.3-dev.21/independent.py) computes medians, nearest-rank percentiles, maxima and throughput directly from the raw files. It checks 84 comparisons per peer in each of seven samples, including the pooled data, three single guests and three two-guest subsets. These are 1,176 cross-checks of the same nine guests.

Each block holds 1,200 consecutive jobs. The checker compares the median, p95, p99, maximum and jobs per second for each of eight workload and client combinations. It pools raw times and divides the job count by the sum of block durations. It also shows each guest separately and, from three guests onward, recalculates after omitting each guest. The subsets overlap. They measure sensitivity to one guest.

The default exit code reports data validity. Add `--strict` to return status 1 on **any** tie or loss, including the slowest observed job and each subset. Invalid or incomplete inputs return status 2. Verify the supplied SHA-256 manifests separately. A matching checksum confirms file identity, while a repeat run on a different host tests how well the findings generalize.

## Repeat just the API matrix

With the same tag already loaded and all selected daemons running, specify their Unix sockets directly.

```bash
python3 bench/throughput.py --bolt /run/bolt.sock --docker /run/docker.sock \
    --kiri /run/kiri/docker.sock --runs 100 --warmups 5 --repeats 3 \
    --levels 1,2,4,8 --output trial.json
```

| Native script variable | Default | Meaning for the API matrix |
| --- | ---: | --- |
| RUNS | 100 | Jobs per measured block, shared across clients |
| WARMUPS | 5 | Untimed jobs per client before each block. The standalone Python command defaults to one. |
| REPEATS | 3 | Blocks per engine, workload and client count |
| LEVELS | 1,2,4,8 | Simultaneous clients. Defaults above RUNS are skipped. Explicit counts must be distinct and between 1 and the smaller of RUNS and 64. |

A default three-engine run measures 7,200 matrix jobs plus warmups and the separate serial trials. Use small values for a smoke test. For tail latency, use at least several hundred jobs per row and repeat the experiment on an idle machine.

## How to interpret a row

The report counts first places separately for median, p95, p99 and throughput. Each comparison uses one workload, interface and client count. The default run compares latency across four serial tests and eight API tests with fixed client counts. The latter eight also measure throughput. Each tied leader receives a first place, using unrounded values. A single-engine run omits these rankings.

Each worker checks engine identity, version and image metadata, warms its own HTTP connection, then waits for every other worker. The block clock starts when the workers are released together. Each sends create, start, wait and remove for one container at a time, taking the next available job until the block drains. The clock stops when the final removal response arrives. Only one engine is measured at a time. First position rotates across repetitions. Engines receive the same commands and tokens within a block, with external networking disabled and the image cached.

- **Jobs per second** divides all successful jobs in a row by the sum of the measured block durations. The block range shows run-to-run variation.
- **Latency** starts before create and ends after removal. It includes HTTP processing and reconnects. The median pools the raw samples. The p95 and p99 use nearest rank.
- **Failures** stop the trial. The client attempts forced removal after a failed start or wait. An incomplete report records the error and suppresses rankings. Check the engines for leftovers after connection loss.

The client uses a closed loop, so it measures performance with a fixed number of callers and no external request queue. Python scheduling and host contention can limit throughput. This test excludes image pulls, application readiness, resource consumption and network I/O. Compare matched rows on the same host. Prewarmed pool dispatch timings and older software-emulated runs cover different conditions.

## MCP Code Mode

The published results measure the engine. They exclude the [MCP companion](mcp.md), the JavaScript runtime and model latency.
