# Sustained API load against Kiri Lite

Bolt 0.3.0-dev.17 led Kiri Lite 0.3.3 in **37/40 pooled comparisons**, including **8/8 p99** and **5/8 maximum latency** comparisons. All three fresh guests contributed to the **57,600 timed jobs**, with 28,800 per engine. The lowest score across the seven checks was 34/40. The exceptions below include individual guests and omissions.

[All measurements by sample](details.md) · [Unrounded comparisons](summary.json) · [Setup and hashes](setup.json) · [File checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/8df714a7eced9b55c4661c3f708013360c318a38)

## Strict wins by sample

Each column counts Bolt wins across two commands and four client counts. Higher throughput and lower latency win. Max is the slowest observed job. Ties count as no lead. Removing one guest at a time checks sensitivity. The resulting subsets overlap and provide no additional independent trials.

| Sample | Jobs/s | Median | p95 | p99 | Max | All |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 8/8 | 8/8 | 8/8 | 8/8 | 5/8 | 37/40 |
| Guest 1 | 8/8 | 8/8 | 8/8 | 7/8 | 3/8 | 34/40 |
| Guest 2 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Guest 3 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Omit guest 1 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Omit guest 2 | 8/8 | 8/8 | 8/8 | 8/8 | 5/8 | 37/40 |
| Omit guest 3 | 8/8 | 8/8 | 8/8 | 8/8 | 3/8 | 35/40 |

## Pooled measurements

Each cell lists **Bolt / Kiri Lite** for 3,600 timed jobs per engine. Rates use total jobs divided by total timed block duration. Latency percentiles use nearest ranks over individual jobs. Scores use unrounded values.

| Command | Clients | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 1,133.3 / 439.7 | 0.7352 / 2.0140 | 1.7582 / 3.9959 | 2.6487 / 5.9797 | 10.9638 / 62.7779 |
| No-op | 2 | 1,188.4 / 607.7 | 1.4923 / 3.0180 | 3.0471 / 6.2823 | 4.7108 / 8.0058 | 49.6904 / 17.1546 |
| No-op | 4 | 1,271.1 / 643.9 | 3.0322 / 5.6244 | 4.7479 / 10.6290 | 6.5169 / 11.8334 | 31.0244 / 25.7224 |
| No-op | 8 | 1,293.3 / 600.2 | 6.2301 / 12.8453 | 8.0794 / 19.0625 | 9.6354 / 23.3592 | 12.4708 / 79.8616 |
| Shell check | 1 | 1,138.3 / 447.0 | 0.7154 / 2.1055 | 1.7133 / 3.0917 | 2.7100 / 5.8326 | 11.0633 / 11.2385 |
| Shell check | 2 | 1,227.7 / 605.0 | 1.5379 / 3.0328 | 2.8378 / 6.3291 | 3.8209 / 8.1027 | 7.2085 / 9.3730 |
| Shell check | 4 | 1,214.6 / 674.1 | 3.0356 / 5.4710 | 5.0525 / 10.0092 | 7.1778 / 11.2264 | 75.3137 / 16.3611 |
| Shell check | 8 | 1,312.1 / 664.6 | 6.1375 / 11.2526 | 7.9238 / 17.0478 | 9.6583 / 18.3560 | 22.3003 / 33.0794 |

## Every tie and loss

Latencies are in milliseconds. Throughput is in jobs per second. A single slow job can affect several overlapping subsets.

| Sample | Command | Clients | Metric | Outcome | Bolt | Kiri Lite |
| --- | --- | ---: | --- | --- | ---: | ---: |
| Combined | No-op | 2 | Max | Loss | 49.690375 | 17.154584 |
| Combined | No-op | 4 | Max | Loss | 31.024375 | 25.722417 |
| Combined | Shell check | 4 | Max | Loss | 75.313750 | 16.361125 |
| Guest 1 | No-op | 1 | Max | Loss | 8.120083 | 7.778250 |
| Guest 1 | No-op | 2 | Max | Loss | 49.690375 | 9.123542 |
| Guest 1 | No-op | 4 | Max | Loss | 31.024375 | 13.231584 |
| Guest 1 | Shell check | 1 | Max | Loss | 11.063333 | 9.466541 |
| Guest 1 | Shell check | 4 | p99 | Loss | 19.328875 | 11.798333 |
| Guest 1 | Shell check | 4 | Max | Loss | 75.313750 | 16.361125 |
| Guest 2 | No-op | 2 | Max | Loss | 11.591792 | 9.503625 |
| Guest 3 | Shell check | 8 | Max | Loss | 22.300292 | 17.765833 |
| Omit guest 1 | Shell check | 8 | Max | Loss | 22.300292 | 19.007000 |
| Omit guest 2 | No-op | 2 | Max | Loss | 49.690375 | 17.154584 |
| Omit guest 2 | No-op | 4 | Max | Loss | 31.024375 | 13.231584 |
| Omit guest 2 | Shell check | 4 | Max | Loss | 75.313750 | 16.361125 |
| Omit guest 3 | No-op | 1 | Max | Loss | 8.120083 | 7.778250 |
| Omit guest 3 | No-op | 2 | Max | Loss | 49.690375 | 9.503625 |
| Omit guest 3 | No-op | 4 | Max | Loss | 31.024375 | 25.722417 |
| Omit guest 3 | Shell check | 1 | Max | Loss | 11.063333 | 9.466541 |
| Omit guest 3 | Shell check | 4 | Max | Loss | 75.313750 | 16.361125 |

## Guest observations

| Guest | Start UTC | Jobs | Raw samples | HTML |
| --- | --- | ---: | --- | --- |
| 1 | 2026-12-15 19:25:20 | 19,200 | [JSON](trial-1/throughput.json) | [Report](trial-1/throughput.html) |
| 2 | 2026-12-15 19:30:22 | 19,200 | [JSON](trial-2/throughput.json) | [Report](trial-2/throughput.html) |
| 3 | 2026-12-15 19:43:05 | 19,200 | [JSON](trial-3/throughput.json) | [Report](trial-3/throughput.html) |

## Method and reproduction

The nine fresh guests ran sequentially on one Apple M4 Max. Each round used one three-engine short-job guest and one sustained guest per peer. The first round ran short jobs, Kiri and Docker. The next ran Kiri, Docker and short jobs. The final round ran Docker, short jobs and Kiri. Only the three Bolt versus Kiri Lite sustained guests contribute here. The Docker daemon remained available but received no timed requests in these guests.

Each guest used four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and LinuxKit 6.12.76 with the default tunnel setting. Both engines used the same cached Alpine layer with external networking disabled. The commands were a no-op and a shell write and readback check.

The benchmark rotated the first engine across commands and client counts. Each block ran 1,200 timed jobs after five untimed warmups per worker. Each worker started the next job after removal acknowledgement. A pause of at least 500 ms followed every block. The API timer spans create, start, wait and removal over a Unix socket. It excludes VM startup, image pulls, pauses and later reclamation. Deferred work may still affect subsequent jobs. Results on one host cannot establish a universal ranking.

See the [timing wrapper](guest_measure.py), [driver](../../../bench/throughput.py) and [benchmark guide](../../../docs/benchmarking.md). Run the following in Bash from the repository root to check the observations. Adding `--strict` makes any tie or loss return status 1.

```bash
d=results/0.3-dev.17/stress
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_sustained.py "$d"/trial-{1..3} --peer kiri
```
