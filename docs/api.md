# Running concurrent jobs over the local API

Use a dedicated, unprivileged Linux account and trusted callers. Anyone who can connect can start jobs, run commands inside them, and stop or remove any container in the daemon. Keep the Unix socket in a private directory. The daemon has no TCP listener, user authentication or per-client ownership.

## Run a job

Import a trusted Alpine root filesystem as `local:demo` in the same store first. In one terminal, start the server in the foreground.

```bash
export BOLT_HOME="${BOLT_HOME:-$HOME/.local/share/bolt}"
mkdir -p -m 700 "$BOLT_HOME/run"
bolt serve --socket "$BOLT_HOME/run/bolt.sock" </dev/null
```

In a second terminal, use the same store and send a create, start, wait and remove sequence. The example needs Bash, curl and Python 3. It prints the exit status and cleans up the record on failure.

```bash
(
  set -eu
  socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
  request() { curl --unix-socket "$socket" --fail --silent --show-error "$@"; }
  url=http://localhost/v1.44/containers
  job='{"Image":"local:demo","Cmd":["/bin/sh","-ec","test -s /etc/alpine-release"],"HostConfig":{"NetworkMode":"none","ReadonlyRootfs":true}}'
  created=$(request -H 'Content-Type: application/json' -d "$job" "$url/create")
  id=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["Id"])' <<<"$created")
  trap 'request -X DELETE "$url/$id?force=1" || true' EXIT
  request -X POST "$url/$id/start"
  request -X POST "$url/$id/wait"
  printf '\n'
  request -X DELETE "$url/$id"
  trap - EXIT
)
```

## Use the Docker CLI

With the same server and imported `local:demo` image, target Bolt explicitly for each command. This leaves your Docker context untouched. The Docker client negotiates API v1.44 with `HEAD /_ping`. With the Linux Docker CLI 28.5.1 and 29.10.2, we tested foreground and detached runs, automatic removal, logs, piped input, interactive run and exec, terminal resizing, detach and reattach, signal forwarding and graceful stop. Earlier detached runs without names or filters also worked with 27.5.1 and 28.0.4.

```bash
(
  set -eu
  socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
  client() { docker -H "unix://$socket" "$@"; }
  id=$(client run -d --name report-job --pull never --network none --read-only \
    -e MESSAGE=done -w /tmp local:demo /bin/sh -ec 'echo "$MESSAGE"')
  trap 'client rm -f "$id" >/dev/null || true' EXIT
  client wait report-job
  client ps -a --filter 'name=^/report-job$' --filter status=exited
  client rename report-job report-done
  client inspect --format '{{.State.ExitCode}}' report-done
  client logs --tail 1 report-done
)
```

Use a local tag. A raw root filesystem imported with `bolt import` needs an explicit executable. If you used `bolt pull` to store a trusted image as `app:demo`, you can check its defaults and run it without supplying a command when it has one.

```bash
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker -H "unix://$socket" image inspect --format '{{json .Config}}' app:demo
docker -H "unix://$socket" run -d --pull never --network none app:demo
```

The CLI adapter recognizes [specific default fields](../src/api/detached-defaults.json) sent by Docker, including zero for an unspecified resource limit. Explicit non-default values still have to pass the same checks as a direct API request. Image pulls through Docker, host mounts and network access through this API remain unsupported.

### Run in the foreground or follow a service

For a short job, omit `-d` to stream stdout and stderr and return the process exit code. Add `--rm` to release the container record, name and retained logs on exit. This example also starts a detached job and follows its last line and subsequent output.

```bash
(
  set -eu
  socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
  client() { docker -H "unix://$socket" "$@"; }
  client run --rm --pull never --network none local:demo \
    /bin/sh -ec 'echo ready; echo warning >&2'
  id=$(client run -d --pull never --network none local:demo \
    /bin/sh -ec 'echo started; sleep 2; echo finished')
  trap 'client rm -f "$id" >/dev/null || true' EXIT
  client logs --follow --tail 1 "$id"
  client wait "$id"
)
```

Use `docker -H "unix://$socket" attach --no-stdin ID` for new output only. Closing an output reader leaves the job running. A detached `--rm` job can disappear before a later observer connects. Keep its record if you need to retrieve the result after exit.

### Pipe input or open a terminal

Use `-i` to send standard input and `-t` to allocate a private pseudo-terminal (PTY). Run the second command from a terminal. Type `exit` in the shell to finish.

```bash
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
printf '%s\n' 'hello from stdin' | docker -H "unix://$socket" run --rm -i \
  --pull never --network none local:demo /bin/cat
docker -H "unix://$socket" run --rm -it --name demo-shell \
  --pull never --network none local:demo /bin/sh
```

