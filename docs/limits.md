# Per-job resource limits on Linux

Give a job a budget for memory, CPU and processes. The options have the same names as in Docker, and work for `bolt run`, Compose and the [Docker API](api.md).

```bash
bolt run --memory 64m --cpus 0.5 --pids-limit 32 local:demo /bin/sh -ec 'cat /sys/fs/cgroup/memory.max'
```

On a Linux host with systemd, memory, CPU time and process limits need no setup. CPU sets usually need one file. See [set up a host](#set-up-a-host) for servers, containers and hosts without systemd.

| Option | Kernel setting | Meaning |
| --- | --- | --- |
| `-m`, `--memory 64m` | `memory.max` | Memory, including files that the job writes to its own filesystem. At least 1 MiB. `--memory-mb 64` is the same. |
| `--memory-swap 96m` | `memory.swap.max` | Memory and swap together. By default a job may use as much swap as memory. Use `-1` for no swap limit, or the same value as `--memory` for no swap. |
| `--memory-reservation 32m` | `memory.low` | Memory that the kernel tries to leave to the job when the host runs low. |
| `--cpus 0.375` | `cpu.max` | CPU time across all processes, at least 0.01. |
| `--cpu-quota`, `--cpu-period` | `cpu.max` | The same limit in microseconds, 100,000 per period by default. |
| `-c`, `--cpu-shares 512` | `cpu.weight` | Share of a busy CPU relative to other jobs, 1024 by default. |
| `--cpuset-cpus 0-2,4` | `cpuset.cpus` | CPUs that the job may use. |
| `--cpuset-mems 0` | `cpuset.mems` | Memory nodes that the job may use. |
| `--pids-limit 32` | `pids.max` | Processes and threads, including the first one. |
| `--ulimit nofile=1024:2048` | `setrlimit` | Soft and hard limit for each process. Repeat it for more limits. `-1` means unlimited. |
| `--shm-size 256m` | tmpfs size | A separate `/dev/shm` of this size. |

On current master, Bolt checks the effective CPU and memory node lists when applying a placement limit. Linux may grant a smaller set if some requested entries are unavailable. Bolt rejects an empty set or a grant outside the requested list, including a fallback to the entire parent set. This check runs at launch and on updates. It does not monitor later CPU hotplug events.

Sizes accept `b`, `k`, `m`, `g` and `t`, in powers of 1024. `--ulimit` and `--shm-size` need no cgroup. An account cannot raise its own hard limits, so Bolt refuses a `--ulimit` above the hard limit of the launching shell or service. A parent cgroup can impose stricter limits than the job asks for.

A command without limits gets no cgroup and pays nothing for this feature. `bolt serve` gives every container a new cgroup, so that it can be paused or limited later. The server makes and removes cgroups while no client waits for it. Under sustained load a small helper process, `bolt-cgroups`, does that work until the load ends.

This has a cost. Each container's cgroup has the `memory` and `io` controllers, which `docker stats` and the OOMKilled state read. The kernel needs time to set up and tear down a memory controller, so on GitHub's hosted runners `bolt serve` creates 5.3 to 13.4 percent fewer containers per second than without per-container cgroups, at 1 to 8 clients on x86-64 and ARM64. The loss grows with the number of clients. A cgroup is never reused, because the kernel cannot reset its OOM counters. The `cpu`, `cpuset` and `pids` controllers are turned on the first time a container asks for one of their limits, and stay on until the server ends. Without the `pids` controller, Bolt counts a container's tasks itself. With this cost, Bolt's median time per container is still 3.1 to 8.8 times shorter than Kiri's and 24 to 71 times shorter than Docker's in the same measurements, with lower 95th and 99th percentiles than both.

### Limit the writable layer

Files that a container writes outside volumes have no fixed limit. Set one with `--scratch-mb N` for `bolt run`.

On Linux 6.6 and later the writable layer is kept in memory, where it can grow to half of the machine's RAM. Put large outputs on a [volume](mounts.md), and set `--scratch-mb` or `--memory` when several jobs write a lot at once. On earlier kernels, such as the one in Ubuntu 22.04, the layer is a temporary directory in the Bolt store and can use its free disk space. The same applies on every kernel to a container that the [API server](api.md#containers-after-a-server-restart) keeps after its exit, so its memory limit does not cover these files. An explicit `--scratch-mb` always selects memory. On those kernels it then cannot remove or replace directories that came with the image.

`/dev/shm` is writable by every user of the container and holds up to 64 MiB. Choose another size with `--shm-size`.

## How limits apply

Bolt creates one [cgroup v2](https://docs.kernel.org/admin-guide/cgroup-v2.html) directory per limited job, writes the limits and starts the job inside it. The job sees that directory read-only as `/sys/fs/cgroup`, so runtimes such as Java, Go and Node.js can size themselves to the limit. Bolt removes the directory when the job ends.

A `--privileged` container gets a cgroup without limits too, if the host delegates one, and can write to `/sys/fs/cgroup`. Programs such as systemd can then manage cgroups inside the container. On other hosts the container starts without that directory. A command that `exec` starts while the container moves its processes waits for up to 200 ms. Other requests and containers do not wait.

If a limit cannot be enforced, the job does not start. Bolt reads each value back from the kernel and never retries without it.

A command started by [exec](services.md#run-a-command-inside-a-service) shares the service's budget and `--ulimit` values. If the service already fills its `--pids-limit`, exec fails. Leave room for diagnostic commands.

To change limits while an API container runs, use [`docker update`](api.md#change-limits-while-a-container-runs).

When the kernel stops a job for lack of memory, API inspect reports `State.OOMKilled`.

## Set up a host

Bolt looks for a place to create cgroups when the first limited job starts, in this order:

1. The directory in `BOLT_CGROUP_PARENT`.
2. The cgroup of its own service, if the service manager delegated it. For systemd, set `Delegate=yes` in the unit.
3. A new scope from the account's systemd user session. The Bolt process moves into that scope, which systemd removes when Bolt exits. `bolt serve` does this when it starts, other commands only for a limited job. If you run `bolt serve` from a unit of your own, prefer `Delegate=yes` so that it stays in its unit.

A command asks for that scope when its container needs it, and `bolt serve` asks when it starts. If systemd does not finish within five seconds, a container with limits fails to start with an error that says so. Containers without limits, and all other requests to `bolt serve` or a Compose project, never wait for systemd. A later start asks again.

Logged-in users on systemd distributions have a user session. For an account that runs without a login, enable one:

```bash
sudo loginctl enable-linger "$USER"
```

The host must use cgroup v2 alone, which is the default on current distributions. By default, systemd 255 delegates the `cpu`, `memory` and `pids` controllers to user sessions, and older versions may leave out `cpu`. `--cpuset-cpus` and `--cpuset-mems` need the `cpuset` controller too. If Bolt reports that a controller is not delegated, add this file, then run `sudo systemctl daemon-reload` and restart the session or the host:

```ini
# /etc/systemd/system/user@.service.d/delegate.conf
[Service]
Delegate=cpu cpuset io memory pids
```

### Use your own subtree

Without systemd, prepare a delegated subtree and name it in `BOLT_CGROUP_PARENT`. It needs an empty parent with the controllers enabled in `cgroup.subtree_control`, and a child that holds the launcher. The launching account needs permission to create directories there and to write `cgroup.procs` at the common ancestor of launcher and job. Bolt leaves the parent configuration unchanged.

```bash
export BOLT_CGROUP_PARENT=/sys/fs/cgroup/path/to/delegated/subtree
cat "$BOLT_CGROUP_PARENT/cgroup.subtree_control"
```

If the launcher is killed, an empty directory can remain in such a subtree. Its owner should remove it.

## Verify the integration

```bash
BOLT_TEST_ROOTFS=/absolute/path/to/alpine-minirootfs.tar.gz \
cargo test --locked --test limits -- --ignored
```

The tests check every limit on a live job, refusal without a session or cgroup, exec inside a full task budget and removal of the directories. Set `BOLT_TEST_CGROUP_PARENT` to check your own subtree as well.

## MCP Code Mode

[MCP program limits](mcp.md#limits-and-recovery) apply to agent orchestration. They do not set cgroup quotas on the containers that an agent starts.
