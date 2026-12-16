# Bolt 0.3.0-dev.21 on LinuxKit

Bolt led **73 of 84** pooled comparisons against Kiri Lite 0.3.3 and **84 of 84** against Docker Engine 29.10.2. Across all three rounds, Bolt consistently led on **55 of 84** metrics against Kiri Lite and **84 of 84** against Docker.

[Offline charts](index.html) · [Short jobs](stock/) · [Sustained vs. Kiri Lite](stress/) · [Sustained vs. Docker](docker-stress/) · [Published binary](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.21/bolt-0.3.0-dev.21-linux-aarch64.tar.gz)

The Mac was busy during this series. Its one-minute load average ranged from 11.1 to 82.0 across 151 readings on a 16-core host. [Load sampling](host-load.csv) started during the first guest at 2026-12-16T10:07:23Z and continued about every 15 seconds. The load average describes host scheduling pressure. It cannot tell us how much CPU the guest used. Contention can affect individual blocks and extreme latency. The difference from dev.17 cannot be attributed to code changes alone.

## Repeatability

Bolt led all 20 pooled median latency comparisons against Kiri Lite. Kiri led on ten tail-latency measures and one throughput measure. Only one Kiri lead repeated in every round. Under sustained load with four clients running shell checks, Kiri had a lower maximum latency in all three guests. The pooled maxima were 64.63 ms for Kiri and 131.36 ms for Bolt.

In total, 28 of 84 comparisons changed leaders between rounds. Treat the absolute timings as observations from a busy machine. For example, Bolt completed between 207 and 899 eight-client shell jobs per second in the short trials.

Each round used three new virtual machines, one for short jobs with all three engines and one for each sustained pair. An omission row pools the two remaining rounds from raw data. All seven views share observations. A lead requires strictly lower latency or higher throughput before rounding. A tie counts as no lead.

| Sample | Kiri short | Kiri sustained | Kiri total | Docker short | Docker sustained | Docker total |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 38/44 | 35/40 | 73/84 | 44/44 | 40/40 | 84/84 |
| Round 1 | 37/44 | 32/40 | 69/84 | 44/44 | 40/40 | 84/84 |
| Round 2 | 41/44 | 29/40 | 70/84 | 44/44 | 40/40 | 84/84 |
| Round 3 | 38/44 | 32/40 | 70/84 | 44/44 | 40/40 | 84/84 |
| Omit round 1 | 40/44 | 30/40 | 70/84 | 44/44 | 40/40 | 84/84 |
| Omit round 2 | 38/44 | 35/40 | 73/84 | 44/44 | 40/40 | 84/84 |
| Omit round 3 | 37/44 | 34/40 | 71/84 | 44/44 | 40/40 | 84/84 |

Omitting one round at a time gave Bolt 70–73/84 against Kiri and 84/84 against Docker. Across the pooled, individual and omission views, 54 comparisons against Kiri and 84 against Docker favored Bolt in every view.

| Metric | Kiri pooled | Kiri all three | Docker pooled | Docker all three |
| --- | ---: | ---: | ---: | ---: |
| Median | 20/20 | 19/20 | 20/20 | 20/20 |
| p95 | 17/20 | 14/20 | 20/20 | 20/20 |
| p99 | 16/20 | 8/20 | 20/20 | 20/20 |
| Maximum | 5/8 | 1/8 | 8/8 | 8/8 |
| Throughput | 15/16 | 13/16 | 16/16 | 16/16 |

## How much did the timings vary?

For each workload, divide the highest of its three round values by the lowest. Each cell shows the median of these ratios for one metric. Equal measurements give a ratio of 1.00×. A ratio of 1.50× means the high value was 50% larger than the low value. Each column includes the 44 shared short-job comparisons and the 40 sustained comparisons for that pair.

| Metric | Bolt vs. Kiri | Kiri Lite | Bolt vs. Docker | Docker |
| --- | ---: | ---: | ---: | ---: |
| Median | 2.56× | 2.72× | 3.13× | 1.53× |
| p95 | 3.13× | 3.32× | 3.85× | 1.77× |
| p99 | 4.02× | 4.07× | 4.64× | 1.99× |
| Maximum | 6.32× | 4.57× | 8.01× | 2.67× |
| Throughput | 3.22× | 2.93× | 3.43× | 1.57× |

### Host load during each guest

Times are UTC on December 16. The last column is the median one-minute load average sampled on the host during the guest, including setup. These measurements provide context for variation. They cannot establish its cause.

