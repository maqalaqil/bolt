# Timing details and sensitivity checks

[Summary and original guest data](README.md) · [All unrounded metrics](summary.json)

## Pooled measurements

Kiri values come from the same guests as the Bolt build named in each row. Rates use summed block time. The seconds column gives the sum of block durations. Latencies are in milliseconds.

| Command | Clients | Guest build | Timed engine | Seconds | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | dev.12 | Bolt | 3.430978 | 1,049.3 | 0.7625 | 1.8644 | 3.0202 | 14.9135 |
| No-op | 1 | dev.12 | Kiri | 7.369487 | 488.5 | 1.8894 | 2.6464 | 5.6999 | 7.4302 |
| No-op | 1 | dev.13 | Bolt | 3.333123 | 1,080.1 | 0.7351 | 1.8030 | 2.8718 | 22.4398 |
| No-op | 1 | dev.13 | Kiri | 7.901023 | 455.6 | 2.0151 | 3.2127 | 5.8173 | 8.9931 |
| No-op | 2 | dev.12 | Bolt | 3.307781 | 1,088.3 | 1.6021 | 3.1890 | 8.7679 | 24.7502 |
| No-op | 2 | dev.12 | Kiri | 5.756855 | 625.3 | 2.9116 | 6.2795 | 7.8500 | 9.4441 |
| No-op | 2 | dev.13 | Bolt | 2.887950 | 1,246.6 | 1.5168 | 2.7493 | 3.8999 | 9.2594 |
| No-op | 2 | dev.13 | Kiri | 5.985586 | 601.4 | 2.9768 | 6.4099 | 8.0747 | 10.2872 |
| No-op | 4 | dev.12 | Bolt | 3.106069 | 1,159.0 | 3.2726 | 5.3566 | 11.7090 | 19.7760 |
| No-op | 4 | dev.12 | Kiri | 5.519563 | 652.2 | 5.4449 | 10.4587 | 12.4325 | 15.7521 |
| No-op | 4 | dev.13 | Bolt | 2.802396 | 1,284.6 | 2.9991 | 4.8117 | 6.5852 | 31.4642 |
| No-op | 4 | dev.13 | Kiri | 5.331659 | 675.2 | 5.3591 | 10.0626 | 11.5734 | 19.3959 |
| No-op | 8 | dev.12 | Bolt | 3.079356 | 1,169.1 | 6.7235 | 9.5596 | 16.6205 | 22.0273 |
| No-op | 8 | dev.12 | Kiri | 5.803958 | 620.3 | 11.6002 | 19.3673 | 29.5720 | 46.0235 |
| No-op | 8 | dev.13 | Bolt | 2.751628 | 1,308.3 | 6.2092 | 7.9368 | 9.7576 | 13.9521 |
| No-op | 8 | dev.13 | Kiri | 5.225522 | 688.9 | 10.8313 | 16.7366 | 19.4861 | 40.9463 |
| Shell | 1 | dev.12 | Bolt | 3.701632 | 972.5 | 0.8467 | 1.9435 | 3.7240 | 14.1562 |
| Shell | 1 | dev.12 | Kiri | 7.666779 | 469.6 | 1.9808 | 2.8443 | 5.4871 | 9.1919 |
| Shell | 1 | dev.13 | Bolt | 3.153082 | 1,141.7 | 0.7499 | 1.6910 | 2.4059 | 6.5409 |
| Shell | 1 | dev.13 | Kiri | 8.585138 | 419.3 | 2.0243 | 4.3362 | 6.2910 | 23.9036 |
| Shell | 2 | dev.12 | Bolt | 3.286116 | 1,095.5 | 1.5923 | 3.1659 | 7.6347 | 22.6542 |
| Shell | 2 | dev.12 | Kiri | 5.994948 | 600.5 | 3.0280 | 6.4392 | 7.9332 | 16.7970 |
| Shell | 2 | dev.13 | Bolt | 2.964734 | 1,214.3 | 1.4896 | 2.8098 | 4.0078 | 56.4367 |
| Shell | 2 | dev.13 | Kiri | 6.306816 | 570.8 | 3.0984 | 6.6521 | 8.4952 | 63.5679 |
| Shell | 4 | dev.12 | Bolt | 3.103558 | 1,160.0 | 3.2744 | 5.2269 | 11.1680 | 16.1817 |
| Shell | 4 | dev.12 | Kiri | 6.030663 | 596.9 | 6.1297 | 10.9119 | 12.8232 | 19.2577 |
| Shell | 4 | dev.13 | Bolt | 2.783940 | 1,293.1 | 3.0094 | 4.8206 | 6.4588 | 10.8248 |
| Shell | 4 | dev.13 | Kiri | 5.445120 | 661.1 | 5.3137 | 10.0915 | 12.1380 | 43.0613 |
| Shell | 8 | dev.12 | Bolt | 3.023675 | 1,190.6 | 6.7104 | 9.1976 | 15.0328 | 19.1088 |
| Shell | 8 | dev.12 | Kiri | 5.734206 | 627.8 | 11.7810 | 18.5338 | 21.2123 | 73.1461 |
| Shell | 8 | dev.13 | Bolt | 2.728434 | 1,319.4 | 6.1267 | 7.8320 | 9.2742 | 11.5830 |
| Shell | 8 | dev.13 | Kiri | 5.254983 | 685.1 | 10.9734 | 15.8625 | 16.9538 | 21.8455 |

