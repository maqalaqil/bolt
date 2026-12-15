# One sustained API run against Docker

In one fresh guest on default LinuxKit, Bolt 0.3.0-dev.13 led Docker Engine 29.10.2 in **8/8 throughput** and **8/8 p99** comparisons across **19,200 timed jobs**. This single follow-up cannot establish repeatability.

We scheduled one additional guest after the [three-engine trials](../stock/) to check how Bolt and Docker handled longer blocks. The [paired sustained runs against Kiri](../stress/) used a different peer and their own guests. Each series keeps its own results.

[Raw timings](throughput.json) · [HTML report](throughput.html) · [Setup and hashes](setup.json) · [Unrounded block summaries](summary.json) · [Checksums](SHA256SUMS) · [Engine commit](https://github.com/maqalaqil/bolt/commit/a731ffee09424828ae294e42c32b36b7d173daf0)

## Bolt wins out of eight comparisons per metric

| Jobs/s | Median | p95 | p99 | Max |
| ---: | ---: | ---: | ---: | ---: |
| 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |

Higher throughput and lower times win. Max is the slowest observed job in each block. The checker uses unrounded timings. Ties do not count as wins.

## Every block

Each cell lists **Bolt / Docker** for 1,200 timed jobs per engine. There was one block per engine for each command and client count.

| Command | Clients | Jobs/s | Median (ms) | p95 (ms) | p99 (ms) | Max (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 1,039.6 / 18.7 | 0.8061 / 53.1782 | 1.7664 / 64.6398 | 3.0068 / 70.9531 | 9.4171 / 121.4995 |
| No-op | 2 | 1,234.7 / 38.2 | 1.4843 / 51.5120 | 2.8505 / 64.8559 | 4.3712 / 75.9465 | 12.1425 / 96.6777 |
| No-op | 4 | 1,287.5 / 62.7 | 3.0436 / 61.8735 | 4.6874 / 81.7721 | 6.6563 / 102.1204 | 8.4655 / 128.8296 |
| No-op | 8 | 1,284.8 / 83.6 | 6.0675 / 94.8380 | 8.4756 / 116.9070 | 13.8726 / 141.6912 | 30.2054 / 169.4615 |
| Shell | 1 | 645.5 / 19.0 | 1.1733 / 52.5662 | 3.4454 / 63.2163 | 6.7141 / 70.9684 | 25.4592 / 113.6300 |
| Shell | 2 | 1,239.1 / 36.8 | 1.4568 / 52.8220 | 2.9199 / 68.6582 | 4.6134 / 88.4861 | 9.4302 / 201.6553 |
| Shell | 4 | 1,308.4 / 67.0 | 2.9889 / 58.9697 | 4.7423 / 71.0968 | 6.2234 / 82.3815 | 10.5855 / 107.7568 |
| Shell | 8 | 1,329.9 / 75.4 | 6.0838 / 101.9827 | 7.7611 / 149.3382 | 8.9375 / 180.1002 | 12.5260 / 223.4093 |

## Ties and losses

There were no ties or losses in this guest.

## Method and scope

The run started at 2026-12-15 15:25:52 UTC. It used LinuxKit 6.12.76 with the default tunnel setting, four ARM64 virtual CPUs, 2 GiB RAM and tmpfs on an Apple M4 Max. Both engines used the same cached Alpine layer with external networking disabled. The Kiri daemon remained available in the guest but received no timed requests.

The [measurement wrapper](guest_measure.py) and [timing code](../../../bench/throughput.py) were unchanged from the paired Kiri runs. The benchmark selected the Bolt and Docker Unix sockets. The first engine rotated across commands and client counts. Each worker ran five untimed warmups before the block, then requested the next job when the previous one finished. Every block was followed by at least 500 ms of rest.

Timing includes create, start, wait and removal acknowledgement. It excludes VM startup, image preparation, pauses and later resource reclamation. Deferred cleanup can still affect subsequent jobs. Rates divide completed jobs by each timed block duration. Percentiles use nearest ranks.

From the repository root, verify the files and recompute all 40 comparisons from the raw samples.

```bash
d=results/0.3-dev.13/docker-stress
(cd "$d" && shasum -a 256 -c SHA256SUMS)
python3 bench/check_sustained.py "$d" --peer docker
```
