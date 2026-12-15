# Sustained API load against Kiri Lite

Bolt 0.3.0-dev.16 led Kiri Lite 0.3.3 in **39/40 pooled comparisons**, including **8/8 p99** and **7/8 maximum latency** comparisons. All three fresh guests contributed to the **57,600 timed jobs**, with 28,800 per engine. The lowest score across the seven checks was 36/40. The exceptions below include individual guests and omissions.

[All measurements by sample](details.md) · [Unrounded comparisons](summary.json) · [Setup and hashes](setup.json) · [File checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/3770c53cb721d05fd10309570f60404497b3430c)

## Strict wins by sample

Each column counts Bolt wins across two commands and four client counts. Higher throughput and lower latency win. Max is the slowest observed job. Ties count as no lead. Removing one guest at a time checks sensitivity. The resulting subsets overlap and provide no additional independent trials.

| Sample | Jobs/s | Median | p95 | p99 | Max | All |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Combined | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Guest 1 | 8/8 | 8/8 | 8/8 | 7/8 | 6/8 | 37/40 |
| Guest 2 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Guest 3 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Omit guest 1 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |
| Omit guest 2 | 8/8 | 8/8 | 8/8 | 7/8 | 5/8 | 36/40 |
| Omit guest 3 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 | 39/40 |

## Pooled measurements

Each cell lists **Bolt / Kiri Lite** for 3,600 timed jobs per engine. Rates use total jobs divided by total timed block duration. Latency percentiles use nearest ranks over individual jobs. Scores use unrounded values.

| Command | Clients | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 943.8 / 392.0 | 0.8747 / 2.3843 | 2.1414 / 3.5620 | 4.1137 / 5.8859 | 22.6159 / 15.3780 |
| No-op | 2 | 1,165.2 / 513.1 | 1.5676 / 3.5866 | 3.1872 / 7.0002 | 5.0205 / 8.7544 | 12.9019 / 19.1012 |
| No-op | 4 | 1,287.7 / 555.7 | 3.0242 / 6.3377 | 4.7752 / 11.4909 | 6.1307 / 14.3013 | 10.7404 / 95.8422 |
| No-op | 8 | 1,223.8 / 582.6 | 6.0725 / 12.5359 | 9.9601 / 18.6874 | 22.4793 / 30.9308 | 40.4118 / 66.5943 |
| Shell check | 1 | 1,008.7 / 392.8 | 0.8627 / 2.4010 | 1.8212 / 3.4956 | 2.9569 / 5.7480 | 11.1273 / 13.6004 |
| Shell check | 2 | 1,134.7 / 433.4 | 1.5462 / 4.1403 | 3.1413 / 7.9897 | 4.8455 / 10.0273 | 49.0131 / 64.2523 |
| Shell check | 4 | 1,290.6 / 371.6 | 3.0000 / 7.4627 | 4.8658 / 22.7273 | 6.5377 / 73.4753 | 10.1949 / 305.6470 |
| Shell check | 8 | 1,300.0 / 555.5 | 6.0972 / 13.5772 | 8.4844 / 18.7451 | 10.4079 / 22.2658 | 12.9355 / 51.4392 |

## Every tie and loss

Latencies are in milliseconds. Throughput is in jobs per second. A single slow job can affect several overlapping subsets.

| Sample | Command | Clients | Metric | Outcome | Bolt | Kiri Lite |
| --- | --- | ---: | --- | --- | ---: | ---: |
| Combined | No-op | 1 | Max | Loss | 22.615917 | 15.377958 |
| Guest 1 | No-op | 8 | p99 | Loss | 26.570875 | 18.265542 |
| Guest 1 | No-op | 8 | Max | Loss | 40.411792 | 19.640375 |
| Guest 1 | Shell check | 1 | Max | Loss | 11.127250 | 6.308166 |
| Guest 2 | No-op | 1 | Max | Loss | 22.615917 | 7.955083 |
| Guest 3 | Shell check | 2 | Max | Loss | 49.013084 | 17.973333 |
| Omit guest 1 | No-op | 1 | Max | Loss | 22.615917 | 7.955083 |
| Omit guest 2 | No-op | 8 | p99 | Loss | 20.837750 | 19.919166 |
| Omit guest 2 | No-op | 8 | Max | Loss | 40.411792 | 35.446167 |
| Omit guest 2 | Shell check | 1 | Max | Loss | 11.127250 | 7.964667 |
| Omit guest 2 | Shell check | 2 | Max | Loss | 49.013084 | 17.973333 |
| Omit guest 3 | No-op | 1 | Max | Loss | 22.615917 | 15.377958 |

## Guest observations

| Guest | Start UTC | Jobs | Raw samples | HTML |
| --- | --- | ---: | --- | --- |
| 1 | 2026-12-15 18:14:54 | 19,200 | [JSON](trial-1/throughput.json) | [Report](trial-1/throughput.html) |
| 2 | 2026-12-15 18:20:15 | 19,200 | [JSON](trial-2/throughput.json) | [Report](trial-2/throughput.html) |
| 3 | 2026-12-15 18:34:49 | 19,200 | [JSON](trial-3/throughput.json) | [Report](trial-3/throughput.html) |

## Method and reproduction

The nine fresh guests ran sequentially on one Apple M4 Max. Each round used one three-engine short-job guest and one sustained guest per peer. The first round ran short jobs, Kiri and Docker. The next ran Kiri, Docker and short jobs. The final round ran Docker, short jobs and Kiri. Only the three Bolt versus Kiri Lite sustained guests contribute here. The Docker daemon remained available but received no timed requests in these guests.

Each guest used four ARM64 virtual CPUs, 2 GiB RAM, tmpfs and LinuxKit 6.12.76 with the default tunnel setting. Both engines used the same cached Alpine layer with external networking disabled. The commands were a no-op and a shell write and readback check.

The benchmark rotated the first engine across commands and client counts. Each block ran 1,200 timed jobs after five untimed warmups per worker. Each worker started the next job after removal acknowledgement. A pause of at least 500 ms followed every block. The API timer spans create, start, wait and removal over a Unix socket. It excludes VM startup, image pulls, pauses and later reclamation. Deferred work may still affect subsequent jobs. Results on one host cannot establish a universal ranking.

See the [timing wrapper](guest_measure.py), [driver](../../../bench/throughput.py) and [benchmark guide](../../../docs/benchmarking.md). Run the following in Bash from the repository root to check the observations. Adding `--strict` makes any tie or loss return status 1.

```bash
d=results/0.3-dev.16/stress
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_sustained.py "$d"/trial-{1..3} --peer kiri
```
