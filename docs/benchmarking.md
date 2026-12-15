# Measuring concurrent API performance

The native benchmark compares complete container lifecycles on a single Linux host. It records throughput, median, p95 and p99 latency for both a no-op and a shell job that checks for a clean filesystem, writes a unique token, reads it back and verifies the value.

## Run the full comparison

Use a dedicated Linux x86-64 or arm64 test machine with the [runtime prerequisites](../README.md#quick-start), Python 3.9+, Bash, curl, gzip and GNU coreutils. Start Docker and Kiri Lite locally and install the Docker CLI. Point both socket paths at dedicated test engines. Unix sockets can be forwarded, so confirm that the daemons and client run on the same host.

```bash
cargo build --locked --release
DOCKER_SOCKET=/run/docker.sock KIRI_SOCKET=/run/kiri/docker.sock bash bench/native.sh
```

The script verifies the pinned Alpine archive, starts Bolt with a temporary image store and loads the same layer into each selected engine. It leaves the benchmark image tagged `bolt-local:bench` on Docker and Kiri. An existing tag with a different image ID stops the script. Set `BOLT_FIXTURE` to the matching Alpine minirootfs tar.gz to run offline. Use `BOLT_BIN` to select a different Bolt executable.

To omit a peer, explicitly set its socket to `none`. A missing selected socket is an error. A Bolt-only smoke test needs no Docker CLI.

```bash
DOCKER_SOCKET=none KIRI_SOCKET=none RUNS=8 WARMUPS=1 REPEATS=1 LEVELS=1,2,4 bash bench/native.sh
```

The script writes a new directory named `bolt-native-<UTC timestamp>`. Set `RESULT_DIR` to choose an unused path. Open `Bolt-benchmarks.html` offline to compare API and CLI latency, peak throughput and results at each client count. Expand the individual times to inspect the samples. Set `BENCH_ENVIRONMENT` when launching the script to label the environment, for example `BENCH_ENVIRONMENT='Apple Virtualization guest'`.

The separate `throughput.html` shows the range of block rates. Its companion `throughput.json` contains every measured API matrix latency, block duration, workload, engine version, layer digest and the order in which the blocks ran. Keep the executable digest in `bolt.sha256` with the results.

The files `api.json` and `api-shell.json` contain separate single-client trials. The CLI trial in `cli.json` includes process startup and output capture. The concurrent API report excludes CLI startup and does not attach to the command's output.

To regenerate the combined report from a completed run, use the following command. It checks host metadata, image layers, job counts and the reported statistics against the raw samples. Use the same code version that collected the measurements.

```bash
python3 bench/native_report.py /path/to/results --environment 'Apple Virtualization guest'
```

## Repeat just the API matrix

With the same tag already loaded and all selected daemons running, specify their Unix sockets directly.

```bash
python3 bench/throughput.py --bolt /run/bolt.sock --docker /run/docker.sock \
    --kiri /run/kiri/docker.sock --runs 100 --warmups 5 --repeats 3 \
    --levels 1,2,4,8 --output trial.json
```

| Native script variable | Default | Meaning for the API matrix |
| --- | ---: | --- |
| RUNS | 100 | Jobs per measured block, shared across clients |
| WARMUPS | 5 | Untimed jobs per client before each block. The standalone Python command defaults to one. |
| REPEATS | 3 | Blocks per engine, workload and client count |
| LEVELS | 1,2,4,8 | Simultaneous clients. Defaults above RUNS are skipped. Explicit counts must be distinct and between 1 and the smaller of RUNS and 64. |

A default three-engine run measures 7,200 matrix jobs plus warmups and the separate serial trials. Use small values for a smoke test. For tail latency, use at least several hundred jobs per row and repeat the experiment on an idle machine.

## How to interpret a row

The report counts first places separately for median, p95, p99 and throughput. Each comparison uses one workload, interface and client count. The default run compares latency across four serial tests and eight API tests with fixed client counts. The latter eight also measure throughput. Each tied leader receives a first place, using unrounded values. A single-engine run omits these rankings.

Each worker checks engine identity, version and image metadata, warms its own HTTP connection, then waits for every other worker. The block clock starts when the workers are released together. Each sends create, start, wait and remove for one container at a time, taking the next available job until the block drains. The clock stops when the final removal response arrives. Only one engine is measured at a time. First position rotates across repetitions. Engines receive the same commands and tokens within a block, with external networking disabled and the image cached.

- **Jobs per second** divides all successful jobs in a row by the sum of the measured block durations. The block range shows run-to-run variation.
- **Latency** starts before create and ends after removal. It includes HTTP processing and reconnects. The median pools the raw samples. The p95 and p99 use nearest rank.
- **Failures** stop the trial. The client attempts forced removal after a failed start or wait. An incomplete report records the error and suppresses rankings. Check the engines for leftovers after connection loss.

The client uses a closed loop, so it measures performance with a fixed number of callers and no external request queue. Python scheduling and host contention can limit throughput. This test excludes image pulls, application readiness, resource consumption and network I/O. Compare matched rows on the same host. Prewarmed pool dispatch timings and older software-emulated runs cover different conditions.
