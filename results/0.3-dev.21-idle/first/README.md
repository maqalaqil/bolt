# Initial Ubuntu series

The [first workflow run](https://github.com/maqalaqil/bolt/actions/runs/49808917129) tested the published dev.21 executable in nine fresh ARM64 VMs. GitHub assigned two different kernel builds. The table keeps each trial separate. Scores add the 44 short-job and 40 sustained comparisons for the numbered round.

| Round | vs. Kiri Lite | vs. Docker |
| --- | ---: | ---: |
| 1 | 84/84 | 84/84 |
| 2 | 84/84 | 84/84 |
| 3 | 84/84 | 84/84 |

| VM | Run attempt | Kernel | Runner image | Matrix start UTC | CPU idle before test |
| --- | ---: | ---: | ---: | ---: | ---: |
| [short 1](stock/trial-1/) | 1 | 6.8.0-1077-azure | 20261213.219.1 | 13:35:45Z | 99.64% |
| [short 2](stock/trial-2/) | 1 | 6.8.0-1077-azure | 20261213.219.1 | 13:35:36Z | 99.66% |
| [short 3](stock/trial-3/) | 1 | 6.8.0-1073-azure | 20261207.214.1 | 13:35:36Z | 99.55% |
| [kiri 1](stress/trial-1/) | 1 | 6.8.0-1077-azure | 20261213.219.1 | 13:34:50Z | 99.71% |
| [kiri 2](stress/trial-2/) | 1 | 6.8.0-1077-azure | 20261213.219.1 | 13:34:43Z | 99.61% |
| [kiri 3](stress/trial-3/) | 1 | 6.8.0-1073-azure | 20261207.214.1 | 13:34:40Z | 99.67% |
| [docker 1](docker-stress/trial-1/) | 1 | 6.8.0-1073-azure | 20261207.214.1 | 13:34:37Z | 99.82% |
| [docker 2](docker-stress/trial-2/) | 1 | 6.8.0-1073-azure | 20261207.214.1 | 13:34:37Z | 99.70% |
| [docker 3](docker-stress/trial-3/) | 1 | 6.8.0-1077-azure | 20261213.219.1 | 13:34:37Z | 99.67% |

The [second series](../) required one runner image before any measurements started. Both series retain every completed trial. The [offline verifier](../verify.py) checks both.
