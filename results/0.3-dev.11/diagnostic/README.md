# Eight-client shell latency on default LinuxKit

Bolt had a lower p99 in **12 of 12 pairs**. Kiri Lite had a lower p99 in 0, with 0 ties. Across all 1,200 timed jobs per engine, the pooled p99 was **8.5537 ms for Bolt** and **17.6110 ms for Kiri Lite**.

This separate diagnostic followed a cluster of slow shell jobs in the [default-kernel comparison](../stock/). Its timing probes add overhead, and its 500 ms pauses change the workload. None of these observations count toward the 44 comparisons. A new run cannot establish the cause of an earlier stall.

| Pair | First | Bolt p99 (ms) | Kiri p99 (ms) | Bolt jobs/s | Kiri jobs/s |
| ---: | --- | ---: | ---: | ---: | ---: |
| 1 | Bolt | 8.1875 | 14.6880 | 1,692.5 | 758.7 |
| 2 | Kiri | 5.8688 | 13.9176 | 2,049.1 | 741.7 |
| 3 | Bolt | 9.0747 | 15.3195 | 2,012.3 | 806.0 |
| 4 | Kiri | 6.7391 | 15.6037 | 2,011.5 | 756.4 |
| 5 | Bolt | 9.0699 | 14.0303 | 1,942.4 | 831.4 |
| 6 | Kiri | 8.4628 | 13.5870 | 2,139.3 | 796.1 |
| 7 | Bolt | 7.3292 | 57.1720 | 2,085.7 | 551.9 |
| 8 | Kiri | 7.7798 | 14.4744 | 2,041.7 | 738.8 |
| 9 | Bolt | 8.2953 | 18.3008 | 1,998.2 | 710.9 |
| 10 | Kiri | 8.6945 | 15.2963 | 1,688.8 | 686.8 |
| 11 | Bolt | 7.9260 | 15.9098 | 1,953.8 | 722.9 |
| 12 | Kiri | 8.4217 | 16.8079 | 1,812.1 | 629.8 |

In pair 7, Kiri’s p99 reached 57.17 ms. The host and guest each recorded a gap of about 30 ms between heartbeat samples in that block. The clocks are independent, so this observation cannot establish a cause. We retained the entire block.

## What ran

One fresh LinuxKit 6.12.76 guest used four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and the same cached Alpine layer for both engines. The [Bolt 0.3.0-dev.11 executable](https://github.com/maqalaqil/bolt/commit/6aa028080aba8e03395cc89f6c4d511ab5eb86e7) and Kiri Lite 0.3.3 ran sequentially, alternating first position. Each block started with five untimed warmups per client, followed by 100 timed shell jobs across eight clients. Each job created, started, waited for and removed a container. The shell wrote a unique token and verified it. Job latency includes client-side overhead. The p99 uses nearest rank on unrounded samples. Each block’s throughput divides its 100 completed jobs by its measured wall time.

Bolt held zero network namespace descriptors at every sample in all 24 idle windows. A separate guest process sampled Bolt’s descriptors approximately every 16 ms. The idle window covers 350–500 ms after each block. These snapshots cannot establish exactly when the kernel finished reclaiming a namespace.

## Inspect the data

[Raw observations and setup](observations.json) include all 2,400 measured jobs, phase timings for 960 warmups, the dispatch index and client lane for each job, and guest and host heartbeat samples. Temporary socket paths are omitted. `measurement.blocks` follows execution order. In each block, `traces` and `raw_ms` share a dispatch index. `warmup_traces` is separate. Each trace identifies the worker and gives the start and end times of the four API calls in guest monotonic nanoseconds. Host and guest clocks are independent. Host markers include serial transport delay. Heartbeats target 4 ms intervals, and scheduling can lengthen a gap.

The [guest driver](guest_measure.py) wraps the repository’s [throughput client](../../../bench/throughput.py) and starts the [heartbeat monitor](eight_heartbeat.py). The setup also identifies the local host scripts by digest. Verify the [checksums](SHA256SUMS) from this directory with `sha256sum -c SHA256SUMS` or `shasum -a 256 -c SHA256SUMS`.
