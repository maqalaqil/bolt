# Sustained API load with the LinuxKit tunnel setting

In this guest, Bolt dev.11 led Kiri Lite in **8/8 p99 comparisons** and **8/8 throughput comparisons**. On [LinuxKit defaults](../stress/), the same executable led 0/8 and 8/8 respectively. Looking at Bolt alone, the tuned guest had a lower p99 in 8/8 rows and a higher rate in 8/8.

We ran one additional guest to see whether `fb_tunnels=initns` also helps during long blocks. It completed **19,200 timed jobs**. The [primary tuned comparison](../) and [default comparison](../stock/) keep their original scores. The two sustained runs used separate boots at different times. One observation per setting cannot isolate the effect of tuning from host load.

[Raw timings and descriptor samples](throughput.json) · [Setup](setup.json) · [Summary with maxima](summary.json) · [Offline HTML](throughput.html) · [Control and source hashes](verification.json) · [Checksums](SHA256SUMS)

## How often did Bolt lead Kiri Lite?

Higher throughput and lower latency win. A maximum represents the single slowest measured job in a row. The 40 comparisons share observations.

| LinuxKit | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Default | 8/8 | 8/8 | 6/8 | 0/8 | 2/8 |
| Tuned | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |

## Effect of the setting on each engine

Counts below compare each engine with itself. Each column counts rows where the tuned guest had higher throughput or lower latency than the guest using defaults.

| Engine | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Bolt | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |
| Kiri Lite | 8/8 | 7/8 | 8/8 | 8/8 | 6/8 |

| Workload | Clients | Engine | Default p99 (ms) | Tuned p99 (ms) | Default jobs/s | Tuned jobs/s |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| No-op | 1 | Bolt | 6.8454 | 1.5905 | 967.7 | 1,497.5 |
| No-op | 1 | Kiri Lite | 5.1446 | 2.4184 | 539.3 | 639.2 |
| No-op | 2 | Bolt | 12.3235 | 2.5210 | 1,234.7 | 2,080.5 |
| No-op | 2 | Kiri Lite | 7.8968 | 3.8469 | 689.4 | 755.3 |
| No-op | 4 | Bolt | 16.6806 | 3.2814 | 1,212.0 | 2,562.2 |
| No-op | 4 | Kiri Lite | 10.7599 | 5.4156 | 769.1 | 1,022.4 |
| No-op | 8 | Bolt | 21.0668 | 5.1723 | 1,667.3 | 2,929.4 |
| No-op | 8 | Kiri Lite | 18.1840 | 10.4056 | 756.0 | 1,055.9 |
| Shell | 1 | Bolt | 6.7176 | 1.4929 | 906.4 | 1,305.0 |
| Shell | 1 | Kiri Lite | 5.4906 | 2.3142 | 514.7 | 621.4 |
| Shell | 2 | Bolt | 12.0851 | 2.4964 | 1,235.1 | 1,764.6 |
| Shell | 2 | Kiri Lite | 7.5932 | 3.8783 | 698.7 | 784.7 |
| Shell | 4 | Bolt | 15.1052 | 3.3522 | 1,449.3 | 2,484.6 |
| Shell | 4 | Kiri Lite | 10.4417 | 9.9419 | 789.8 | 895.7 |
| Shell | 8 | Bolt | 20.3012 | 5.3112 | 1,534.6 | 2,917.7 |
| Shell | 8 | Kiri Lite | 16.1483 | 10.6508 | 741.3 | 987.0 |

## Tuned guest measurements

