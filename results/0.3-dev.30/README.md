# Mac integration results for Bolt dev.30

On 21 December 2026 we ran 14 local environments sequentially on one Apple Silicon Mac. The [per-run data](mac-labs.csv) covers provisioning, readiness, HTTP responses and teardown. It excludes private project names and files. These are integration checks, separate from the [startup benchmarks](../../docs/benchmarking.md).

## Setup

- [Release v0.3.0-dev.30](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.30), commit `cb81b27a121062fe238036e16f13d56668948672`
- Apple Silicon app ZIP SHA-256 `34d7598b633691645999bd23ac55db81c995e2fb5979e364e74120a5e48769ed`
- Isolated Bolt Linux VM with 4 CPUs, 8 GiB RAM and a 16 GiB disk. The first run used the signed release guest before installation. The other 13 used the installed app with a byte-identical guest.
- [Socket access for one boot](../../docs/macos.md#let-a-trusted-container-control-bolt) allowed Floci to create sibling services and a local K3s node. The tests used local EKS emulation. They exercised no hosted AWS services.

## What passed

All 14 environments started and shut down successfully. At each readiness check the node was Ready, Floci reported the cluster active, and the database and cache were available. Summing those snapshots gives **222 of 222 tracked pods ready**. One run continued across a test runner interruption. The original startup process exited successfully.

After each teardown, the test found no lab containers, named volumes or custom networks. All 13 checked ports were free each time (4566, 6500, 8080, 6390–6394 and 7001–7005). An intermittent port retention report outside this suite remains under investigation. See [how to check the listener](../../docs/macos.md#if-a-port-stays-busy-after-removal).

## What needed a second check

The first run had no HTTP probes. In the other 13 runs, all 52 checks across Grafana, Pager, Prometheus and Alertmanager returned HTTP 200. The first product request returned **200 in five runs and 502 in eight**. All 13 environments eventually returned a valid product with HTTP 200. Two follow-ups required separate full runs. One same-run follow-up returned another 502 before succeeding.

The CSV lists successive follow-up status codes in order. Blank fields mean no probe was run. Repeat runs are excluded from the pod and teardown totals. This sample measures service readiness on one machine. It cannot establish the cause of a 502 or guarantee immediate availability.
