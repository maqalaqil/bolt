# Bolt 0.3.0-dev.12 vs Kiri Lite 0.3.3

[Offline charts](index.html) · [Short-job timings](head-to-head/Bolt-benchmarks.html) · [Sustained raw data](stress/summary.json) · [Engine source](https://github.com/maqalaqil/bolt/commit/18a0ee37b814409b1afd7b33b9df7fc0d2ac3ff3)

In [five short-job trials](head-to-head/), Bolt led **44/44** pooled comparisons. Scores by guest were 44/44, 43/44, 44/44, 44/44, 43/44. The pooled result stayed at 44/44 when we omitted any one guest. At eight clients, no-op API p99 was **18.14 ms for Bolt** and **31.57 ms for Kiri**. This was the [only pooled loss for dev.11](../0.3-dev.11/head-to-head/) in a separate five-guest run.

The [strict repeatability check](head-to-head/#all-ties-and-losses) failed on two eight-client p99 comparisons. In trial 2, eight requests in [one no-op block](head-to-head/trial-2/throughput.json) took 95.8–104.0 ms. No-op p99 in this guest was 99.15 ms for Bolt and 31.57 ms for Kiri. In trial 5, shell p99 was 38.80 ms for Bolt and 25.53 ms for Kiri. The pooled result includes both slowdowns. The timings do not identify their cause.

In [three pairs of sustained runs](stress/), dev.12 led **8/8** on throughput, **8/8** on median latency, **8/8** on p95 and **5/8** on p99. For p99 the three dev.12 guests scored 5/8, 5/8, 4/8. Dropping each pair in turn gave 6/8, 5/8, 4/8.

## Sustained load on default LinuxKit

The same cached image ran a no-op or a shell write and readback check at 1, 2, 4 and 8 clients. Each entry pools 3,600 jobs. Lower p99 and higher throughput win. The Kiri column uses the guests that also ran dev.12. See the [full table](stress/details.md) for Kiri in the separate dev.11 guests.

| Command · clients | dev.11 p99 (ms) | dev.12 p99 (ms) | Kiri p99 (ms) | dev.11 jobs/s | dev.12 jobs/s | Kiri jobs/s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op · 1 | 6.874 | 3.033 | 5.886 | 734.6 | 1,038.7 | 440.6 |
| No-op · 2 | 11.907 | 7.038 | 7.845 | 993.6 | 1,122.0 | 596.2 |
| No-op · 4 | 15.835 | 13.739 | 12.830 | 1,060.2 | 1,140.1 | 639.9 |
| No-op · 8 | 25.119 | 18.186 | 20.168 | 1,165.9 | 1,145.2 | 612.2 |
| Shell · 1 | 7.213 | 3.211 | 6.271 | 692.3 | 1,028.5 | 381.3 |
| Shell · 2 | 11.200 | 8.299 | 7.931 | 981.4 | 1,108.8 | 568.2 |
| Shell · 4 | 14.675 | 11.374 | 11.481 | 1,166.0 | 1,148.5 | 630.3 |
| Shell · 8 | 22.904 | 18.817 | 18.788 | 1,230.9 | 1,153.6 | 595.0 |

Against dev.11, dev.12 had lower p99 in **8/8** cases and higher throughput in **5/8**. Pooled p99 fell by 13.2% to 55.9%. Changes in jobs per second ranged from −6.3% to +48.6%. The [new standby policy](../../docs/api.md#standby-workers-for-sustained-offline-jobs) prepares single-use workers and spaces out matching starts. This uses additional resources and can cost throughput. The builds ran in separate guests, so the measurements also reflect changes in host load.

Kiri retained three p99 leads. Its two-client shell result was 7.931 ms against 8.299 ms for Bolt. At four clients, the no-op took 12.830 ms against 13.739 ms. Eight-client shell p99 differed by just **0.029 ms**. In that last case Bolt also lost 6.3% throughput and its median latency rose 33.0% against dev.11.

Kiri itself also recorded higher throughput in all eight cases and lower p99 in seven cases in the dev.12 guests compared with the control guests. The change in guest conditions matters when comparing the two Bolt versions. The same-guest Kiri measurements are shown separately for this reason.

## How to read the evidence

All 11 guests used the default LinuxKit 6.12.76 tunnel setting, four virtual CPUs, 2 GiB of RAM and tmpfs on one Apple M4 Max. The Docker daemon ran in the guests. Only Bolt and Kiri Lite had timed jobs. We used the same ARM64 Bolt dev.12 binary in both studies. The [previous Docker comparison](../0.3-dev.11/) used dev.11.

- The [short-job study](head-to-head/) includes 28,000 timed jobs in five fresh guests. It covers CLI and serial API latency, plus API latency and throughput at four client counts. Each concurrent block contains 100 timed jobs. We kept every guest.
- The [sustained study](stress/) includes 115,200 timed jobs in six other guests. Half compared dev.12 with Kiri, and half compared dev.11 with Kiri. The order was dev.11 first, dev.12 first, then dev.11 first. Blocks ran for 1,200 jobs with a pause of at least 500 ms between blocks. We kept all six guests.
- Both studies measure complete offline jobs using a cached Alpine layer. Timing excludes image downloads, booting the Mac VM and remaining kernel cleanup after removal. These results do not establish a general lead on other hosts, service workloads or networked jobs.
- We used separate development pilots to select settings before fixing the release binary and trial order. Omission checks reuse measurements. They show sensitivity to individual guests and provide no additional independent runs.

Use the [benchmark guide](../../docs/benchmarking.md) to reproduce the workload. The [short-job](head-to-head/SHA256SUMS) and [sustained](stress/SHA256SUMS) manifests cover the raw data, reports and setup records.
