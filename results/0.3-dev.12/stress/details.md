# Timing details and sensitivity checks

[Summary and original guest data](README.md) · [All unrounded metrics](summary.json)

## Pooled measurements

Kiri values come from the same guests as the Bolt build named in each row. Rates use summed block time. All other measurements below are milliseconds.

| Command | Clients | Guest build | Timed engine | Seconds | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | dev.11 | Bolt | 4.900808 | 734.6 | 1.1616 | 2.0090 | 6.8736 | 9.9201 |
| No-op | 1 | dev.11 | Kiri | 10.393345 | 346.4 | 2.6993 | 4.9576 | 6.7962 | 18.3867 |
| No-op | 1 | dev.12 | Bolt | 3.466000 | 1,038.7 | 0.7749 | 1.8824 | 3.0332 | 12.7910 |
| No-op | 1 | dev.12 | Kiri | 8.171130 | 440.6 | 2.0696 | 3.3752 | 5.8857 | 13.4702 |
| No-op | 2 | dev.11 | Bolt | 3.623179 | 993.6 | 1.6656 | 3.0729 | 11.9073 | 18.2379 |
| No-op | 2 | dev.11 | Kiri | 6.779569 | 531.0 | 3.4051 | 7.1144 | 8.8886 | 28.1394 |
| No-op | 2 | dev.12 | Bolt | 3.208466 | 1,122.0 | 1.5998 | 2.9615 | 7.0376 | 15.2152 |
| No-op | 2 | dev.12 | Kiri | 6.038463 | 596.2 | 3.0589 | 6.2939 | 7.8453 | 9.3444 |
| No-op | 4 | dev.11 | Bolt | 3.395565 | 1,060.2 | 2.9872 | 11.4111 | 15.8346 | 27.2712 |
| No-op | 4 | dev.11 | Kiri | 6.526568 | 551.6 | 6.7237 | 11.4420 | 13.5421 | 42.8053 |
| No-op | 4 | dev.12 | Bolt | 3.157556 | 1,140.1 | 3.2654 | 5.3530 | 13.7386 | 35.6903 |
| No-op | 4 | dev.12 | Kiri | 5.625953 | 639.9 | 5.5683 | 10.5349 | 12.8299 | 54.0659 |
| No-op | 8 | dev.11 | Bolt | 3.087784 | 1,165.9 | 5.2689 | 18.7782 | 25.1190 | 58.7297 |
| No-op | 8 | dev.11 | Kiri | 6.075798 | 592.5 | 13.0120 | 18.6374 | 22.5610 | 34.1986 |
| No-op | 8 | dev.12 | Bolt | 3.143506 | 1,145.2 | 6.6788 | 12.8534 | 18.1860 | 26.7995 |
| No-op | 8 | dev.12 | Kiri | 5.880582 | 612.2 | 12.3541 | 17.8186 | 20.1683 | 36.0363 |
| Shell | 1 | dev.11 | Bolt | 5.199879 | 692.3 | 1.2319 | 2.0767 | 7.2130 | 18.6856 |
| Shell | 1 | dev.11 | Kiri | 9.624530 | 374.0 | 2.4706 | 3.9620 | 6.1441 | 21.5813 |
| Shell | 1 | dev.12 | Bolt | 3.500179 | 1,028.5 | 0.7784 | 1.7900 | 3.2114 | 12.7668 |
| Shell | 1 | dev.12 | Kiri | 9.440605 | 381.3 | 2.2376 | 4.4840 | 6.2714 | 192.1472 |
| Shell | 2 | dev.11 | Bolt | 3.668249 | 981.4 | 1.7166 | 3.1136 | 11.2005 | 15.5433 |
| Shell | 2 | dev.11 | Kiri | 7.544602 | 477.2 | 3.7192 | 7.5107 | 9.2060 | 37.7280 |
| Shell | 2 | dev.12 | Bolt | 3.246778 | 1,108.8 | 1.5969 | 3.1374 | 8.2987 | 14.1936 |
| Shell | 2 | dev.12 | Kiri | 6.335274 | 568.2 | 3.1574 | 6.5930 | 7.9307 | 64.0924 |
| Shell | 4 | dev.11 | Bolt | 3.087377 | 1,166.0 | 2.7317 | 9.2341 | 14.6749 | 39.0529 |
| Shell | 4 | dev.11 | Kiri | 6.977808 | 515.9 | 7.1069 | 12.2664 | 15.9679 | 62.3725 |
| Shell | 4 | dev.12 | Bolt | 3.134535 | 1,148.5 | 3.2664 | 5.7422 | 11.3738 | 15.3270 |
| Shell | 4 | dev.12 | Kiri | 5.711604 | 630.3 | 5.8056 | 10.3881 | 11.4812 | 17.7960 |
| Shell | 8 | dev.11 | Bolt | 2.924761 | 1,230.9 | 4.9894 | 17.6558 | 22.9044 | 69.1333 |
| Shell | 8 | dev.11 | Kiri | 6.934357 | 519.2 | 14.5257 | 22.6367 | 31.4901 | 89.2810 |
| Shell | 8 | dev.12 | Bolt | 3.120593 | 1,153.6 | 6.6338 | 10.2198 | 18.8168 | 40.3467 |
| Shell | 8 | dev.12 | Kiri | 6.050473 | 595.0 | 13.0095 | 17.7051 | 18.7878 | 30.1950 |

