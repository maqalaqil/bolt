# Run a background service on Linux

Use `bolt run -d` for a trusted, noninteractive command that should outlive the launching terminal. A local supervisor manages the job. It needs no running `bolt serve` daemon. [Compose projects](compose.md) and [API jobs](api.md) have separate controls.

## Start, inspect and stop

With a local Alpine tag named `alpine:demo`, start a process that prints one line every five seconds.

```sh
bolt run -d --name clock alpine:demo /bin/sh -ec 'while true; do date; sleep 5; done'
bolt ps
bolt logs clock
bolt stop clock
```

Place all options before the image tag. A detached job uses the same [image defaults and overrides](registry.md#image-settings-and-identity) as a foreground run. The command prints the job name after launch. Omit `--name` for a generated name such as `bolt-1234`. Names must start with an ASCII letter or digit and contain only letters, digits, dots, underscores and hyphens, up to 128 bytes. A name must be unique among active detached CLI jobs in the same store.

| Command | What to expect |
| --- | --- |
| `bolt ps` | List active detached CLI jobs in the current store. Use `bolt compose ps` for a project. |
| `bolt logs NAME` | Print a snapshot of captured standard output and error. Early calls may return no data if the program has yet to write or flush it. |
| `bolt exec NAME PROGRAM [args...]` | Run a second process in an active job and return its exit status. |
| `bolt stop NAME` | Terminate the job immediately, wait for cleanup and release its name. |

Use the same Linux account and `BOLT_HOME` for all commands. `--detach` is equivalent to `-d`. The `--name` option requires detached mode. Detached jobs cannot produce filesystem snapshots. For an exit code or output from a short command, use foreground `bolt run`.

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

- Put options before the name. Use `-i` or `--interactive` for piped stdin. The default is `/dev/null`. Standard output and error stream to the caller separately and do not enter `bolt logs`. There is no pseudo-terminal.
- The command starts with the service's configured environment and working directory. Later changes internal to PID 1 stay private to that process. Repeat `-e NAME=VALUE` or `--env NAME=VALUE` to override variables, and use `-w` or `--workdir` with an existing absolute directory. Overrides last for one command.
- Supply the executable directly. Bolt skips the image entrypoint and passes arguments literally. Invoke a shell explicitly for redirection, pipelines or expansion. The request accepts UTF-8, up to 4,096 arguments and 4,096 variables, within a 64 KiB encoded request.
- Exit codes match `bolt run`. A launcher failure returns 125, an unexecutable file returns 126, and a missing program returns 127. A command failure leaves the service running. A supervisor accepts up to 32 concurrent exec commands.
- Closing the client cancels its running command and initial process group. Programs that start separate sessions or background work can outlive the client. Stop the service to end every process in its PID namespace.

Use `bolt compose exec -T SERVICE PROGRAM [args...]` for a [supervised Compose project](compose.md). Use [`docker exec`](api.md#execute-a-command-in-a-running-container) for a container started through the API. Choose the same control path that launched the service.

Exec requires Linux 5.8 or newer with `pidfd_open` and `setns` enabled. Resource-limited services also require `clone3` with `CLONE_INTO_CGROUP`. An unavailable namespace or a full task budget prevents launch. The command cannot request a different user, new mounts, broader network access or extra privileges.

## Publish a local TCP port

The default `--network none` creates a network namespace with no active interface. `--network loopback` enables private loopback without publishing anything. A `-p` or `--publish` option selects loopback when no network was specified. It conflicts with explicit `--network none`. Choose [bridge or slirp](networking.md) for a separate service address.

The following example uses the Python image from the [counter project](../examples/stack/). Run it from the repository root with [BuildKit and crane](build.md) available. It serves a single file from a temporary read-only host directory.

```sh
(
  set -eu
  bolt compose -f examples/stack/compose.yaml build
  site=$(mktemp -d)
  printf '%s\n' 'Hello from Bolt' > "$site/index.html"
  bolt run -d --name preview -v "$site:/srv:ro" -p 127.0.0.1:18081:8080 \
    --entrypoint python3 bolt-stack:local -u -m http.server 8080 --bind 127.0.0.1 --directory /srv
  trap 'bolt stop preview; rm "$site/index.html"; rmdir "$site"' EXIT
  curl --retry 5 --retry-all-errors --retry-delay 1 -fsS http://127.0.0.1:18081/
  bolt logs preview
)
```

The command should print `Hello from Bolt`. The subshell stops the service when it exits. A successful launch confirms that the program executed. The application may still be starting, so retry a real request before sending work.

- Use `HOST_PORT:CONTAINER_PORT` or `127.0.0.1:HOST_PORT:CONTAINER_PORT`, optionally ending in `/tcp`. Port numbers must be 1–65535. Choose an unused, unprivileged host port.
- The relay listens only on the Linux host's IPv4 loopback address and connects to the service address on a bridge or to `127.0.0.1` in loopback mode. Other local users may reach a published port. Require application authentication for sensitive endpoints. If Bolt runs inside a VM, test from that VM.
- Each independent `bolt run` has its own network. Bridge members can reuse internal ports. Loopback services share a port space. Host networking and UDP publication are unsupported.
- Each job or project can publish up to 32 ports. Its relay accepts up to 64 simultaneous forwarded connections. It allows two seconds for a backend connection and sets 120-second socket read and write timeouts. A failed connection may appear as a reset while an application starts.

## Supervision and cleanup

Control uses a private Unix socket under `$BOLT_HOME/services`. Keep the store private and run as a dedicated unprivileged user. A supervisor starts each job once. There is no automatic restart, interactive terminal, attach, persistent job history or boot-time recovery. Detached standard input is `/dev/null`. Use [resource limits](limits.md) and an external time budget for long-running jobs.

Detached startup fails if setup or execution fails. The supervisor cancels a pending launch if its starter disconnects before acknowledgement. A very short job may finish before it can detach. Run such jobs in the foreground.

The supervisor keeps up to 256 KiB of combined output per detached service in memory. Frequent switching between streams can shorten that history. Truncated logs carry a marker. Logs disappear when the supervisor exits. Save important results to a [named volume or writable bind mount](mounts.md).

**Stopping is immediate.** `bolt stop` and `bolt compose down` use SIGKILL for running jobs. Flush durable state through the application's own shutdown mechanism first when needed. The supervisor reaps children, releases port listeners and volume locks, and removes its control socket. Scratch files disappear even without `--rm`. Named volumes and changes made through writable binds persist.

If a service disappears from `bolt ps`, check that you are using the same store. Run the command without `-d` and `--name` to see startup errors and the final exit code. If a port cannot bind, choose another host port or stop the service already using it. See the [operations guide](operations.md) for host requirements and recovery.
