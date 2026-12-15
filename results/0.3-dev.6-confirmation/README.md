# Five fresh trials on LinuxKit

**Bolt 0.3.0-dev.6 led Kiri Lite 0.3.3 and Docker 29.10.2 in all 44 comparisons in each of five new trials on tuned LinuxKit.** The combined result was unchanged when we omitted any single VM. The result applies to fresh, offline jobs on this host with `fb_tunnels=initns` enabled for all engines.

[Combined report](Bolt-benchmarks.html) · [Guest and binary checksums](setup.json) · [Original measurements](../0.3-dev.6-linuxkit/) · [Newer engine](../0.3-dev.7/)

## Did one run decide the result?

We fixed the number of new trials at five before starting. Each used a fresh VM and measured 8,400 jobs across three engines. All 42,000 measurements are included. The last two columns below compare the four-client shell test, the one p99 result that Bolt lost in the first exploratory trial.

| Trial | Start UTC on Dec 15, 2026 | Wins vs Kiri | Wins vs Docker | Bolt no-op jobs/s at 8 clients | Bolt shell p99 at 4 clients (ms) | Kiri shell p99 at 4 clients (ms) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| [1](trial-1/Bolt-benchmarks.html) | 10:25:07 | 44/44 | 44/44 | 3,059.6 | 2.947 | 5.575 |
| [2](trial-2/Bolt-benchmarks.html) | 10:26:45 | 44/44 | 44/44 | 3,021.9 | 2.687 | 4.954 |
| [3](trial-3/Bolt-benchmarks.html) | 10:28:24 | 44/44 | 44/44 | 2,789.3 | 3.280 | 5.656 |
| [4](trial-4/Bolt-benchmarks.html) | 10:30:02 | 44/44 | 44/44 | 2,613.9 | 3.360 | 5.820 |
| [5](trial-5/Bolt-benchmarks.html) | 10:31:46 | 44/44 | 44/44 | 2,431.4 | 3.685 | 8.109 |

Each row below leaves out **all 8,400 jobs from one VM**. We recomputed every comparison using the other four VMs. These are overlapping subsets of the same observations.

| VM omitted | Wins vs Kiri | Wins vs Docker |
| --- | ---: | ---: |
| 1 | 44/44 | 44/44 |
| 2 | 44/44 | 44/44 |
| 3 | 44/44 | 44/44 |
| 4 | 44/44 | 44/44 |
| 5 | 44/44 | 44/44 |

The closest pooled p99 comparison was the one-client no-op API test. Bolt measured 1.516 ms and Kiri 2.273 ms, a 33.3% difference relative to Kiri. The ranking held across trials even as the absolute rates moved. Bolt’s eight-client no-op throughput declined from 3,059.6 to 2,431.4 jobs/s between the first and last trial. The combined rate was 2,762.2 jobs/s.

The original tuned series scored 43/44, 44/44 and 44/44 against Kiri. The separate [default LinuxKit run](../0.3-dev.6-linuxkit/stock/) scored 38/44. Neither set contributes to these five trials. All of the new runs took place in one session on a single Apple M4 Max running macOS 27.2. A different host, kernel, workload, storage device or scheduling environment can change the result. Several comparisons use the same samples. A count of 44 wins cannot be interpreted as 44 independent statistical tests.

## Tail latency

Each value is the pooled p99 in milliseconds. The last column counts trials in which Bolt had a lower p99 than Kiri. Each serial row contains 500 jobs per engine. Each fixed-client API row contains 1,500. The API and CLI measure different work.

| Workload and interface | Bolt | Kiri Lite | Docker | Trial wins vs Kiri |
| --- | ---: | ---: | ---: | ---: |
| No-op · API serial | 1.266 | 2.361 | 62.827 | 5/5 |
| No-op · CLI serial | 1.254 | 17.243 | 75.142 | 5/5 |
| No-op · 1 client | 1.516 | 2.273 | 67.266 | 5/5 |
| No-op · 2 clients | 2.190 | 3.998 | 65.871 | 5/5 |
| No-op · 4 clients | 3.515 | 6.241 | 67.885 | 5/5 |
| No-op · 8 clients | 5.469 | 11.508 | 114.757 | 5/5 |
| Shell check · API serial | 1.395 | 2.647 | 65.060 | 5/5 |
| Shell check · CLI serial | 1.363 | 14.709 | 75.962 | 5/5 |
| Shell check · 1 client | 1.559 | 2.374 | 65.340 | 5/5 |
| Shell check · 2 clients | 2.241 | 4.861 | 67.031 | 5/5 |
| Shell check · 4 clients | 3.416 | 6.143 | 64.317 | 5/5 |
| Shell check · 8 clients | 6.327 | 22.497 | 137.053 | 5/5 |