| Workload | Clients | Engine | Timed seconds | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | Bolt | 0.801361 | 1,497.4532 | 0.6341 | 0.8178 | 1.5905 | 1.8404 |
| No-op | 1 | Kiri Lite | 1.877419 | 639.1753 | 1.5037 | 1.9045 | 2.4184 | 11.1107 |
| No-op | 2 | Bolt | 0.576776 | 2,080.5308 | 0.8998 | 1.2488 | 2.5210 | 2.9990 |
| No-op | 2 | Kiri Lite | 1.588876 | 755.2507 | 2.6105 | 3.3616 | 3.8469 | 4.8261 |
| No-op | 4 | Bolt | 0.468354 | 2,562.1659 | 1.4638 | 2.4594 | 3.2814 | 4.3081 |
| No-op | 4 | Kiri Lite | 1.173729 | 1,022.3824 | 3.8359 | 4.8756 | 5.4156 | 6.2767 |
| No-op | 8 | Bolt | 0.409636 | 2,929.4279 | 2.5514 | 4.4945 | 5.1723 | 7.1960 |
| No-op | 8 | Kiri Lite | 1.136508 | 1,055.8656 | 7.4623 | 8.7710 | 10.4056 | 15.9292 |
| Shell | 1 | Bolt | 0.919525 | 1,305.0223 | 0.7300 | 0.9306 | 1.4929 | 3.0913 |
| Shell | 1 | Kiri Lite | 1.931191 | 621.3783 | 1.5559 | 1.9598 | 2.3142 | 3.8656 |
| Shell | 2 | Bolt | 0.680038 | 1,764.6077 | 1.0770 | 1.5056 | 2.4964 | 2.9309 |
| Shell | 2 | Kiri Lite | 1.529211 | 784.7185 | 2.4809 | 3.2301 | 3.8783 | 6.7308 |
| Shell | 4 | Bolt | 0.482977 | 2,484.5880 | 1.5127 | 2.4857 | 3.3522 | 5.2365 |
| Shell | 4 | Kiri Lite | 1.339661 | 895.7491 | 4.2350 | 5.6175 | 9.9419 | 21.9418 |
| Shell | 8 | Bolt | 0.411277 | 2,917.7430 | 2.5950 | 4.3232 | 5.3112 | 6.4135 |
| Shell | 8 | Kiri Lite | 1.215798 | 987.0059 | 7.9726 | 9.5618 | 10.6508 | 11.7120 |

## Ties and losses against Kiri Lite in the tuned guest

Bolt led all five metrics at each of the eight workload and client combinations.

## Resource retention

The driver sampled the Bolt daemon’s open file descriptors before each block, immediately afterward and after at least 500 ms of idle time. The counts below cover the eight blocks where Bolt was the timed engine. The raw data include additional observations during Kiri’s blocks. Network counts include only descriptors referring to network namespaces. Snapshots can miss short peaks.

| Guest | Before | After | Network after | After idle | Network after idle | Idle period (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Default | 4 | 4–17 | 0–13 | 4 | 0 | 500.69–507.42 |
| Tuned | 4 | 4 | 0 | 4 | 0 | 501.64–504.65 |

On kernels that add fallback tunnel devices, Bolt can retain a bounded number of namespace references and release them gradually. The tuned guest’s fresh namespace contained only loopback. A client’s removal acknowledgement can precede kernel cleanup, and closing the last descriptor does not establish that every kernel resource has been reclaimed.

## Method and reproduction

- The tuned run started at 2026-12-15T14:05:39Z. The [default sustained run](../stress/continuous/throughput.json) started at 2026-12-15T14:03:29Z. Both used the same [Bolt 0.3.0-dev.11 build](https://github.com/maqalaqil/bolt/commit/6aa028080aba8e03395cc89f6c4d511ab5eb86e7), Kiri Lite 0.3.3 and cached Alpine layer. Each guest ran on the same Apple M4 Max with four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and LinuxKit 6.12.76.
- The only intended guest configuration change was the [kernel boot option](../../../docs/benchmarking.md#offline-linuxkit-guests). The measured setting was 1 before and after the tuned run, and 0 for the control. The policy applied to both engines. The Docker daemon was present in both guests, with no Docker jobs in the timed schedule.
- An unprivileged client ran each engine separately over Unix sockets. A worker created, started, waited for and removed a fresh container with networking disabled, then started the next job. The commands were a no-op and a shell write and readback check. The starting engine rotated across levels and workloads.
- Each row used one uninterrupted block of 1,200 jobs after five warmups per worker. Latency includes client and HTTP overhead. Throughput uses the measured block wall time. Percentiles use nearest rank. The post-block observation and idle period are outside that interval. Scores use unrounded measurements.

To repeat this check, follow the [sustained-load setup](../stress/#measurement-and-verification) with the same [measurement wrapper](../stress/guest_measure.py), 1,200 jobs per block, one repeat and the tuned kernel option. Only use the setting on guests whose workloads can run without automatically created fallback tunnel interfaces.

From this directory, verify the files with `shasum -a 256 -c SHA256SUMS`.
