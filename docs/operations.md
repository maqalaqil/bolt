# Operating Bolt

Bolt targets trusted local jobs and development services. Start with a private pilot on a dedicated Linux host, separate from unrelated workloads. A user namespace is part of the isolation model and the host kernel remains shared. See the [security policy](../SECURITY.md).

## Preflight

Use a regular user on Linux x86-64 or ARM64 with user namespaces, rootless OverlayFS and a writable private local filesystem. The following commands verify permission to create the required namespaces and check that the intended engine is on the path.

```bash
test "$(id -u)" -ne 0
unshare -Urnmpf --mount-proc true
bolt --version
umask 077
export BOLT_HOME="${BOLT_HOME:-$HOME/.local/share/bolt}"
mkdir -p "$BOLT_HOME/run"
stat -c '%U %a %n' "$BOLT_HOME" "$BOLT_HOME/run"
```

Both directories should belong to the runtime user and have mode 700. If a preflight fails, use a supported guest or consult the host administrator. Do not relax host-wide security policies for a demo. Use a trusted local filesystem with atomic rename and advisory file locks. Keep image data out of shared home directories.

1. Run the [demo](../demo.sh) in a separate temporary store with `BOLT_BIN="$(command -v bolt)" bash demo.sh` from a source checkout.
2. Import a known-good native image by digest or verify its archive with the publisher before import. Run a read-only probe. Preload images before a burst of requests.
3. Apply a host-level service budget and configure [per-job limits](limits.md). Verify each controller with a real job before admitting traffic. The writable layer has [no default limit](limits.md#limit-the-writable-layer). API containers keep their files in the store until you remove them. Budget disk space for stopped containers as well as running ones.
4. If using the [Unix API](api.md), place the socket in the private run directory. Use a supervisor that captures stdout and stderr, sets a deadline, and manages the whole process group. Run one daemon per socket.

## Check the host with bolt doctor

`bolt doctor` tries each part that Bolt needs and prints the command that fixes a missing one. It works before the first image is imported.

```bash
bolt doctor
bolt doctor --json | jq '.checks[] | select(.status != "ok")'
```

It opens namespaces, mounts an overlay and runs a small built-in container twice from a temporary store. The store is deleted afterwards. The reported time is the second run and includes starting the `bolt` program. The checks need no network and do not change your images, volumes or services. The first container on a host with delegated IDs starts [one idle process](registry.md#how-identities-map-to-the-host) per account, as any `bolt run` does.

| Mark | Meaning |
| --- | --- |
| `ok` | The part works. |
| `warn` | An optional feature such as limits, bridges or image pulls is unavailable. Other containers run. |
| `FAIL` | Bolt cannot run containers here. The command exits with status 1. |

`--json` prints one line with `ok`, `version` and `checks`. Each check has an `id`, a `status` of `ok`, `warn` or `fail`, a `detail` and a `fix` when something is missing.

### Write a report for a bug

`bolt diag report` saves the doctor result with the kernel version, distribution, CPU count, memory, seven kernel settings and the number of images, volumes and services. The file is `bolt-report-N.json` in the current directory, readable only by your account. Use `-o FILE` for another name or `-o -` for standard output. An existing file is never replaced.

The report has no environment values, container or image names, logs or command lines. Your store path, home directory, cgroup parent and host name are replaced with labels such as `<store>`. Read it before you share it.

## Signals to monitor

| Observation | Action |
| --- | --- |
| `GET /version` fails or hangs | Check the supervisor and socket ownership. Verify a full create, start, wait and remove cycle with a cached image. |
| HTTP 503 | Stop adding work and retry with bounded backoff. Check the active waits and number of different cold image pulls. |
| HTTP 409 on create | Remove completed records after recording their exit status. The server keeps up to 64 jobs. |
| Job status 125 or HTTP 500 | Inspect the daemon log and verify namespace permission, image state, free space and controller delegation. Avoid automatic retries of non-idempotent jobs. |
| Increasing disk usage | Check the store, retained images, snapshot archives and logs. There is no automatic image garbage collection. |
| Unexpected latency | Separate import time, queueing and execution. Compare on the same CPU, image, storage, kernel and concurrency. |

Check the job's returned status even after HTTP 200. For sensitive workloads use your own log retention and redaction policy. API containers keep up to [100 MiB of logs](docker-cli.md#retention-and-delivery) each in the store. Collect them before removal.

## Budget for standby workers

During [sustained offline API traffic](api.md#standby-workers-for-sustained-offline-jobs), dev.26 can hold up to 12 unused workers on both loopback-only kernels and kernels with fallback tunnels. At most eight workers can be preparing at a time. The published dev.22 limits are 32 and four respectively. Each uses a process, private namespaces and mounts, a control socket and usually a process descriptor. Writable workers also have a fresh scratch layer. These resources count toward host and service limits even when the API has few active jobs.

Allow for one cleanup helper and an extra mount namespace descriptor for each running job dispatched through a worker. After a job exits, the daemon can pass the descriptor to the helper for closing. In dev.26, explicitly deleting an eligible offline container during a burst can also send its detached in-memory root to the same helper. A stopped container keeps its files for restart until removal. Disk-backed roots close locally with their scratch directories. The helper holds the latest descriptor until another arrives or the helper shuts down. That way, the daemon has already closed its copy when the helper drops the previous one. A bounded socket queue (16 KiB requested send buffer) may also hold references while the kernel tears down earlier mounts. Each reference can retain a complete mount tree and its scratch data. If the helper or its queue is unavailable, the daemon closes the descriptor itself.

Bolt checks capacity before starting a reserve and about every 250 ms during matching traffic. It needs room for at least eight workers. The estimate considers open descriptors, file and process limits, namespace quotas, available memory and visible cgroup v2 memory and task limits. It leaves a margin of 64 descriptors and 256 MiB, then budgets 24 MiB per worker. These estimates cannot guarantee capacity when other processes share the same limits.

Without a matching launch, the daemon schedules unused workers for shutdown after 40 ms. For intermittent traffic on loopback-only kernels, workers stay ready for up to 350 ms instead. This requires at least two gaps of 32 ms or more in the last eight offline starts of the burst. Running jobs continue. The daemon checks for cancelled workers to exit without blocking the request loop. Ordinary launches remain available while the next reserve waits for that cleanup. On preparation failures or resource pressure, Bolt can discard the reserve and pause preparation for one second. An ordinary launch can still fail if the host is out of resources. Kernel cleanup can outlast the idle interval.

For removed containers, a separate helper deletes files first and groups the final closes of detached disk mounts. It starts closing a group after a 75 ms gap, five seconds of gathering or 1,536 mounts, whichever comes first. When the time or mount limit is reached, the next groups hold at most 512 mounts until a quiet gap. File limits, available memory and the user namespace quota can reduce that cap. Two queues hold up to 128 items each. Drains triggered by the time or capacity limit use up to 256 closing threads. A quiet drain or shutdown uses up to 128. A deletion worker requests a parent directory sync every 64 discarded mounts, starting with the first group. This bounds the amount of metadata in each batch without scheduling extra commits during startup. These hints do not delay forced drains or change how kept containers are stored. If another such sync is still running, the worker skips this request and continues deleting. The daemon retires an idle helper after 320 ms. A busy disk can still delay jobs during a drain or when the queues fill. Kept layers stay on disk for restarts and file copies.

During sustained traffic the cgroup helper removes at most eight old cgroups per request. For up to 50 ms after taking a cgroup, brief pauses between clients let the helper continue instead of making the API loop remove cgroups. Each new container still gets a fresh cgroup on hosts that support them.

For a tight service budget or a throughput comparison, drain active jobs and restart the daemon with the following option. Keep any existing bind grants in the launch command.

```bash
bolt serve --socket "$BOLT_HOME/run/bolt.sock" --no-standby </dev/null
```

This disables standby workers and their start pacing. Short bursts can still use [deferred network cleanup](api.md#offline-network-cleanup). Compare jobs per second and p99 latency with the same image, kernel, concurrency and pauses. Include a continuous run long enough to overlap cleanup with new requests.

## Local services

Use [service controls](services.md) and [Compose](compose.md) to inspect live supervisors. Check a real request after startup, since a listening relay can precede application readiness. Inspect named volumes and back up important data separately. Check [bridge and outbound requirements](networking.md) before enabling service DNS. Payload limits exclude the supervisor, port relay, network helper with its DNS service, builder and sibling services. Budget the entire user account.

Use `bolt stop NAME` for standalone detached jobs and `bolt compose down` from each project before upgrading. Both send SIGTERM and allow ten seconds for shutdown by default. Use `--timeout SECONDS` for a different grace period. Finish important writes first, verify cleanup and confirm published ports have closed. The [Docker API](api.md#send-a-signal-or-stop-a-job) also supports graceful stop and a configurable timeout. The [counter stack](../examples/stack/) includes a disposable persistence and shutdown check.

For deployment checks use `bolt compose up --wait --wait-timeout 60` with an application-specific `healthcheck`. Inspect `bolt compose ps` for `unhealthy` and rising restart counts. Run the probe manually with `exec -T` to diagnose failures. Health checks consume the service’s task budget and their output goes to `/dev/null`. A failing probe alone leaves the process running. Prefer a bounded retry policy for services with side effects. See [health checks and restarts](services.md#health-checks-and-restarts).

For an exec readiness check, start a long-running trusted service and run `bolt exec NAME /bin/true` if that program exists in the image. For the counter example use `bolt compose exec -T worker python3 --version`. A failed command can leave the original service healthy. If setup fails, check kernel support for pidfd-based `setns`, the service status and its remaining task budget. The [service guide](services.md#run-a-command-inside-a-service) lists the requirements.

For a web service, record the first response through its public route as well as the health check. Verify the response body. In the [dev.30 local lab checks](../results/0.3-dev.30/), eight of 13 initial product requests returned 502 even though the tracked pods were ready.

On macOS, [check the listener PID](macos.md#if-a-port-stays-busy-after-removal) if a port stays busy after teardown. Save the container list and engine status before interrupting other workloads.

To check an HTTP route through a local ingress, run the following from the source checkout with Python 3. Replace the example host, path and expected fields with values from a read-only route in your service.

```sh
python3 scripts/check-readiness.py --port 8080 --host preview.test --path /items/1 \
  --expect '{"id":1}' --attempts 3 --interval 2
```

The probe connects directly to IPv4 loopback. The optional host overrides the HTTP Host header. A pass requires HTTP 200 and matching top-level JSON fields in a response of at most 256 KiB. A failed first request returns a nonzero exit code even after recovery. Add `--allow-recovery` for a deployment that explicitly permits a warm-up period. Both modes preserve `first_ready` separately from `ready`.

In the current source checkout, `--timeout` sets a deadline for the whole attempt (five seconds by default). A server that sends headers and then trickles bytes can time out even with HTTP 200. The report omits response bodies. For each attempt, `connect_ms`, `headers_ms` and `elapsed_ms` measure time from the start of that attempt until TCP connects, headers arrive and the check ends, respectively. A missing timing means the step did not finish. A timeout or transport error includes the phase that failed. See [diagnosing a slow first request](kubernetes.md#diagnose-a-slow-first-request).

## Upgrade and rollback

Restart the daemon and recreate existing services with the new executable before using interactive exec, health checks, restart policies, port lookup or graceful shutdown. A client upgrade alone cannot add the feature to running supervisors.

Starting with `0.3.0-dev.2`, newly built and pulled tags include the image’s startup settings. The new executable still reads old tags. Rebuild or pull from the original trusted digest to recover the defaults. Inspect the result with `bolt image inspect TAG` and review existing commands. Positional arguments now replace `CMD` and are passed to an image entrypoint. Use `--entrypoint ''` to run a complete replacement command.

Older executables cannot read the new tag format. Use a separate `BOLT_HOME` for a trial and keep a matching store backup for rollback. Preserve any newer application data separately before restoring a backup.

### Images after a rollback

Since `0.3.0-dev.21`, images that you pull or load are stored by layer. Upgrading needs no migration. `0.3.0-dev.20` and earlier cannot read such images, so after going back to one of them on the same store:

| Image | In the earlier version |
| --- | --- |
| Stored by the earlier version, also under names that the new version added | Works as before |
| Pulled or loaded by the new version, also under a name that existed before | Fails with `invalid image reference`. Pull or load it again with the earlier version. |

Until you have done that for every such image, `bolt images` of the earlier version fails with the same error. The message names the next image.

Volumes are not affected. Images that the earlier version loads again also work in the new one.

### Steps

1. Keep the previous executable, source commit, checksums and original image archives. Stop new submissions, wait for active jobs, record results and delete completed records.
2. Send SIGTERM to the supervised daemon and confirm its children and socket have gone away. SIGTERM gives all running containers their stop timeout at the same time, ten seconds by default, and refuses new connections. A second SIGTERM kills them at once. Set the stop limit of your service manager a few seconds above the longest timeout, for example `TimeoutStopSec=30` in systemd. Pulls stop too. The next server [finds the containers again](api.md#containers-after-a-server-restart) and their logs, but not their events. It starts those with a [restart policy](api.md#restart-policies) again.
3. Back up the stopped store, including `owners/`, with permissions and hard links preserved. Reimport older images without ownership records before using non-root users. Install the new binary under a versioned path, test in a separate store, then switch the supervisor to the tested version.
4. Run the preflight, read-only job and API probes again. On failure, stop the new version and select the previous executable and its matching store backup. Never restore onto a live store.

After an unclean shutdown, first confirm that the old process and workers are gone. Inspect any stale socket, staging directories and [cgroup leaves](limits.md) before cleanup. Preserve logs and a copy of the store for diagnosis. Reimport damaged layers from verified archives.

## What the runtime does

1. Import hashes the archive, validates the required paths, extracts it once, then atomically updates the tag. Bolt records archive ownership separately and applies it to the stored tree on the first launch with [delegated IDs](registry.md#file-ownership). Tags use letters, digits, underscore, period, colon and dash. Use a private local filesystem for the store.
2. By default a fork-like Linux clone creates a new child in new mount, PID, IPC, UTS and network namespaces. All containers of an account share [one mapped user namespace](registry.md#how-identities-map-to-the-host). Without delegated IDs each container gets its own with a single mapped user. Monitored jobs request a process descriptor with clone3 and fall back to clone plus pidfd_open when necessary. Loopback services in one Compose project share a network namespace. Each API job has its own network namespace. Bridged services keep separate namespaces connected by virtual Ethernet interfaces. UID 0 and GID 0 inside always map to the caller outside. The job becomes PID 1, except during snapshot capture when the archive supervisor takes that role.
3. The child makes mount propagation private. Writable jobs use OverlayFS. Its upper and work directories are in memory, or in the store on kernels before 6.6. API containers that stay after they exit always use `writable/` in the store, so that a [restart](api.md#restart-a-container) finds their files. Their settings are in `containers/`. Each launch mounts devices, DNS files and external data separately. Read-only jobs use a private read-only bind mount, except when a bridge needs a disposable overlay for DNS configuration. It adds read-only procfs and sysfs and selected devices.
4. The child changes root with pivot_root, detaches the old root, looks up the user, keeps [Docker's default or the selected capabilities](registry.md#change-capabilities) for root or none for other users, sets no_new_privs when requested or when only one identity is mapped, closes inherited file descriptors above 2 and executes the command. The parent waits for it. The kernel releases private mounts when the namespace and any retained mount handles are gone.

The runtime uses a single-threaded parent. Do not call the raw clone path from a multithreaded server. For a service, keep the main application in the foreground inside the container. Use `bolt run -d` to detach the launcher. When PID 1 exits, Linux terminates remaining processes in that PID namespace. The payload must handle its own PID 1 duties. There is no independent init process. For detached CLI jobs and Compose projects, [graceful shutdown](services.md#graceful-shutdown) sends the stop signal to running services and waits ten seconds by default. Set `--timeout` on `bolt stop` or `bolt compose down` to choose a different deadline.

## Foreground exit codes

| Outcome | Exit code |
| --- | --- |
| Command finished | Command exit code |
| Terminated by signal | 128 plus the signal number |
| Launcher or setup error | 125 |
| Could not execute program | 126 |
| Program not found | 127 |

## MCP Code Mode

For AI clients, review [MCP permissions and limits](mcp.md#choose-permissions). Start the companion through a trusted local client under a dedicated account. Keep logs and mutation grants off until needed.

## Rehearse a Linux database upgrade and rollback

Use a disposable Linux account with 65,536 subordinate UIDs and GIDs, uidmap, the Docker CLI, curl and about 3 GiB free in `/tmp`. The [recovery test](../scripts/check-linux-recovery.sh) downloads the checksum-verified dev.33 CLI for ARM64 or x86-64 and a pinned PostgreSQL 16 image. Pass the previous Linux executable as a second argument to test another upgrade path.

```sh
bash scripts/check-linux-recovery.sh /path/to/candidate/bolt
# To test the published dev.32 to dev.33 upgrade instead
bash scripts/check-linux-recovery.sh /path/to/dev.33/bolt /path/to/dev.32/bolt
```

Use the executable extracted from the [verified Linux archive](releasing.md#linux-archives) on its matching architecture. Keep the output with the release evidence. The test records both executable digests and the PostgreSQL image ID.

The test uses a private Bolt socket. It checks the same non-root database, image and container IDs, named volume, offline network mode, restart policy and committed rows after the upgrade, a PostgreSQL process crash and a server restart. It uses `bolt unshare cp -a` on the stopped store so the backup retains the mapped owners.

The previous executable opens a separate restored copy. It must see only the pre-upgrade row. The test commits a distinct row there, stops the old engine and reopens the upgraded store with the candidate. Its original and post-upgrade records must still be present, with no row from the restored copy. The test removes its temporary data on exit. This rehearsal covers a database process crash. It does not simulate host power loss.

## Rehearse a Mac database upgrade and rollback

Use an Apple Silicon Mac with APFS, Python 3, the Docker CLI, internet access to Docker Hub and two signed app bundles. Run the [PostgreSQL check](../macos/test-database.py) from a Bolt checkout with the previous app first and the candidate second.

```sh
python3 macos/test-database.py "$HOME/Applications/Bolt.app" "$PWD/target/Bolt.app"
```

The test creates a private 4 GiB disk with two CPUs and 2 GiB of memory. It pulls a pinned PostgreSQL 16 image, then runs it offline with a named volume, no published ports and no socket grant. It never switches your Docker context or opens your regular engine store.

The old app commits a record, stops its VM and clones the stopped store. The candidate opens the original test store, checks the record and commits another. Both records must survive a forced PostgreSQL process exit followed by a manual start, then an engine restart.

The previous app opens a separate copy of the backup, verifies that only the first record exists and commits a distinct record. The candidate then reopens the upgraded store. It must contain only the first two records. At every stage the test checks the container and image IDs, the named volume, offline networking, the `unless-stopped` policy and the real and effective user IDs of the PostgreSQL server. The test removes its files after verified shutdown.

For a real rollback, stop writes and save a database backup and any post-upgrade changes separately. Shut down the VM before copying its entire store. Keep the original backup untouched and restore a copy with the matching previous app. Confirm the expected records before reopening service. An APFS clone on the same disk cannot protect against disk failure. The process crash test does not simulate host power loss.
