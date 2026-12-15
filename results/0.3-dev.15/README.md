# Bolt 0.3.0-dev.15 on default LinuxKit

Bolt led **44/44 short-job comparisons against Kiri Lite** and **44/44 against Docker**. Under sustained load, Bolt led **39/40 against Kiri Lite** and **40/40 against Docker**. These scores pool three fresh guests per series. See [all ties and losses](#ties-and-losses) for the individual guests and two-guest subsets.

[Charts](index.html) · [Short jobs](stock/) · [Sustained vs Kiri](stress/) · [Sustained vs Docker](docker-stress/) · [Engine source](https://github.com/maqalaqil/bolt/commit/8efd363007070ca088c064e4e12b41cc70ebd0ce)

## Where did Kiri lead?

Kiri had the lower maximum for the two-client no-op. The slowest job took **11.032 ms for Kiri and 20.074 ms for Bolt**. Bolt completed 1,204 jobs/s to Kiri’s 640, with p99 latency of 4.797 ms versus 7.815 ms. Across 3,600 Bolt jobs, 6 took longer than Kiri’s slowest.

## Did the previous loss repeat?

Bolt had the lower maximum in the new pooled results. The [previous run](../0.3-dev.14/stress/) favored Kiri on the slowest shell job with **two concurrent clients**. Times below are in milliseconds. Each guest ran 1,200 measured jobs per engine in this configuration. Each combined row pools 3,600 jobs per engine.

| Sample | Bolt p99 | Kiri p99 | Bolt maximum | Kiri maximum |
| --- | ---: | ---: | ---: | ---: |
| dev.14 | 3.9263 | 7.8864 | 34.0770 | 9.5250 |
| Guest 1 | 3.8480 | 7.7533 | 5.5238 | 10.5174 |
| Guest 2 | 5.0773 | 8.2831 | 8.2978 | 22.6455 |
| Guest 3 | 4.0822 | 10.0590 | 8.2101 | 18.4537 |
| Combined | 4.1890 | 8.4359 | 8.2978 | 22.6455 |

A single delay can decide the maximum. The engine change in dev.15 concerns image imports, which happen outside the timed workload. These are fresh measurements with different guests. Differences between builds do not establish a speedup or a regression.

## How consistent were the runs?

A win requires strictly lower latency or higher throughput. Ties count as no lead. Each guest row uses a different fresh VM for each series. The two short-job columns share the same three-engine guest. An omission row pools the remaining two guests in each series. These subsets reuse the same observations. Metrics also share samples, so a count of wins is not a probability of winning on another machine.

| Sample | Kiri short | Kiri sustained | Docker short | Docker sustained |
| --- | ---: | ---: | ---: | ---: |
| Combined | 44/44 | 39/40 | 44/44 | 40/40 |
| Guest 1 | 44/44 | 38/40 | 44/44 | 40/40 |
| Guest 2 | 44/44 | 38/40 | 44/44 | 40/40 |
| Guest 3 | 44/44 | 39/40 | 44/44 | 40/40 |
| Omit guest 1 | 44/44 | 39/40 | 44/44 | 40/40 |
| Omit guest 2 | 44/44 | 39/40 | 44/44 | 40/40 |
| Omit guest 3 | 44/44 | 39/40 | 44/44 | 40/40 |

## Ties and losses

- Sustained · Combined · No-op · 2 clients · Maximum — Bolt 20.073833 ms, Kiri Lite 11.032000 ms
- Sustained · Guest 1 · No-op · 4 clients · Maximum — Bolt 14.798875 ms, Kiri Lite 12.892750 ms
- Sustained · Guest 1 · Shell · 8 clients · Maximum — Bolt 30.059125 ms, Kiri Lite 18.863958 ms
- Sustained · Guest 2 · No-op · 4 clients · p99 — Bolt 13.707583 ms, Kiri Lite 12.960750 ms
- Sustained · Guest 2 · Shell · 1 client · Maximum — Bolt 10.481959 ms, Kiri Lite 7.099000 ms
- Sustained · Guest 3 · No-op · 2 clients · Maximum — Bolt 20.073833 ms, Kiri Lite 11.032000 ms
- Sustained · Omit guest 1 · No-op · 2 clients · Maximum — Bolt 20.073833 ms, Kiri Lite 11.032000 ms
- Sustained · Omit guest 2 · No-op · 2 clients · Maximum — Bolt 20.073833 ms, Kiri Lite 11.032000 ms
- Sustained · Omit guest 3 · Shell · 8 clients · Maximum — Bolt 30.059125 ms, Kiri Lite 19.574292 ms

## Short jobs

Each of three guests ran 8,400 jobs across Bolt, Kiri Lite 0.3.3 and Docker Engine 29.10.2. The 44 comparisons cover 38 API and six CLI metrics. Each command ran serially and at fixed API client counts. The no-op runs `true`. The shell command writes and verifies a unique token.

| Eight API clients | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| No-op p99 (ms) | 11.74 | 27.32 | 220.37 |
| No-op throughput (jobs/s) | 1,547.91 | 594.37 | 81.73 |
| Shell p99 (ms) | 12.84 | 27.89 | 178.46 |
| Shell throughput (jobs/s) | 1,481.64 | 539.11 | 86.45 |

[All short-job results and raw trials](stock/) · [Versions, hashes and guest settings](stock/setup.json)

## Sustained API load

Each series ran 57,600 timed jobs. Each of the three guests per peer ran two commands at one, two, four and eight concurrent clients. There were 1,200 timed jobs per engine per block. Each of the five columns counts wins across eight cases. Throughput divides completed jobs by total measured time. Latency percentiles use all raw samples in the selected guests.

| Peer | Jobs/s | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: | ---: |
| Kiri Lite | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Docker | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |

[Kiri measurements](stress/details.md) · [Docker measurements](docker-stress/details.md) · [Kiri raw files](stress/) · [Docker raw files](docker-stress/)

## Scope and verification

We ran nine guests sequentially on December 15, 2026 on one Apple M4 Max with four virtual CPUs and 2 GiB of RAM per guest. Every guest used LinuxKit 6.12.76 with its default fallback tunnel policy, tmpfs storage, a cached Alpine image and job networking disabled. The three series rotated positions in a [fixed schedule](schedule.json). For sustained trials the first engine varied across workloads and client counts. Each guest for a given peer used the same order for a given workload and client count. An order effect could therefore persist across guests.

| Round | First | Second | Third |
| --- | --- | --- | --- |
| 1 | Short | Kiri sustained | Docker sustained |
| 2 | Kiri sustained | Docker sustained | Short |
| 3 | Docker sustained | Short | Kiri sustained |

The 140,400 timed jobs exclude warmups. The host was on AC power. Its one-minute load average was 6.57 before the series and 12.59 when it finished. Host activity was not isolated. The measured binary came from the packaged Linux ARM64 archive. These observations cover local container lifecycles. They exclude image downloads, desktop startup and VM boot. They cannot predict every host, kernel, workload or future maximum.

Run the [offline verifier](verify.py) from the repository root. The first command verifies checksums, engine identity, guest order and all reported scores. The second also fails on any tie or loss in any guest, pooled comparison or omission.

```sh
python3 -B results/0.3-dev.15/verify.py
python3 -B results/0.3-dev.15/verify.py --strict
```

See the [benchmark guide](../../docs/benchmarking.md) for workload definitions and rerun instructions.
