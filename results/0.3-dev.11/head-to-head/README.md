# Bolt and Kiri Lite on default LinuxKit

Across five new guests and **28,000 timed jobs**, Bolt 0.3.0-dev.11 led **43/44** comparisons against Kiri Lite 0.3.3. Kiri led on eight-client no-op API p99 at **27.8738 ms** against **49.4465 ms** for Bolt. The eight-client shell API p99 was **17.6311 ms for Bolt** and **35.6985 ms for Kiri**.

## Why we ran this follow-up

We chose this five-guest comparison after seeing [43/44 against Kiri in the original three-engine series](../stock/). The only pooled loss was the eight-client shell API p99 at 28.3215 ms for Bolt and 23.1082 ms for Kiri. In [guest 2](../stock/trial-2/), Bolt’s three 100-job blocks had p99 values of 8.3713, 9.2185 and 33.2841 ms. All three blocks remain in the original score.

The follow-up scheduled only Bolt and Kiri. The Docker daemon still ran in the guest and the Docker CLI still called Kiri. Setting `DOCKER_SOCKET=none` removed Docker’s timed blocks and changed the spacing and rotation of jobs. That can change the time available for deferred kernel cleanup. We cannot attribute a difference to any one cause. These measurements stand apart from the [main results](../) and the sustained-load checks. We ran this two-engine schedule only with LinuxKit defaults.

[Combined HTML](Bolt-benchmarks.html) · [Setup and executable hashes](setup.json) · [File checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/6aa028080aba8e03395cc89f6c4d511ab5eb86e7)

## Does the result depend on one guest?

The shell p99 columns use the eight-client API measurement that prompted this test. Each trial includes 5,600 timed jobs across both engines. Every trial appears in the pooled result.

| Sample | Start UTC | Bolt wins | API wins | CLI wins | Bolt shell p99 (ms) | Kiri shell p99 (ms) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Combined | All five | 43/44 | 37/38 | 6/6 | 17.6311 | 35.6985 |
| [Trial 1](trial-1/Bolt-benchmarks.html) | 2026-12-15 14:04:04 | 44/44 | 38/38 | 6/6 | 17.7957 | 26.5404 |
| [Trial 2](trial-2/Bolt-benchmarks.html) | 2026-12-15 14:04:18 | 44/44 | 38/38 | 6/6 | 13.1547 | 22.8345 |
| [Trial 3](trial-3/Bolt-benchmarks.html) | 2026-12-15 14:04:33 | 42/44 | 36/38 | 6/6 | 16.7917 | 49.6558 |
| [Trial 4](trial-4/Bolt-benchmarks.html) | 2026-12-15 14:04:49 | 42/44 | 36/38 | 6/6 | 17.4997 | 26.8910 |
| [Trial 5](trial-5/Bolt-benchmarks.html) | 2026-12-15 14:05:04 | 43/44 | 37/38 | 6/6 | 17.6311 | 47.4381 |

Removing one guest at a time tests the sensitivity of the pooled ranking. The four-guest subsets overlap.

| Guest omitted | Bolt wins | Bolt shell p99 (ms) | Kiri shell p99 (ms) |
| --- | ---: | ---: | ---: |
| 1 | 43/44 | 17.4607 | 44.2388 |
| 2 | 43/44 | 17.7957 | 44.2388 |
| 3 | 44/44 | 17.6311 | 31.7640 |
| 4 | 43/44 | 17.6311 | 44.2388 |
| 5 | 43/44 | 17.4997 | 30.5754 |

## All ties and losses

