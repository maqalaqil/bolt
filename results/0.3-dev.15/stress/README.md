# Sustained API load against Kiri Lite

Bolt 0.3.0-dev.15 led Kiri Lite 0.3.3 in **39/40 pooled comparisons**, including **8/8 p99** and **7/8 maximum latency** comparisons. All three fresh guests contributed to the **57,600 timed jobs**, with 28,800 per engine. The lowest score across the seven checks was 38/40. The exceptions below include individual guests and omissions.

[All measurements by sample](details.md) · [Unrounded comparisons](summary.json) · [Setup and hashes](setup.json) · [File checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/8efd363007070ca088c064e4e12b41cc70ebd0ce)

## Strict wins by sample

Each column counts Bolt wins across two commands and four client counts. Higher throughput and lower latency win. Max is the slowest observed job. Ties count as no lead. Removing one guest at a time checks sensitivity. The resulting subsets overlap and provide no additional independent trials.

| Sample | Jobs/s | Median | p95 | p99 | Max | All |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Guest 1 | 8/8 | 8/8 | 8/8 | 8/8 | 6/8 | 38/40 |
| Guest 2 | 8/8 | 8/8 | 8/8 | 7/8 | 7/8 | 38/40 |
| Guest 3 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Omit guest 1 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Omit guest 2 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Omit guest 3 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |

## Pooled measurements

Each cell lists **Bolt / Kiri Lite** for 3,600 timed jobs per engine. Rates use total jobs divided by total timed block duration. Latency percentiles use nearest ranks over individual jobs. Scores use unrounded values.

| Command | Clients | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 1,042.0 / 443.8 | 0.8332 / 1.8611 | 1.8548 / 4.5923 | 2.9397 / 6.8002 | 12.5466 / 56.0221 |
| No-op | 2 | 1,204.1 / 640.3 | 1.5139 / 2.7607 | 2.8575 / 6.1274 | 4.7969 / 7.8150 | 20.0738 / 11.0320 |
| No-op | 4 | 1,239.3 / 643.3 | 3.0311 / 5.6505 | 5.1276 / 10.7692 | 9.1302 / 12.9608 | 24.5321 / 52.4430 |
| No-op | 8 | 1,304.4 / 736.1 | 6.2273 / 10.0811 | 7.9553 / 15.6140 | 9.3782 / 18.9619 | 13.9093 / 30.2490 |
| Shell check | 1 | 1,135.6 / 461.9 | 0.7149 / 1.9799 | 1.7629 / 3.1195 | 2.5552 / 5.9748 | 10.4820 / 18.8623 |
| Shell check | 2 | 1,249.1 / 576.6 | 1.4580 / 3.1568 | 2.8359 / 6.6930 | 4.1890 / 8.4359 | 8.2978 / 22.6455 |
| Shell check | 4 | 1,299.8 / 683.0 | 3.0078 / 5.3432 | 4.5583 / 10.0459 | 5.9715 / 11.0086 | 19.7022 / 30.3468 |
| Shell check | 8 | 1,293.1 / 708.9 | 6.1442 / 10.5099 | 8.2453 / 15.4525 | 12.6435 / 16.7629 | 30.0591 / 42.6732 |

## Every tie and loss

Latencies are in milliseconds. Throughput is in jobs per second. A single slow job can affect several overlapping subsets.

| Sample | Command | Clients | Metric | Outcome | Bolt | Kiri Lite |
| --- | --- | ---: | --- | --- | ---: | ---: |
| Combined | No-op | 2 | Max | Loss | 20.073833 | 11.032000 |
| Guest 1 | No-op | 4 | Max | Loss | 14.798875 | 12.892750 |
| Guest 1 | Shell check | 8 | Max | Loss | 30.059125 | 18.863958 |
| Guest 2 | No-op | 4 | p99 | Loss | 13.707583 | 12.960750 |
| Guest 2 | Shell check | 1 | Max | Loss | 10.481959 | 7.099000 |
| Guest 3 | No-op | 2 | Max | Loss | 20.073833 | 11.032000 |
| Omit guest 1 | No-op | 2 | Max | Loss | 20.073833 | 11.032000 |
| Omit guest 2 | No-op | 2 | Max | Loss | 20.073833 | 11.032000 |
| Omit guest 3 | Shell check | 8 | Max | Loss | 30.059125 | 19.574292 |

## Guest observations

| Guest | Start UTC | Jobs | Raw samples | HTML |
| --- | --- | ---: | --- | --- |
| 1 | 2026-12-15 17:08:39 | 19,200 | [JSON](trial-1/throughput.json) | [Report](trial-1/throughput.html) |
| 2 | 2026-12-15 17:13:27 | 19,200 | [JSON](trial-2/throughput.json) | [Report](trial-2/throughput.html) |
| 3 | 2026-12-15 17:26:47 | 19,200 | [JSON](trial-3/throughput.json) | [Report](trial-3/throughput.html) |

## Method and reproduction

The nine fresh guests ran sequentially on one Apple M4 Max. Each round used one three-engine short-job guest and one sustained guest per peer. The first round ran short jobs, Kiri and Docker. The next ran Kiri, Docker and short jobs. The final round ran Docker, short jobs and Kiri. Only the three Bolt versus Kiri Lite sustained guests contribute here. The Docker daemon remained available but received no timed requests in these guests.

Each guest used four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and LinuxKit 6.12.76 with the default tunnel setting. Both engines used the same cached Alpine layer with external networking disabled. The commands were a no-op and a shell write and readback check.

The benchmark rotated the first engine across commands and client counts. Each block ran 1,200 timed jobs after five untimed warmups per worker. Each worker started the next job after removal acknowledgement. A pause of at least 500 ms followed every block. The API timer spans create, start, wait and removal over a Unix socket. It excludes VM startup, image pulls, pauses and later reclamation. Deferred work may still affect subsequent jobs. Results on one host cannot establish a universal ranking.

See the [timing wrapper](guest_measure.py), [driver](../../../bench/throughput.py) and [benchmark guide](../../../docs/benchmarking.md). Run the following in Bash from the repository root to check the observations. Adding `--strict` makes any tie or loss return status 1.

```bash
d=results/0.3-dev.15/stress
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_sustained.py "$d"/trial-{1..3} --peer kiri
```
