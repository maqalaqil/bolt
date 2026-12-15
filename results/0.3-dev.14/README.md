# Bolt 0.3.0-dev.14 on default LinuxKit

Bolt led **44/44 short-job comparisons against Kiri Lite** and **44/44 against Docker**. Under sustained load, Bolt led **39/40 against Kiri Lite** and **40/40 against Docker**. These scores pool three fresh guests per series. Some comparisons changed across guests or subsets. The list below includes every tie and loss.

[Charts](index.html) · [Short jobs](stock/) · [Sustained vs Kiri](stress/) · [Sustained vs Docker](docker-stress/) · [Engine source](https://github.com/maqalaqil/bolt/commit/8208459544e5534d4a26e087129bd52a7d829377)

## Did the two previous losses repeat?

Bolt now led in both pooled comparisons. The table shows the **slowest no-op job in milliseconds**. Each guest ran 1,200 measured jobs per engine at each client count. The combined row takes the maximum across all 3,600 jobs per engine and client count.

| Sample | Bolt · 1 client | Kiri · 1 client | Bolt · 4 clients | Kiri · 4 clients |
| --- | ---: | ---: | ---: | ---: |
| dev.13 pooled | 22.4398 | 8.9931 | 31.4642 | 19.3959 |
| Guest 1 | 5.9798 | 7.4401 | 8.7136 | 13.2569 |
| Guest 2 | 4.1454 | 8.9750 | 10.7238 | 12.2041 |
| Guest 3 | 6.3317 | 7.5735 | 8.5000 | 11.6103 |
| Combined | 6.3317 | 8.9750 | 10.7238 | 13.2569 |

The [previous series](../0.3-dev.13/stress/) used different guests. This build starts a ready job before preparing its replacement. When the reserve expires, Bolt signals all unused workers before it waits for any of them to exit. Changes in the maximum alone cannot establish the effect of either change. A single scheduling delay or kernel stall can decide that comparison.

## How consistent were the runs?

A win requires strictly lower latency or higher throughput. Ties count as no lead. Each guest row uses a different fresh VM for each series. The two short-job columns share the same three-engine guest. An omission row pools the remaining two guests in each series. These subsets reuse the same observations.

| Sample | Kiri short | Kiri sustained | Docker short | Docker sustained |
| --- | ---: | ---: | ---: | ---: |
| Combined | 44/44 | 39/40 | 44/44 | 40/40 |
| Guest 1 | 44/44 | 40/40 | 44/44 | 40/40 |
| Guest 2 | 44/44 | 39/40 | 44/44 | 40/40 |
| Guest 3 | 44/44 | 39/40 | 44/44 | 40/40 |
| Omit guest 1 | 44/44 | 39/40 | 44/44 | 40/40 |
| Omit guest 2 | 44/44 | 39/40 | 44/44 | 40/40 |
| Omit guest 3 | 44/44 | 39/40 | 44/44 | 40/40 |

## Ties and losses

The pooled loss came from the [third Kiri guest](stress/trial-3/throughput.json). Two of Bolt’s 3,600 two-client shell jobs exceeded Kiri’s maximum of 9.525 ms. Their latencies were 34.077 ms and 29.316 ms. The raw timings do not identify where those two jobs stalled. Excluding this guest changes which case loses, shown below.

- Sustained · Combined · Shell · 2 clients · Maximum — Bolt 34.077000 ms, Kiri Lite 9.525000 ms
- Sustained · Guest 2 · Shell · 1 client · Maximum — Bolt 7.538333 ms, Kiri Lite 6.740292 ms
- Sustained · Guest 3 · Shell · 2 clients · Maximum — Bolt 34.077000 ms, Kiri Lite 9.525000 ms
- Sustained · Omit guest 1 · Shell · 2 clients · Maximum — Bolt 34.077000 ms, Kiri Lite 9.525000 ms
- Sustained · Omit guest 2 · Shell · 2 clients · Maximum — Bolt 34.077000 ms, Kiri Lite 9.525000 ms
- Sustained · Omit guest 3 · Shell · 1 client · Maximum — Bolt 7.538333 ms, Kiri Lite 6.888625 ms

## Short jobs

Each of three guests ran 8,400 jobs across Bolt, Kiri Lite 0.3.3 and Docker Engine 29.10.2. The 44 comparisons cover 38 API and six CLI metrics. Each command ran serially and at fixed API client counts. The no-op runs `true`. The shell command writes and verifies a unique token.

| Eight API clients | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| No-op p99 (ms) | 9.22 | 26.24 | 123.31 |
| No-op throughput (jobs/s) | 1,800.40 | 647.99 | 95.43 |
| Shell p99 (ms) | 10.08 | 27.44 | 122.02 |
| Shell throughput (jobs/s) | 1,661.78 | 579.25 | 94.50 |

[All short-job results and raw trials](stock/) · [Versions, hashes and guest settings](stock/setup.json)

## Sustained API load

Each series ran 57,600 timed jobs. Each of the three guests per peer ran two commands at one, two, four and eight concurrent clients. There were 1,200 timed jobs per engine per block. Each of the five columns counts wins across eight cases. Throughput divides completed jobs by total measured time. Latency percentiles use all raw samples in the selected guests.

| Peer | Jobs/s | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: | ---: |
| Kiri Lite | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Docker | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |

[Kiri measurements](stress/details.md) · [Docker measurements](docker-stress/details.md) · [Kiri raw files](stress/) · [Docker raw files](docker-stress/)

## Scope and verification

We ran nine guests sequentially on one Apple M4 Max with four virtual CPUs and 2 GiB of RAM per guest. Every guest used LinuxKit 6.12.76 with its default fallback tunnel policy, tmpfs storage, a cached Alpine image and job networking disabled. The three series rotated positions in a fixed schedule.

| Round | First | Second | Third |
| --- | --- | --- | --- |
| 1 | Short | Kiri sustained | Docker sustained |
| 2 | Kiri sustained | Docker sustained | Short |
| 3 | Docker sustained | Short | Kiri sustained |

The 140,400 timed jobs exclude warmups. These observations cover local container lifecycles. They exclude image downloads, desktop startup and VM boot. They cannot predict every host, kernel, workload or future maximum.

Run the [offline verifier](verify.py) from the repository root. The first command verifies checksums, engine identity, guest order and all reported scores. The second also fails on any tie or loss in any guest, pooled comparison or omission.

```sh
python3 -B results/0.3-dev.14/verify.py
python3 -B results/0.3-dev.14/verify.py --strict
```

See the [benchmark guide](../../docs/benchmarking.md) for workload definitions and rerun instructions.
