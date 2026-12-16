# Sustained API load against Kiri Lite

Bolt 0.3.0-dev.21 led Kiri Lite 0.3.3 in **35/40 pooled comparisons**, including **7/8 p99** and **5/8 maximum latency** comparisons. All three fresh guests contributed to the **57,600 timed jobs**, with 28,800 per engine. The lowest score across the seven checks was 29/40. The exceptions below include individual guests and omissions.

[All measurements by sample](details.md) · [Unrounded comparisons](summary.json) · [Setup and hashes](setup.json) · [File checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/c8d0ea10df5e9c1997d4124af0097997a09b3a84)

## Strict wins by sample

Each column counts Bolt wins across two commands and four client counts. Higher throughput and lower latency win. Max is the slowest observed job. Ties count as no lead. Removing one guest at a time checks sensitivity. The resulting subsets overlap and provide no additional independent trials.

| Sample | Jobs/s | Median | p95 | p99 | Max | All |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 8/8 | 8/8 | 7/8 | 7/8 | 5/8 | 35/40 |
| Guest 1 | 8/8 | 8/8 | 6/8 | 5/8 | 5/8 | 32/40 |
| Guest 2 | 7/8 | 7/8 | 6/8 | 6/8 | 3/8 | 29/40 |
| Guest 3 | 8/8 | 8/8 | 6/8 | 5/8 | 5/8 | 32/40 |
| Omit guest 1 | 7/8 | 8/8 | 6/8 | 6/8 | 3/8 | 30/40 |
| Omit guest 2 | 8/8 | 8/8 | 7/8 | 6/8 | 6/8 | 35/40 |
| Omit guest 3 | 7/8 | 8/8 | 7/8 | 7/8 | 5/8 | 34/40 |

## Pooled measurements

Each cell lists **Bolt / Kiri Lite** for 3,600 timed jobs per engine. Rates use total jobs divided by total timed block duration. Latency percentiles use nearest ranks over individual jobs. Scores use unrounded values.

| Command | Clients | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 249.9 / 148.5 | 2.6496 / 3.1956 | 10.0302 / 19.5089 | 18.7448 / 38.0230 | 95.5985 / 190.0213 |
| No-op | 2 | 553.7 / 282.1 | 2.5449 / 4.4074 | 9.0343 / 19.7750 | 16.5538 / 39.8073 | 56.0685 / 79.4453 |
| No-op | 4 | 647.4 / 415.9 | 4.8350 / 7.7280 | 13.0445 / 19.7222 | 19.7206 / 41.4525 | 125.6726 / 121.1333 |
| No-op | 8 | 438.1 / 426.3 | 10.5305 / 16.8455 | 58.0821 / 31.2204 | 120.1515 / 57.3090 | 265.8670 / 109.1264 |
| Shell check | 1 | 224.4 / 151.0 | 2.3827 / 3.2268 | 12.4573 / 15.1665 | 23.4292 / 34.0630 | 75.4197 / 233.8779 |
| Shell check | 2 | 482.0 / 325.5 | 2.9246 / 4.7020 | 9.4732 / 13.6927 | 19.8380 / 23.0735 | 133.1065 / 191.0487 |
| Shell check | 4 | 536.8 / 398.3 | 5.2829 / 8.3509 | 17.6586 / 17.7141 | 40.0099 / 41.1899 | 131.3645 / 64.6264 |
| Shell check | 8 | 363.8 / 123.8 | 13.1786 / 24.2193 | 71.5237 / 230.1475 | 153.7081 / 449.8163 | 369.4542 / 1137.4993 |

## Every tie and loss

Latencies are in milliseconds. Throughput is in jobs per second. A single slow job can affect several overlapping subsets.