## Strict leads by sample

The left side wins when it has higher throughput or lower latency. A tie never counts as a win. Omission rows exclude both guests in the named pair.

### dev.11 vs Kiri

| Sample | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Pooled | 8/8 | 8/8 | 7/8 | 2/8 | 7/8 |
| Pair 1 | 8/8 | 8/8 | 6/8 | 1/8 | 2/8 |
| Pair 2 | 8/8 | 8/8 | 7/8 | 1/8 | 6/8 |
| Pair 3 | 8/8 | 8/8 | 7/8 | 3/8 | 5/8 |
| Omit pair 1 | 8/8 | 8/8 | 7/8 | 3/8 | 6/8 |
| Omit pair 2 | 8/8 | 8/8 | 7/8 | 2/8 | 6/8 |
| Omit pair 3 | 8/8 | 8/8 | 6/8 | 2/8 | 7/8 |

### dev.12 vs Kiri

| Sample | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Pooled | 8/8 | 8/8 | 8/8 | 5/8 | 6/8 |
| Pair 1 | 8/8 | 8/8 | 8/8 | 5/8 | 2/8 |
| Pair 2 | 8/8 | 8/8 | 8/8 | 5/8 | 1/8 |
| Pair 3 | 8/8 | 8/8 | 8/8 | 4/8 | 4/8 |
| Omit pair 1 | 8/8 | 8/8 | 8/8 | 6/8 | 5/8 |
| Omit pair 2 | 8/8 | 8/8 | 8/8 | 5/8 | 5/8 |
| Omit pair 3 | 8/8 | 8/8 | 8/8 | 4/8 | 3/8 |

### dev.12 vs dev.11

| Sample | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Pooled | 5/8 | 4/8 | 7/8 | 8/8 | 6/8 |
| Pair 1 | 4/8 | 3/8 | 4/8 | 7/8 | 4/8 |
| Pair 2 | 6/8 | 5/8 | 7/8 | 8/8 | 7/8 |
| Pair 3 | 7/8 | 3/8 | 4/8 | 8/8 | 7/8 |
| Omit pair 1 | 8/8 | 4/8 | 7/8 | 8/8 | 7/8 |
| Omit pair 2 | 6/8 | 4/8 | 5/8 | 8/8 | 5/8 |
| Omit pair 3 | 5/8 | 4/8 | 8/8 | 8/8 | 6/8 |

### Kiri in dev.12 vs dev.11 guests

| Sample | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Pooled | 8/8 | 8/8 | 7/8 | 7/8 | 4/8 |
| Pair 1 | 4/8 | 4/8 | 3/8 | 3/8 | 3/8 |
| Pair 2 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Pair 3 | 8/8 | 8/8 | 8/8 | 8/8 | 6/8 |
| Omit pair 1 | 8/8 | 8/8 | 8/8 | 8/8 | 6/8 |
| Omit pair 2 | 7/8 | 8/8 | 7/8 | 7/8 | 4/8 |
| Omit pair 3 | 6/8 | 7/8 | 6/8 | 7/8 | 5/8 |

## p99 by workload and sample

Values are milliseconds. The Kiri columns show the control measured with the respective build.

### Pooled

