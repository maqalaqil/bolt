# Sustained API load against Kiri Lite

Bolt 0.3.0-dev.14 led Kiri Lite 0.3.3 in **39/40 pooled comparisons**, including **8/8 p99** and **7/8 maximum latency** comparisons. All three fresh guests contributed to the **57,600 timed jobs**, with 28,800 per engine. The lowest score across the seven checks was 39/40. The exceptions below include individual guests and omissions.

[All measurements by sample](details.md) · [Unrounded comparisons](summary.json) · [Setup and hashes](setup.json) · [File checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/8208459544e5534d4a26e087129bd52a7d829377)

## Strict wins by sample

Each column counts Bolt wins across two commands and four client counts. Higher throughput and lower latency win. Max is the slowest observed job. Ties count as no lead. Removing one guest at a time checks sensitivity. The resulting subsets overlap and provide no additional independent trials.

| Sample | Jobs/s | Median | p95 | p99 | Max | All |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Guest 1 | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 | 40/40 |
| Guest 2 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Guest 3 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Omit guest 1 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Omit guest 2 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Omit guest 3 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |

## Pooled measurements

Each cell lists **Bolt / Kiri Lite** for 3,600 timed jobs per engine. Rates use total jobs divided by total timed block duration. Latency percentiles use nearest ranks over individual jobs. Scores use unrounded values.

| Command | Clients | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 1,174.7 / 513.4 | 0.7256 / 1.7775 | 1.7446 / 2.6488 | 2.2777 / 5.6435 | 6.3317 / 8.9750 |
| No-op | 2 | 1,256.2 / 621.9 | 1.4976 / 2.9314 | 2.7367 / 6.3342 | 3.7359 / 8.1094 | 9.4809 / 9.7980 |
| No-op | 4 | 1,280.1 / 716.0 | 3.0511 / 5.0345 | 4.6044 / 10.0617 | 6.3472 / 11.4405 | 10.7238 / 13.2569 |
| No-op | 8 | 1,309.5 / 730.3 | 6.1891 / 10.1562 | 7.8213 / 15.6055 | 9.1097 / 16.9975 | 13.6614 / 21.1019 |
| Shell check | 1 | 1,169.5 / 497.6 | 0.7047 / 1.8685 | 1.7622 / 2.6002 | 2.3509 / 5.4225 | 7.5383 / 8.2380 |
| Shell check | 2 | 1,234.0 / 639.0 | 1.4940 / 2.8358 | 2.7716 / 6.1794 | 3.9263 / 7.8864 | 34.0770 / 9.5250 |
| Shell check | 4 | 1,304.9 / 709.1 | 3.0224 / 5.1376 | 4.4183 / 9.9902 | 5.7387 / 11.1194 | 9.2653 / 12.3153 |
| Shell check | 8 | 1,312.9 / 728.2 | 6.1868 / 10.2161 | 7.8643 / 15.3895 | 9.1729 / 16.3896 | 13.0921 / 18.0284 |

## Every tie and loss

Latencies are in milliseconds. Throughput is in jobs per second. A single slow job can affect several overlapping subsets.

| Sample | Command | Clients | Metric | Outcome | Bolt | Kiri Lite |
| --- | --- | ---: | --- | --- | ---: | ---: |
| Combined | Shell check | 2 | Max | Loss | 34.077000 | 9.525000 |
| Guest 2 | Shell check | 1 | Max | Loss | 7.538333 | 6.740292 |
| Guest 3 | Shell check | 2 | Max | Loss | 34.077000 | 9.525000 |
| Omit guest 1 | Shell check | 2 | Max | Loss | 34.077000 | 9.525000 |
| Omit guest 2 | Shell check | 2 | Max | Loss | 34.077000 | 9.525000 |
| Omit guest 3 | Shell check | 1 | Max | Loss | 7.538333 | 6.888625 |

## Guest observations

| Guest | Start UTC | Jobs | Raw samples | HTML |
| --- | --- | ---: | --- | --- |
| 1 | 2026-12-15 16:04:27 | 19,200 | [JSON](trial-1/throughput.json) | [Report](trial-1/throughput.html) |
| 2 | 2026-12-15 16:09:30 | 19,200 | [JSON](trial-2/throughput.json) | [Report](trial-2/throughput.html) |
| 3 | 2026-12-15 16:21:55 | 19,200 | [JSON](trial-3/throughput.json) | [Report](trial-3/throughput.html) |

## Method and reproduction

The nine fresh guests ran sequentially on one Apple M4 Max. Each round used one three-engine short-job guest and one sustained guest per peer. The first round ran short jobs, Kiri and Docker. The next ran Kiri, Docker and short jobs. The final round ran Docker, short jobs and Kiri. Only the three Bolt versus Kiri Lite sustained guests contribute here. The Docker daemon remained available but received no timed requests in these guests.

Each guest used four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and LinuxKit 6.12.76 with the default tunnel setting. Both engines used the same cached Alpine layer with external networking disabled. The commands were a no-op and a shell write and readback check.

The benchmark rotated the first engine across commands and client counts. Each block ran 1,200 timed jobs after five untimed warmups per worker. Each worker started the next job after removal acknowledgement. A pause of at least 500 ms followed every block. The API timer spans create, start, wait and removal over a Unix socket. It excludes VM startup, image pulls, pauses and later reclamation. Deferred work may still affect subsequent jobs. Results on one host cannot establish a universal ranking.

See the [timing wrapper](guest_measure.py), [driver](../../../bench/throughput.py) and [benchmark guide](../../../docs/benchmarking.md). Run the following in Bash from the repository root to check the observations. Adding `--strict` makes any tie or loss return status 1.

```bash
d=results/0.3-dev.14/stress
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_sustained.py "$d"/trial-{1..3} --peer kiri
```