## Strict leads by sample

The left side wins when it has higher throughput or lower latency. A tie never counts as a win. Omission rows exclude both guests in the named pair.

### dev.12 vs Kiri

| Sample | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Pooled | 8/8 | 8/8 | 8/8 | 7/8 | 3/8 |
| Pair 1 | 8/8 | 8/8 | 8/8 | 7/8 | 3/8 |
| Pair 2 | 8/8 | 8/8 | 8/8 | 6/8 | 2/8 |
| Pair 3 | 8/8 | 8/8 | 8/8 | 6/8 | 3/8 |
| Omit pair 1 | 8/8 | 8/8 | 8/8 | 6/8 | 3/8 |
| Omit pair 2 | 8/8 | 8/8 | 8/8 | 6/8 | 3/8 |
| Omit pair 3 | 8/8 | 8/8 | 8/8 | 7/8 | 3/8 |

### dev.13 vs Kiri

| Sample | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Pooled | 8/8 | 8/8 | 8/8 | 8/8 | 6/8 |
| Pair 1 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Pair 2 | 8/8 | 8/8 | 8/8 | 8/8 | 6/8 |
| Pair 3 | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |
| Omit pair 1 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Omit pair 2 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Omit pair 3 | 8/8 | 8/8 | 8/8 | 8/8 | 5/8 |

### dev.13 vs dev.12

| Sample | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Pooled | 8/8 | 8/8 | 8/8 | 8/8 | 5/8 |
| Pair 1 | 8/8 | 8/8 | 7/8 | 8/8 | 7/8 |
| Pair 2 | 7/8 | 8/8 | 7/8 | 6/8 | 6/8 |
| Pair 3 | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |
| Omit pair 1 | 7/8 | 8/8 | 8/8 | 7/8 | 6/8 |
| Omit pair 2 | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Omit pair 3 | 8/8 | 8/8 | 8/8 | 7/8 | 5/8 |

### Kiri in dev.13 vs dev.12 guests

| Sample | Jobs/s | Median | p95 | p99 | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Pooled | 4/8 | 4/8 | 4/8 | 4/8 | 2/8 |
| Pair 1 | 4/8 | 4/8 | 3/8 | 5/8 | 6/8 |
| Pair 2 | 7/8 | 7/8 | 6/8 | 6/8 | 4/8 |
| Pair 3 | 4/8 | 4/8 | 4/8 | 4/8 | 2/8 |
| Omit pair 1 | 4/8 | 3/8 | 4/8 | 5/8 | 2/8 |
| Omit pair 2 | 4/8 | 4/8 | 4/8 | 4/8 | 2/8 |
| Omit pair 3 | 7/8 | 7/8 | 6/8 | 6/8 | 4/8 |

## p99 by workload and sample

Values are milliseconds. The Kiri columns show the control measured with the respective build.

### Pooled