| Command | Clients | Bolt dev.11 | Kiri with dev.11 | Bolt dev.12 | Kiri with dev.12 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 6.87362 | 6.79621 | 3.03325 | 5.88567 |
| No-op | 2 | 11.90733 | 8.88858 | 7.03763 | 7.84529 |
| No-op | 4 | 15.83458 | 13.54213 | 13.73863 | 12.82992 |
| No-op | 8 | 25.11900 | 22.56096 | 18.18600 | 20.16825 |
| Shell | 1 | 7.21304 | 6.14412 | 3.21137 | 6.27137 |
| Shell | 2 | 11.20046 | 9.20596 | 8.29867 | 7.93075 |
| Shell | 4 | 14.67488 | 15.96792 | 11.37379 | 11.48117 |
| Shell | 8 | 22.90442 | 31.49012 | 18.81683 | 18.78783 |

### Pair 1

| Command | Clients | Bolt dev.11 | Kiri with dev.11 | Bolt dev.12 | Kiri with dev.12 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 6.70104 | 5.74629 | 3.03325 | 5.51546 |
| No-op | 2 | 11.94271 | 8.33379 | 6.88979 | 7.94829 |
| No-op | 4 | 15.47563 | 11.40729 | 14.86887 | 12.94758 |
| No-op | 8 | 22.24288 | 18.03125 | 16.27775 | 22.64208 |
| Shell | 1 | 7.17642 | 5.69883 | 3.06700 | 7.50413 |
| Shell | 2 | 11.12237 | 7.84533 | 7.72554 | 7.87954 |
| Shell | 4 | 14.59163 | 16.94562 | 12.45121 | 11.49858 |
| Shell | 8 | 19.47071 | 17.46408 | 20.62600 | 18.68750 |

### Pair 2

| Command | Clients | Bolt dev.11 | Kiri with dev.11 | Bolt dev.12 | Kiri with dev.12 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 7.33471 | 6.91242 | 2.78433 | 5.60425 |
| No-op | 2 | 11.53804 | 8.74117 | 8.23783 | 7.77979 |
| No-op | 4 | 16.48838 | 16.06837 | 6.86367 | 12.26700 |
| No-op | 8 | 20.85908 | 24.64296 | 18.40671 | 18.12912 |
| Shell | 1 | 7.22096 | 6.84567 | 2.70783 | 5.57596 |
| Shell | 2 | 10.93212 | 10.14517 | 6.02325 | 7.98546 |
| Shell | 4 | 14.44454 | 13.68383 | 11.34163 | 11.20925 |
| Shell | 8 | 31.47896 | 28.61596 | 18.79521 | 19.01063 |

### Pair 3

| Command | Clients | Bolt dev.11 | Kiri with dev.11 | Bolt dev.12 | Kiri with dev.12 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 6.66025 | 7.75338 | 3.08729 | 6.76942 |
| No-op | 2 | 12.01133 | 9.21292 | 6.01462 | 7.81267 |
| No-op | 4 | 15.68037 | 14.22325 | 13.07554 | 12.67362 |
| No-op | 8 | 34.39796 | 23.80163 | 18.21533 | 18.10346 |
| Shell | 1 | 7.21304 | 5.73125 | 6.41967 | 5.50929 |
| Shell | 2 | 11.48171 | 9.36317 | 8.60896 | 7.90242 |
| Shell | 4 | 15.00200 | 15.34196 | 9.42625 | 11.62133 |
| Shell | 8 | 20.37171 | 54.31321 | 12.98279 | 17.85475 |

### Omit pair 1

| Command | Clients | Bolt dev.11 | Kiri with dev.11 | Bolt dev.12 | Kiri with dev.12 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 6.92129 | 7.34671 | 3.01887 | 6.08146 |
| No-op | 2 | 11.56442 | 9.05067 | 7.03763 | 7.81267 |
| No-op | 4 | 16.16979 | 15.78483 | 11.77946 | 12.58342 |
| No-op | 8 | 25.77629 | 24.40150 | 18.34096 | 18.12633 |
| Shell | 1 | 7.22096 | 6.41683 | 3.47279 | 5.53667 |
| Shell | 2 | 11.26696 | 9.63963 | 8.29867 | 7.94821 |
| Shell | 4 | 14.78087 | 15.20542 | 10.64929 | 11.47787 |
| Shell | 8 | 25.43854 | 46.98817 | 15.91537 | 18.79150 |

### Omit pair 2