To leave an interactive container running, press Ctrl-P followed by Ctrl-Q. Reconnect with `docker -H "unix://$socket" attach demo-shell`. Only one connection can send input at a time. Other clients can still follow the logs or attach with `--no-stdin`. A terminal combines stdout and stderr and may echo input into the retained logs. Use plain `-i` for binary transfers.

### Send a signal or stop a job

`docker -H "unix://$socket" kill -s USR1 ID` sends a signal to the main process. `docker -H "unix://$socket" stop -t 10 ID` gives it up to ten seconds to shut down. Without a TTY, the Docker client can forward signals such as SIGINT from Ctrl-C through the kill endpoint. Use `--sig-proxy=false` on `docker run` or `docker attach` to disable this forwarding. In a terminal, the terminal driver handles control characters.

| Request | Result |
| --- | --- |
| `POST /containers/{id}/kill?signal=USR1` | Send one signal to the container’s PID 1. The default is `SIGKILL`. For other signals, HTTP 204 confirms the request and the job can keep running. A stopped job returns 409. |
| `POST /containers/{id}/stop?signal=TERM&t=10` | Send the requested signal, then `SIGKILL` if the job outlives the grace period. Uses the configured stop signal and timeout unless overridden by the request. A stopped job returns 304. |

Bolt defaults to `SIGTERM` and a one-second grace period. Set different defaults at creation with `--stop-signal HUP --stop-timeout 3` or the `StopSignal` and `StopTimeout` fields. Inspect shows both settings in `Config`. The kill endpoint ignores these defaults.

Use a Linux signal number from 1 to 31 or a case-insensitive name with an optional `SIG` prefix. Set `t` to an integer from 0 to 600 seconds on stop only. A zero timeout or an explicit `SIGKILL` forces immediate termination. Unknown, duplicate or invalid query parameters return 400 without signaling the job.

Stop and forced kill return 204 after the job exits and Bolt drains its final output. Other connections can continue to read logs or control jobs during shutdown. Disconnecting the caller leaves the stop deadline in place. Concurrent stops can shorten the deadline but cannot extend it. Programs running as PID 1 should install handlers for the signals they expect to receive.

## Names and list filters

Use `POST /containers/create?name=report-job` or pass `--name report-job` to `docker run`. Names are case-sensitive, with 2 to 128 ASCII characters. Start with a letter or digit, then use letters, digits, dots, underscores or hyphens. Bolt reserves 12 to 64 lowercase hexadecimal characters for IDs and `bolt-` followed by 12 lowercase hexadecimal characters for generated names. Create and rename accept a single leading slash in the query value. Use the bare name in a route. Inspect and list display a leading slash.

