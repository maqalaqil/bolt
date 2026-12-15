# Per-job resource limits on Linux

Bolt can place each job in its own ephemeral [cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html) leaf. The launcher stays in its original cgroup. Jobs with no limit flags skip this setup.

| Option | Controller | Meaning |
| --- | --- | --- |
| `--memory-mb 64` | `memory.max` | 64 MiB of cgroup-charged memory. Swap policy stays inherited. |
| `--pids-limit 8` | `pids.max` | Eight kernel tasks including threads and the job's initial process. |
| `--cpus 0.375` | `cpu.max` | 37,500 µs of CPU time per 100,000 µs period, shared across tasks. |

Each option can stand alone. Use positive whole numbers for MiB and tasks, and at least 0.01 for CPU quota. A parent cgroup can impose stricter limits. The memory budget includes charged tmpfs writes.

### Limit the writable layer

Files that a container writes outside volumes have no fixed limit. Set one with `--scratch-mb N` for `bolt run`.

On Linux 6.6 and later the writable layer is kept in memory, where it can grow to half of the machine's RAM. Put large outputs on a [volume](mounts.md), and set `--scratch-mb` or `--memory-mb` when several jobs write a lot at once. On earlier kernels, such as the one in Ubuntu 22.04, the layer is a temporary directory in the Bolt store and can use its free disk space. An explicit `--scratch-mb` always selects memory. On those kernels it then cannot remove or replace directories that came with the image.

`/dev/shm` is writable by every user of the container and holds up to 64 MiB.

## Run a limited job

Use an existing private, delegated cgroup v2 subtree. A typical delegation has an empty parent, a child holding the launcher and room for sibling job leaves. The host administrator or service manager must enable the relevant controllers in the delegated parent's `cgroup.subtree_control`. The launching account needs permission to create leaves and to write `cgroup.procs` at the common ancestor of launcher and job. Bolt leaves the parent configuration unchanged.

```bash
export BOLT_CGROUP_PARENT=/sys/fs/cgroup/path/to/delegated/subtree
cat "$BOLT_CGROUP_PARENT/cgroup.subtree_control"
bolt run --memory-mb 64 --pids-limit 8 --cpus 0.375 local:demo /bin/sh -ec 'cat /proc/self/cgroup'
```

A command started by [exec](services.md#run-a-command-inside-a-service) shares the service's cgroup and consumes its existing CPU, memory and task budget. Linux must support `clone3` with `CLONE_INTO_CGROUP` for that command. If the running job already fills its `pids.max`, exec fails. Reserve space for diagnostic commands and any processes they may spawn.

Bolt verifies the filesystem, creates a fresh leaf and checks the kernel values before launch. The child joins before the payload executes. Missing delegation, a missing controller, a denied migration or an invalid value prevents execution. Normal cleanup removes the leaf when the launcher reaps the child. Abrupt launcher termination can leave empty directories that the delegation owner should inspect.

## Verify the integration

```bash
BOLT_TEST_ROOTFS=/absolute/path/to/alpine-minirootfs.tar.gz \
BOLT_TEST_CGROUP_PARENT="$BOLT_CGROUP_PARENT" \
cargo test --locked --test limits -- --ignored
```

The test verifies refusal on missing delegation and ordinary directories. With BOLT_TEST_CGROUP_PARENT set, it also checks a live job's membership, all three limit files, leaf removal and whether the job can start a second process under one-task and two-task budgets.

## MCP Code Mode

[MCP program limits](mcp.md#limits-and-recovery) apply to agent orchestration. They do not set cgroup quotas on the containers that an agent starts.