| Command | Clients | Bolt dev.11 | Kiri with dev.11 | Bolt dev.12 | Kiri with dev.12 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 6.70104 | 6.62942 | 3.08729 | 6.22063 |
| No-op | 2 | 11.97579 | 8.88858 | 6.14075 | 7.85588 |
| No-op | 4 | 15.63350 | 13.09896 | 14.42092 | 12.94758 |
| No-op | 8 | 26.15200 | 22.28933 | 17.70688 | 20.92758 |
| Shell | 1 | 7.18612 | 5.71229 | 3.28921 | 6.59500 |
| Shell | 2 | 11.22433 | 8.38133 | 8.34446 | 7.90242 |
| Shell | 4 | 14.82533 | 16.05142 | 11.37379 | 11.59587 |
| Shell | 8 | 20.15733 | 35.60388 | 18.81683 | 18.35008 |

### Omit pair 3

| Command | Clients | Bolt dev.11 | Kiri with dev.11 | Bolt dev.12 | Kiri with dev.12 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 6.92129 | 6.60513 | 2.89179 | 5.55358 |
| No-op | 2 | 11.88150 | 8.61796 | 8.07612 | 7.85967 |
| No-op | 4 | 16.06492 | 13.30129 | 13.82483 | 12.82992 |
| No-op | 8 | 21.52375 | 21.17846 | 18.01029 | 20.95400 |
| Shell | 1 | 7.19362 | 6.32750 | 3.03392 | 6.57171 |
| Shell | 2 | 10.99488 | 9.16071 | 7.72554 | 7.96192 |
| Shell | 4 | 14.50579 | 16.25346 | 11.86575 | 11.40958 |
| Shell | 8 | 25.43854 | 26.07621 | 19.72725 | 18.80996 |

## Every tie and loss against Kiri

Each entry gives Bolt / Kiri. Latencies are in milliseconds and throughput is in jobs per second. An equals sign marks a tie. The same underlying observation can contribute to several subsets.

### dev.11 vs Kiri

| Sample | Command | Clients | Jobs/s | Median | p95 | p99 | Max |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Pooled | No-op | 1 | — | — | — | 6.873625 / 6.796209 | — |
| Pooled | No-op | 2 | — | — | — | 11.907334 / 8.888583 | — |
| Pooled | No-op | 4 | — | — | — | 15.834584 / 13.542125 | — |
| Pooled | No-op | 8 | — | — | 18.778166 / 18.637375 | 25.119000 / 22.560958 | 58.729708 / 34.198584 |
| Pooled | Shell | 1 | — | — | — | 7.213042 / 6.144125 | — |
| Pooled | Shell | 2 | — | — | — | 11.200458 / 9.205958 | — |
| Pair 1 | No-op | 1 | — | — | — | 6.701042 / 5.746292 | 9.122584 / 7.508709 |
| Pair 1 | No-op | 2 | — | — | — | 11.942709 / 8.333792 | — |
| Pair 1 | No-op | 4 | — | — | — | 15.475625 / 11.407291 | 17.780334 / 12.518209 |
| Pair 1 | No-op | 8 | — | — | 18.421208 / 16.295375 | 22.242875 / 18.031250 | 31.570417 / 19.225875 |
| Pair 1 | Shell | 1 | — | — | — | 7.176417 / 5.698833 | 9.323459 / 7.763292 |
| Pair 1 | Shell | 2 | — | — | — | 11.122375 / 7.845333 | 12.936042 / 8.771125 |
| Pair 1 | Shell | 8 | — | — | 16.869083 / 16.217708 | 19.470708 / 17.464083 | 21.873958 / 18.728417 |
| Pair 2 | No-op | 1 | — | — | — | 7.334709 / 6.912417 | — |
| Pair 2 | No-op | 2 | — | — | — | 11.538042 / 8.741167 | 16.487750 / 14.882041 |
| Pair 2 | No-op | 4 | — | — | 12.763666 / 12.036291 | 16.488375 / 16.068375 | — |
| Pair 2 | Shell | 1 | — | — | — | 7.220958 / 6.845667 | — |
| Pair 2 | Shell | 2 | — | — | — | 10.932125 / 10.145166 | — |
| Pair 2 | Shell | 4 | — | — | — | 14.444542 / 13.683833 | — |
| Pair 2 | Shell | 8 | — | — | — | 31.478958 / 28.615959 | 69.133333 / 58.112125 |
| Pair 3 | No-op | 2 | — | — | — | 12.011333 / 9.212917 | — |
| Pair 3 | No-op | 4 | — | — | — | 15.680375 / 14.223250 | — |
| Pair 3 | No-op | 8 | — | — | 20.578750 / 19.847500 | 34.397959 / 23.801625 | 58.729708 / 31.816000 |
| Pair 3 | Shell | 1 | — | — | — | 7.213042 / 5.731250 | 18.685625 / 11.935625 |
| Pair 3 | Shell | 2 | — | — | — | 11.481709 / 9.363167 | — |
| Pair 3 | Shell | 4 | — | — | — | — | 39.052875 / 24.702125 |
| Omit pair 1 | No-op | 2 | — | — | — | 11.564416 / 9.050667 | — |
| Omit pair 1 | No-op | 4 | — | — | 12.293458 / 11.967000 | 16.169792 / 15.784833 | — |
| Omit pair 1 | No-op | 8 | — | — | — | 25.776292 / 24.401500 | 58.729708 / 34.198584 |
| Omit pair 1 | Shell | 1 | — | — | — | 7.220958 / 6.416834 | — |
| Omit pair 1 | Shell | 2 | — | — | — | 11.266958 / 9.639625 | — |
| Omit pair 1 | Shell | 4 | — | — | — | — | 39.052875 / 24.702125 |
| Omit pair 2 | No-op | 1 | — | — | — | 6.701042 / 6.629417 | — |
| Omit pair 2 | No-op | 2 | — | — | — | 11.975792 / 8.888583 | — |
| Omit pair 2 | No-op | 4 | — | — | — | 15.633500 / 13.098958 | — |
| Omit pair 2 | No-op | 8 | — | — | 19.479333 / 18.630001 | 26.152000 / 22.289333 | 58.729708 / 31.816000 |
| Omit pair 2 | Shell | 1 | — | — | — | 7.186125 / 5.712291 | 18.685625 / 11.935625 |
| Omit pair 2 | Shell | 2 | — | — | — | 11.224333 / 8.381334 | — |
| Omit pair 3 | No-op | 1 | — | — | — | 6.921291 / 6.605125 | — |
| Omit pair 3 | No-op | 2 | — | — | — | 11.881500 / 8.617958 | — |
| Omit pair 3 | No-op | 4 | — | — | 11.669208 / 11.165167 | 16.064917 / 13.301291 | — |
| Omit pair 3 | No-op | 8 | — | — | 17.573292 / 17.565833 | 21.523750 / 21.178459 | — |
| Omit pair 3 | Shell | 1 | — | — | — | 7.193625 / 6.327500 | — |
| Omit pair 3 | Shell | 2 | — | — | — | 10.994875 / 9.160709 | — |
| Omit pair 3 | Shell | 8 | — | — | — | — | 69.133333 / 58.112125 |