| Sample | Command | Clients | Metric | Outcome | Bolt | Kiri Lite |
| --- | --- | ---: | --- | --- | ---: | ---: |
| Combined | No-op | 4 | Max | Loss | 125.672625 | 121.133292 |
| Combined | No-op | 8 | p95 | Loss | 58.082125 | 31.220375 |
| Combined | No-op | 8 | p99 | Loss | 120.151542 | 57.309000 |
| Combined | No-op | 8 | Max | Loss | 265.867000 | 109.126375 |
| Combined | Shell check | 4 | Max | Loss | 131.364542 | 64.626375 |
| Guest 1 | No-op | 4 | p99 | Loss | 17.151542 | 15.354000 |
| Guest 1 | No-op | 8 | p95 | Loss | 53.269583 | 28.394000 |
| Guest 1 | No-op | 8 | p99 | Loss | 156.522542 | 68.111125 |
| Guest 1 | No-op | 8 | Max | Loss | 252.803125 | 109.126375 |
| Guest 1 | Shell check | 2 | Max | Loss | 48.575541 | 41.207083 |
| Guest 1 | Shell check | 4 | p95 | Loss | 20.817417 | 15.277291 |
| Guest 1 | Shell check | 4 | p99 | Loss | 40.290625 | 32.584167 |
| Guest 1 | Shell check | 4 | Max | Loss | 66.414333 | 41.189917 |
| Guest 2 | No-op | 1 | Max | Loss | 39.957916 | 20.690875 |
| Guest 2 | No-op | 2 | p95 | Loss | 10.568375 | 7.214375 |
| Guest 2 | No-op | 2 | p99 | Loss | 17.732125 | 8.733500 |
| Guest 2 | No-op | 2 | Max | Loss | 34.842584 | 21.216834 |
| Guest 2 | No-op | 4 | Max | Loss | 125.672625 | 121.133292 |
| Guest 2 | No-op | 8 | Jobs/s | Loss | 283.069710 | 489.294749 |
| Guest 2 | No-op | 8 | Median | Loss | 18.411125 | 15.773229 |
| Guest 2 | No-op | 8 | p95 | Loss | 77.847459 | 20.485000 |
| Guest 2 | No-op | 8 | p99 | Loss | 137.437208 | 30.356125 |
| Guest 2 | No-op | 8 | Max | Loss | 265.867000 | 42.646666 |
| Guest 2 | Shell check | 4 | Max | Loss | 72.247375 | 64.626375 |
| Guest 3 | No-op | 2 | p95 | Loss | 10.586542 | 7.674250 |
| Guest 3 | No-op | 2 | p99 | Loss | 18.584917 | 9.073000 |
| Guest 3 | No-op | 2 | Max | Loss | 56.068500 | 28.881667 |
| Guest 3 | Shell check | 1 | p99 | Loss | 13.122500 | 9.885916 |
| Guest 3 | Shell check | 1 | Max | Loss | 75.419750 | 26.682458 |
| Guest 3 | Shell check | 4 | p95 | Loss | 18.718958 | 11.745750 |
| Guest 3 | Shell check | 4 | p99 | Loss | 46.615917 | 13.079583 |
| Guest 3 | Shell check | 4 | Max | Loss | 131.364542 | 14.334000 |
| Omit guest 1 | No-op | 2 | p95 | Loss | 10.586125 | 7.403084 |
| Omit guest 1 | No-op | 2 | p99 | Loss | 18.584917 | 8.945834 |
| Omit guest 1 | No-op | 2 | Max | Loss | 56.068500 | 28.881667 |
| Omit guest 1 | No-op | 4 | Max | Loss | 125.672625 | 121.133292 |
| Omit guest 1 | No-op | 8 | Jobs/s | Loss | 428.100251 | 436.804892 |
| Omit guest 1 | No-op | 8 | p95 | Loss | 60.861708 | 32.717958 |
| Omit guest 1 | No-op | 8 | p99 | Loss | 115.106167 | 56.538250 |
| Omit guest 1 | No-op | 8 | Max | Loss | 265.867000 | 67.429458 |
| Omit guest 1 | Shell check | 1 | Max | Loss | 75.419750 | 45.611125 |
| Omit guest 1 | Shell check | 4 | Max | Loss | 131.364542 | 64.626375 |
| Omit guest 2 | No-op | 8 | p99 | Loss | 81.918500 | 60.801792 |
| Omit guest 2 | No-op | 8 | Max | Loss | 252.803125 | 109.126375 |
| Omit guest 2 | Shell check | 4 | p95 | Loss | 19.544458 | 13.051583 |
| Omit guest 2 | Shell check | 4 | p99 | Loss | 43.010583 | 26.467583 |
| Omit guest 2 | Shell check | 4 | Max | Loss | 131.364542 | 41.189917 |
| Omit guest 3 | No-op | 4 | Max | Loss | 125.672625 | 121.133292 |
| Omit guest 3 | No-op | 8 | Jobs/s | Loss | 350.319835 | 444.134239 |
| Omit guest 3 | No-op | 8 | p95 | Loss | 70.291458 | 24.760291 |
| Omit guest 3 | No-op | 8 | p99 | Loss | 137.633416 | 50.060376 |
| Omit guest 3 | No-op | 8 | Max | Loss | 265.867000 | 109.126375 |
| Omit guest 3 | Shell check | 4 | Max | Loss | 72.247375 | 64.626375 |

## Guest observations

| Guest | Start UTC | Jobs | Raw samples | HTML |
| --- | --- | ---: | --- | --- |
| 1 | 2026-12-16 10:10:46 | 19,200 | [JSON](trial-1/throughput.json) | [Report](trial-1/throughput.html) |
| 2 | 2026-12-16 10:21:08 | 19,200 | [JSON](trial-2/throughput.json) | [Report](trial-2/throughput.html) |
| 3 | 2026-12-16 10:43:56 | 19,200 | [JSON](trial-3/throughput.json) | [Report](trial-3/throughput.html) |

## Method and reproduction

The nine fresh guests ran sequentially on one Apple M4 Max. Each round used one three-engine short-job guest and one sustained guest per peer. The first round ran short jobs, Kiri and Docker. The next ran Kiri, Docker and short jobs. The final round ran Docker, short jobs and Kiri. Only the three Bolt versus Kiri Lite sustained guests contribute here. The Docker daemon remained available but received no timed requests in these guests.

Each guest used four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and LinuxKit 6.12.76 with the default tunnel setting. Both engines used the same cached Alpine layer with external networking disabled. The commands were a no-op and a shell write and readback check.

The benchmark rotated the first engine across commands and client counts. Each block ran 1,200 timed jobs after five untimed warmups per worker. Each worker started the next job after removal acknowledgement. A pause of at least 500 ms followed every block. The API timer spans create, start, wait and removal over a Unix socket. It excludes VM startup, image pulls, pauses and later reclamation. Deferred work may still affect subsequent jobs. Results on one host cannot establish a universal ranking.

See the [timing wrapper](guest_measure.py), [driver](../../../bench/throughput.py) and [benchmark guide](../../../docs/benchmarking.md). Run the following in Bash from the repository root to check the observations. Adding `--strict` makes any tie or loss return status 1.

```bash
d=results/0.3-dev.21/stress
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_sustained.py "$d"/trial-{1..3} --peer kiri
```
