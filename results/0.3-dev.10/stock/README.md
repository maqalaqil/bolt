# Bolt 0.3.0-dev.10 on LinuxKit defaults

The [ARM64 build from this commit](https://github.com/maqalaqil/bolt/commit/b201ea7cfdb6a1f635aec444d1716f014604d63a) led **38/44 against Kiri Lite and 44/44 against Docker** after pooling three fresh Linux guests. The test set covers short jobs on one Apple M4 Max. It measures process and container lifecycle overhead. It does not measure interactive sessions, volume mounts, event delivery, published ports or desktop VM startup.

Kiri Lite led the six pooled API p99 comparisons at one, two and four clients. Only the two-client shell check favored Kiri in all three guests. Its pooled p99 was 7.3735 ms for Kiri and 8.5910 ms for Bolt.

The combined score uses the pooled observations for each metric. A p99 computed from the pooled samples can change rank even when the per-guest scores are similar. See [the same binary with the tuned kernel setting](../) for the other three guests.

[Combined report](Bolt-benchmarks.html) · [Guest configuration and checksums](setup.json) · [Reproduction guide](../../../docs/benchmarking.md)

| Pooled results · 25,200 jobs | Bolt 0.3.0-dev.10 | Kiri Lite 0.3.3 | Docker 29.10.2 |
| --- | ---: | ---: | ---: |
| Serial API no-op median | 1.100 ms | 2.172 ms | 50.737 ms |
| Serial API shell median | 1.211 ms | 2.278 ms | 51.248 ms |
| Eight clients, no-op jobs/s | 1,545.1 | 651.3 | 91.7 |
| Eight clients, shell jobs/s | 1,451.8 | 624.0 | 89.6 |

## How much did the results vary?

We set the trial count for this configuration to three before starting its first guest. Each trial booted a fresh guest and measured 8,400 jobs across three engines. All three trials are included. We tracked the four-client shell p99 because it varied across earlier builds.

| Trial | Start UTC on Dec 15, 2026 | Wins vs Kiri | Wins vs Docker | Bolt no-op jobs/s at 8 clients | Bolt shell p99 at 4 clients (ms) | Kiri shell p99 at 4 clients (ms) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| [1](trial-1/Bolt-benchmarks.html) | 13:01:35 | 40/44 | 44/44 | 1,561.9 | 16.566 | 13.172 |
| [2](trial-2/Bolt-benchmarks.html) | 13:03:21 | 39/44 | 44/44 | 1,564.2 | 11.425 | 11.559 |
| [3](trial-3/Bolt-benchmarks.html) | 13:05:07 | 39/44 | 44/44 | 1,510.4 | 11.639 | 11.177 |

Across guests, Bolt completed between 1,510.4 and 1,564.2 no-op jobs/s at eight clients. Absolute rates depend on host load.

We also removed each guest’s observations in turn and recomputed the comparisons using the other two guests. These subsets overlap, so they do not count as new trials.

| Guest omitted | Wins vs Kiri | Wins vs Docker |
| --- | ---: | ---: |
| 1 | 39/44 | 44/44 |
| 2 | 39/44 | 44/44 |
| 3 | 39/44 | 44/44 |

## Ties and losses

This table lists all ties and losses, including those in overlapping two-guest subsets. Latency is in milliseconds and throughput is in jobs per second.

| Sample | Peer | Metric | Bolt | Peer value |
| --- | --- | --- | ---: | ---: |
| Combined | Kiri Lite | No-op API, 1 client p99 | 6.6246 | 6.0803 |
| Combined | Kiri Lite | No-op API, 2 clients p99 | 8.8313 | 7.9653 |
| Combined | Kiri Lite | No-op API, 4 clients p99 | 13.7757 | 12.1948 |
| Combined | Kiri Lite | Shell check API, 1 client p99 | 5.6098 | 5.5268 |
| Combined | Kiri Lite | Shell check API, 2 clients p99 | 8.5910 | 7.3735 |
| Combined | Kiri Lite | Shell check API, 4 clients p99 | 12.0539 | 11.7212 |
| Trial 1 | Kiri Lite | No-op API, 2 clients p99 | 8.8313 | 7.4534 |
| Trial 1 | Kiri Lite | Shell check API, 1 client p99 | 5.3619 | 5.3535 |
| Trial 1 | Kiri Lite | Shell check API, 2 clients p99 | 10.1047 | 7.3735 |
| Trial 1 | Kiri Lite | Shell check API, 4 clients p99 | 16.5662 | 13.1722 |
| Trial 2 | Kiri Lite | No-op API, 1 client p99 | 7.3928 | 5.5110 |
| Trial 2 | Kiri Lite | No-op API, 2 clients p99 | 8.6812 | 8.2287 |
| Trial 2 | Kiri Lite | No-op API, 4 clients p99 | 13.6464 | 11.6497 |
| Trial 2 | Kiri Lite | No-op API, 8 clients p99 | 17.4712 | 16.4205 |
| Trial 2 | Kiri Lite | Shell check API, 2 clients p99 | 8.2249 | 7.2860 |
| Trial 3 | Kiri Lite | No-op API, 1 client p99 | 6.2193 | 6.1272 |
| Trial 3 | Kiri Lite | No-op API, 4 clients p99 | 15.0341 | 12.5803 |
| Trial 3 | Kiri Lite | Shell check API, 1 client p99 | 5.5317 | 5.3720 |
| Trial 3 | Kiri Lite | Shell check API, 2 clients p99 | 9.6402 | 7.2560 |
| Trial 3 | Kiri Lite | Shell check API, 4 clients p99 | 11.6388 | 11.1774 |
| Omit trial 1 | Kiri Lite | No-op API, 1 client p99 | 7.1510 | 6.0803 |
| Omit trial 1 | Kiri Lite | No-op API, 2 clients p99 | 8.8001 | 8.5122 |
| Omit trial 1 | Kiri Lite | No-op API, 4 clients p99 | 14.4892 | 12.3223 |
| Omit trial 1 | Kiri Lite | Shell check API, 2 clients p99 | 8.5519 | 7.2860 |
| Omit trial 1 | Kiri Lite | Shell check API, 4 clients p99 | 11.6388 | 11.2349 |
| Omit trial 2 | Kiri Lite | No-op API, 1 client p99 | 6.2193 | 6.1272 |
| Omit trial 2 | Kiri Lite | No-op API, 2 clients p99 | 9.0080 | 7.7687 |
| Omit trial 2 | Kiri Lite | No-op API, 4 clients p99 | 13.7757 | 12.3565 |
| Omit trial 2 | Kiri Lite | Shell check API, 1 client p99 | 5.5317 | 5.3720 |
| Omit trial 2 | Kiri Lite | Shell check API, 2 clients p99 | 9.8821 | 7.3735 |
| Omit trial 3 | Kiri Lite | No-op API, 1 client p99 | 6.6246 | 5.9240 |
| Omit trial 3 | Kiri Lite | No-op API, 2 clients p99 | 8.8001 | 7.7327 |
| Omit trial 3 | Kiri Lite | No-op API, 8 clients p99 | 17.1945 | 17.0099 |
| Omit trial 3 | Kiri Lite | Shell check API, 1 client p99 | 5.6098 | 5.5268 |
| Omit trial 3 | Kiri Lite | Shell check API, 2 clients p99 | 8.3573 | 7.3735 |

## Lowest relative p99 reduction against Kiri Lite

For each sample, the table selects the smallest relative latency reduction against Kiri Lite across the twelve p99 comparisons. Positive values mean Bolt finished sooner. A negative value means Kiri finished sooner. The calculation uses unrounded times and divides the difference by Kiri’s p99.

| Sample | Workload | Bolt p99 (ms) | Kiri p99 (ms) | Reduction |
| --- | --- | ---: | ---: | ---: |
| Combined | Shell check API, 2 clients | 8.5910 | 7.3735 | -16.5% |
| 1 | Shell check API, 2 clients | 10.1047 | 7.3735 | -37.0% |
| 2 | No-op API, 1 client | 7.3928 | 5.5110 | -34.1% |
| 3 | Shell check API, 2 clients | 9.6402 | 7.2560 | -32.9% |

## Tail latency

Each value is the pooled p99 in milliseconds. A serial row has 300 observations per engine. Each fixed-client API row has 900 per engine. A single slow job can move an individual trial’s serial p99.

| Workload and interface | Bolt | Kiri Lite | Docker | Trial wins vs Kiri |
| --- | ---: | ---: | ---: | ---: |
| No-op · API serial | 1.492 | 2.704 | 63.803 | 3/3 |
| No-op · CLI serial | 2.269 | 25.815 | 86.296 | 3/3 |
| No-op · 1 client | 6.625 | 6.080 | 65.661 | 1/3 |
| No-op · 2 clients | 8.831 | 7.965 | 68.565 | 1/3 |
| No-op · 4 clients | 13.776 | 12.195 | 73.140 | 1/3 |
| No-op · 8 clients | 17.471 | 17.923 | 116.334 | 2/3 |
| Shell check · API serial | 2.085 | 3.024 | 66.151 | 3/3 |
| Shell check · CLI serial | 2.171 | 20.085 | 85.673 | 3/3 |
| Shell check · 1 client | 5.610 | 5.527 | 65.730 | 1/3 |
| Shell check · 2 clients | 8.591 | 7.373 | 67.610 | 0/3 |
| Shell check · 4 clients | 12.054 | 11.721 | 69.823 | 1/3 |
| Shell check · 8 clients | 15.576 | 17.613 | 121.315 | 3/3 |

## API throughput

Values are completed jobs per second, with one, two, four or eight clients. Each fixed-client test used three blocks of 100 jobs after five warmups per worker per block in each trial.

| Workload | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| No-op · 1 client | 925.0 | 487.2 | 19.7 |
| No-op · 2 clients | 1,325.6 | 668.9 | 41.6 |
| No-op · 4 clients | 1,419.4 | 694.8 | 74.1 |
| No-op · 8 clients | 1,545.1 | 651.3 | 91.7 |
| Shell check · 1 client | 941.8 | 491.1 | 19.8 |
| Shell check · 2 clients | 1,284.0 | 660.4 | 41.2 |
| Shell check · 4 clients | 1,339.5 | 671.0 | 75.5 |
| Shell check · 8 clients | 1,451.8 | 624.0 | 89.6 |

## Scope and method

- All engines shared a four-vCPU ARM64 guest with 2 GiB RAM, tmpfs and the same cached Alpine layer. The LinuxKit 6.12.76 kernel used its default tunnel policy. The probe found loopback and nine fallback tunnel interfaces in a fresh network namespace in each guest.
- Each job created a fresh container. The no-op ran `/bin/true`. The shell job checked that a file was absent, wrote a unique token and verified the readback. API timing includes creation through removal acknowledgement. CLI timing includes process startup and output capture.
- The strict checker compares median, p95 and p99 latency across 12 rows plus throughput across eight rows. Lower latency or higher throughput wins.
- Benchmarks on one host do not establish a universal ranking. A guest boot is the unit of repetition. The 44 comparisons share observations, and three guests do not establish statistical significance.

## Recompute the comparison

From the repository root in Bash, use the raw data for [trial 1](trial-1/), [trial 2](trial-2/) and [trial 3](trial-3/). The strict checker returns status 1 if any trial, pooled result or two-guest subset has a tie or loss.

```bash
dir=results/0.3-dev.10/stock
python3 bench/check_lead.py "$dir"/trial-{1,2,3} --peer kiri --repeatability
python3 bench/check_lead.py "$dir"/trial-{1,2,3} --peer docker --repeatability
python3 bench/native_report.py "$dir"/trial-1 --combine "$dir"/trial-{2,3} \
  --environment 'Apple Virtualization guest · 2 GiB RAM · tmpfs storage' \
  --output "$dir"/Bolt-benchmarks.html
```