### dev.12 vs Kiri

| Sample | Command | Clients | Jobs/s | Median | p95 | p99 | Max |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Pooled | No-op | 2 | — | — | — | — | 15.215208 / 9.344375 |
| Pooled | No-op | 4 | — | — | — | 13.738625 / 12.829916 | — |
| Pooled | Shell | 2 | — | — | — | 8.298667 / 7.930750 | — |
| Pooled | Shell | 8 | — | — | — | 18.816834 / 18.787833 | 40.346667 / 30.195042 |
| Pair 1 | No-op | 1 | — | — | — | — | 10.942500 / 6.803334 |
| Pair 1 | No-op | 2 | — | — | — | — | 15.215208 / 8.874375 |
| Pair 1 | No-op | 4 | — | — | — | 14.868875 / 12.947583 | 35.690292 / 21.314291 |
| Pair 1 | Shell | 2 | — | — | — | — | 11.891875 / 9.142792 |
| Pair 1 | Shell | 4 | — | — | — | 12.451209 / 11.498583 | 15.327042 / 13.817417 |
| Pair 1 | Shell | 8 | — | — | — | 20.626000 / 18.687500 | 40.346667 / 20.254166 |
| Pair 2 | No-op | 1 | — | — | — | — | 11.130959 / 7.661542 |
| Pair 2 | No-op | 2 | — | — | — | 8.237834 / 7.779792 | 13.040083 / 9.344375 |
| Pair 2 | No-op | 4 | — | — | — | — | 16.479834 / 16.211500 |
| Pair 2 | No-op | 8 | — | — | — | 18.406708 / 18.129125 | 22.051417 / 20.954000 |
| Pair 2 | Shell | 1 | — | — | — | — | 10.600584 / 8.000709 |
| Pair 2 | Shell | 4 | — | — | — | 11.341625 / 11.209250 | 14.113542 / 12.544500 |
| Pair 2 | Shell | 8 | — | — | — | — | 22.574709 / 19.931084 |
| Pair 3 | No-op | 2 | — | — | — | — | 12.317250 / 9.279625 |
| Pair 3 | No-op | 4 | — | — | — | 13.075542 / 12.673625 | — |
| Pair 3 | No-op | 8 | — | — | — | 18.215333 / 18.103458 | 21.031833 / 20.767500 |
| Pair 3 | Shell | 1 | — | — | — | 6.419667 / 5.509291 | 12.766792 / 7.104125 |
| Pair 3 | Shell | 2 | — | — | — | 8.608958 / 7.902416 | 12.444125 / 9.396250 |
| Omit pair 1 | No-op | 2 | — | — | — | — | 13.040083 / 9.344375 |
| Omit pair 1 | No-op | 8 | — | — | — | 18.340959 / 18.126333 | 22.051417 / 20.954000 |
| Omit pair 1 | Shell | 1 | — | — | — | — | 12.766792 / 8.000709 |
| Omit pair 1 | Shell | 2 | — | — | — | 8.298667 / 7.948208 | — |
| Omit pair 2 | No-op | 2 | — | — | — | — | 15.215208 / 9.279625 |
| Omit pair 2 | No-op | 4 | — | — | — | 14.420917 / 12.947583 | — |
| Omit pair 2 | Shell | 2 | — | — | — | 8.344459 / 7.902416 | 12.444125 / 9.396250 |
| Omit pair 2 | Shell | 8 | — | — | — | 18.816834 / 18.350083 | 40.346667 / 30.195042 |
| Omit pair 3 | No-op | 1 | — | — | — | — | 11.130959 / 7.661542 |
| Omit pair 3 | No-op | 2 | — | — | — | 8.076125 / 7.859667 | 15.215208 / 9.344375 |
| Omit pair 3 | No-op | 4 | — | — | — | 13.824833 / 12.829916 | 35.690292 / 21.314291 |
| Omit pair 3 | Shell | 4 | — | — | — | 11.865750 / 11.409584 | 15.327042 / 13.817417 |
| Omit pair 3 | Shell | 8 | — | — | — | 19.727250 / 18.809958 | 40.346667 / 20.254166 |