| Command | Clients | Bolt dev.12 | Kiri with dev.12 | Bolt dev.13 | Kiri with dev.13 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 3.02025 | 5.69987 | 2.87179 | 5.81729 |
| No-op | 2 | 8.76792 | 7.85000 | 3.89992 | 8.07475 |
| No-op | 4 | 11.70904 | 12.43250 | 6.58521 | 11.57342 |
| No-op | 8 | 16.62050 | 29.57196 | 9.75758 | 19.48613 |
| Shell | 1 | 3.72400 | 5.48712 | 2.40592 | 6.29096 |
| Shell | 2 | 7.63467 | 7.93317 | 4.00779 | 8.49517 |
| Shell | 4 | 11.16796 | 12.82325 | 6.45875 | 12.13800 |
| Shell | 8 | 15.03275 | 21.21233 | 9.27421 | 16.95379 |

### Pair 1

| Command | Clients | Bolt dev.12 | Kiri with dev.12 | Bolt dev.13 | Kiri with dev.13 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 2.75179 | 5.57450 | 2.32987 | 5.55783 |
| No-op | 2 | 9.02221 | 7.67558 | 3.79162 | 8.29346 |
| No-op | 4 | 9.74433 | 11.01217 | 7.59087 | 10.62558 |
| No-op | 8 | 16.99842 | 18.46004 | 8.81825 | 16.73096 |
| Shell | 1 | 3.17242 | 5.44225 | 2.25458 | 5.31762 |
| Shell | 2 | 6.52600 | 7.56133 | 3.54604 | 7.86442 |
| Shell | 4 | 10.75150 | 10.80500 | 6.33863 | 10.88729 |
| Shell | 8 | 14.03717 | 17.71650 | 9.44042 | 16.29283 |

### Pair 2

| Command | Clients | Bolt dev.12 | Kiri with dev.12 | Bolt dev.13 | Kiri with dev.13 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 3.20512 | 5.93446 | 4.70433 | 5.69846 |
| No-op | 2 | 6.00413 | 7.77800 | 3.16317 | 7.54596 |
| No-op | 4 | 12.61363 | 11.44829 | 6.43442 | 11.17550 |
| No-op | 8 | 15.83704 | 17.82471 | 10.22987 | 15.78029 |
| Shell | 1 | 3.15250 | 5.65854 | 2.46279 | 5.41096 |
| Shell | 2 | 4.60579 | 7.93317 | 5.98933 | 8.12613 |
| Shell | 4 | 13.40233 | 12.00925 | 6.00338 | 10.26892 |
| Shell | 8 | 15.64612 | 15.95842 | 9.25429 | 16.68958 |

### Pair 3

| Command | Clients | Bolt dev.12 | Kiri with dev.12 | Bolt dev.13 | Kiri with dev.13 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 3.02025 | 5.60117 | 2.55167 | 6.13971 |
| No-op | 2 | 8.89546 | 8.08167 | 4.93313 | 8.02662 |
| No-op | 4 | 10.39304 | 13.35700 | 5.84292 | 12.52608 |
| No-op | 8 | 16.53837 | 37.98392 | 10.57812 | 23.91217 |
| Shell | 1 | 5.02363 | 5.41750 | 2.40592 | 7.52142 |
| Shell | 2 | 9.33696 | 8.23100 | 4.29871 | 12.98954 |
| Shell | 4 | 10.47396 | 13.34004 | 6.92983 | 13.82300 |
| Shell | 8 | 14.87129 | 29.91446 | 8.75808 | 17.58213 |

### Omit pair 1

| Command | Clients | Bolt dev.12 | Kiri with dev.12 | Bolt dev.13 | Kiri with dev.13 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 3.10404 | 5.84442 | 3.38996 | 6.01837 |
| No-op | 2 | 8.60637 | 7.92638 | 3.89992 | 7.91858 |
| No-op | 4 | 12.19458 | 12.88533 | 6.00363 | 12.14192 |
| No-op | 8 | 16.52179 | 33.73904 | 10.37067 | 21.46517 |
| Shell | 1 | 3.78458 | 5.48712 | 2.40846 | 6.57725 |
| Shell | 2 | 8.02558 | 8.02192 | 4.60275 | 9.01358 |
| Shell | 4 | 11.75042 | 13.06150 | 6.49067 | 12.45158 |
| Shell | 8 | 15.27483 | 22.36546 | 9.00883 | 17.08696 |