| Sample | Metric | Outcome | Bolt | Kiri Lite |
| --- | --- | --- | ---: | ---: |
| Combined | No-op API, 8 clients p99 (ms) | Loss | 49.446541 | 27.873792 |
| Trial 3 | No-op API, 8 clients p95 (ms) | Loss | 49.446541 | 25.434083 |
| Trial 3 | No-op API, 8 clients p99 (ms) | Loss | 61.605041 | 37.216375 |
| Trial 4 | No-op API serial p99 (ms) | Loss | 3.965708 | 3.710292 |
| Trial 4 | Shell check API serial p99 (ms) | Loss | 4.599167 | 2.332000 |
| Trial 5 | No-op API serial p99 (ms) | Loss | 4.771166 | 4.656875 |
| Omit trial 1 | No-op API, 8 clients p99 (ms) | Loss | 51.501083 | 26.869541 |
| Omit trial 2 | No-op API, 8 clients p99 (ms) | Loss | 51.501083 | 28.261709 |
| Omit trial 4 | No-op API, 8 clients p99 (ms) | Loss | 51.501083 | 28.261709 |
| Omit trial 5 | No-op API, 8 clients p99 (ms) | Loss | 51.501083 | 28.261709 |

## Pooled API and CLI measurements

| Workload | Interface | Bolt p99 (ms) | Kiri p99 (ms) | Bolt jobs/s | Kiri jobs/s |
| --- | --- | ---: | ---: | ---: | ---: |
| No-op | API serial | 3.9657 | 6.2513 | — | — |
| No-op | CLI serial | 1.7870 | 17.0583 | — | — |
| No-op | API, 1 client | 3.1423 | 8.5013 | 1,003.5 | 477.9 |
| No-op | API, 2 clients | 5.5070 | 15.3052 | 1,289.7 | 581.1 |
| No-op | API, 4 clients | 10.8137 | 19.1458 | 1,451.3 | 668.2 |
| No-op | API, 8 clients | 49.4465 | 27.8738 | 1,442.0 | 631.7 |
| Shell check | API serial | 4.0626 | 6.6839 | — | — |
| Shell check | CLI serial | 1.8560 | 14.8811 | — | — |
| Shell check | API, 1 client | 3.3140 | 6.2638 | 918.1 | 465.8 |
| Shell check | API, 2 clients | 4.8710 | 15.6560 | 1,278.3 | 567.8 |
| Shell check | API, 4 clients | 8.7156 | 18.4372 | 1,500.5 | 649.4 |
| Shell check | API, 8 clients | 17.6311 | 35.6985 | 1,588.5 | 581.6 |

Each serial row pools 500 jobs per engine. Each fixed-client API row pools 1,500 jobs per engine. The checker compares median, p95 and p99 for each of twelve rows plus throughput for eight fixed-client rows. Lower latency and higher throughput win. Ties do not count as wins.

## Method and reproduction

Each fresh guest used four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and LinuxKit 6.12.76 on one Apple M4 Max. Probes confirmed the default tunnel setting and nine fallback tunnel devices alongside loopback in each guest. Both engines used the same cached Alpine layer, with external networking disabled. The commands were a no-op and a shell write and readback check. Each API timer ran through the container removal acknowledgement. The CLI timer included process startup and captured output. These short jobs exclude image downloads, VM boot time and the time to reclaim all resources after a run. Rankings on one host cannot establish a universal advantage.

For a new run, follow the [native guide](../../../docs/benchmarking.md) in each of five fresh guests with both daemons running, the same images and the settings below. The three 100-job blocks per client count and workload use five warmups per worker in each block.

```bash
DOCKER_SOCKET=none RUNS=100 WARMUPS=5 REPEATS=3 LEVELS=1,2,4,8 bash bench/native.sh
```

To recompute the scores using the published observations, run these commands in Bash at the repository root. The strict checker exits with status 1 for any tie or loss in a guest, the pool or a four-guest subset.

```bash
dir=results/0.3-dev.11/head-to-head
python3 bench/check_lead.py "$dir"/trial-{1..5} --peer kiri --repeatability
python3 bench/native_report.py "$dir"/trial-1 --combine "$dir"/trial-{2..5} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' \
  --output "$dir"/Bolt-benchmarks.html
```