## Bolt server descriptors

Ranges include observations after every timed block in the guest, including Kiri blocks. Network counts cover only network namespace references. The idle sample followed a pause of at least 500 ms. A snapshot can miss short peaks. A closed descriptor does not prove kernel teardown has finished.

| Pair | Build | Network after block | Network after idle | Total after idle | Shortest rest (ms) |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | dev.11 | 0 | 0 | 4 | 500.913 |
| 1 | dev.12 | 0 | 0 | 4 | 500.122 |
| 2 | dev.11 | 0 | 0 | 4 | 500.147 |
| 2 | dev.12 | 0 | 0 | 4 | 501.920 |
| 3 | dev.11 | 0 | 0 | 4 | 500.606 |
| 3 | dev.12 | 0 | 0 | 4 | 500.661 |

## Verify the numbers

In this directory use `shasum -a 256 -c SHA256SUMS` to verify the files. The following Python example recalculates every summary row, including the omitted-pair subsets, directly from the raw blocks.

```python
import json, math, statistics
from pathlib import Path

report = json.loads(Path("summary.json").read_text())
for sample in report["samples"].values():
    for build, engines in sample["metrics"].items():
        guests = [json.loads(Path(f"pair-{i}/{build}/throughput.json").read_text())
                  for i in sample["included_pairs"]]
        for engine, rows in engines.items():
            for key, row in rows.items():
                work, level = key.split("-")
                blocks = [b for g in guests for b in g["blocks"] if
                          (b["engine"], b["workload"], b["level"]) == (engine, work, int(level))]
                x = sorted(t for b in blocks for t in b["raw_ms"])
                ns = sum(b["elapsed_ns"] for b in blocks)
                assert len(x) == row["count"] == 1200 * len(guests)
                assert ns == row["elapsed_ns"]
                assert len(x) * 1e9 / ns == row["jobs_per_sec"]
                assert statistics.median(x) == row["median_ms"]
                assert x[math.ceil(.95 * len(x)) - 1] == row["p95_ms"]
                assert x[math.ceil(.99 * len(x)) - 1] == row["p99_ms"]
                assert max(x) == row["max_ms"]
print("All measurements matched.")
```
