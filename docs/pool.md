# Prewarmed single-use containers

Use a pool when many short jobs need the same image, arguments and environment. Each run consumes a fresh container. Writable jobs get a private layer. Every worker is discarded after one use.

```bash
cargo build --locked --release
target/release/bolt import lab /path/to/alpine-minirootfs.tar.gz
target/release/bolt pool --size 4 --runs 200 lab /bin/true
target/release/bolt pool --size 8 --parallel 4 --runs 200 lab /bin/true
target/release/bolt pool --size 2 --runs 6 -w /tmp lab /bin/sh -ec \
    'test ! -e marker && echo fresh >marker && cat marker'
```

## Choose a batch size and concurrency

Place pool settings before the usual run options. Bolt resolves the image and its [startup settings](registry.md#image-settings-and-identity) once for the batch. Omit the command to use the image defaults. Each worker receives the same effective arguments, directory and environment. A pool cannot publish a snapshot.

| Option | Default | Meaning |
| --- | --- | --- |
| `--runs N` | 1 | Number of jobs to execute, from 1 to 100,000 |
| `--size N` | 4 | Maximum number of workers in setup, ready or executing combined, from 1 to 64 |
| `--parallel N` | 1 | Maximum number of dispatched jobs awaiting reap, from 1 to the pool size |

Both size and parallelism are capped at the run count. With `--size 8 --parallel 4`, four workers can execute while the remaining four prepare or wait for release. A larger pool can hide setup delays but costs more memory, file descriptors and kernel resources. Parallel execution requires Linux process descriptors. Bolt requests one atomically with `clone3` and uses `pidfd_open` after legacy `clone` on hosts where `clone3` is unavailable. Serial batches avoid both operations. Compare several settings on the target machine using the same command and run count, checking throughput alongside p95 latency.

Keep the default of one active payload if order matters. Use parallelism only for independent, trusted, noninteractive jobs. Pool workers require `--network none`. Explicitly mounted directories and volumes are shared across workers, so use read-only input and avoid competing writes. Jobs share the caller's standard streams, so they can compete for input and interleave output. Per-job CPU, task and memory limits apply separately to every worker, including those waiting for dispatch. Budget for the entire pool.

## How dispatch works

Each child completes namespace creation, optional cgroup placement, root filesystem setup, capability reduction, working directory selection and command construction. It retains two control pipe ends, acknowledges readiness and waits for a release byte. The first batch is fully prepared before dispatch.

The launcher stays single-threaded. For parallel batches it polls readiness pipes, exec acknowledgements and Linux process descriptors. A newly ready worker can run while an earlier worker is still preparing. As payloads finish, the launcher reaps them in any order and starts replacements up to the size and run limits. In serial mode the parent waits directly on the next worker.

A failed command counts as one run. The batch finishes all requested runs and returns the first failing exit status in dispatch order. A setup or control-channel error interrupts the batch. The launcher kills and reaps outstanding children on drop.

## Interpreting the report

Payload output goes to stdout and stderr as usual. The final stderr line begins with `bolt pool: ` followed by JSON.

| Field | Meaning |
| --- | --- |
| runs, successes, failures | Requested run count and the number of zero and nonzero exits |
| size, parallel | Effective worker and dispatch limits |
| peak_in_flight | Highest number of released workers whose status had yet to be collected |
| initial_ms | Option handling, image resolution, initial worker setup and readiness |
| refill_spawn_ms | Parent time spent starting replacement workers |
| refill_wait_ms | Time blocked awaiting events while a replacement is needed and capacity is available. This can overlap other jobs. |
| dispatch_to_exec_ms | Median and nearest-rank p95 from the release write through observed pipe closure |
| dispatch_to_exit_ms | Median and p95 from release through reaping |
| wall_ms | Whole batch including initial preparation, replacement waits, executions and cleanup |
| wall_ms_per_job | Batch time divided by all requested jobs |
| successful_jobs_per_second | Successful job count divided by total batch seconds |

Both dispatch distributions include only jobs with status zero. A batch with no successful jobs reports null for both. Dispatch excludes preparation, and the parent can observe pipe closure after execution has begun. In parallel batches, wall time per job measures throughput cost. It does not measure a single job's latency. The wall clock excludes CLI startup and final report formatting. Compare full lifecycles with Docker or Kiri using the harnesses in `bench/`.

## MCP Code Mode

The [Code Mode companion](mcp.md) exposes `bolt.jobs.pool()` on Linux and Windows. A program can request up to 32 runs and four concurrent jobs per batch.
