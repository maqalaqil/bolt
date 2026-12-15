# Bolt 0.3.0-dev.17 on default LinuxKit

Bolt led **44/44 short-job comparisons against Kiri Lite** and **44/44 against Docker**. Under sustained load, Bolt led **37/40 against Kiri Lite** and **40/40 against Docker**. The pooled score changed from 82/84 to **81/84 against Kiri** and stayed at **84/84 against Docker**. The three losses were sustained maximums. See [all ties and losses](#ties-and-losses) for the individual guests and the two-guest subsets.

[Charts](index.html) · [Short jobs](stock/) · [Sustained vs Kiri](stress/) · [Sustained vs Docker](docker-stress/) · [Engine source](https://github.com/maqalaqil/bolt/commit/8df714a7eced9b55c4661c3f708013360c318a38)

## The two comparisons Kiri won in dev.16

Four-client shell p99 was 7.632 ms for Bolt and 15.176 ms for Kiri. Bolt led in 3 of 3 guests. The single-client no-op maximum was 10.964 ms for Bolt and 62.778 ms for Kiri. Bolt led in 2 of 3 guests.

Each time is in milliseconds. The [dev.16 row](../0.3-dev.16/) shows the previous pooled result. The shell ran with four clients in the short series and the no-op with one client in the sustained Kiri series. These are separate sets of guests.

| Sample | Bolt shell p99 | Kiri shell p99 | Bolt no-op max | Kiri no-op max |
| --- | ---: | ---: | ---: | ---: |
| dev.16 | 43.6316 | 15.9138 | 22.6159 | 15.3780 |
| Guest 1 | 6.7510 | 20.6974 | 8.1201 | 7.7782 |
| Guest 2 | 9.2788 | 14.8561 | 4.9760 | 6.7749 |
| Guest 3 | 7.4504 | 19.4612 | 10.9638 | 62.7779 |
| Combined | 7.6322 | 15.1764 | 10.9638 | 62.7779 |

The combined shell p99 is the tenth slowest of 900 jobs per engine. The maximum is a single observation out of 3,600. Of 3,600 single-client no-ops per engine, 1 Bolt jobs and 8 Kiri jobs took longer than 10 ms. This extra count is outside the score.

This build processes ready clients before preparing up to one replacement worker per event loop iteration. The daemon cancels unused workers when the reserve expires and checks for their exit between requests. Different builds ran in different guests, so these measurements cannot establish how much either change affected the timings.

## How consistent were the runs?

Bolt led **77 of 84** comparisons against Kiri Lite in all three individual runs. It led **all 84** against Docker in all three runs. The four-client shell p99 favored Bolt in every short trial. The single-client no-op maximum favored Kiri when the third guest was left out, at 7.778 ms against Bolt’s 8.120 ms.

All three pooled losses against Kiri came from Bolt’s slowest jobs in the first sustained guest. The table shows each engine’s maximum in milliseconds. Only the two-client no-op favored Kiri more than once.

| Workload | Guest 1 Bolt / Kiri | Guest 2 Bolt / Kiri | Guest 3 Bolt / Kiri |
| --- | ---: | ---: | ---: |
| No-op, 2 clients | 49.690 / 9.124 | 11.592 / 9.504 | 10.547 / 17.155 |
| No-op, 4 clients | 31.024 / 13.232 | 8.240 / 25.722 | 7.943 / 11.978 |
| Shell, 4 clients | 75.314 / 16.361 | 7.214 / 11.451 | 7.725 / 11.803 |

A win requires strictly lower latency or higher throughput. Ties count as no lead. Each guest row uses a different fresh VM for each series. The two short-job columns share the same three-engine guest. An omission row pools the remaining two guests in each series. These subsets reuse the same observations. Metrics also share samples, so a count of wins is not a probability of winning on another machine.

| Sample | Kiri short | Kiri sustained | Docker short | Docker sustained |
| --- | ---: | ---: | ---: | ---: |
| Combined | 44/44 | 37/40 | 44/44 | 40/40 |
| Guest 1 | 44/44 | 34/40 | 44/44 | 40/40 |
| Guest 2 | 44/44 | 39/40 | 44/44 | 40/40 |
| Guest 3 | 44/44 | 39/40 | 44/44 | 40/40 |
| Omit guest 1 | 44/44 | 39/40 | 44/44 | 40/40 |
| Omit guest 2 | 44/44 | 37/40 | 44/44 | 40/40 |
| Omit guest 3 | 44/44 | 35/40 | 44/44 | 40/40 |

## Ties and losses

- Sustained · Combined · No-op · 2 clients · Maximum — Bolt 49.690375 ms, Kiri Lite 17.154584 ms
- Sustained · Combined · No-op · 4 clients · Maximum — Bolt 31.024375 ms, Kiri Lite 25.722417 ms
- Sustained · Combined · Shell · 4 clients · Maximum — Bolt 75.313750 ms, Kiri Lite 16.361125 ms
- Sustained · Guest 1 · No-op · 1 client · Maximum — Bolt 8.120083 ms, Kiri Lite 7.778250 ms
- Sustained · Guest 1 · No-op · 2 clients · Maximum — Bolt 49.690375 ms, Kiri Lite 9.123542 ms
- Sustained · Guest 1 · No-op · 4 clients · Maximum — Bolt 31.024375 ms, Kiri Lite 13.231584 ms
- Sustained · Guest 1 · Shell · 1 client · Maximum — Bolt 11.063333 ms, Kiri Lite 9.466541 ms
- Sustained · Guest 1 · Shell · 4 clients · p99 — Bolt 19.328875 ms, Kiri Lite 11.798333 ms
- Sustained · Guest 1 · Shell · 4 clients · Maximum — Bolt 75.313750 ms, Kiri Lite 16.361125 ms
- Sustained · Guest 2 · No-op · 2 clients · Maximum — Bolt 11.591792 ms, Kiri Lite 9.503625 ms
- Sustained · Guest 3 · Shell · 8 clients · Maximum — Bolt 22.300292 ms, Kiri Lite 17.765833 ms
- Sustained · Omit guest 1 · Shell · 8 clients · Maximum — Bolt 22.300292 ms, Kiri Lite 19.007000 ms
- Sustained · Omit guest 2 · No-op · 2 clients · Maximum — Bolt 49.690375 ms, Kiri Lite 17.154584 ms
- Sustained · Omit guest 2 · No-op · 4 clients · Maximum — Bolt 31.024375 ms, Kiri Lite 13.231584 ms
- Sustained · Omit guest 2 · Shell · 4 clients · Maximum — Bolt 75.313750 ms, Kiri Lite 16.361125 ms
- Sustained · Omit guest 3 · No-op · 1 client · Maximum — Bolt 8.120083 ms, Kiri Lite 7.778250 ms
- Sustained · Omit guest 3 · No-op · 2 clients · Maximum — Bolt 49.690375 ms, Kiri Lite 9.503625 ms
- Sustained · Omit guest 3 · No-op · 4 clients · Maximum — Bolt 31.024375 ms, Kiri Lite 25.722417 ms
- Sustained · Omit guest 3 · Shell · 1 client · Maximum — Bolt 11.063333 ms, Kiri Lite 9.466541 ms
- Sustained · Omit guest 3 · Shell · 4 clients · Maximum — Bolt 75.313750 ms, Kiri Lite 16.361125 ms

## Short jobs

Each of three guests ran 8,400 jobs across Bolt, Kiri Lite 0.3.3 and Docker Engine 29.10.2. The 44 comparisons cover 38 API and six CLI metrics. Each command ran serially and at fixed API client counts. The no-op runs `true`. The shell command writes and verifies a unique token.

| Eight API clients | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| No-op p99 (ms) | 9.81 | 24.88 | 126.99 |
| No-op throughput (jobs/s) | 1,547.15 | 592.76 | 84.49 |
| Shell p99 (ms) | 11.71 | 25.35 | 176.39 |
| Shell throughput (jobs/s) | 1,489.25 | 561.15 | 79.62 |

### Four-client shell check

All three engines shared one guest per trial. Each cell shows p99 in milliseconds. The combined row uses all 900 raw timings for each engine.

| Sample | Bolt | Kiri Lite | Docker |
| --- | ---: | ---: | ---: |
| Trial 1 | 6.751 | 20.697 | 83.368 |
| Trial 2 | 9.279 | 14.856 | 103.294 |
| Trial 3 | 7.450 | 19.461 | 76.279 |
| Combined | 7.632 | 15.176 | 81.406 |

[All short-job results and raw trials](stock/) · [Versions, hashes and guest settings](stock/setup.json)

## Sustained API load

Each series ran 57,600 timed jobs. Each of the three guests per peer ran two commands at one, two, four and eight concurrent clients. There were 1,200 timed jobs per engine per block. Each of the five columns counts wins across eight cases. Throughput divides completed jobs by total measured time. Latency percentiles use all raw samples in the selected guests.

| Peer | Jobs/s | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: | ---: |
| Kiri Lite | 8/8 | 8/8 | 8/8 | 8/8 | 5/8 |
| Docker | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |

[Kiri measurements](stress/details.md) · [Docker measurements](docker-stress/details.md) · [Kiri raw files](stress/) · [Docker raw files](docker-stress/)

## Scope and verification

We ran nine guests sequentially on one Apple M4 Max with four virtual CPUs and 2 GiB of RAM per guest. Every guest used LinuxKit 6.12.76 with its default fallback tunnel policy, tmpfs storage, a cached Alpine image and job networking disabled. The three series rotated positions in a [fixed schedule](schedule.json). For sustained trials the first engine varied across workloads and client counts. Each guest for a given peer used the same order for a given workload and client count. An order effect could therefore persist across guests.

Bolt and the benchmark clients ran as an unprivileged user. Docker and Kiri Lite ran as root. Docker used overlay2 with the containerd snapshotter, bridge, forwarding and firewall setup disabled. Kiri CLI measurements include Docker client startup. Each client waits for a job to finish before sending its next request. These measurements describe those configurations.

The host also ran other applications. The data cannot separate host scheduling stalls from engine or guest delays. We kept every timed observation. Development trials comparing worker preparation strategies preceded this fixed series and do not contribute to its scores.

| Round | First | Second | Third |
| --- | --- | --- | --- |
| 1 | Short | Kiri sustained | Docker sustained |
| 2 | Kiri sustained | Docker sustained | Short |
| 3 | Docker sustained | Short | Kiri sustained |

The 140,400 timed jobs exclude warmups. The measured executable came from the [Linux ARM64 distribution job on GitHub Actions](https://github.com/maqalaqil/bolt/actions/runs/49626320701). It is the same engine shipped in the ARM64 desktop package. These observations cover local container lifecycles. They exclude image downloads, desktop startup and VM boot. They cannot predict every host, kernel, workload or future maximum.

Run the [offline verifier](verify.py) from the repository root. The first command verifies checksums, engine identity, guest order and all reported scores. The [independent checker](independent.py) recalculates all 1,176 paired comparisons directly from raw observations using only the Python standard library. The last command fails on any tie or loss in any guest, pooled comparison or omission.

```sh
python3 -B results/0.3-dev.17/verify.py
python3 -B results/0.3-dev.17/independent.py
python3 -B results/0.3-dev.17/verify.py --strict
```

See the [benchmark guide](../../docs/benchmarking.md) for workload definitions and rerun instructions.
