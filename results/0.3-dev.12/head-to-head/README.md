# Bolt and Kiri Lite on default LinuxKit

Bolt 0.3.0-dev.12 led **44/44** pooled comparisons against Kiri Lite 0.3.3 across **28,000 timed jobs in five fresh guests**. Bolt led 43–44 of 44 comparisons in individual guests and 44/44 when omitting one guest at a time.

At eight concurrent clients, no-op API p99 was **18.1404 ms for Bolt** and **31.5725 ms for Kiri**. This was the one pooled loss for Bolt in the [five separate dev.11 guests](../../0.3-dev.11/head-to-head/), where Bolt led 43/44 and recorded 49.4465 ms against 27.8738 ms for Kiri on that measure. The earlier observations stay in their own series. The two runs used different Bolt builds at different times, so a change in latency cannot be attributed to the build alone.

[Combined HTML](Bolt-benchmarks.html) · [Setup and executable hashes](setup.json) · [File checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/18a0ee37b814409b1afd7b33b9df7fc0d2ac3ff3)

## Does the result depend on one guest?

Each trial includes 5,600 timed jobs across both engines. The p99 columns track the eight-client no-op API case. All five trials contribute to the pooled result.

| Sample | Start UTC | Bolt wins | API wins | CLI wins | Bolt no-op p99 (ms) | Kiri no-op p99 (ms) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Combined | All five | 44/44 | 38/38 | 6/6 | 18.1404 | 31.5725 |
| [Trial 1](trial-1/Bolt-benchmarks.html) | 2026-12-15 14:55:16 | 44/44 | 38/38 | 6/6 | 8.9528 | 27.1004 |
| [Trial 2](trial-2/Bolt-benchmarks.html) | 2026-12-15 14:55:34 | 43/44 | 37/38 | 6/6 | 99.1504 | 31.5725 |
| [Trial 3](trial-3/Bolt-benchmarks.html) | 2026-12-15 14:55:51 | 44/44 | 38/38 | 6/6 | 16.7052 | 35.8108 |
| [Trial 4](trial-4/Bolt-benchmarks.html) | 2026-12-15 14:56:10 | 44/44 | 38/38 | 6/6 | 11.8088 | 26.0116 |
| [Trial 5](trial-5/Bolt-benchmarks.html) | 2026-12-15 14:56:27 | 43/44 | 37/38 | 6/6 | 9.1123 | 27.1899 |

Removing one guest at a time tests the sensitivity of the pooled ranking. The four-guest subsets overlap and share observations with the full pool.

| Guest omitted | Bolt wins | Bolt no-op p99 (ms) | Kiri no-op p99 (ms) |
| --- | ---: | ---: | ---: |
| 1 | 44/44 | 19.7744 | 32.7667 |
| 2 | 44/44 | 15.0935 | 31.5641 |
| 3 | 44/44 | 19.7744 | 27.9896 |
| 4 | 44/44 | 19.7744 | 32.7667 |
| 5 | 44/44 | 19.7744 | 32.7667 |

## All ties and losses

| Sample | Metric | Outcome | Bolt | Kiri Lite |
| --- | --- | --- | ---: | ---: |
| Trial 2 | No-op API, 8 clients p99 (ms) | Loss | 99.150416 | 31.572541 |
| Trial 5 | Shell check API, 8 clients p99 (ms) | Loss | 38.796791 | 25.526333 |

## Pooled API and CLI measurements

| Workload | Interface | Bolt p99 (ms) | Kiri p99 (ms) | Bolt jobs/s | Kiri jobs/s |
| --- | --- | ---: | ---: | ---: | ---: |
| No-op | API serial | 4.4915 | 6.6529 | — | — |
| No-op | CLI serial | 3.3041 | 51.9586 | — | — |
| No-op | API, 1 client | 3.2922 | 7.7769 | 898.2 | 418.8 |
| No-op | API, 2 clients | 5.5369 | 17.3681 | 1,023.8 | 460.9 |
| No-op | API, 4 clients | 7.1161 | 21.1760 | 1,320.4 | 583.1 |
| No-op | API, 8 clients | 18.1404 | 31.5725 | 1,253.3 | 534.9 |
| Shell check | API serial | 3.9992 | 7.3292 | — | — |
| Shell check | CLI serial | 4.2518 | 36.5885 | — | — |
| Shell check | API, 1 client | 3.5467 | 6.6358 | 818.4 | 390.4 |
| Shell check | API, 2 clients | 5.1868 | 17.4050 | 1,106.1 | 485.9 |
| Shell check | API, 4 clients | 9.4344 | 22.4013 | 1,229.8 | 561.5 |
| Shell check | API, 8 clients | 20.1853 | 68.4439 | 1,131.1 | 470.5 |

Each serial row pools 500 jobs per engine. Each fixed-client API row pools 1,500 jobs per engine. Percentiles use nearest ranks on pooled latencies. Throughput divides total jobs by summed block time. The checker compares median, p95 and p99 for each of twelve rows plus throughput for eight fixed-client rows. Lower latency and higher throughput win. Ties do not count as wins.

## Method and reproduction

Only Bolt and Kiri ran timed jobs. The Docker daemon was running, and the Docker CLI drove Kiri. Setting `DOCKER_SOCKET=none` excluded Docker from the schedule. This changes engine rotation and the time available for deferred cleanup. Keep this score separate from three-engine benchmarks and sustained-load tests.

Each fresh guest used four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and LinuxKit 6.12.76 on one Apple M4 Max. Probes confirmed the default tunnel setting and nine fallback tunnel devices alongside loopback in each guest. Both engines used the same cached Alpine layer, with external networking disabled. The commands were a no-op and a shell write and readback check. Each API timer ran through the container removal acknowledgement. The CLI timer included process startup and captured output. These short jobs exclude image downloads, VM boot time and the time to reclaim all resources after a run. Rankings on one host cannot establish a universal advantage.

For a new run, follow the [native guide](../../../docs/benchmarking.md) in each of five fresh guests with both daemons running, the same images and the settings below. The three 100-job blocks per client count and workload use five warmups per worker in each block.

```bash
DOCKER_SOCKET=none RUNS=100 WARMUPS=5 REPEATS=3 LEVELS=1,2,4,8 bash bench/native.sh
```

To recompute the scores using the published observations, run these commands in Bash at the repository root. The strict checker exits with status 1 for any tie or loss in a guest, the pool or a four-guest subset.

```bash
dir=results/0.3-dev.12/head-to-head
python3 bench/check_lead.py "$dir"/trial-{1..5} --peer kiri --repeatability
python3 bench/native_report.py "$dir"/trial-1 --combine "$dir"/trial-{2..5} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' \
  --output "$dir"/Bolt-benchmarks.html
```
