# Short bursts and sustained API load on default LinuxKit

Against Kiri Lite 0.3.3, Bolt dev.11 led **8/8 p99 comparisons in short blocks** and **0/8 in sustained blocks**. It led 8/8 sustained throughput comparisons and 2/8 comparisons of the slowest observed job.

These three extra guests measured 43,200 jobs in total. Each row below is one guest with one job pattern. The [main default-kernel comparison](../stock/) and [tuned series](../) use separate observations. Only the two local API engines ran timed jobs here.

## Strict leads against Kiri Lite

| Run | Timed blocks per engine and workload at each client count | Jobs/s | Median | p95 | p99 | Max |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| dev.10 sustained | 1 × 1,200 jobs | 8/8 | 8/8 | 7/8 | 1/8 | 5/8 |
| dev.11 short blocks | 3 × 100 jobs | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |
| dev.11 sustained | 1 × 1,200 jobs | 8/8 | 8/8 | 6/8 | 0/8 | 2/8 |

Higher jobs per second and lower latency win. The eight rows per metric cover two commands at one, two, four and eight clients. Max is the single slowest measured job in a row. A maximum from 1,200 samples has more opportunities to capture a rare stall than one from 300.

## What changes under sustained load?

An offline job receives its own private network namespace. On kernels that create fallback tunnel devices, [Bolt dev.11 can hold a bounded set of namespace descriptors](../../../src/api/retirement.rs) and close them gradually. This can move part of kernel cleanup beyond the client’s removal acknowledgement. The tradeoff is temporarily retaining descriptors and network resources. In a longer run some cleanup can overlap later jobs.

After the short Bolt blocks the largest observed count was 94 open network namespace descriptors. The timed interval excludes the subsequent observation and idle period. The sustained run keeps issuing requests for 1,200 jobs before that pause. Neither measurement reports the time for the kernel to reclaim all resources.

## Pooled p99 and maximum by workload

All times below are milliseconds. Each pair compares Bolt and Kiri Lite within the same guest. The two sustained guests use the same job counts. Absolute times can change between guests.

Each cell lists **Bolt / Kiri Lite**.

| Workload | Clients | dev.10 sustained p99 | dev.11 short p99 | dev.11 sustained p99 | dev.11 sustained max |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 7.1708 / 5.0802 | 2.3227 / 5.3445 | 6.8454 / 5.1446 | 10.8752 / 10.1795 |
| No-op | 2 | 10.9499 / 7.5619 | 4.8392 / 7.2680 | 12.3235 / 7.8968 | 14.0208 / 40.5751 |
| No-op | 4 | 13.9954 / 11.7181 | 5.9348 / 11.4440 | 16.6806 / 10.7599 | 19.5078 / 19.3932 |
| No-op | 8 | 20.6661 / 20.3594 | 9.0323 / 36.0848 | 21.0668 / 18.1840 | 26.9637 / 36.1142 |
| Shell | 1 | 6.1480 / 5.4393 | 2.8757 / 5.0156 | 6.7176 / 5.4906 | 8.6711 / 7.0687 |
| Shell | 2 | 10.4492 / 7.7763 | 4.1356 / 7.0696 | 12.0851 / 7.5932 | 14.6067 / 8.8415 |
| Shell | 4 | 14.1622 / 16.2173 | 5.8745 / 8.9962 | 15.1052 / 10.4417 | 19.3221 / 12.2337 |
| Shell | 8 | 17.2870 / 16.7170 | 7.8264 / 14.4107 | 20.3012 / 16.1483 | 31.3382 / 16.8163 |

## File descriptors and cleanup

The driver sampled Bolt’s server before each block, immediately after its workers returned and again after at least 500 ms without a measured job. It counted open file descriptors and the subset with `net:[…]` links. Even during Kiri blocks these observations refer to Bolt. The after-block values are snapshots and can miss shorter peaks.

| Run | Timed engine | Blocks | Timed seconds | Idle interval (ms) | Before | After | Network after | After idle | Network after idle |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| dev.10 sustained | Bolt | 8 | 7.605007 | 500.19–505.00 | 4 | 4 | 0 | 4 | 0 |
| dev.10 sustained | Kiri Lite | 8 | 14.885709 | 501.83–505.77 | 4 | 4 | 0 | 4 | 0 |
| dev.11 short blocks | Bolt | 24 | 1.663017 | 500.28–506.08 | 4 | 74–98 | 70–94 | 4 | 0 |
| dev.11 short blocks | Kiri Lite | 24 | 3.591505 | 500.57–506.30 | 4 | 4 | 0 | 4 | 0 |
| dev.11 sustained | Bolt | 8 | 7.827183 | 500.69–507.42 | 4 | 4–17 | 0–13 | 4 | 0 |
| dev.11 sustained | Kiri Lite | 8 | 14.300175 | 501.34–505.74 | 4 | 4 | 0 | 4 | 0 |

