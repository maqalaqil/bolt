# Bolt 0.3.0-dev.16 on default LinuxKit

Bolt led **82 of 84 pooled comparisons against Kiri Lite** and **84 of 84 against Docker**. Each score combines three guests per series. The individual results varied.

Kiri won two pooled comparisons. The four-client shell p99 was 15.914 ms for Kiri and 43.632 ms for Bolt in the short tests. The sustained single-client no-op maximum was 15.378 ms for Kiri and 22.616 ms for Bolt. Docker won one comparison in the first short-job guest.

[Charts](index.html) · [Short jobs](stock/) · [Sustained vs Kiri](stress/) · [Sustained vs Docker](docker-stress/) · [Engine source](https://github.com/maqalaqil/bolt/commit/3770c53cb721d05fd10309570f60404497b3430c)

## Did the previous loss repeat?

Bolt had the lower maximum in every guest and in the pooled results. The [previous run](../0.3-dev.15/stress/) favored Kiri on the slowest no-op with **two concurrent clients**. Times below are in milliseconds. Each guest ran 1,200 measured jobs per engine in this configuration. Each combined row pools 3,600 jobs per engine.

| Sample | Bolt p99 | Kiri p99 | Bolt maximum | Kiri maximum |
| --- | ---: | ---: | ---: | ---: |
| dev.15 | 4.7969 | 7.8150 | 20.0738 | 11.0320 |
| Guest 1 | 4.4454 | 8.8097 | 8.5493 | 10.7226 |
| Guest 2 | 7.1725 | 8.9770 | 12.9019 | 19.1012 |
| Guest 3 | 4.2451 | 8.1719 | 8.8082 | 9.9982 |
| Combined | 5.0205 | 8.7544 | 12.9019 | 19.1012 |

Of 3,600 jobs per engine, 2 Bolt jobs and 12 Kiri jobs took longer than 10 ms. This extra count is outside the score.

A single delay can decide the maximum. This build can prepare single-use workers earlier when foreground launches repeatedly slow down. It allows up to eight workers to prepare at once, within the existing 32-worker limit. These are fresh measurements with different guests. Differences between builds do not establish a speedup or a regression.

## How consistent were the runs?

A win requires strictly lower latency or higher throughput. Ties count as no lead. Each guest row uses a different fresh VM for each series. The two short-job columns share the same three-engine guest. An omission row pools the remaining two guests in each series. These subsets reuse the same observations. Metrics also share samples, so a count of wins is not a probability of winning on another machine.

| Sample | Kiri short | Kiri sustained | Docker short | Docker sustained |
| --- | ---: | ---: | ---: | ---: |
| Combined | 43/44 | 39/40 | 44/44 | 40/40 |
| Guest 1 | 42/44 | 37/40 | 43/44 | 40/40 |
| Guest 2 | 44/44 | 39/40 | 44/44 | 40/40 |
| Guest 3 | 44/44 | 39/40 | 44/44 | 40/40 |
| Omit guest 1 | 44/44 | 39/40 | 44/44 | 40/40 |
| Omit guest 2 | 43/44 | 36/40 | 44/44 | 40/40 |
| Omit guest 3 | 43/44 | 39/40 | 44/44 | 40/40 |

## Ties and losses

- Short · Combined · Shell check API clients=4 p99_ms — Bolt 43.631625 ms, Kiri Lite 15.913791 ms
- Short · Trial 1 · Shell check API clients=4 p95_ms — Bolt 12.681292 ms, Kiri Lite 12.385458 ms
- Short · Trial 1 · Shell check API clients=4 p99_ms — Bolt 124.074584 ms, Kiri Lite 14.829625 ms
- Short · Omit trial 2 · Shell check API clients=4 p99_ms — Bolt 83.461916 ms, Kiri Lite 15.666125 ms
- Short · Omit trial 3 · Shell check API clients=4 p99_ms — Bolt 83.461916 ms, Kiri Lite 15.089167 ms
- Sustained · Combined · No-op · 1 client · Maximum — Bolt 22.615917 ms, Kiri Lite 15.377958 ms
- Sustained · Guest 1 · No-op · 8 clients · p99 — Bolt 26.570875 ms, Kiri Lite 18.265542 ms
- Sustained · Guest 1 · No-op · 8 clients · Maximum — Bolt 40.411792 ms, Kiri Lite 19.640375 ms
- Sustained · Guest 1 · Shell · 1 client · Maximum — Bolt 11.127250 ms, Kiri Lite 6.308166 ms
- Sustained · Guest 2 · No-op · 1 client · Maximum — Bolt 22.615917 ms, Kiri Lite 7.955083 ms
- Sustained · Guest 3 · Shell · 2 clients · Maximum — Bolt 49.013084 ms, Kiri Lite 17.973333 ms
- Sustained · Omit guest 1 · No-op · 1 client · Maximum — Bolt 22.615917 ms, Kiri Lite 7.955083 ms
- Sustained · Omit guest 2 · No-op · 8 clients · p99 — Bolt 20.837750 ms, Kiri Lite 19.919166 ms
- Sustained · Omit guest 2 · No-op · 8 clients · Maximum — Bolt 40.411792 ms, Kiri Lite 35.446167 ms
- Sustained · Omit guest 2 · Shell · 1 client · Maximum — Bolt 11.127250 ms, Kiri Lite 7.964667 ms
- Sustained · Omit guest 2 · Shell · 2 clients · Maximum — Bolt 49.013084 ms, Kiri Lite 17.973333 ms
- Sustained · Omit guest 3 · No-op · 1 client · Maximum — Bolt 22.615917 ms, Kiri Lite 15.377958 ms
- Short · Trial 1 · Shell check API clients=4 p99_ms — Bolt 124.074584 ms, Docker 113.492792 ms

## Short jobs

Each of three guests ran 8,400 jobs across Bolt, Kiri Lite 0.3.3 and Docker Engine 29.10.2. The 44 comparisons cover 38 API and six CLI metrics. Each command ran serially and at fixed API client counts. The no-op runs `true`. The shell command writes and verifies a unique token.

| Eight API clients | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| No-op p99 (ms) | 15.08 | 61.57 | 225.86 |
| No-op throughput (jobs/s) | 1,242.79 | 423.45 | 68.43 |
| Shell p99 (ms) | 13.29 | 22.40 | 188.76 |
| Shell throughput (jobs/s) | 1,237.12 | 495.38 | 70.93 |

### Four-client shell check

Bolt had a cluster of slow requests in the first guest. Each cell shows p99 in milliseconds. The combined row uses all 900 raw timings for each engine.

| Sample | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| Trial 1 | 124.075 | 14.830 | 113.493 |
| Trial 2 | 7.133 | 23.036 | 81.237 |
| Trial 3 | 6.719 | 16.444 | 80.254 |
| Combined | 43.632 | 15.914 | 101.445 |

[All short-job results and raw trials](stock/) · [Versions, hashes and guest settings](stock/setup.json)

## Sustained API load

Each series ran 57,600 timed jobs. Each of the three guests per peer ran two commands at one, two, four and eight concurrent clients. There were 1,200 timed jobs per engine per block. Each of the five columns counts wins across eight cases. Throughput divides completed jobs by total measured time. Latency percentiles use all raw samples in the selected guests.

| Peer | Jobs/s | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: | ---: |
| Kiri Lite | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Docker | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |

[Kiri measurements](stress/details.md) · [Docker measurements](docker-stress/details.md) · [Kiri raw files](stress/) · [Docker raw files](docker-stress/)

## Scope and verification

We ran nine guests sequentially on one Apple M4 Max with four virtual CPUs and 2 GiB of RAM per guest. Every guest used LinuxKit 6.12.76 with its default fallback tunnel policy, tmpfs storage, a cached Alpine image and job networking disabled. The three series rotated positions in a [fixed schedule](schedule.json). For sustained trials the first engine varied across workloads and client counts. Each guest for a given peer used the same order for a given workload and client count. An order effect could therefore persist across guests.

The host also ran other applications. Both Bolt and Kiri recorded requests over 100 ms during the first short-job guest, in different blocks. The data cannot separate host scheduling stalls from engine or guest delays. We kept all samples, including those blocks. Development trials of worker preparation preceded the fixed series and are excluded from its scores.

| Round | First | Second | Third |
| --- | --- | --- | --- |
| 1 | Short | Kiri sustained | Docker sustained |
| 2 | Kiri sustained | Docker sustained | Short |
| 3 | Docker sustained | Short | Kiri sustained |

The 140,400 timed jobs exclude warmups. The measured executable came from the [Linux ARM64 distribution job on GitHub Actions](https://github.com/maqalaqil/bolt/actions/runs/49611682425). It is the same engine shipped in the ARM64 desktop package. These observations cover local container lifecycles. They exclude image downloads, desktop startup and VM boot. They cannot predict every host, kernel, workload or future maximum.

Run the [offline verifier](verify.py) from the repository root. The first command verifies checksums, engine identity, guest order and all reported scores. The [independent checker](independent.py) recalculates all 1,176 paired comparisons directly from raw observations using only the Python standard library. The last command fails on any tie or loss in any guest, pooled comparison or omission.

```sh
python3 -B results/0.3-dev.16/verify.py
python3 -B results/0.3-dev.16/independent.py
python3 -B results/0.3-dev.16/verify.py --strict
```

See the [benchmark guide](../../docs/benchmarking.md) for workload definitions and rerun instructions.