## Throughput

These are API jobs per second at the indicated client count. Rates use total completed jobs divided by the total measured block duration. Each row below uses 15 blocks per engine.

| Workload and API clients | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| No-op · 1 client | 1,348.2 | 621.2 | 19.9 |
| No-op · 2 clients | 2,021.5 | 835.1 | 42.1 |
| No-op · 4 clients | 2,493.3 | 975.3 | 82.5 |
| No-op · 8 clients | 2,762.2 | 905.2 | 101.4 |
| Shell check · 1 client | 1,269.5 | 599.0 | 19.9 |
| Shell check · 2 clients | 1,927.8 | 830.2 | 42.0 |
| Shell check · 4 clients | 2,462.2 | 946.5 | 85.0 |
| Shell check · 8 clients | 2,382.1 | 768.2 | 94.8 |

## Conditions and scope

- We used the [benchmark scripts from d036d41](https://github.com/maqalaqil/bolt/tree/d036d417ddd1b209a638491cc7c46cc651b358ce/bench) and the original packaged Bolt 0.3.0-dev.6 binary. Kiri Lite was 0.3.3 and Docker was 29.10.2. Each engine used the same cached Alpine 3.22.8 layer. All three ran in the same VM per trial, with four virtual CPUs, 2 GiB RAM, tmpfs storage and no external network.
- The original 6.12.76-linuxkit kernel ran with [`fb_tunnels=initns`](../../docs/benchmarking.md#offline-linuxkit-guests) for every engine. Before and after each trial the guest reported the value 1. Each fresh namespace probe saw only loopback. Bolt and the Python 3.12.16 clients ran as an unprivileged guest user. Docker and Kiri ran as guest root. Docker used classic overlay2, with its bridge, firewall management, forwarding, masquerading and userland proxy disabled.
- Each new container ran either `/bin/true` or a shell command that checked that the target file was absent, wrote a unique token and verified the readback. The API measures create, start, wait for success and remove through acknowledgement. It excludes output attachment. The CLI measures launch to return with `--rm` requested and output verified. Bolt used its native CLI. The Docker CLI drove both peers. Background work after return, external queuing, VM or daemon startup, image pulls, builds, service readiness, durable storage and network traffic are outside these timings.
- The 38 API comparisons cover median, p95 and p99 for ten rows plus eight throughput measurements. The CLI adds six latency comparisons. Lower latency and higher throughput win. A tie counts as a non-win in the strict checker. The HTML first-place table credits all leaders for a tie. Medians use the middle of the ordered samples. The p95 and p99 columns use nearest rank on all samples in each row, without averaging percentiles across trials. The serial clients rotate or shuffle engine order. Only one engine runs at a time in the throughput matrix, which rotates the starting engine each block.
- Each trial measured 100 jobs per serial row after five warmups and three blocks of 100 jobs per fixed-client row after five warmups per client per block. Trials were run sequentially. The new HTML uses the current renderer so the client versions and omission checks are visible.

## Verify or repeat

Download the HTML to open it offline. The raw observations for [trial 1](trial-1/), [2](trial-2/), [3](trial-3/), [4](trial-4/) and [5](trial-5/) are included. From the repository root in Bash, run the following.

```bash
dir=results/0.3-dev.6-confirmation
python3 bench/check_lead.py "$dir"/trial-{1,2,3,4,5} --peer kiri --repeatability
python3 bench/check_lead.py "$dir"/trial-{1,2,3,4,5} --peer docker --repeatability
python3 bench/native_report.py "$dir"/trial-1 --combine "$dir"/trial-{2,3,4,5} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' \
  --output "$dir"/Bolt-benchmarks.html
```

The [strict checker](../../bench/check_lead.py) exits with status 1 for any tie or loss in an individual trial, the combined result or any omission. To collect new measurements, follow the [native benchmark guide](../../docs/benchmarking.md). Use the same executable and settings throughout each series and report each build separately.