### Omit pair 2

| Command | Clients | Bolt dev.12 | Kiri with dev.12 | Bolt dev.13 | Kiri with dev.13 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 2.92129 | 5.60117 | 2.48338 | 5.97046 |
| No-op | 2 | 9.02221 | 7.85571 | 4.07338 | 8.21371 |
| No-op | 4 | 10.38500 | 12.88533 | 6.87008 | 11.72208 |
| No-op | 8 | 16.82542 | 33.73904 | 9.41388 | 21.46517 |
| Shell | 1 | 4.13858 | 5.44225 | 2.36171 | 6.53358 |
| Shell | 2 | 8.51412 | 7.84350 | 3.79175 | 8.78067 |
| Shell | 4 | 10.75150 | 13.04075 | 6.69317 | 12.45158 |
| Shell | 8 | 14.76283 | 22.36546 | 9.27421 | 17.02267 |

### Omit pair 3

| Command | Clients | Bolt dev.12 | Kiri with dev.12 | Bolt dev.13 | Kiri with dev.13 |
| --- | ---: | ---: | ---: | ---: | ---: |
| No-op | 1 | 2.99042 | 5.69987 | 3.11117 | 5.64858 |
| No-op | 2 | 7.69621 | 7.75717 | 3.45063 | 8.24025 |
| No-op | 4 | 12.08292 | 11.30942 | 6.88067 | 10.86442 |
| No-op | 8 | 16.82542 | 18.36646 | 9.47479 | 16.27196 |
| Shell | 1 | 3.17242 | 5.58308 | 2.38471 | 5.36800 |
| Shell | 2 | 5.55617 | 7.81758 | 3.79175 | 8.08975 |
| Shell | 4 | 11.42287 | 11.60717 | 6.10450 | 10.61513 |
| Shell | 8 | 15.35346 | 16.77254 | 9.39500 | 16.56408 |

## Every tie and loss against Kiri

Each entry gives Bolt / Kiri. Latencies are in milliseconds and throughput is in jobs per second. An equals sign marks a tie. The same underlying observation can contribute to several subsets.

### dev.12 vs Kiri

