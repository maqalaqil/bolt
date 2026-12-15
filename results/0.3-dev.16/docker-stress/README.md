# Sustained API load against Docker

Bolt 0.3.0-dev.16 led Docker Engine 29.10.2 in **40/40 pooled comparisons**, including **8/8 p99** and **8/8 maximum latency** comparisons. All three fresh guests contributed to the **57,600 timed jobs**, with 28,800 per engine. Bolt also led all 40 comparisons in each guest and each two-guest subset.

[All measurements by sample](details.md) · [Unrounded comparisons](summary.json) · [Setup and hashes](setup.json) · [File checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/3770c53cb721d05fd10309570f60404497b3430c)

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
| No-op | 1 | 1,090.7 / 17.8 | 0.7749 / 55.1334 | 1.8339 / 69.7269 | 2.8027 / 97.0191 | 22.6343 / 201.5175 |
| No-op | 2 | 1,214.1 / 36.0 | 1.5520 / 54.4059 | 2.9240 / 72.1219 | 4.1974 / 92.1891 | 9.1433 / 170.0592 |
| No-op | 4 | 1,283.3 / 61.6 | 3.0331 / 63.2823 | 4.7691 / 81.7689 | 6.2520 / 99.2446 | 12.2741 / 191.1620 |
| No-op | 8 | 1,302.9 / 76.5 | 6.1138 / 102.2831 | 8.3615 / 132.2536 | 9.7386 / 162.8887 | 12.7791 / 253.4697 |
| Shell check | 1 | 942.0 / 18.5 | 0.8919 / 53.8944 | 2.0011 / 65.4048 | 3.3345 / 72.8238 | 53.8456 / 120.8582 |
| Shell check | 2 | 1,194.4 / 36.7 | 1.5313 / 53.6253 | 3.0305 / 67.1359 | 5.1885 / 77.9507 | 9.6276 / 139.8384 |
| Shell check | 4 | 1,270.4 / 61.8 | 3.0189 / 63.0821 | 5.0325 / 79.9028 | 7.1356 / 97.3269 | 11.0575 / 162.2532 |
| Shell check | 8 | 1,311.7 / 74.6 | 6.0786 / 103.9657 | 8.0548 / 140.7002 | 9.6297 / 185.4658 | 17.6447 / 269.8805 |

## Every tie and loss

Latencies are in milliseconds. Throughput is in jobs per second. A single slow job can affect several overlapping subsets.

No ties or losses across these checks.

## Guest observations

| Guest | Start UTC | Jobs | Raw samples | HTML |
| --- | --- | ---: | --- | --- |
| 1 | 2026-12-15 18:15:32 | 19,200 | [JSON](trial-1/throughput.json) | [Report](trial-1/throughput.html) |
| 2 | 2026-12-15 18:20:57 | 19,200 | [JSON](trial-2/throughput.json) | [Report](trial-2/throughput.html) |
| 3 | 2026-12-15 18:27:49 | 19,200 | [JSON](trial-3/throughput.json) | [Report](trial-3/throughput.html) |

## Method and reproduction

The nine fresh guests ran sequentially on one Apple M4 Max. Each round used one three-engine short-job guest and one sustained guest per peer. The first round ran short jobs, Kiri and Docker. The next ran Kiri, Docker and short jobs. The final round ran Docker, short jobs and Kiri. Only the three Bolt versus Docker sustained guests contribute here. The Kiri Lite daemon remained available but received no timed requests in these guests.

Each guest used four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and LinuxKit 6.12.76 with the default tunnel setting. Both engines used the same cached Alpine layer with external networking disabled. The commands were a no-op and a shell write and readback check.

The benchmark rotated the first engine across commands and client counts. Each block ran 1,200 timed jobs after five untimed warmups per worker. Each worker started the next job after removal acknowledgement. A pause of at least 500 ms followed every block. The API timer spans create, start, wait and removal over a Unix socket. It excludes VM startup, image pulls, pauses and later reclamation. Deferred work may still affect subsequent jobs. Results on one host cannot establish a universal ranking.

See the [timing wrapper](guest_measure.py), [driver](../../../bench/throughput.py) and [benchmark guide](../../../docs/benchmarking.md). Run the following in Bash from the repository root to check the observations. Adding `--strict` makes any tie or loss return status 1.

```bash
d=results/0.3-dev.16/docker-stress
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_sustained.py "$d"/trial-{1..3} --peer docker
```