- `POST /containers/report-job/rename?name=report-done` returns 204 on success. The previous name immediately becomes available. The ID, process, hostname, logs, pending waits and existing exec records stay with the same container.
- A name stays taken after exit until removal or rename. A conflicting name returns 409. Invalid names and renaming to the same name return 400. Names live only in the current daemon. A later request by name can refer to a replacement job, so use the full ID for cleanup as in the example above.
- The [Docker list filters](https://docs.docker.com/reference/cli/docker/container/ls/#filtering---filter) supported here are `name`, `id` and `status`. Combine keys to narrow a result. Multiple values for one key match any of those values. Filters apply before the limit. A positive limit or an explicit status includes non-running records. Without those options use `-a` to see stopped jobs.
- Name and ID expressions match substrings. Use `^` and `$` to anchor the start and end. A dot matches one character, and `\.` matches a literal dot. For example, `--filter 'name=^/worker\.1$'` selects only `worker.1`. Bolt supports these fixed-width patterns and rejects other regex operators. Name matching checks both the bare and slash-prefixed forms. Bolt reports `created`, `running` and `exited`. The other Docker statuses match no jobs.
- Send the URL-encoded `filters` JSON object to `GET /containers/json`. Both `{"name":["worker"],"status":["running"]}` and Docker's `{"name":{"worker":true},"status":{"running":true}}` are accepted. Supply 1 to 64 values per key. Unknown keys or invalid expressions return 400.

## Execute a command in a running container

Use the same Docker client socket for both the original container and the additional command. This example runs a short-lived Alpine service, writes a file through standard input and reads it from a second command.

```bash
(
  set -eu
  socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
  client() { docker -H "unix://$socket" "$@"; }
  id=$(client run -d --pull never --network none -e COLOR=blue local:demo /bin/sleep 90)
  trap 'client rm -f "$id" >/dev/null || true' EXIT
  printf '%s\n' 'hello' | client exec -i -w /tmp "$id" /bin/sh -ec 'cat > note'
  client exec -e COLOR=green "$id" /bin/sh -ec 'echo "$COLOR $(cat /tmp/note)"'
  client exec "$id" /bin/sh -ec 'echo "$COLOR"'
)
```

The last two commands print `green hello` and `blue`. A new process shares the running container’s filesystem, namespaces, read-only restrictions and resource limits. It starts with the environment and working directory from container creation. Use `-e NAME=VALUE` and `-w /path` to override them for one command. The image entrypoint is skipped.

Use `-i` for piped input, `-t` for terminal output or `-it` for an interactive shell. To explore the service, add `client exec -it "$id" /bin/sh` before the closing parenthesis in the example. The exec terminal is independent of the main process’s terminal. Use `-d` to start a command with no attached streams. Detached exec with stdin or a TTY, user changes, privileged mode and custom detach keys are unsupported.

Exec needs Linux 5.8 or newer with `pidfd_open` and `setns` enabled. A resource-limited job also needs `clone3` with `CLONE_INTO_CGROUP`. Setup fails if Bolt cannot join the required namespaces or apply the same limits. Wait for the main command to start before calling exec. The API returns HTTP 409 while a container is starting, stopping or already stopped.

| Request | Result |
| --- | --- |
| `POST /containers/{id}/exec` | Create a single-use exec instance. Send `Cmd` as a nonempty array of strings. Optional fields include `Env`, `WorkingDir`, `AttachStdin`, `AttachStdout`, `AttachStderr`, `Tty` and `ConsoleSize`. Returns HTTP 201 with `Id`. |
| `POST /exec/{id}/start` | Send `{"Detach":true}` for a background command or `{}` to stream non-TTY output. For a TTY, set `"Tty":true` at both create and start. An optional `ConsoleSize` on start overrides the initial size. A second start returns HTTP 409. |
| `POST /exec/{id}/resize?h=42&w=113` | Resize a running exec terminal to 42 rows and 113 columns. Returns 200 on success or 409 without a running terminal. |
| `GET /exec/{id}/json` | Inspect `ContainerID`, `ProcessConfig`, `Running` and `ExitCode`. A null exit code means there is no result yet. |

Use the full exec ID from the create response. For an exec terminal, enable `Tty` and `AttachStdout` at creation so the merged output has a reader. You can set `ConsoleSize` directly in the exec create or start body, for example `{"Tty":true,"ConsoleSize":[30,100]}` on start.

Non-TTY output uses the same binary frames as logs. A terminal sends raw, merged output. A plain HTTP response ends at EOF. For stdin, send `Connection: Upgrade` and `Upgrade: tcp` on the Unix socket, wait for HTTP 101 and write raw bytes. With pipes, close the write half to deliver EOF while continuing to read output. For a terminal in canonical mode, use Ctrl-D on an empty line to send EOF.

A full disconnect cancels the attached exec command and its process group. Commands that create a separate session can continue until the container stops. Detached output is discarded. Exec output never enters the main container’s logs.

The daemon permits 32 simultaneous exec commands and retains up to 128 exec records. A new create may evict the oldest idle record, including one that was never started. Active commands and open streams keep their records. Removing the container clears its records. When the main program exits, its PID namespace ends and remaining commands are terminated.

## Inspect jobs and retrieve output

| Request | Result |
| --- | --- |
| `HEAD /_ping` or `GET /_ping` | API version and OS headers. GET also returns `OK`. |
| `GET /images/{tag}/json` | Image ID, flattened root filesystem layer digest and saved execution defaults in `Config`. |
| `GET /containers/json` | Running jobs, newest first. Set `all=1` for all records and `limit=N` for the newest N. |
| `GET /containers/{id}/json` | Effective entrypoint, command, environment, working directory, image ID, limits, state, timestamps, running PID, exit code and log truncation flag. |
| `GET /containers/{id}/logs?stdout=1&stderr=1` | Snapshot of the retained output. Select at least one stream. Use `tail=N` for the last N lines of selected output, or `tail=all` for all retained bytes. Set `follow=1` to continue reading a running job. |
| `POST /containers/{id}/attach?stream=1&stdout=1&stderr=1` | Subscribe before start or while running. Select at least one of `stdin`, `stdout` and `stderr`. Use `stdin=1` only if created with `OpenStdin`. |
| `POST /containers/{id}/resize?h=42&w=113` | Resize the main terminal and update `HostConfig.ConsoleSize` in inspect. Returns 200 on success, 400 without a TTY or 409 if the terminal job is inactive. |

All container operations accept the full ID or the exact current name, including generated names. Inspect, logs, attach, resize and exec creation also accept a unique ID prefix of at least 12 characters. Disk size reporting, timestamps on output and events are unsupported.

When the host provides `/dev/tty`, terminal programs inside API jobs can open it directly. A process without a controlling terminal cannot use it to reach the daemon’s terminal.

For both container and exec terminals, specify `ConsoleSize` as `[rows, columns]`. Use whole numbers from 1 to 65,535 for each dimension. Omit the initial size or use `[0, 0]` for the 24 × 80 default. A resize request always needs positive `h` and `w` values.

A live log request returns HTTP 200 with chunked transfer encoding. Decode HTTP chunks before reading the output. `tail` applies once, at subscription time. Use `tail=0&follow=1` to skip the snapshot. A job that has not started or has already exited returns the snapshot immediately. Bolt drains the final output before sending the last HTTP chunk. The truncation header describes history at subscription time.

Attach requires `stream=1`, `Connection: Upgrade` and `Upgrade: tcp`. After HTTP 101, write raw input bytes and read new output directly until EOF. Attach does not replay old logs or support custom detach keys. Register the attachment and a `next-exit` or `removed` wait on separate sockets before starting a short job to avoid races. The subscriptions stay with the original job through rename and removal.

With `OpenStdin`, one client at a time can write to the main process. Closing the write half releases that slot while you continue to read output. On a pipe, `StdinOnce` closes the job’s stdin when the first input client disconnects or finishes writing. Otherwise the pipe stays open for another writer. A PTY stays open across disconnects, even with `StdinOnce`. Send Ctrl-P Ctrl-Q to detach the main terminal. This sequence applies only to container attach. An exec client should exit its command normally.

Each reader has a bounded queue. The daemon can hold one batch in transit and up to 264 KiB of additional output per reader. A stalled reader never blocks the producer. If a reader falls behind, the daemon aborts a chunked response without the final HTTP chunk. For upgraded connections, it sends a Docker system error frame on a multiplexed stream or a text warning on a terminal stream, then closes the connection. A blocked write times out after 15 seconds. An idle stream with no pending output has no deadline.

The daemon collects output even without a log reader. It keeps the newest 256 KiB per job across both streams in memory, with a second limit of 1,024 consecutive runs of one stream. Earlier bytes may be discarded at either limit. Check `BoltLogsTruncated` in inspect or the `X-Bolt-Logs-Truncated` response header.

With a TTY, select `stdout=1` for logs and attach. Both stdout and stderr arrive as a single stream of raw terminal bytes. The content type is `application/vnd.docker.raw-stream`.

Without a TTY, the content type is `application/vnd.docker.multiplexed-stream`. Each frame has a one-byte stream ID (1 for stdout and 2 for stderr), three zero bytes and a four-byte big-endian length followed by the payload. Ordering within each stream is preserved. Interleaving reflects the order in which the daemon read the two pipes.

Removing the record or stopping the daemon discards its logs. Anyone with socket access can read job arguments, image and request environment values, and output. Keep credentials out of all three. Launch the daemon with standard input redirected from `/dev/null` as shown above.

## Scheduling and cleanup

- Use a separate Unix connection per concurrent caller. Each connection supports HTTP/1.1 keep-alive and receives responses in request order. A pending wait delays subsequent requests on that connection. Other connections can start, wait on, stop or remove jobs while it waits.
- The single-threaded launcher accepts up to 128 active connections and stores up to 64 container records. Each request has a 16 KiB header limit, a 64 KiB body limit and a 15-second read deadline. Responses have a 15-second write deadline. Up to 96 connections can wait for running jobs, deferred images, live logs or attached streams. At capacity, further pending waits and streams receive HTTP 503. Stop and kill requests can use additional slots until 112 requests are pending. A job wait has no deadline. Disconnecting a wait client leaves the main job or shared pull active.
- The server reaps finished children even when no client calls wait. Linux process descriptors notify the event loop of exits. If the kernel denies a process descriptor, the server polls that child with nonblocking waitpid. Exit codes remain available until removal. A successful wait returns HTTP 200 even for a failed job, so check `StatusCode`.
- Delete returns 409 while a job runs unless the caller supplies `?force=1`. Existing waiters still receive the final status after forced removal. Future calls for a removed ID return 404.
- Container creation, exec creation and exec start accept request bodies. Use `POST /containers/{id}/wait?condition=not-running` for a wait that allows connection reuse. A pending wait with no query sends headers immediately. Its JSON body uses chunked encoding on persistent connections and ends at EOF when the caller requests close. The same handshake lets a client register `?condition=next-exit` or `?condition=removed` before starting a job. The former completes on exit, the latter when the record is removed. A failed start releases next-exit waiters with status 125. Deleting a job before start also reports 125.
- Create and image inspection wait for a deferred image in a separate process. The daemon runs up to four concurrent pulls and shares a single pull across requests for the same tag. A fifth distinct cold tag receives HTTP 503. Each pull has a five-minute deadline, including time spent waiting on a store lock. Failure or timeout returns HTTP 500. Callers can retry. Other connections can continue to inspect cached images and control jobs while a pull runs. Materialize images before a latency-sensitive batch. See [the concurrent benchmark](benchmarking.md) for a same-host comparison.
- SIGINT and SIGTERM shut down the server, terminate jobs and pull process groups, reap the direct children and remove the staging directories and socket it created. Records live only in memory. Abrupt termination can leave a socket path. Verify that no live daemon owns the socket before removing it.

## Create options

Bolt implements a subset of the [Docker Engine API v1.44](https://docs.docker.com/reference/api/engine/version/v1.44/). Send a JSON body with Content-Length. Supply a local `Image` tag and `HostConfig`. You may also set `Hostname`. At create time Bolt resolves the tag once and stores the resulting image ID and execution settings with the job. Changing the tag before start leaves existing jobs unchanged.

| Request field | How Bolt selects the value |
| --- | --- |
| `Cmd` | An array of strings replaces the image arguments. Omit it or use `null` or `[]` to inherit the image command when the entrypoint allows it. |
| `Entrypoint` | Omit it or use `null` to inherit the image entrypoint. A nonempty array of strings replaces the entrypoint and discards the default command. Supply the new arguments in `Cmd`. |
| `Env` | An array of `NAME=VALUE` strings. Request values override matching image variables. |
| `AttachStdin`, `AttachStdout`, `AttachStderr` | Optional booleans recorded in inspect. The attach request selects the actual streams. Setting `AttachStdin` to true requires `OpenStdin`. |
| `OpenStdin` | Set to true to allow input over an upgraded attach connection. Defaults to false. |
| `StdinOnce` | Set to true to close piped stdin when the first input writer finishes. Requires `OpenStdin`. Defaults to false. |
| `Tty` | Set to true for a private terminal. Bolt supplies `TERM=xterm` if the image and request leave it unset. Defaults to false. |
| `StopSignal` | Default stop signal as a string, for example `"HUP"` or `"1"`. Defaults to `SIGTERM`. |
| `StopTimeout` | Default grace period in whole seconds from 0 to 600. Defaults to one second. |
| `WorkingDir` | An absolute path overrides the image directory. The fallback is `/`. |

Docker sends `Entrypoint: [""]` for `--entrypoint ""`. This clears both defaults and requires a command. The API also accepts `Entrypoint: []` to clear just the entrypoint and keep the image command if one is available. Bolt passes the combined argument list directly to the executable. It returns HTTP 400 if the result has no executable or if the image requests an unsupported user. The API never supplies an implicit shell.

Container inspect shows the effective `Config.Entrypoint` and `Config.Cmd` separately. `Path` is the executable and `Args` contains the remaining arguments.

| HostConfig field | Accepted value |
| --- | --- |
| NetworkMode | Required. Only `"none"` is supported. |
| ConsoleSize | Initial terminal size in rows and columns, for example `[30, 100]`. A nonzero size requires `Tty`. |
| ReadonlyRootfs | Boolean, false by default. |
| AutoRemove | Boolean, false by default. Removes the record and frees the name after exit or a failed start. Existing subscriptions keep the final output and status. |
| Memory | Positive integer bytes in whole MiB, for example 67108864 for 64 MiB. The byte count must fit in a signed 64-bit integer. |
| NanoCpus | Integer in increments of 10,000 from 10,000,000 to 100,000,000,000,000. For example 375,000,000 grants 0.375 CPU. |
| PidsLimit | Integer from 1 to 2,147,483,647 tasks. |

Omit unused limits in direct API requests. Before resolving an image, the server rejects unsupported fields and checks that each requested limit is a positive integer it can enforce without rounding. To enforce any CPU, memory or task limit, start the daemon with [a delegated cgroup v2 parent](limits.md) in `BOLT_CGROUP_PARENT`. A parent-side launch failure, including unavailable controllers, returns HTTP 500. Failures during child setup appear as exit status 125. The server never retries without the requested limits.