| Guest | Start | Stop | Readings | Host load |
| --- | ---: | ---: | ---: | ---: |
| short-1 | 10:05:59 | 10:10:38 | 14 | 40.2 |
| kiri-1 | 10:10:38 | 10:12:24 | 7 | 45.7 |
| docker-1 | 10:12:24 | 10:21:03 | 34 | 47.0 |
| kiri-2 | 10:21:03 | 10:22:27 | 6 | 31.0 |
| docker-2 | 10:22:27 | 10:29:49 | 29 | 25.5 |
| short-2 | 10:29:49 | 10:32:29 | 11 | 20.2 |
| docker-3 | 10:32:29 | 10:40:33 | 32 | 26.4 |
| short-3 | 10:40:33 | 10:43:51 | 13 | 23.4 |
| kiri-3 | 10:43:51 | 10:44:49 | 4 | 22.3 |

## Pooled ties and losses

| Peer | Test | Bolt | Peer value | Rounds Bolt led |
| --- | ---: | ---: | ---: | ---: |
| Kiri Lite | Short · No-op API · clients=1 p95 (ms) | 14.218167 | 13.950875 | 2/3 |
| Kiri Lite | Short · No-op API · clients=1 p99 (ms) | 33.483000 | 23.966583 | 1/3 |
| Kiri Lite | Short · Shell check API serial p99 (ms) | 22.000333 | 21.712125 | 2/3 |
| Kiri Lite | Short · Shell check API · clients=1 p95 (ms) | 17.405375 | 13.980250 | 1/3 |
| Kiri Lite | Short · Shell check API · clients=1 p99 (ms) | 43.999250 | 18.067000 | 1/3 |
| Kiri Lite | Short · Shell check API · clients=1 throughput (jobs/s) | 158.650336 | 166.960968 | 2/3 |
| Kiri Lite | Sustained · No-op API · clients=4 maximum (ms) | 125.672625 | 121.133292 | 2/3 |
| Kiri Lite | Sustained · No-op API · clients=8 p95 (ms) | 58.082125 | 31.220375 | 1/3 |
| Kiri Lite | Sustained · No-op API · clients=8 p99 (ms) | 120.151542 | 57.309000 | 1/3 |
| Kiri Lite | Sustained · No-op API · clients=8 maximum (ms) | 265.867000 | 109.126375 | 1/3 |
| Kiri Lite | Sustained · Shell check API · clients=4 maximum (ms) | 131.364542 | 64.626375 | 0/3 |

Each maximum is the single slowest job among 3,600 timed jobs per engine for that sustained workload and client count. See the individual reports above for every tie and loss in the seven views.

## Eight-client short jobs

| Workload | Bolt | Kiri Lite | Docker | Bolt range by round |
| --- | ---: | ---: | ---: | ---: |
| No-op (jobs/s) | 837.859 | 388.026 | 47.066 | 708.395–1,011.299 |
| No-op p99 (ms) | 30.168 | 82.796 | 509.336 | 18.070–40.749 |
| Shell check (jobs/s) | 383.548 | 178.128 | 28.531 | 206.768–898.780 |
| Shell check p99 (ms) | 99.996 | 203.634 | 801.117 | 20.495–129.813 |

## Method

On December 16, 2026, nine fresh LinuxKit 6.12.76 ARM64 guests ran sequentially on one Apple M4 Max. Each guest used four virtual CPUs, 2 GiB of RAM, tmpfs, default tunnel policy, a cached Alpine 3.22.8 layer and no job networking. Bolt ran rootless. The other daemons ran as root. [Guest order](schedule.json) and [engine hashes](stock/setup.json) identify the setup.

The short series measured 25,200 jobs across serial CLI, serial API and 1, 2, 4 or 8 API clients. Each sustained series measured 57,600 jobs, with 1,200 consecutive jobs per block. Total measured jobs numbered 140,400. API timings cover create, start, wait and removal acknowledgement. CLI times include process startup. A no-op runs `true`. A shell job writes and reads a unique token. Warmups, image pulls and boot time are excluded.

Pooled rates divide all jobs by the sum of the timed block durations. Pooled percentiles use nearest ranks across individual job times. The comparisons share samples and measure container lifecycle costs on one host. They do not measure image downloads, application throughput, GPU inference or model splitting.

The [dev.17 series](../0.3-dev.17/) used the same workload, peers and guest settings. Bolt led 81/84 against Kiri and 84/84 against Docker in that series.

## Verify the results

Compare the extracted ARM64 `bolt` executable with SHA-256 `16bc2020b8e0ade52e7d60e3d60377bb69f6f84aead7786ea7db8591dc256ddc`. The [release source](https://github.com/maqalaqil/bolt/commit/c8d0ea10df5e9c1997d4124af0097997a09b3a84) predates the measurements. From the repository root, run both checkers using Python 3.

```bash
python3 -B results/0.3-dev.21/verify.py
python3 -B results/0.3-dev.21/independent.py
```

The [verifier](verify.py) checks identities, block order, file hashes and scores. Adding `--strict` returns status 1 for any tie or loss. The [independent checker](independent.py) recomputes all 1,176 comparisons from the raw observations without importing Bolt benchmark code. See the [benchmark guide](../../docs/benchmarking.md) for reproduction steps.