| Sample | Command | Clients | Jobs/s | Median | p95 | p99 | Max |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Pooled | No-op | 1 | — | — | — | — | 14.913542 / 7.430208 |
| Pooled | No-op | 2 | — | — | — | 8.767917 / 7.850000 | 24.750208 / 9.444125 |
| Pooled | No-op | 4 | — | — | — | — | 19.776042 / 15.752084 |
| Pooled | Shell | 1 | — | — | — | — | 14.156250 / 9.191875 |
| Pooled | Shell | 2 | — | — | — | — | 22.654208 / 16.797000 |
| Pair 1 | No-op | 1 | — | — | — | — | 14.913542 / 7.385083 |
| Pair 1 | No-op | 2 | — | — | — | 9.022208 / 7.675583 | 11.745458 / 8.627042 |
| Pair 1 | No-op | 4 | — | — | — | — | 14.326458 / 12.432500 |
| Pair 1 | No-op | 8 | — | — | — | — | 22.027333 / 20.386667 |
| Pair 1 | Shell | 1 | — | — | — | — | 9.780791 / 7.782875 |
| Pair 2 | No-op | 1 | — | — | — | — | 13.143209 / 7.253959 |
| Pair 2 | No-op | 2 | — | — | — | — | 12.948042 / 9.444125 |
| Pair 2 | No-op | 4 | — | — | — | 12.613625 / 11.448292 | 19.776042 / 12.284250 |
| Pair 2 | Shell | 1 | — | — | — | — | 11.404542 / 9.191875 |
| Pair 2 | Shell | 2 | — | — | — | — | 13.420917 / 8.355500 |
| Pair 2 | Shell | 4 | — | — | — | 13.402334 / 12.009250 | — |
| Pair 2 | Shell | 8 | — | — | — | — | 19.108750 / 16.650500 |
| Pair 3 | No-op | 1 | — | — | — | — | 9.818708 / 7.430208 |
| Pair 3 | No-op | 2 | — | — | — | 8.895458 / 8.081667 | 24.750208 / 8.863708 |
| Pair 3 | No-op | 4 | — | — | — | — | 15.966750 / 15.752084 |
| Pair 3 | Shell | 1 | — | — | — | — | 14.156250 / 6.102042 |
| Pair 3 | Shell | 2 | — | — | — | 9.336958 / 8.231000 | 22.654208 / 16.797000 |
| Omit pair 1 | No-op | 1 | — | — | — | — | 13.143209 / 7.430208 |
| Omit pair 1 | No-op | 2 | — | — | — | 8.606375 / 7.926375 | 24.750208 / 9.444125 |
| Omit pair 1 | No-op | 4 | — | — | — | — | 19.776042 / 15.752084 |
| Omit pair 1 | Shell | 1 | — | — | — | — | 14.156250 / 9.191875 |
| Omit pair 1 | Shell | 2 | — | — | — | 8.025584 / 8.021916 | 22.654208 / 16.797000 |
| Omit pair 2 | No-op | 1 | — | — | — | — | 14.913542 / 7.430208 |
| Omit pair 2 | No-op | 2 | — | — | — | 9.022208 / 7.855709 | 24.750208 / 8.863708 |
| Omit pair 2 | No-op | 4 | — | — | — | — | 15.966750 / 15.752084 |
| Omit pair 2 | Shell | 1 | — | — | — | — | 14.156250 / 7.782875 |
| Omit pair 2 | Shell | 2 | — | — | — | 8.514125 / 7.843500 | 22.654208 / 16.797000 |
| Omit pair 3 | No-op | 1 | — | — | — | — | 14.913542 / 7.385083 |
| Omit pair 3 | No-op | 2 | — | — | — | — | 12.948042 / 9.444125 |
| Omit pair 3 | No-op | 4 | — | — | — | 12.082917 / 11.309416 | 19.776042 / 12.432500 |
| Omit pair 3 | Shell | 1 | — | — | — | — | 11.404542 / 9.191875 |
| Omit pair 3 | Shell | 2 | — | — | — | — | 13.420917 / 13.007250 |

### dev.13 vs Kiri

| Sample | Command | Clients | Jobs/s | Median | p95 | p99 | Max |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Pooled | No-op | 1 | — | — | — | — | 22.439792 / 8.993125 |
| Pooled | No-op | 4 | — | — | — | — | 31.464250 / 19.395917 |
| Pair 1 | No-op | 4 | — | — | — | — | 31.464250 / 12.048542 |
| Pair 2 | No-op | 1 | — | — | — | — | 22.439792 / 8.993125 |
| Pair 2 | Shell | 2 | — | — | — | — | 56.436708 / 10.931042 |
| Omit pair 1 | No-op | 1 | — | — | — | — | 22.439792 / 8.993125 |
| Omit pair 2 | No-op | 4 | — | — | — | — | 31.464250 / 19.395917 |
| Omit pair 3 | No-op | 1 | — | — | — | — | 22.439792 / 8.993125 |
| Omit pair 3 | No-op | 4 | — | — | — | — | 31.464250 / 15.061125 |
| Omit pair 3 | Shell | 2 | — | — | — | — | 56.436708 / 11.051333 |

## Bolt server descriptors

Ranges include observations after every timed block in the guest, including Kiri blocks. Network counts cover only network namespace references. The idle sample followed a pause of at least 500 ms. A snapshot can miss short peaks. A closed descriptor does not prove kernel teardown has finished.

| Pair | Build | Network after block | Network after idle | Total after idle | Shortest rest (ms) |
| --- | --- | ---: | ---: | ---: | ---: |
| 1 | dev.12 | 0 | 0 | 4 | 500.790 |
| 1 | dev.13 | 0 | 0 | 4 | 501.027 |
| 2 | dev.12 | 0 | 0 | 4 | 500.807 |
| 2 | dev.13 | 0 | 0 | 4 | 501.349 |
| 3 | dev.12 | 0 | 0 | 4 | 500.639 |
| 3 | dev.13 | 0 | 0 | 4 | 500.119 |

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
