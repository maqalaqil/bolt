# Sustained API load against Docker

Bolt 0.3.0-dev.14 led Docker Engine 29.10.2 in **40/40 pooled comparisons**, including **8/8 p99** and **8/8 maximum latency** comparisons. All three fresh guests contributed to the **57,600 timed jobs**, with 28,800 per engine. Bolt also led all 40 comparisons in each guest and each two-guest subset.

[All measurements by sample](details.md) · [Unrounded comparisons](summary.json) · [Setup and hashes](setup.json) · [File checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/8208459544e5534d4a26e087129bd52a7d829377)

## Strict wins by sample

Each column counts Bolt wins across two commands and four client counts. Higher throughput and lower latency win. Max is the slowest observed job. Ties count as no lead. Removing one guest at a time checks sensitivity. The resulting subsets overlap and provide no additional independent trials.

| Sample | Jobs/s | Median | p95 | p99 | Max | All |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 | 40/40 |
| Guest 1 | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 | 40/40 |
| Guest 2 | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 | 40/40 |
| Guest 3 | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 | 40/40 |
| Omit guest 1 | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 | 40/40 |
| Omit guest 2 | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 | 40/40 |
| Omit guest 3 | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 | 40/40 |

## Pooled measurements

Each cell lists **Bolt / Docker** for 3,600 timed jobs per engine. Rates use total jobs divided by total timed block duration. Latency percentiles use nearest ranks over individual jobs. Scores use unrounded values.

| Command | Clients | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 1,171.7 / 19.8 | 0.7338 / 50.7439 | 1.7655 / 60.6904 | 2.3568 / 65.8815 | 5.3337 / 94.2243 |
| No-op | 2 | 1,237.8 / 42.2 | 1.5553 / 46.6128 | 2.7415 / 59.1152 | 3.7054 / 64.8887 | 8.8374 / 99.2118 |
| No-op | 4 | 1,284.7 / 74.6 | 3.0376 / 52.6591 | 4.6492 / 66.9612 | 6.4702 / 77.7332 | 13.5853 / 107.9133 |
| No-op | 8 | 1,311.2 / 90.9 | 6.1689 / 86.5873 | 7.8532 / 111.3639 | 9.0371 / 128.7632 | 11.2311 / 253.3948 |
| Shell check | 1 | 1,158.5 / 19.9 | 0.7096 / 50.5330 | 1.7662 / 60.1508 | 2.4621 / 66.0375 | 5.0340 / 109.9513 |
| Shell check | 2 | 1,261.9 / 40.4 | 1.4781 / 48.7911 | 2.7560 / 62.5055 | 3.8590 / 71.7276 | 8.4054 / 105.2543 |
| Shell check | 4 | 1,260.6 / 77.3 | 3.0111 / 50.9283 | 5.0707 / 64.0533 | 7.6410 / 70.9826 | 33.6273 / 135.4236 |
| Shell check | 8 | 1,317.8 / 92.2 | 6.1327 / 85.2796 | 7.7114 / 110.6222 | 9.0744 / 124.1714 | 15.6937 / 203.1302 |

## Every tie and loss

Latencies are in milliseconds. Throughput is in jobs per second. A single slow job can affect several overlapping subsets.

No ties or losses across these checks.

## Guest observations

| Guest | Start UTC | Jobs | Raw samples | HTML |
| --- | --- | ---: | --- | --- |
| 1 | 2026-12-15 16:05:02 | 19,200 | [JSON](trial-1/throughput.json) | [Report](trial-1/throughput.html) |
| 2 | 2026-12-15 16:10:05 | 19,200 | [JSON](trial-2/throughput.json) | [Report](trial-2/throughput.html) |
| 3 | 2026-12-15 16:16:00 | 19,200 | [JSON](trial-3/throughput.json) | [Report](trial-3/throughput.html) |

## Method and reproduction

The nine fresh guests ran sequentially on one Apple M4 Max. Each round used one three-engine short-job guest and one sustained guest per peer. The first round ran short jobs, Kiri and Docker. The next ran Kiri, Docker and short jobs. The final round ran Docker, short jobs and Kiri. Only the three Bolt versus Docker sustained guests contribute here. The Kiri Lite daemon remained available but received no timed requests in these guests.

Each guest used four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and LinuxKit 6.12.76 with the default tunnel setting. Both engines used the same cached Alpine layer with external networking disabled. The commands were a no-op and a shell write and readback check.

The benchmark rotated the first engine across commands and client counts. Each block ran 1,200 timed jobs after five untimed warmups per worker. Each worker started the next job after removal acknowledgement. A pause of at least 500 ms followed every block. The API timer spans create, start, wait and removal over a Unix socket. It excludes VM startup, image pulls, pauses and later reclamation. Deferred work may still affect subsequent jobs. Results on one host cannot establish a universal ranking.

See the [timing wrapper](guest_measure.py), [driver](../../../bench/throughput.py) and [benchmark guide](../../../docs/benchmarking.md). Run the following in Bash from the repository root to check the observations. Adding `--strict` makes any tie or loss return status 1.

```bash
d=results/0.3-dev.14/docker-stress
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_sustained.py "$d"/trial-{1..3} --peer docker
```
