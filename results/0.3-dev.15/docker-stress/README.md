# Sustained API load against Docker

Bolt 0.3.0-dev.15 led Docker Engine 29.10.2 in **40/40 pooled comparisons**, including **8/8 p99** and **8/8 maximum latency** comparisons. All three fresh guests contributed to the **57,600 timed jobs**, with 28,800 per engine. Bolt also led all 40 comparisons in each guest and each two-guest subset.

[All measurements by sample](details.md) · [Unrounded comparisons](summary.json) · [Setup and hashes](setup.json) · [File checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/8efd363007070ca088c064e4e12b41cc70ebd0ce)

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
| No-op | 1 | 1,190.7 / 20.2 | 0.7265 / 49.6404 | 1.7708 / 59.0969 | 2.2666 / 64.1317 | 5.3932 / 143.4525 |
| No-op | 2 | 1,231.2 / 42.3 | 1.4874 / 46.3627 | 2.8236 / 59.8106 | 4.2995 / 66.0916 | 50.4273 / 102.5536 |
| No-op | 4 | 1,291.0 / 72.6 | 3.0496 / 53.1497 | 4.5988 / 72.6685 | 5.8275 / 82.4538 | 10.8422 / 124.5983 |
| No-op | 8 | 1,303.6 / 89.5 | 6.2516 / 84.4051 | 7.9010 / 132.1033 | 8.9638 / 159.1174 | 13.0996 / 227.4114 |
| Shell check | 1 | 1,181.2 / 19.3 | 0.6851 / 50.7182 | 1.7310 / 62.9369 | 2.5648 / 91.2880 | 9.4611 / 519.7725 |
| Shell check | 2 | 1,242.9 / 40.9 | 1.4802 / 47.8128 | 2.8043 / 61.6419 | 3.8807 / 76.3975 | 8.8624 / 165.9514 |
| Shell check | 4 | 1,269.2 / 70.2 | 3.0405 / 53.7567 | 4.9079 / 79.6489 | 7.3157 / 99.5460 | 15.1236 / 146.7985 |
| Shell check | 8 | 1,303.3 / 92.1 | 6.2090 / 84.7277 | 8.0373 / 112.5044 | 9.8840 / 129.9900 | 15.9302 / 170.9822 |

## Every tie and loss

Latencies are in milliseconds. Throughput is in jobs per second. A single slow job can affect several overlapping subsets.

No ties or losses across these checks.

## Guest observations

| Guest | Start UTC | Jobs | Raw samples | HTML |
| --- | --- | ---: | --- | --- |
| 1 | 2026-12-15 17:09:12 | 19,200 | [JSON](trial-1/throughput.json) | [Report](trial-1/throughput.html) |
| 2 | 2026-12-15 17:14:04 | 19,200 | [JSON](trial-2/throughput.json) | [Report](trial-2/throughput.html) |
| 3 | 2026-12-15 17:20:05 | 19,200 | [JSON](trial-3/throughput.json) | [Report](trial-3/throughput.html) |

## Method and reproduction

The nine fresh guests ran sequentially on one Apple M4 Max. Each round used one three-engine short-job guest and one sustained guest per peer. The first round ran short jobs, Kiri and Docker. The next ran Kiri, Docker and short jobs. The final round ran Docker, short jobs and Kiri. Only the three Bolt versus Docker sustained guests contribute here. The Kiri Lite daemon remained available but received no timed requests in these guests.

Each guest used four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and LinuxKit 6.12.76 with the default tunnel setting. Both engines used the same cached Alpine layer with external networking disabled. The commands were a no-op and a shell write and readback check.

The benchmark rotated the first engine across commands and client counts. Each block ran 1,200 timed jobs after five untimed warmups per worker. Each worker started the next job after removal acknowledgement. A pause of at least 500 ms followed every block. The API timer spans create, start, wait and removal over a Unix socket. It excludes VM startup, image pulls, pauses and later reclamation. Deferred work may still affect subsequent jobs. Results on one host cannot establish a universal ranking.

See the [timing wrapper](guest_measure.py), [driver](../../../bench/throughput.py) and [benchmark guide](../../../docs/benchmarking.md). Run the following in Bash from the repository root to check the observations. Adding `--strict` makes any tie or loss return status 1.

```bash
d=results/0.3-dev.15/docker-stress
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_sustained.py "$d"/trial-{1..3} --peer docker
```