All 80 post-idle samples showed zero open network namespace descriptors in Bolt. This checks the server’s references at the sample time. Kernel teardown can continue after the last descriptor closes.

## dev.10 sustained

Started at 2026-12-15T13:44:28Z with 1,200 measured jobs per engine, workload and client count. Bolt led 1/8 p99 comparisons and 5/8 comparisons of the slowest observed job.

[Raw observations](baseline/throughput.json) · [Summaries with maxima](baseline/summary.json) · [Setup and hashes](baseline/setup.json) · [Offline HTML](baseline/throughput.html) · [Engine source](https://github.com/maqalaqil/bolt/commit/b201ea7cfdb6a1f635aec444d1716f014604d63a)

| Workload | Clients | Engine | Timed seconds | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | Bolt | 1.229113 | 976.3135 | 0.8578 | 1.3855 | 7.1708 | 12.2408 |
| No-op | 1 | Kiri Lite | 2.303998 | 520.8337 | 1.7288 | 2.9252 | 5.0802 | 13.7989 |
| No-op | 2 | Bolt | 0.900065 | 1,333.2366 | 1.2259 | 2.1158 | 10.9499 | 12.8385 |
| No-op | 2 | Kiri Lite | 1.742558 | 688.6429 | 2.6126 | 5.9818 | 7.5619 | 10.5250 |
| No-op | 4 | Bolt | 0.796804 | 1,506.0161 | 2.0626 | 4.7109 | 13.9954 | 18.0221 |
| No-op | 4 | Kiri Lite | 1.539687 | 779.3790 | 4.5636 | 9.3877 | 11.7181 | 13.4795 |
| No-op | 8 | Bolt | 0.707500 | 1,696.1130 | 3.5923 | 17.3931 | 20.6661 | 22.9012 |
| No-op | 8 | Kiri Lite | 1.607913 | 746.3091 | 9.7503 | 14.8769 | 20.3594 | 34.0643 |
| Shell | 1 | Bolt | 1.348827 | 889.6616 | 0.9417 | 1.6075 | 6.1480 | 24.9825 |
| Shell | 1 | Kiri Lite | 2.329157 | 515.2078 | 1.7926 | 2.6025 | 5.4393 | 8.8119 |
| Shell | 2 | Bolt | 1.023766 | 1,172.1429 | 1.3719 | 2.8665 | 10.4492 | 13.0000 |
| Shell | 2 | Kiri Lite | 1.844281 | 650.6601 | 2.7081 | 5.9446 | 7.7763 | 35.3849 |
| Shell | 4 | Bolt | 0.872661 | 1,375.1038 | 2.3253 | 5.5423 | 14.1622 | 16.6645 |
| Shell | 4 | Kiri Lite | 1.921432 | 624.5342 | 5.3347 | 11.9053 | 16.2173 | 42.4341 |
| Shell | 8 | Bolt | 0.726269 | 1,652.2804 | 3.8221 | 13.9603 | 17.2870 | 19.6578 |
| Shell | 8 | Kiri Lite | 1.596682 | 751.5585 | 9.8511 | 15.1733 | 16.7170 | 28.5602 |

### Ties and losses against Kiri Lite

| Workload | Clients | Metric | Outcome | Bolt | Kiri Lite |
| --- | ---: | --- | --- | ---: | ---: |
| No-op | 1 | p99 (ms) | Loss | 7.170833 | 5.080166 |
| No-op | 2 | p99 (ms) | Loss | 10.949917 | 7.561917 |
| No-op | 2 | Max (ms) | Loss | 12.838500 | 10.525042 |
| No-op | 4 | p99 (ms) | Loss | 13.995375 | 11.718084 |
| No-op | 4 | Max (ms) | Loss | 18.022083 | 13.479458 |
| No-op | 8 | p95 (ms) | Loss | 17.393125 | 14.876875 |
| No-op | 8 | p99 (ms) | Loss | 20.666125 | 20.359416 |
| Shell | 1 | p99 (ms) | Loss | 6.148000 | 5.439291 |
| Shell | 1 | Max (ms) | Loss | 24.982542 | 8.811917 |
| Shell | 2 | p99 (ms) | Loss | 10.449166 | 7.776292 |
| Shell | 8 | p99 (ms) | Loss | 17.287041 | 16.717041 |

## dev.11 short blocks

Started at 2026-12-15T14:02:54Z with 300 measured jobs per engine, workload and client count. Bolt led 8/8 p99 comparisons and 8/8 comparisons of the slowest observed job.

[Raw observations](isolated/throughput.json) · [Summaries with maxima](isolated/summary.json) · [Setup and hashes](isolated/setup.json) · [Offline HTML](isolated/throughput.html) · [Engine source](https://github.com/maqalaqil/bolt/commit/6aa028080aba8e03395cc89f6c4d511ab5eb86e7)

| Workload | Clients | Engine | Timed seconds | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | Bolt | 0.320032 | 937.4053 | 1.0335 | 1.3177 | 2.3227 | 3.4487 |
| No-op | 1 | Kiri Lite | 0.613139 | 489.2856 | 1.8459 | 3.4695 | 5.3445 | 13.4856 |
| No-op | 2 | Bolt | 0.200534 | 1,496.0047 | 1.2666 | 1.5691 | 4.8392 | 5.0478 |
| No-op | 2 | Kiri Lite | 0.444247 | 675.2996 | 2.6662 | 5.3862 | 7.2680 | 7.6722 |
| No-op | 4 | Bolt | 0.169028 | 1,774.8499 | 2.0446 | 3.2315 | 5.9348 | 7.2119 |
| No-op | 4 | Kiri Lite | 0.368094 | 815.0095 | 4.3844 | 8.7402 | 11.4440 | 12.9115 |
| No-op | 8 | Bolt | 0.146083 | 2,053.6229 | 3.5203 | 7.4339 | 9.0323 | 9.5056 |
| No-op | 8 | Kiri Lite | 0.404318 | 741.9908 | 9.0193 | 14.9658 | 36.0848 | 39.0989 |
| Shell | 1 | Bolt | 0.308018 | 973.9698 | 0.9556 | 1.2343 | 2.8757 | 4.5127 |
| Shell | 1 | Kiri Lite | 0.583731 | 513.9358 | 1.8205 | 2.3088 | 5.0156 | 6.1354 |
| Shell | 2 | Bolt | 0.199495 | 1,503.7980 | 1.2493 | 1.5053 | 4.1356 | 4.7244 |
| Shell | 2 | Kiri Lite | 0.411566 | 728.9238 | 2.4830 | 4.1190 | 7.0696 | 7.9479 |
| Shell | 4 | Bolt | 0.175484 | 1,709.5551 | 2.1485 | 3.3631 | 5.8745 | 6.2553 |
| Shell | 4 | Kiri Lite | 0.388784 | 771.6360 | 4.7139 | 8.4247 | 8.9962 | 9.8005 |
| Shell | 8 | Bolt | 0.144341 | 2,078.4044 | 3.4312 | 7.0039 | 7.8264 | 9.0030 |
| Shell | 8 | Kiri Lite | 0.377627 | 794.4342 | 9.3449 | 13.5589 | 14.4107 | 15.6202 |

### Ties and losses against Kiri Lite

Bolt led each of the five metrics at all eight workload and client combinations.

### Individual short blocks

Bolt also led all five metrics for each pair of 100-job blocks.

## dev.11 sustained

Started at 2026-12-15T14:03:29Z with 1,200 measured jobs per engine, workload and client count. Bolt led 0/8 p99 comparisons and 2/8 comparisons of the slowest observed job.

[Raw observations](continuous/throughput.json) · [Summaries with maxima](continuous/summary.json) · [Setup and hashes](continuous/setup.json) · [Offline HTML](continuous/throughput.html) · [Engine source](https://github.com/maqalaqil/bolt/commit/6aa028080aba8e03395cc89f6c4d511ab5eb86e7)

| Workload | Clients | Engine | Timed seconds | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | ---: | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | Bolt | 1.240095 | 967.6675 | 0.8892 | 1.2412 | 6.8454 | 10.8752 |
| No-op | 1 | Kiri Lite | 2.225005 | 539.3247 | 1.6948 | 2.5082 | 5.1446 | 10.1795 |
| No-op | 2 | Bolt | 0.971893 | 1,234.7043 | 1.3162 | 2.3033 | 12.3235 | 14.0208 |
| No-op | 2 | Kiri Lite | 1.740636 | 689.4032 | 2.5279 | 5.5191 | 7.8968 | 40.5751 |
| No-op | 4 | Bolt | 0.990091 | 1,212.0101 | 2.6040 | 7.2792 | 16.6806 | 19.5078 |
| No-op | 4 | Kiri Lite | 1.560317 | 769.0745 | 4.5999 | 9.5612 | 10.7599 | 19.3932 |
| No-op | 8 | Bolt | 0.719718 | 1,667.3186 | 3.7186 | 15.3748 | 21.0668 | 26.9637 |
| No-op | 8 | Kiri Lite | 1.587214 | 756.0417 | 9.6429 | 14.7222 | 18.1840 | 36.1142 |
| Shell | 1 | Bolt | 1.323860 | 906.4405 | 0.9548 | 1.3238 | 6.7176 | 8.6711 |
| Shell | 1 | Kiri Lite | 2.331329 | 514.7279 | 1.8010 | 2.3996 | 5.4906 | 7.0687 |
| Shell | 2 | Bolt | 0.971579 | 1,235.1029 | 1.3099 | 2.2938 | 12.0851 | 14.6067 |
| Shell | 2 | Kiri Lite | 1.717545 | 698.6716 | 2.5712 | 5.6623 | 7.5932 | 8.8415 |
| Shell | 4 | Bolt | 0.827997 | 1,449.2800 | 2.1803 | 4.5032 | 15.1052 | 19.3221 |
| Shell | 4 | Kiri Lite | 1.519289 | 789.8433 | 4.5278 | 9.3432 | 10.4417 | 12.2337 |
| Shell | 8 | Bolt | 0.781950 | 1,534.6249 | 4.0974 | 16.4953 | 20.3012 | 31.3382 |
| Shell | 8 | Kiri Lite | 1.618840 | 741.2713 | 9.9201 | 15.0660 | 16.1483 | 16.8163 |

### Ties and losses against Kiri Lite

| Workload | Clients | Metric | Outcome | Bolt | Kiri Lite |
| --- | ---: | --- | --- | ---: | ---: |
| No-op | 1 | p99 (ms) | Loss | 6.845375 | 5.144625 |
| No-op | 1 | Max (ms) | Loss | 10.875250 | 10.179500 |
| No-op | 2 | p99 (ms) | Loss | 12.323500 | 7.896791 |
| No-op | 4 | p99 (ms) | Loss | 16.680583 | 10.759917 |
| No-op | 4 | Max (ms) | Loss | 19.507834 | 19.393166 |
| No-op | 8 | p95 (ms) | Loss | 15.374833 | 14.722166 |
| No-op | 8 | p99 (ms) | Loss | 21.066833 | 18.184042 |
| Shell | 1 | p99 (ms) | Loss | 6.717625 | 5.490583 |
| Shell | 1 | Max (ms) | Loss | 8.671125 | 7.068667 |
| Shell | 2 | p99 (ms) | Loss | 12.085125 | 7.593208 |
| Shell | 2 | Max (ms) | Loss | 14.606667 | 8.841500 |
| Shell | 4 | p99 (ms) | Loss | 15.105208 | 10.441708 |
| Shell | 4 | Max (ms) | Loss | 19.322125 | 12.233667 |
| Shell | 8 | p95 (ms) | Loss | 16.495333 | 15.066000 |
| Shell | 8 | p99 (ms) | Loss | 20.301208 | 16.148250 |
| Shell | 8 | Max (ms) | Loss | 31.338250 | 16.816334 |

## Measurement and verification

The guest order was dev.10 sustained, dev.11 short blocks, dev.11 sustained. Each used default LinuxKit 6.12.76 on one Apple M4 Max with four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and the same cached Alpine layer. The client ran as an unprivileged user over Unix sockets. Host load could vary between guests. These single-guest checks measure one host and job pattern at a time.

Each worker ran five untimed warmups before its block, then repeatedly created, started, waited for and removed a container with networking disabled. The no-op used `/bin/true`. The shell job wrote and verified a unique value. The two engines rotated first position. A pause of at least 500 ms followed every block, including Kiri blocks.

Job throughput divides completed requests by the sum of the block wall times. Latency includes client and API overhead. Percentiles use nearest rank across all samples for the same engine, workload and client count. The maximum uses the largest individual sample. All comparisons use unrounded values.

The files in each folder include the per-job observations, block times in nanoseconds, descriptor samples and summary values. The [checksums](SHA256SUMS) cover these files and the guest measurement wrapper. From this directory, verify them with `sha256sum -c SHA256SUMS` or `shasum -a 256 -c SHA256SUMS`.

The [guest measurement wrapper](guest_measure.py) calls the repository’s [throughput driver](../../../bench/throughput.py). The `driver_sha256` field identifies the full host orchestration script used locally. The separately published wrapper is the Python code that ran in the guest. Use the same [native guest setup](../../../docs/benchmarking.md), place the wrapper next to `throughput.py`, set `BOLT_SERVER_PID` to the running Bolt daemon’s PID and point the API clients at dedicated sockets. Use a fresh guest for each run.

```bash
# Set RUNS=100 and REPEATS=3 for the short blocks.
RUNS=1200
REPEATS=1
python3 bench/guest_measure.py --runs "$RUNS" --repeats "$REPEATS" \
  --levels 1,2,4,8 --warmups 5 --docker none \
  --bolt "$BOLT_SOCKET" --kiri "$KIRI_SOCKET" --output throughput.json
```
