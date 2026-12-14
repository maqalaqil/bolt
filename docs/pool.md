# Prewarmed single-use containers

Use a pool when many short jobs need the same image, arguments and environment. The command prepares isolated containers up front, runs the requested payload once in each, and prepares replacements after each execution. Every job has its own writable layer. A released child can never return to the queue.

```bash
cargo build --locked --release
target/release/bolt import lab /path/to/alpine-minirootfs.tar.gz
target/release/bolt pool --size 4 --runs 200 lab /bin/true
target/release/bolt pool --size 2 --runs 6 -w /tmp lab /bin/sh -ec \
    'test ! -e marker && echo fresh >marker && cat marker'
```

Place pool settings before the usual run options. The pool size defaults to 4, with a range of 1 through 64. The run count defaults to 1 and supports up to 100,000. At most the requested number of jobs are prepared. The image is resolved once for the batch. A pool cannot publish a snapshot. Use trusted, noninteractive jobs. Each payload inherits standard streams and may perform its requested side effects multiple times.

## What happens before release

Each child completes namespace creation, optional cgroup placement, root filesystem setup, capability removal, working directory selection and command construction. The child keeps two control pipe ends until it executes. It acknowledges readiness and waits for a byte. The parent releases one child at a time and receives EOF when the kernel closes the pipe on exec. Payload execution is serial. Preparation can overlap across children. Once the payload exits, the parent reaps it and replenishes the queue if another job remains.

A failed command still counts as one run. The batch returns the first failing exit status after finishing the requested runs. A preparation or control-channel error interrupts the batch and drops outstanding workers. The launcher kills and reaps each undispatched child on drop.

## Interpreting the report

Payload output goes to stdout and stderr as usual. The final stderr line begins with `bolt pool: ` followed by JSON.

| Field | Measured interval |
| --- | --- |
| initial_ms | Option handling, image resolution, first worker setups and readiness |
| refill_spawn_ms | Parent time spent starting replacement workers |
| refill_wait_ms | Parent time waiting for replacement readiness |
| dispatch_to_exec_ms | Median and nearest-rank p95 from the release write through observed pipe closure |
| dispatch_to_exit_ms | Median and p95 from release through reaping |
| wall_ms | Whole batch including initial preparation, replacement waits, executions and cleanup |
| wall_ms_per_job | Batch time divided by all requested jobs |
| successful_jobs_per_second | Successful job count divided by total batch seconds |

The two dispatch distributions include only jobs with status zero. A batch with no successful jobs reports null for both. The dispatch clock excludes preparation, and pipe closure can be observed after the first instructions have executed. The wall clock excludes CLI startup and final report formatting. For comparisons with Docker or Kiri use the complete lifecycle harnesses in `bench/`. Dispatch timing alone cannot establish a full-lifecycle speedup.
