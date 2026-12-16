# Sustained API load against Docker

Bolt 0.3.0-dev.21 led Docker Engine 29.10.2 in **40/40 pooled comparisons**, including **8/8 p99** and **8/8 maximum latency** comparisons. All three fresh guests contributed to the **57,600 timed jobs**, with 28,800 per engine. Bolt also led all 40 comparisons in each guest and each two-guest subset.

[All measurements by sample](details.md) · [Unrounded comparisons](summary.json) · [Setup and hashes](setup.json) · [File checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/c8d0ea10df5e9c1997d4124af0097997a09b3a84)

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
| No-op | 1 | 245.9 / 10.3 | 2.5717 / 86.2781 | 9.3468 / 178.6201 | 33.5576 / 275.8987 | 175.9369 / 567.9386 |
| No-op | 2 | 336.8 / 25.7 | 3.3501 / 62.9733 | 18.7117 / 157.4469 | 36.1583 / 238.8798 | 74.9595 / 867.2867 |
| No-op | 4 | 619.8 / 38.9 | 4.4210 / 79.8523 | 15.4296 / 215.6728 | 33.5733 / 385.7087 | 229.4487 / 1686.7042 |
| No-op | 8 | 424.2 / 34.2 | 10.2061 / 138.0975 | 54.2530 / 582.9881 | 153.5193 / 761.8636 | 250.2813 / 1063.7252 |
| Shell check | 1 | 446.2 / 13.8 | 1.7362 / 59.1547 | 4.6420 / 100.5829 | 9.2124 / 157.6655 | 82.2405 / 30110.4357 |
| Shell check | 2 | 343.5 / 19.3 | 3.1996 / 65.6375 | 17.6882 / 233.5946 | 28.5210 / 431.6730 | 126.8013 / 1221.2231 |
| Shell check | 4 | 341.5 / 35.4 | 6.7181 / 77.7727 | 36.2256 / 264.9614 | 65.2253 / 435.0221 | 147.5922 / 688.9958 |
| Shell check | 8 | 369.5 / 48.6 | 13.8887 / 124.8936 | 60.6460 / 415.6743 | 122.7958 / 596.8728 | 335.4256 / 1319.1838 |

## Every tie and loss

Latencies are in milliseconds. Throughput is in jobs per second. A single slow job can affect several overlapping subsets.

No ties or losses across these checks.

## Guest observations

| Guest | Start UTC | Jobs | Raw samples | HTML |
| --- | --- | ---: | --- | --- |
| 1 | 2026-12-16 10:12:30 | 19,200 | [JSON](trial-1/throughput.json) | [Report](trial-1/throughput.html) |
| 2 | 2026-12-16 10:22:32 | 19,200 | [JSON](trial-2/throughput.json) | [Report](trial-2/throughput.html) |
| 3 | 2026-12-16 10:32:33 | 19,200 | [JSON](trial-3/throughput.json) | [Report](trial-3/throughput.html) |

## Method and reproduction

The nine fresh guests ran sequentially on one Apple M4 Max. Each round used one three-engine short-job guest and one sustained guest per peer. The first round ran short jobs, Kiri and Docker. The next ran Kiri, Docker and short jobs. The final round ran Docker, short jobs and Kiri. Only the three Bolt versus Docker sustained guests contribute here. The Kiri Lite daemon remained available but received no timed requests in these guests.

Each guest used four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and LinuxKit 6.12.76 with the default tunnel setting. Both engines used the same cached Alpine layer with external networking disabled. The commands were a no-op and a shell write and readback check.

The benchmark rotated the first engine across commands and client counts. Each block ran 1,200 timed jobs after five untimed warmups per worker. Each worker started the next job after removal acknowledgement. A pause of at least 500 ms followed every block. The API timer spans create, start, wait and removal over a Unix socket. It excludes VM startup, image pulls, pauses and later reclamation. Deferred work may still affect subsequent jobs. Results on one host cannot establish a universal ranking.

See the [timing wrapper](guest_measure.py), [driver](../../../bench/throughput.py) and [benchmark guide](../../../docs/benchmarking.md). Run the following in Bash from the repository root to check the observations. Adding `--strict` makes any tie or loss return status 1.

```bash
d=results/0.3-dev.21/docker-stress
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_sustained.py "$d"/trial-{1..3} --peer docker
```
