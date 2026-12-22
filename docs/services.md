# Run a background service on Linux

A detached application can run until you stop it, its main process exits without another retry, or its supervisor or Linux environment shuts down. There is no fixed job duration. Restart policies do not restore services after a host reboot. [Try a web server](../README.md#run-a-background-service) or [run a multi-service project](compose.md).

Use `bolt run -d` for a trusted, noninteractive command that should outlive the launching terminal. A local supervisor manages the job. It needs no running `bolt serve` daemon. [Compose projects](compose.md) and [API jobs](api.md) have separate controls.

## Start, inspect and stop

With a local Alpine tag named `alpine:demo`, start a process that prints one line every five seconds.

```sh
bolt run -d --name clock alpine:demo /bin/sh -ec 'while true; do date; sleep 5; done'
bolt ps
bolt logs clock
```

Leave the clock running for the next example, or finish with `bolt stop clock`. Place all options before the image tag. A detached job uses the same [image defaults and overrides](registry.md#image-settings-and-identity) as a foreground run. The command prints the job name after launch. Omit `--name` for a generated name such as `bolt-1234`. Names must start with an ASCII letter or digit and contain only letters, digits, dots, underscores and hyphens, up to 128 bytes. A name must be unique among active detached CLI jobs in the same store.

| Command | What to expect |
| --- | --- |
| `bolt ps` | List active detached CLI jobs in the current store. Use `bolt compose ps` for a project. |
| `bolt ps --json` | Return one JSON array of detached CLI jobs with stable IDs, state and local port mappings. An empty store returns `[]`. |
| `bolt port NAME [CONTAINER_PORT[/tcp]]` | List all TCP mappings or print only the loopback addresses for a specific container port. |
| `bolt logs [--id ID] [--tail N] NAME` | Print a snapshot of captured standard output and error. Early calls may return no data if the program has yet to write or flush it. |
| `bolt exec NAME PROGRAM [args...]` | Run a second process in an active job and return its exit status. |
| `bolt stop [-t SECONDS] [--id ID] NAME` | Request shutdown, wait for cleanup and release the name. The default grace period is ten seconds. |

Use the same Linux account and `BOLT_HOME` for all commands. `--detach` is equivalent to `-d`. The `--name` option requires detached mode. Detached jobs cannot produce filesystem snapshots. For an exit code or output from a short command, use foreground `bolt run`. `bolt run -it IMAGE sh` opens a shell. `-t` fails without a terminal on standard input and output. A foreground job gets a terminal of its own and its input even without these options.

## Track a service across retries

Use the ID when a script or desktop app will act on a service after displaying its name. This example uses `jq` and assumes the `clock` service above is running.

```sh
(
  set -eu
  id=$(bolt ps --json | jq -er '.[] | select(.name == "clock") | .id')
  bolt logs --id "$id" --tail 10 clock
  bolt stop --id "$id" clock
)
```

The supervisor checks the ID on the same connection that reads logs or requests shutdown. A service can restart with a new PID and keep its ID. Stopping it and creating another `clock` assigns a fresh ID. A stale ID returns status 125 without printing the replacement's logs or stopping it. Without `--id`, logs and stop target whichever service owns that name at connection time. Anyone with access to the store can read the ID.

`bolt ps --json` sorts by name and queries each supervisor separately. A job may change state while the list is being collected. Each record contains these fields.

| Fields | Meaning |
| --- | --- |
| `name`, `id`, `image` | Service name, 32 lowercase hexadecimal digits identifying this supervisor, and the local image tag used at launch. The tag can later point to another image. |
| `started_at`, `restarts` | Supervisor creation time in Unix seconds and the number of new attempts after the initial launch. |
| `status`, `pid`, `exit_code` | State is `pending`, `starting`, `running`, `restarting`, `stopping` or `exited`. PID is a number only for an executed, live attempt. Exit code is a number during backoff or after exit. Unavailable values are `null`. |
| `health` | `starting`, `healthy` or `unhealthy` on a running job with a configured check, otherwise `null`. |
| `read_only`, `network`, `ports` | Root filesystem policy as a boolean, network mode and an array of mappings such as `["8080/tcp -> 127.0.0.1:49152"]`. |

From dev.21, `init` tells whether an [init process](#run-an-init-process) runs above the command. Dev.19 supervisors also report `restart_policy`, `scratch_mb`, `memory_mb`, `cpus`, `pids_limit`, `mount_count` and `env_count`. Unset quotas are null. The scratch size only applies to writable roots.

The JSON omits command arguments, environment variables, health commands, mount paths and captured output. It has no historical records after supervisor exit. Older supervisors can still answer the text commands. If any active service lacks JSON support, the list command fails without printing a partial array. Guarded actions also fail on older supervisors. Refresh the list after restarting those services with the current CLI.

## Run an init process

The command of a container is PID 1 in its own process list. Linux gives that process two duties that many programs do not expect. It ignores `TERM` unless it handles the signal, and it must collect processes whose parent has ended. Add `--init` when a service takes the whole grace period to stop, or when it leaves zombie processes behind.

```bash
bolt run -d --init --name worker alpine:demo sleep 600
bolt exec worker cat /proc/1/comm
bolt stop worker
```

The second command prints `bolt-init`. This process passes signals on to the command, collects orphaned processes and ends with the command's exit status. It counts as one task for `--pids-limit`. Use `init: true` in a Compose file and `docker run --init` with the [API](api.md).

## Run a command inside a service

Start a job with a writable scratch layer, then use two commands to share a file. Both commands run inside the same container as `sleep`. They can see its files and mounts even if the original image tag has since changed.

```sh
(
  set -eu
  bolt run -d --name lab -e MODE=service -w /tmp alpine:demo /bin/sleep 120
  trap 'bolt stop lab' EXIT
  printf '%s\n' 'hello' | bolt exec -i lab /bin/sh -ec 'cat > note'
  bolt exec -e MODE=probe -w / lab /bin/sh -ec 'echo "$MODE $(cat /tmp/note)"'
  bolt exec lab /bin/sh -ec 'echo "$MODE $PWD"'
)
```

The output is `probe hello` followed by `service /tmp`. The changed file lasts until the service stops. Files written to a writable bind or named volume follow the [mount’s persistence rules](mounts.md).

- Put options before the name. Use `-i` or `--interactive` for piped stdin. The default is `/dev/null`. Standard output and error stream to the caller separately and do not enter `bolt logs`. For a shell with input and job control, run `bolt exec -it lab /bin/sh` from a foreground terminal while `lab` is running.
- The command starts with the service's configured environment and working directory. Later changes internal to PID 1 stay private to that process. Repeat `-e NAME=VALUE` or `--env NAME=VALUE` to override variables, and use `-w` or `--workdir` with an existing absolute directory. Overrides last for one command.
- Supply the executable directly. Bolt skips the image entrypoint and passes arguments literally. Invoke a shell explicitly for redirection, pipelines or expansion. The request accepts UTF-8, up to 4,096 arguments and 4,096 variables, within a 64 KiB encoded request.
- Exit codes match `bolt run`. A launcher failure returns 125, an unexecutable file returns 126, and a missing program returns 127. A command failure leaves the service running. A supervisor accepts up to 32 concurrent exec commands.
- Closing the client cancels its running command and initial process group. Programs that start separate sessions or background work can outlive the client. Stop the service to end every process in its PID namespace.

With `-t` or `--tty`, the supervisor allocates a private Linux pseudoterminal. Standard output and error merge into one stream with terminal line discipline. Combine with `-i` for keyboard input, including control characters. Terminal resizing follows the caller, with a 24 by 80 fallback. Use `-t` alone only for commands that need no input. The host needs a mounted devpts filesystem and an accessible `/dev/ptmx`. A foreground `bolt run` from a terminal also gets one, with the same merged output and keyboard input. A detached service has none, and you cannot attach to its PID 1.

Use `bolt compose exec -it SERVICE /bin/sh` or `bolt compose exec -T SERVICE PROGRAM [args...]` for a [supervised Compose project](compose.md). Use [`docker exec`](api.md#execute-a-command-in-a-running-container) for a container started through the API. Choose the same control path that launched the service.

Exec requires Linux 5.8 or newer with `pidfd_open` and `setns` enabled. Resource-limited services also require `clone3` with `CLONE_INTO_CGROUP`. An unavailable namespace or a full task budget prevents launch. The command cannot request a different user, new mounts, broader network access or extra privileges.

## Restart a container through Docker

For containers created through [Bolt’s Docker API](api.md), use the same private socket for the initial launch and later commands. This example assumes a running server and a local `alpine:demo` image. The second run reads a file written by the first.

```sh
(
  set -eu
  socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
  client() { docker -H "unix://$socket" "$@"; }
  id=$(client create --pull never --network none alpine:demo \
    sh -ec 'echo run >>/tmp/attempts; wc -l </tmp/attempts')
  client start "$id"
  client wait "$id"
  client start "$id"
  client wait "$id"
  client logs "$id"
  client rm "$id"
)
```

Each wait prints the exit code. The logs show counts of `1` and `2`. A running service can use `docker -H "unix://$socket" restart -t 5 ID` to allow up to five seconds for a graceful stop before the next launch. Existing log followers and exit waiters finish with the old process. Reconnect for the next process, which has its own terminal, stdin and exec sessions. Host ports are reserved again on each launch, so check the current mapping with `docker port`.

The API keeps the same ID, image, configuration, logs and writable layer until you remove the container. Keep durable data in a [named volume or authorized bind](mounts.md). A container created with `--rm` cannot restart. If Bolt cannot retain the writable layer, it rejects a restart before stopping a running job. Check important files before choosing to recreate a container.

## Change a running service’s restart policy

With a dev.19 or newer supervisor, select **Settings** on a running native container or use the CLI with its current ID. For a running `clock` service and `jq` installed, run these commands before stopping the service.

```sh
id=$(bolt ps --json | jq -er '.[] | select(.name == "clock") | .id')
bolt update --id "$id" --restart on-failure:3 clock
bolt ps --json
```

The change affects the next process exit. It preserves the current PID, logs, files, mounts and network. Previous retries count toward the limit. Choose `no`, `always`, `unless-stopped`, `on-failure` or `on-failure:N` with a positive retry count. An explicit stop always ends the service. The change lasts only for this supervisor. A missing or stale ID, invalid policy, older supervisor or service that is no longer running causes an error. Refresh the list before retrying. Compose and Docker API jobs have separate controls.

## Health checks and restarts

A detached service can check its own readiness and recover from process failures. Try this with a local Alpine tag.

```sh
bolt run -d --name worker --restart on-failure:3 \
  --health-cmd 'test -s /tmp/ready' --health-interval 2s --health-timeout 1s \
  alpine:demo /bin/sh -ec 'echo ready > /tmp/ready; exec sleep 120'
bolt ps
bolt exec worker /bin/cat /tmp/ready
bolt stop worker
```

`bolt ps` shows `starting` until the first passing check, then `healthy`. A check runs `/bin/sh -c` inside the service with its configured environment, mounts, working directory, network and limits. Its standard streams use `/dev/null`. Allow task capacity for the probe helper, command and any subprocesses. Use short, trusted foreground commands that return zero on success. Avoid starting separate sessions or process groups that can outlive a check. A missing program, a timeout or a nonzero exit counts as a failure. Checks never overlap for one service.

| Option | Default | Behavior |
| --- | --- | --- |
| `--health-interval` | `30s` | Delay before the first check and between each result and the next check outside the grace period. |
| `--health-timeout` | `30s` | Time allowed for one check. |
| `--health-retries` | `3` | Consecutive failures before the status becomes `unhealthy`. A success clears the count and restores `healthy`. |
| `--health-start-period` | `0s` | Ignore failures from checks started during this grace period until a check succeeds. |
| `--health-start-interval` | `5s` | Check more frequently during the initial grace period. |

Durations use whole `h`, `m`, `s` or `ms` units, from `1ms` through `24h`, including combinations such as `1m30s`. Only the start period accepts zero. A check that the [image declares](registry.md#volumes-ports-labels-and-checks-of-an-image) runs without any option. Each option replaces one of its values, and `--no-healthcheck` turns it off. A foreground `bolt run` has no supervisor and runs no checks.

**A failed check alone never restarts a service.** `--restart` applies after the main process has started and exited. The default `no` disables retries. `on-failure` retries nonzero exits, and `on-failure:3` allows three retries over the supervisor's lifetime. Use a positive limit. Both `always` and `unless-stopped` retry any exit while the supervisor is active. Explicit stop cancels pending retries. There is no boot-time recovery.

Retries start after 100 ms, doubling up to 60 seconds. Running for at least 10 seconds resets the delay. Each attempt gets fresh scratch storage and health state. Logs, volume locks and published listeners stay with the supervisor. Existing connections can break, so clients should reconnect. Use a [named volume](mounts.md) for state that must survive a retry.

## Publish a port

The default `--network none` creates a network namespace with no active interface. `--network loopback` enables private loopback without publishing anything. A `-p` or `--publish` option selects loopback when no network was specified. It conflicts with explicit `--network none`. Choose [bridge or slirp](networking.md) for a separate service address.

The following example uses the Python image from the [counter project](../examples/stack/). Run it from the repository root. Bolt [builds the image](build.md) itself. It serves a single file from a temporary read-only host directory.

```sh
(
  set -eu
  bolt compose -f examples/stack/compose.yaml build
  site=$(mktemp -d)
  printf '%s\n' 'Hello from Bolt' > "$site/index.html"
  bolt run -d --name preview -v "$site:/srv:ro" -p 8080 \
    --entrypoint python3 bolt-stack:local -u -m http.server 8080 --bind 127.0.0.1 --directory /srv
  trap 'bolt stop preview; rm "$site/index.html"; rmdir "$site"' EXIT
  endpoint=$(bolt port preview 8080)
  curl --retry 5 --retry-all-errors --retry-delay 1 -fsS "http://$endpoint/"
  bolt logs preview
)
```

The command should print `Hello from Bolt`. The subshell stops the service when it exits. A successful launch confirms that the program executed. The application may still be starting, so retry a real request before sending work.

- To let Linux choose a free host port, use `-p 8080`, `-p 0:8080` or `-p 127.0.0.1::8080`. Bolt keeps the listener open from allocation until teardown. Concurrent jobs can use the same container port with different host ports. In a foreground `bolt run`, requesting a dynamic port prints the mappings to standard error.
- To select a fixed host port, use `HOST_PORT:CONTAINER_PORT`. Add `/udp` for a UDP service. A range such as `8000-8010:8000-8010` publishes each pair. `8000-8010:80` uses the first free host port of the range.
- **A mapping without an address listens on `127.0.0.1` only, unlike with Docker.** To accept connections from other machines, name the address: `-p 0.0.0.0:8080:80` for every IPv4 address, `-p '[::]:8080:80'` for every IPv6 address or `-p 192.0.2.10:8080:80` for one of them. Check your firewall and the application’s own authentication first.
- Ports below 1024 on the host need permission. Choose a higher port or lower `net.ipv4.ip_unprivileged_port_start`.
- `bolt port preview` lists all mappings as `8080/tcp -> 127.0.0.1:49152`. A lookup by container port returns one address per line in declaration order and fails for an unpublished port. Use `bolt compose port SERVICE 8080` for a running project. After recreating a job or project, look up the new assignment.
- The relay connects to the service address on a bridge or to `127.0.0.1` in loopback mode. Other local users may reach a published port. Require application authentication for sensitive endpoints. If Bolt runs inside a VM, test from that VM.
- With `--network slirp`, a service sees the IPv4 address of a client on another machine. In the other modes, and for local or IPv6 clients, it sees the bridge or its own loopback.
- Each independent `bolt run` has its own network. Bridge members can reuse internal ports. Loopback services share a port space. Host networking and SCTP are unsupported.
- Each job or project can publish up to 1024 ports. Bolt accepts a client before it connects to the service, so a failed connection appears as a reset while an application starts. An idle UDP client is forgotten after three minutes, or after 30 seconds if the service never replied.

## Supervision and cleanup

Control uses a private Unix socket under `$BOLT_HOME/services`. Keep the store private and run as a dedicated unprivileged user. The supervisor retains no job history after exit. Detached standard input is `/dev/null`. Use [resource limits](limits.md) and an external time budget for long-running jobs.

Detached startup fails if setup or execution fails. The supervisor cancels a pending launch if its starter disconnects before acknowledgement. A very short job may finish before it can detach. Run such jobs in the foreground.

The supervisor keeps up to 256 KiB of combined output per detached service in memory. Frequent switching between streams can shorten that history. A full snapshot includes a marker when older output was discarded. Logs disappear when the supervisor exits. Save important results to a [named volume or writable bind mount](mounts.md).

`bolt logs --tail 20 clock` prints up to 20 of the most recent retained lines without a truncation marker. The supervisor counts an unfinished final line and preserves its bytes. Use `--tail N` or `--tail=N` before the name with a whole number from 0 to 262144. Zero checks the target and optional ID without printing output. An invalid count or a supervisor that predates this option returns status 125. For an older supervisor, omit the option to read its full retained snapshot.

## Graceful shutdown

`bolt stop NAME` and `bolt compose down` send the stop signal to each running service’s PID 1. That is `--stop-signal`, the image's STOPSIGNAL or SIGTERM. By default the supervisor allows ten seconds for clean exit before it sends SIGKILL to survivors. Linux namespace PID 1 needs an explicit SIGTERM handler to act on this signal. Launch the application directly or use shell `exec` so the signal reaches the intended process. Test that your application flushes important writes to a bind mount or named volume.

```sh
bolt stop --timeout 15 worker
bolt compose down -t 30
```

The timeout accepts whole seconds from 0 to 600. Set it before the name. Zero skips the stop signal and forces immediate cleanup. All services receive their signals before the supervisor waits. Compose honors each service’s [`stop_grace_period`](compose.md#service-shutdown) unless you supply an explicit timeout for the whole project. A second stop can shorten the remaining grace period. A supervisor started by an earlier Bolt version keeps its original shutdown behavior. Restart it with the new binary to use the new settings.

During shutdown, the supervisor cancels exec commands, probes and retries. `ps` shows `stopping` and `logs` remains available while the supervisor drains output. New exec commands are rejected. A successful stop confirms that cleanup finished, even when Bolt had to force termination. Cleanup can take additional time beyond the grace period. The supervisor reaps children, releases port listeners and volume locks, and removes its control socket. Scratch files disappear even without `--rm`. Named volumes and changes made through writable binds persist.

SIGTERM and SIGINT to the supervisor also use the configured grace periods. A second signal forces cleanup. When the service selected by `bolt compose up --exit-code-from SERVICE` exits successfully, its siblings get their configured stop signals and grace periods. Startup failures and automatic teardown after a service failure still trigger immediate cleanup. For [Docker API jobs](api.md#send-a-signal-or-stop-a-job), use `docker stop` with the Bolt socket. The default grace period is also ten seconds. The API accepts a per-job stop signal and timeout.

If a service disappears from `bolt ps`, check that you are using the same store. Run the command without `-d` and `--name` to see startup errors and the final exit code. If a port cannot bind, choose another host port or stop the service already using it. See the [operations guide](operations.md) for host requirements and recovery.

## MCP Code Mode

In [MCP Code Mode](mcp.md), list native services with `bolt.containers.list()`. Use both the returned name and ID for log and stop requests so a replacement with the same name stays untouched.
