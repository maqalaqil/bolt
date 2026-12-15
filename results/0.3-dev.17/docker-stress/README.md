# Sustained API load against Docker

Bolt 0.3.0-dev.17 led Docker Engine 29.10.2 in **40/40 pooled comparisons**, including **8/8 p99** and **8/8 maximum latency** comparisons. All three fresh guests contributed to the **57,600 timed jobs**, with 28,800 per engine. Bolt also led all 40 comparisons in each guest and each two-guest subset.

[All measurements by sample](details.md) · [Unrounded comparisons](summary.json) · [Setup and hashes](setup.json) · [File checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/8df714a7eced9b55c4661c3f708013360c318a38)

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
| No-op | 1 | 1,116.1 / 19.8 | 0.7308 / 50.7132 | 1.8152 / 61.1680 | 3.0804 / 67.7271 | 23.6076 / 111.2669 |
| No-op | 2 | 1,235.5 / 41.5 | 1.5252 / 47.4085 | 2.7342 / 60.8122 | 4.3938 / 67.5196 | 17.8983 / 141.3665 |
| No-op | 4 | 1,286.8 / 73.8 | 3.0456 / 53.1914 | 4.6375 / 66.6152 | 6.0573 / 76.9935 | 10.7767 / 130.9591 |
| No-op | 8 | 1,276.1 / 90.4 | 6.2899 / 84.9521 | 8.0347 / 121.1238 | 10.7642 / 159.5436 | 18.6170 / 248.2540 |
| Shell check | 1 | 1,163.0 / 20.0 | 0.6726 / 50.0270 | 1.7545 / 60.4933 | 2.4596 / 65.6586 | 6.9835 / 152.5816 |
| Shell check | 2 | 1,255.5 / 40.6 | 1.4981 / 48.3099 | 2.7786 / 61.3308 | 3.7362 / 72.8427 | 7.4636 / 177.3044 |
| Shell check | 4 | 1,301.8 / 74.8 | 3.0337 / 52.4857 | 4.5796 / 67.3674 | 5.9111 / 77.3895 | 10.1507 / 137.5307 |
| Shell check | 8 | 1,315.7 / 91.9 | 6.1853 / 85.2109 | 7.9790 / 112.2268 | 9.5316 / 130.6923 | 14.4990 / 177.2484 |

## Every tie and loss

Latencies are in milliseconds. Throughput is in jobs per second. A single slow job can affect several overlapping subsets.

No ties or losses across these checks.

## Guest observations

| Guest | Start UTC | Jobs | Raw samples | HTML |
| --- | --- | ---: | --- | --- |
| 1 | 2026-12-15 19:25:59 | 19,200 | [JSON](trial-1/throughput.json) | [Report](trial-1/throughput.html) |
| 2 | 2026-12-15 19:30:57 | 19,200 | [JSON](trial-2/throughput.json) | [Report](trial-2/throughput.html) |
| 3 | 2026-12-15 19:36:53 | 19,200 | [JSON](trial-3/throughput.json) | [Report](trial-3/throughput.html) |

## Method and reproduction

The nine fresh guests ran sequentially on one Apple M4 Max. Each round used one three-engine short-job guest and one sustained guest per peer. The first round ran short jobs, Kiri and Docker. The next ran Kiri, Docker and short jobs. The final round ran Docker, short jobs and Kiri. Only the three Bolt versus Docker sustained guests contribute here. The Kiri Lite daemon remained available but received no timed requests in these guests.

Each guest used four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and LinuxKit 6.12.76 with the default tunnel setting. Both engines used the same cached Alpine layer with external networking disabled. The commands were a no-op and a shell write and readback check.

The benchmark rotated the first engine across commands and client counts. Each block ran 1,200 timed jobs after five untimed warmups per worker. Each worker started the next job after removal acknowledgement. A pause of at least 500 ms followed every block. The API timer spans create, start, wait and removal over a Unix socket. It excludes VM startup, image pulls, pauses and later reclamation. Deferred work may still affect subsequent jobs. Results on one host cannot establish a universal ranking.

See the [timing wrapper](guest_measure.py), [driver](../../../bench/throughput.py) and [benchmark guide](../../../docs/benchmarking.md). Run the following in Bash from the repository root to check the observations. Adding `--strict` makes any tie or loss return status 1.

```bash
d=results/0.3-dev.17/docker-stress
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_sustained.py "$d"/trial-{1..3} --peer docker
```
