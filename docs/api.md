# Run applications and jobs over the local API

The server manages foreground jobs and long-running containers until they exit or the server stops. For services independent of this server, use [the native supervisor](services.md). See [Docker commands](docker-cli.md) for image management, server information and timestamped logs.

Use a dedicated, unprivileged Linux account and trusted callers. Anyone who can connect can start jobs, run commands inside them, stop or remove any container, read event history and mount the store’s volumes and any shared host directories. Keep the Unix socket in a private directory. The control API listens only on the Unix socket. There is no user authentication or per-client ownership. Clients can publish a job’s TCP service to other users of this Linux host.

To manage API containers from another machine, use [Environments](remote.md) with a restricted SSH key. The gateway checks typed operations against a host policy. Keep the socket private to its Linux account.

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

With the same server and imported `local:demo` image, target Bolt explicitly for each command. This leaves your Docker context untouched. The Docker client negotiates API v1.44 with `HEAD /_ping`. With the Linux Docker CLI 28.5.1 and 29.10.2, we tested foreground and detached runs, automatic removal, logs, piped input, interactive run and exec, terminal resizing, detach and reattach, signal forwarding, graceful stop, filtered events, volumes, bind mounts and localhost port publishing. Earlier detached runs without names or filters also worked with 27.5.1 and 28.0.4.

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

Docker clients and SDKs send many fields that keep Docker’s defaults. Bolt accepts [unset fields](#unset-fields) from any client. A field with a value that Bolt does not support returns an error that names it. Use a local tag or prepare the image with [Bolt’s registry commands](registry.md) first. The Docker adapter supports [named volumes](#use-named-volumes) by default. [Bind mounts](#share-a-host-directory) require a grant from the daemon owner.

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
| `POST /containers/{id}/start` | Start a created or exited container. Returns 204 on launch, 304 if it already runs or 409 while it stops or is being removed. |
| `POST /containers/{id}/restart?signal=TERM&t=10` | Stop a running job with the same signal and deadline rules, then start it again. A created or exited container starts directly. |

Bolt defaults to `SIGTERM` and a ten-second grace period, as in Docker. A container that exits on the signal stops at once. Set different defaults at creation with `--stop-signal HUP --stop-timeout 3` or the `StopSignal` and `StopTimeout` fields. Inspect shows both settings in `Config`. The kill endpoint ignores these defaults.

Use a Linux signal number from 1 to 31 or 34 to 64, or a case-insensitive name with an optional `SIG` prefix, such as `INT` or `SIGRTMIN+3`. Set `t` to an integer from 0 to 600 seconds on stop or restart. A zero timeout or an explicit `SIGKILL` forces immediate termination. Unknown, duplicate or invalid query parameters return 400 without signaling the job.

Stop and forced kill return 204 after the job exits and Bolt drains its final output. Other connections can continue to read logs or control jobs during shutdown. Disconnecting the caller leaves the stop deadline in place. Concurrent stops can shorten the deadline but cannot extend it. Programs running as PID 1 should install handlers for the signals they expect to receive.

### Restart a container

Use `docker -H "unix://$socket" start ID` after an exit or `docker -H "unix://$socket" restart -t 5 ID` while running. Both keep the container ID, name, creation time, resolved image, configuration, mounted volumes and log history. The container’s files stay in the store until you remove the container. [Try a two-run example](services.md#restart-a-container-through-docker). Use a volume or authorized bind mount for data that must outlive the container.

- A restart request returns 204 when Bolt launches the next process. Use wait or inspect to check how that process ended. If a required host port is busy, launch fails and the previous exit status and logs remain available. An automatically assigned host port can change.
- A running restart continues if the requesting client disconnects. Another restart during shutdown returns 409. A later accepted stop, forced kill or removal cancels the queued launch.
- Each attempt gets fresh process namespaces, standard streams and exec sessions. Existing exit waiters and log followers finish with their original attempt. A `condition=removed` waiter stays subscribed through restarts. To attach to a repeated run, start it first and then use `docker attach`.
- Auto-remove containers cannot restart. If a writable root is unavailable, Bolt returns 409 before signalling a running process. Check the current state before choosing to recreate the container.

### Restart policies

Docker Compose sends a service’s `restart` setting to the Docker API when it creates the container. The policies below apply to that API. Native [Bolt Compose](compose.md) supervises its own services.

```bash
docker -H "unix://$socket" run -d --name worker --restart on-failure:3 --network none local:demo /bin/sh -c 'exit 1'
docker -H "unix://$socket" inspect -f '{{.State.Status}} {{.RestartCount}}' worker
```

| Policy | When Bolt starts the container again |
| --- | --- |
| `no` | Never. This is the default. |
| `on-failure`, `on-failure:N` | After a nonzero exit status, at most `N` times. |
| `always` | After every exit. After a server restart, even if you had stopped the container. |
| `unless-stopped` | After every exit and after a server restart, unless you had stopped the container. |

- The first retry follows after 100 ms. The delay doubles up to one minute and starts over once a run lasted 10 seconds.
- `docker stop`, or `docker kill` with `KILL` or the container's stop signal, ends the retries until you start the container again. Other signals do not.
- While it waits for the next attempt, the container is `restarting`. Then `exec` and `rm` without `--force` return 409. `RestartCount` counts retries scheduled by the policy after an exit. The first retry shows `1`, even once the container is running again. Manually starting or restarting the container resets the count. Restoring a running container when the server starts preserves the count.
- `docker logs -f` and attached clients end with each attempt, as in Docker. Unlike in Docker, `docker wait` on a `restarting` container returns the last exit status at once.
- `--rm` cannot be combined with a policy.
- Policies apply while a Bolt server runs. Bolt does not start its server after a reboot. Let your service manager do that.

### Clean up unused networks

`POST /networks/prune` removes unused custom bridges. For example, `docker network prune --filter label=project=lab` asks for confirmation before removing unused networks with that label. Without a filter it selects all unused custom networks on that server. The API accepts `label` and `label!` filters. It rejects unknown filters and age filters before making any changes.

A created or stopped container still protects its networks. Built-in networks are permanent. The server returns `NetworksDeleted` after the store confirms deletion. If the store reports an error, check the remaining networks before retrying. Some removals may already have completed.

### Pause a container

```bash
client pause report-job
client unpause report-job
```

`POST /containers/{id}/pause` stops every process of a running container, including commands started with exec. `POST /containers/{id}/unpause` continues them. Both return 204, or 409 if the container is not running or already in that state. Docker answers 500 instead of 409 to unpause a container that is not paused. Inspect and list report `paused`. An exec in a paused container returns 409. Stop, kill and signals resume a paused container so that it can act on them. Health checks wait while a container is paused, and its health stays as it was. For a container with more than 32 processes, a short-lived helper process asks the kernel to pause or continue them, so that the server answers other clients meanwhile.

### Change limits while a container runs

```bash
client update --memory 256m --memory-swap 512m --cpus 1.5 --pids-limit 100 report-job
```

`POST /containers/{id}/update` takes the [limit fields](#create-options) of `HostConfig`, except `Ulimits` and `ShmSize`. It does not change a restart policy yet, so any `RestartPolicy` other than an unset one returns 400. Fields that are missing, `null`, `0` or empty stay as they are, and `"PidsLimit": -1` removes that limit. If the kernel refuses a value, the container keeps its old limits. The new limits also apply after a restart.

Pause and update need [cgroup v2 delegation](limits.md#set-up-a-host). With it, every API container starts in a cgroup of its own. A container that started before the server had one, such as in the first milliseconds after `bolt serve` starts, moves at its first pause or update. Memory that it used before then does not count toward its new limit. If such a container keeps replacing its processes every few milliseconds, the move can fail after five seconds with an error, and the container runs on.

### Watch resource usage and processes

```bash
client stats report-job
client stats --no-stream
client top report-job
client top report-job -o pid,user,rss,args
```

- `GET /containers/{id}/stats` sends one JSON object per second until the container exits. With `stream=false` it returns a single object after two samples, 100 ms apart. Add `one-shot=true` to skip the first sample.
- CPU, task and network counters work for every container. A container with limits also reports block I/O and the cgroup's memory, which includes cached files. For others, memory is the anonymous memory of all processes, without files in `/dev/shm` or other tmpfs mounts.
- `GET /containers/{id}/top?ps_args=-ef` lists processes with their IDs on the host and their users inside the container. It supports `-ef`, `aux` and `-o` with common column names. Bolt reads the process table itself and does not need `ps`.

### Containers after a server restart

Containers and internal networks belong to the store in `BOLT_HOME`. A new server finds them with the same ID, name, image, labels, files and last exit status, even if the old one was killed. Start them again as usual.

- Stopping the server also stops its containers. Each one receives its stop signal and has its own [stop timeout](#send-a-signal-or-stop-a-job), ten seconds by default. Set a longer one for databases with `--stop-timeout`. A second SIGTERM to the server kills them at once.
- The next server applies each [restart policy](#restart-policies). It leaves manually stopped `unless-stopped` containers stopped.
- A container that was running when the server was killed reports exit status 255.
- The new server needs the same `--allow-bind` options. Without them, it lists a container that uses a shared directory but refuses to start it.
- One server at a time can use a store. If Bolt detects a live owner, a second server exits with an error. If the owner has exited or Linux cannot identify it, Bolt retries for up to 60 seconds while helpers finish. The server must acquire the exclusive lock before it can proceed.
- Changes reach the store within a fraction of a second, or later if the disk is very busy. If the server is killed or the machine loses power right after a change, that change can be missing. The container then has its state from before the change. Renaming a container and creating or removing a network are different: they answer only once the store has the change, and fail with HTTP 500 without any effect if it cannot be saved. A power loss can still undo a change that the disk had not received.
- If the store is full or read-only, a new container still gets an ID, because its record is written a moment later. The server writes the problem to its standard error and tries again every five seconds. If it stops before that succeeds, the container is gone.
- When the server exits, everything that the containers wrote is in the store, and every program that reads the store sees it. The system may still be writing it to the disk. Run `sync -f` with the directory of the store to wait for that, for example before you cut the power or take a snapshot of the disk.
- If the disk is busy, a container that you start again right away can wait for its old files to be released. Other containers do not wait. After two seconds the server writes a line to its standard error that names the container. Stop, kill or remove the container to end the wait at once.
- [Logs](docker-cli.md#retention-and-delivery) stay. Events and exec sessions start empty. `docker run --rm` containers are gone.
- Files on disk cost time when many containers are created and removed at once, because each removal makes the kernel commit the file system journal. On GitHub's 4-CPU runners with 4 clients that create, start and remove containers in a loop, a kept container took 0.2 to 0.4 ms longer at the median than one with `--rm`, its 99th percentile was 2.4 to 4.1 times as long, and 12 % to 20 % fewer jobs finished per second (three runs each on ARM64 and x86-64). The slowest single job took 132 to 170 ms in that earlier test, longer than Kiri's slowest, and once 542 ms on x86-64 for a reason that is not known. Use `docker run --rm` for jobs whose container you do not need afterwards: their files stay in memory.
- The disk space of a removed container comes back within about 1 s when the machine is idle and up to about 5 s under heavy load. `docker rm` answers at once; a short-lived helper frees the space afterwards.

## Names and list filters

Use `POST /containers/create?name=report-job` or pass `--name report-job` to `docker run`. Names are case-sensitive, with 2 to 128 ASCII characters. Start with a letter or digit, then use letters, digits, dots, underscores or hyphens. Bolt reserves 12 to 64 lowercase hexadecimal characters for IDs and `bolt-` followed by 12 lowercase hexadecimal characters for generated names. Create and rename accept a single leading slash in the query value. Use the bare name in a route. Inspect and list display a leading slash.

- `POST /containers/report-job/rename?name=report-done` returns 204 on success. On a named network the DNS name changes with it, also while the container runs. Aliases stay. The previous name immediately becomes available. The ID, process, hostname, logs, pending waits and existing exec records stay with the same container.
- A name stays taken after exit until removal or rename. A conflicting name returns 409. Invalid names and renaming to the same name return 400. Names also stay taken [after a server restart](#containers-after-a-server-restart). A later request by name can refer to a replacement job, so use the full ID for cleanup as in the example above.
- The [Docker list filters](https://docs.docker.com/reference/cli/docker/container/ls/#filtering---filter) supported here are `name`, `id`, `status`, `exited`, `before`, `since`, `label`, `volume`, `ancestor`, `network`, `publish` and `expose`. Combine keys to narrow a result, except that `publish` and `expose` match either port condition. Multiple values for one key are alternatives except for `label`, where every condition must match, and `before` and `since`, which each take a single value. Filters apply before the limit. A positive limit or an explicit status includes non-running records. Without those options use `-a` to see stopped jobs.
- To find jobs that returned 17 or 137, run `docker -H "unix://$socket" ps -a --filter exited=17 --filter exited=137`. Only completed jobs have an exit code. Running and never-started jobs do not match `exited=0`.
- Use `--filter since=first-job` for jobs created after a particular container and `--filter before=last-job` for jobs created earlier. Combining them selects the open interval, newest first. Creation order is independent of when jobs ran or exited. Both filters accept a current name with an optional leading slash, a full ID or a unique ID prefix of at least 12 characters. Timestamps are unsupported. The referenced container must still be present in this daemon. Missing or ambiguous references return 404.
- Name and ID expressions match substrings. Use `^` and `$` to anchor the start and end. A dot matches one character, and `\.` matches a literal dot. For example, `--filter 'name=^/worker\.1$'` selects only `worker.1`. Bolt supports these fixed-width patterns and rejects other regex operators. Name matching checks both the bare and slash-prefixed forms. Bolt reports `created`, `running`, `paused`, `restarting` and `exited`. The other Docker statuses match no jobs.
- `docker -H "unix://$socket" ps -a --filter volume=cache` matches the exact name of a mounted volume. Use `--filter volume=/data` to match an exact mount destination for either a volume or a bind mount. A host source path does not select containers.
- Use `--filter ancestor=local:demo` to select the immutable image currently referenced by a local tag, including containers started through another tag for the same image. An image ID can use 12 to 64 unique hexadecimal digits with an optional `sha256:` prefix. An exact materialized tag takes precedence, including tags beginning with `sha256:`. Bolt checks retained records and local tags without pulling an image. Flattened images have no parent layer history.
- Use `--filter network=none`, `--filter network=bolt-loopback`, a network name or an [API network ID](networking.md#inspect-networks-with-docker) with at least 12 leading characters. Use `--filter publish=8000-8099` for live host ports or `--filter expose=80/tcp` for declared container ports, including bindings. Each port filter takes a single number or an inclusive range. Add `/udp` for UDP ports.
- Send the URL-encoded `filters` JSON object to `GET /containers/json`. Both `{"name":["worker"],"status":["running"]}` and Docker's `{"name":{"worker":true},"status":{"running":true}}` are accepted. Use strings even for decimal exit codes, such as `{"exited":["0","17"]}`. Supply 1 to 64 values per key, with just one per creation boundary. Unknown keys or invalid expressions return 400.

### Find containers by label

Set labels when you create a job. This example finds completed and running jobs that match both the project and service.

```bash
(
  set -eu
  socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
  client() { docker -H "unix://$socket" "$@"; }
  id=$(client run -d --pull never --network none --label project=lab --label service=web local:demo /bin/true)
  trap 'client rm -f "$id" >/dev/null || true' EXIT
  client ps -a --filter label=project=lab --filter label=service=web
  client inspect --format '{{json .Config.Labels}}' "$id"
)
```

Use `label=key` to check for a key, `label=key=` for an empty value and `label=key=value` for an exact, case-sensitive match. Only the first equals sign in the expression separates the key from the value. For example, the API filter `{"label":["project=lab","service"]}` selects jobs in project `lab` with any service label. URL-encode the complete JSON object, including literal plus signs and ampersands.

Labels remain attached to the original container through rename and exit. Inspect returns them under `Config.Labels` and list returns them under `Labels`. Bolt uses labels supplied in the create request. It does not import image labels or add labels to the process environment. Anyone with socket access can read them, including in event history after removal. Keep secrets out of labels.

The list endpoint supports the project, service and config-hash label selectors used for Docker Compose discovery. The plugin can also [launch and remove offline projects](compatibility.md#run-a-docker-compose-project-offline) and [publish localhost services](compatibility.md#publish-a-web-service-with-docker-compose). Use `GET /networks` and `GET /networks/{name-or-id}` to [inspect networks](networking.md#inspect-networks-with-docker). Compose can also create and remove [internal bridges](networking.md#share-an-internal-bridge-with-docker).

## Remove completed containers

Use `docker -H "unix://$socket" container prune --filter label=project=lab --filter 'label!=keep' --filter until=24h` to remove completed jobs in the lab project that were created at least a day ago and lack the `keep` label. Preview candidates with `docker -H "unix://$socket" ps -a --filter label=project=lab --filter status=exited`. The age and exclusion filters narrow that list further. Removing a record discards its retained logs and frees its name.

`POST /containers/prune` accepts the same encoded `filters` object as container lists. All positive `label` conditions must match. Bolt skips records that match all supplied `label!` conditions. A single `until` value can be a whole Unix timestamp in seconds or a whole duration in seconds, minutes or hours, such as `30m`. Bolt rejects invalid filters before removing anything.

Without filters, Bolt removes every record with an observed exit. Running and never-started containers, images and named volumes remain intact. The result includes the deleted IDs and zero disk bytes reclaimed. Removing a record releases its in-memory writable layer. Removal releases leases, notifies waiters and emits a destroy event for each deleted container.

## Watch lifecycle events

This command replays recent starts and exits, then follows new ones. Run a job in a second terminal and press Ctrl-C to stop watching.

```bash
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker -H "unix://$socket" events --since 5m --filter type=container \
  --filter event=start --filter event=die \
  --format '{{.Action}} {{.Actor.Attributes.name}}'
```

`GET /events` returns HTTP 200 with chunked `application/json`. Decode the HTTP chunks and read one JSON object per line. Each event includes `Type`, `Action`, `Actor.ID`, `Actor.Attributes`, `scope`, `time` in Unix seconds and `timeNano` in Unix nanoseconds.

- Without time parameters you receive only new events. Setting `since` or `until` also searches the latest 256 events in this daemon. Both bounds are inclusive. Use Unix seconds with up to nine fractional digits in API requests. The Docker CLI converts relative times such as `5m`. The stream closes at `until` once matching records have drained.
- Container actions include `create`, `start`, `rename`, `kill`, `die`, `stop`, `restart` and `destroy`. Attributes preserve the name and image at the time of the event. Rename includes `oldName`, kill includes `signal` and die includes `exitCode`. A kill event records a signal request and a die event records the actual exit.
- Volume actions are `create` and `destroy`. The actor ID is the volume name. Explicit and implicit creation through this daemon emit one event for each new volume. Changes from another daemon or the standalone Bolt CLI are outside the journal.
- Use the same URL-encoded arrays or sets as [container list filters](#names-and-list-filters). `type`, `event`, `scope` and `image` use exact matches. `container` matches an ID or name prefix and `volume` matches a volume name prefix. Each of these keys accepts 1–64 alternatives of up to 128 bytes each. All supplied keys must match. Exec, network and image lifecycle events are unsupported.
- Event `label` filters use the [same conditions](#find-containers-by-label) as container lists and check the final `Actor.Attributes`. For example, `--filter label=project=lab --filter label=service=web` requires both attributes. Container labels appear alongside lifecycle data. Bolt reserves `name`, `image`, `oldName`, `signal` and `exitCode` for actual event data. Colliding labels remain visible in inspect and list. The same filter can match `driver=local` on volume events.
- The journal clears when the daemon exits. A reader that falls behind the retained history gets an incomplete HTTP stream. Reconnect using `since` and deduplicate records at the inclusive boundary. If records aged out, refresh your view with list and inspect.

## Use named volumes

The Docker adapter and `bolt volume` share [local storage](mounts.md) under the same `BOLT_HOME`. This example creates a fresh volume, writes one file and reads it from another job. The last command deletes the volume with its data.

```bash
(
  set -eu
  socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
  client() { docker -H "unix://$socket" "$@"; }
  cache=$(client volume create)
  client run --rm --network none --pull never -v "$cache:/data" \
    local:demo sh -ec 'echo saved > /data/message'
  client run --rm --network none --pull never \
    --mount "type=volume,src=$cache,target=/data,readonly,volume-nocopy" \
    local:demo cat /data/message
  client volume inspect "$cache"
  client run --rm --network none --pull never -v "$cache:/data" \
    local:demo rm /data/message
  client volume rm "$cache"
)
```

| Request | Result |
| --- | --- |
| `POST /volumes/create` | Send `{"Name":"cache","Driver":"local"}` to create or reuse a volume. An empty object generates a persistent 64-character name. Returns 201 with the volume record. |
| `GET /volumes` | List volumes in the store. Use `filters` with `name`, `driver`, `label` or `dangling`. Bolt scans up to 1,024 entries and returns at most 1 MiB of JSON. A larger list fails with HTTP 500 without returning partial results. Narrow the filters for a smaller response. For larger stores, use `bolt volume ls` or inspect by name. |
| `GET /volumes/{name}` | Inspect a volume, including its local driver, scope and absolute Linux mountpoint. A missing name returns 404. |
| `POST /volumes/prune` | [Delete unused volumes and their data](mounts.md#prune-volumes). Only anonymous volumes are selected unless `filters` has `all=true`. Optional `label` and `label!` narrow selection. |
| `DELETE /volumes/{name}` | Delete an unused volume and its data. Returns 204 on success or 409 if leased. `?force=1` tolerates a missing name. It never bypasses leases. |

`docker -H "unix://$socket" volume ls --filter driver=local --filter dangling=true` selects unused volumes. The `name` filter supports the [fixed-width patterns](#names-and-list-filters) used by container lists. `driver` matches exactly. `dangling` takes one boolean and checks for a lease, including leases held by other Bolt processes using this store. An unused volume can still contain data.

Volume names start with an ASCII letter or digit and may contain letters, digits, dots, underscores and hyphens, up to 128 bytes. Only the local driver is supported. Set [volume labels](mounts.md#volume-labels) at creation for inspection and filtering. Driver options are unsupported.

Bolt creates missing named volumes when the API creates a container, including for a read-only mount. A volume stays leased until the record is removed, even before start and after exit. `--rm` and `docker rm -v` leave named volumes intact, and delete the container's [anonymous ones](mounts.md#let-a-container-have-its-own-volume).

**An empty volume starts with the image’s files** at the target, [copied with their owners and modes](mounts.md#start-a-volume-with-files-from-the-image). Use `volume-nocopy` or `:nocopy` to keep it empty. Starting the same container again copies nothing.

## Share a host directory

The daemon denies host binds by default. To test a read-only grant, start a second server with a separate socket. In the first terminal, use a fresh directory and a store that contains `local:demo`.

```bash
(
  set -eu
  export BOLT_HOME="${BOLT_HOME:-$HOME/.local/share/bolt}"
  mkdir -p -m 700 "$BOLT_HOME/run"
  share="$HOME/bolt-input-example"
  mkdir -m 700 "$share"
  printf '%s\n' 'read-only input' > "$share/message"
  bolt serve --socket "$BOLT_HOME/run/share.sock" --allow-bind-ro "$share"
)
```

In a second terminal on the same Linux host, using the same account and store, request read-only access explicitly.

```bash
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/share.sock"
docker -H "unix://$socket" run --rm --network none --pull never \
  -v "$HOME/bolt-input-example:/input:ro" local:demo cat /input/message
```

Stop the second server with Ctrl-C and remove the example file and directory when finished. A grant covers the directory and its descendants, including single files mounted from it. `--allow-bind-ro DIR` rejects write requests. `--allow-bind DIR` permits both read-only and writable access. All socket clients share those grants. Keep secrets, live sockets and sensitive files outside the shared trees. Even a read-only bind can expose a Unix socket.

Choose up to 64 existing, non-overlapping absolute directories. The shares cannot overlap the Bolt store or expose the API socket. Bolt resolves and checks bind sources at create and walks them again without following symlinks at launch. `docker run -v` creates a missing directory below a writable share.

### Let a container control the engine

Tools such as Portainer, Traefik or Testcontainers expect the API socket inside their container. **This gives the container full control of the engine.** It can start other containers, read every volume and use all folders shared by the server, in effect with your own rights to them. `:ro` does not limit this, since it protects only the file and not what is sent through it. Use images that you trust.

Starting in dev.29, a container that receives this socket also gets `container=bolt` unless the image or caller sets `container`. The marker helps clients choose the right network address for siblings. It conveys no permissions. Docker Java clients can send a null local volume driver and null mount options. Non-null options for a different mount type are still rejected.

The server refuses it unless it was started with `--allow-api-socket`. On macOS, this requires Bolt dev.28 or later. Follow the [per-boot engine instructions](macos.md#let-a-trusted-container-control-bolt). Use the following command on a native Linux server.

```sh
bolt serve --socket "$BOLT_HOME/run/api.sock" --allow-api-socket
docker -H "unix://$BOLT_HOME/run/api.sock" run --rm --network none --pull never \
  -v /var/run/docker.sock:/var/run/docker.sock local:demo ls -l /var/run/docker.sock
```

Testcontainers starts its cleanup container Ryuk this way. Start the server with `--allow-api-socket`, or set `TESTCONTAINERS_RYUK_DISABLED=true` and remove leftover containers yourself.

As a source, `/var/run/docker.sock` stands for the socket of the Bolt server if that path does not exist on the host. If Docker is installed too, name the Bolt socket's own path instead, so that the container cannot end up with the wrong engine. The socket belongs to the container's root user. A container keeps the socket it started with, so restart the container after restarting the server. A native job with `bolt run -v` needs no grant, because whoever starts it already controls the engine.

The Mac guest passes up to two exact `--api-socket-alias PATH` arguments to its server for the Mac proxy and its resolved path. Each must be an absolute path ending in `/docker.sock` and requires `--allow-api-socket`. This substitutes the guest listener for the alias. No other host socket is forwarded. The guest listener is created with mode `0660` inside a server-owned `0700` directory so a controller can retain the socket group after dropping root. The Mac proxy remains private and Linux servers without aliases retain mode `0600`.

### Mount options

- Supply a total of at most 64 mounts in `HostConfig.Binds`, `HostConfig.Mounts`, `HostConfig.Tmpfs` and `Volumes`. Each target must be absolute and can be used once. Targets may lie inside other mounts. Missing targets are created, also on a read-only root. A writable mount can still change persistent data on a read-only root.
- `Binds` accepts strings such as `cache:/data:rw,nocopy` and `/srv/project:/input:ro`. `rw` is the default. `nocopy` applies only to volumes and `rslave` only to binds.
- `Mounts` accepts objects such as `{"Type":"bind","Source":"/srv/project","Target":"/input","ReadOnly":true}`. Set `Type` to `volume` for a named volume or to `tmpfs` for [files in memory](mounts.md#keep-files-in-memory), with `TmpfsOptions.SizeBytes` and `TmpfsOptions.Mode`. `HostConfig.Tmpfs` is an object from targets to options. `VolumeOptions.NoCopy` keeps an empty volume empty. `VolumeOptions` also takes `Subpath` and `Labels`. `BindOptions` takes `Propagation`, `CreateMountpoint` and [the recursive options](mounts.md#host-mounts-inside-a-source). A source may be a [single file](mounts.md#mount-a-single-file). Without `Source` a volume is [anonymous](mounts.md#let-a-container-have-its-own-volume), as are the targets in the top-level `Volumes` object. `VolumesFrom` adds the binds and volumes of other containers, with `:ro` for reading only.
- Mounts require [Linux 5.12 or newer and the mount syscalls](mounts.md#host-requirements). Bolt resolves symlinks in bind sources first and compares the real path with the grants. It rejects the filesystem root and paths under `/dev`, `/proc` or `/sys`. `.` and `..` are resolved by name before these checks and before grants are compared.
- List and inspect show effective `Mounts` including the source, destination and `RW` flag. Inspect also preserves the requested forms in `HostConfig.Binds`, `HostConfig.Mounts` and `HostConfig.Tmpfs`.

## Check the health of a container

`docker run` and Compose can define a command that shows whether a container works. Bolt runs it inside the container, as the container's user.

```sh
client run -d --name web --network none --pull never \
  --health-cmd 'test -e /tmp/ready' --health-interval 5s --health-retries 2 \
  local:demo /bin/sh -c 'sleep 3; touch /tmp/ready; sleep 300'
client ps --filter health=healthy
client inspect -f '{{json .State.Health}}' web
```

- `--health-interval` and `--health-timeout` default to 30 seconds and `--health-retries` to 3. The first check starts one interval after the container, and each further one an interval after the last has ended.
- Failures during `--health-start-period` do not count. `--health-start-interval` sets the pace until the first success or the end of that period, 5 seconds by default. `--no-healthcheck` turns checks off.
- A check that [the image declares](registry.md#volumes-ports-labels-and-checks-of-an-image) runs without any option. Each option replaces one of its values.
- `docker ps` adds `(health: starting)`, `(healthy)` or `(unhealthy)` to the status. Inspect shows the last five results with up to 4096 bytes of output each. A check that exceeds its timeout is stopped and has exit code -1.
- `health_status: healthy` and `health_status: unhealthy` appear in `docker events`. An unhealthy container keeps running. A stopped one counts as unhealthy until it starts again, as in Docker.
- Containers without a check do no extra work. Unlike Docker, Bolt does not report the checks as exec events.

## Import images and volumes

`bolt import` on a Mac reads Docker Desktop, OrbStack or Kiri on the Mac and sends each image and volume to the Linux engine through these Bolt routes. Docker clients do not use them.

| Request | Body | Answer |
|---|---|---|
| `POST /bolt/import/space` | none | `{"Free": BYTES, "Total": BYTES}` of the store |
| `POST /bolt/import/image?name=NAME[&replace=1]` | what `docker save` writes | `{"Name": NAME, "Id": "sha256:..."}` |
| `POST /bolt/import/volume?name=NAME` | a tar archive of the files | `{"Name": NAME}` |

- The body may use `Content-Length` or chunked transfer encoding, and has no size limit.
- An existing image name is kept (409) unless `replace=1` is given. An existing volume is never filled again (409).
- A volume archive is checked like any upload: a path that leaves the volume, or any other failure, removes the new volume. Device files are skipped.
- An upload runs in its own short-lived process, so other clients never wait for it.

## Publish a port

Use `--network bolt-loopback` for a service that needs a private loopback interface. Each job gets its own network namespace. Jobs can listen on the same internal port without seeing one another. This mode does not add a route to the host or the internet.

This Bash example uses the Alpine `local:demo` image, BusyBox `nc` and curl on the Linux host. It requests a free host port, checks the service and removes the job on exit. The readiness loop gives the application time to start listening.

```bash
(
  set -eu
  socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
  client() { docker -H "unix://$socket" "$@"; }
  id=$(client run -d --network bolt-loopback --pull never \
    -p 127.0.0.1::8080 local:demo sh -ec '
      while :; do
        printf "HTTP/1.0 200 OK\r\n\r\nhello from Bolt\n" | nc -l -p 8080 >/dev/null
      done')
  trap 'client rm -f "$id" >/dev/null' EXIT
  endpoint=$(client port "$id" 8080/tcp)
  for attempt in {1..30}; do
    if curl --noproxy "*" -fsS --max-time 2 "http://$endpoint/"; then exit 0; fi
    sleep 0.1
  done
  exit 1
)
```

Docker’s forms work on the default bridge, named networks and `bolt-loopback`:

| Option | Listens on |
| --- | --- |
| `-p 8080:80` | **Every address of the host**, IPv4 and IPv6, as with Docker |
| `-p 127.0.0.1:8080:80` | This machine only |
| `-p 80`, `-p 127.0.0.1::80` | A free port |
| `-p 8000-8010:80` | The first free port of the range |
| `-p 53:53/udp` | UDP |
| `-P` | A free port for each exposed port. Bolt does not read the ports that an image declares, so name them with `--expose`. |

**`-p 8080:80` lets other machines connect.** Start the server with `bolt serve --socket PATH --publish-ip 127.0.0.1` to keep ports without an address on this machine. This option matches `--ip` of Docker’s daemon. An explicit address in a request still applies.

- On outbound networks, a service sees the IPv4 address of a client on another machine. Local and IPv6 clients appear as the network’s gateway, and so do all clients of an internal network.
- Host ports below 1024 need a higher port number or a lower `net.ipv4.ip_unprivileged_port_start`.
- SCTP and bindings with `--network none` are rejected. A container can have 1024 exposed ports and 1024 bindings. `--expose 9000` records a port without opening it.

The daemon reserves ports before launching the job. A collision fails start with `port is already allocated`, leaving the record available for retry. Publishing requires Linux 5.8 or newer with pidfds. The helper of a network serves the ports of all its members, starting when a job executes. On exit the host ports close at once, and the last data of a service still reaches its clients. With `bolt-loopback` each container has its own helper. If a helper fails, Bolt stops the containers that depend on it. See [how published ports behave](services.md#publish-a-port).

In API requests, use `"ExposedPorts":{"8080/tcp":{}}` at the top level and `"PortBindings":{"8080/tcp":[{"HostIp":"127.0.0.1","HostPort":""}]}` in `HostConfig`. A missing or empty `HostIp` means every address. A missing or empty `HostPort`, or `0`, requests a free port. Inspect preserves the request in `HostConfig.PortBindings` and reports assigned addresses under `NetworkSettings.Ports`. An exposed port with no active binding has a null value. The container list shows mappings in `Ports`.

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

The daemon permits 32 simultaneous exec commands and retains up to 128 exec records. A new create may evict the oldest idle record, including one that was never started. Active commands and open streams keep their records. Removing or relaunching the container clears its exec records. When the main program exits, its PID namespace ends and remaining commands are terminated.

## Inspect jobs and retrieve output

| Request | Result |
| --- | --- |
| `HEAD /_ping` or `GET /_ping` | API version and OS headers. GET also returns `OK`. |
| `GET /info` | [Inspect this server](docker-cli.md#inspect-a-bolt-server) with Docker. Includes container counts by state, unique local images and Linux system measurements. |
| `GET /images/json` | [List materialized local images](docker-cli.md#list-and-tag-local-images-through-the-docker-cli) by ID with matching tags and container counts. Supports `reference` and `dangling` filters. |
| `POST /images/{name}/tag?repo=app&tag=dev` | [Tag a local image](docker-cli.md#tag-a-local-image) by name or unique ID. The destination tag defaults to `latest`. Conflicting destinations return 409. |
| `POST /images/create?fromImage=app&tag=v1` | [Pull an image](registry.md#interrupted-pulls). A successful pull returns HTTP 200 with a chunked summary after publication. Failures return an HTTP error with a JSON `message`. `X-Registry-Auth` carries credentials. With `fromSrc=-`, `repo` and `tag`, the body is a root filesystem to import. |
| `POST /images/{name}/push?tag=v1` | [Push an image](registry.md#push-an-image) and stream the progress. |
| `POST /auth` | Check registry credentials without saving them. |
| `GET /images/search?term=nginx` | [Search Docker Hub](registry.md#search-docker-hub). |
| `GET /distribution/{name}/json` | Digest and platforms of an image in its registry. |
| `POST /images/load` | [Load every image](registry.md#save-and-load-images) of a Docker or OCI archive. The body can have any size. |
| `GET /images/{name}/get`, `GET /images/get?names=a&names=b` | Save images as one archive. |
| `DELETE /images/{name}?force=1` | [Remove a name or image](registry.md#remove-images-and-free-disk-space). Returns 409 while a container uses it. `force` covers stopped containers only. |
| `POST /images/prune` | Free files that no name needs. The `dangling=false` filter also removes unused images, which `label`, `label!` and `until` can narrow. |
| `GET /images/{name}/history` | Steps of an image with the disk space of each layer. |
| `GET /system/df` | Disk space of images and volumes. Repeat `type` to select `image`, `container`, `volume` or `build-cache`. Container sizes are missing. |
| `GET /images/{name}/json` | Look up a local name or [unique image ID](docker-cli.md#tag-a-local-image). Returns the resolved ID, root filesystem layer digests and saved execution defaults in `Config`. Dev.27 also returns [extracted size in bytes](docker-cli.md#list-and-tag-local-images-through-the-docker-cli) when available. |
| `POST /containers/prune` | [Remove completed records](#remove-completed-containers) with optional label and age filters. |
| `GET /containers/json` | Running jobs, newest first. Set `all=1` for all records and `limit=N` for the newest N. |
| `GET /containers/{id}/json` | Effective entrypoint, command, environment, labels, working directory, image ID, limits, state, timestamps, running PID, exit code and log truncation flag. |
| `GET /containers/{id}/logs?stdout=1&stderr=1` | Snapshot of the retained output. Select at least one stream. Use `tail=N` for the last N lines of selected output, or `tail=all` for all retained bytes. Use [`since` and `until`](docker-cli.md#container-log-timestamps) in Unix seconds to select reads before applying `tail`. Set `follow=1` to continue until exit or the requested deadline. |
| `HEAD`, `GET` or `PUT /containers/{id}/archive?path=/srv` | [Describe, read or write files](docker-cli.md#copy-files-and-compare-a-container) as a tar stream. `PUT` accepts plain or gzip-compressed archives of any size, `noOverwriteDirNonDir` and `copyUIDGID`. |
| `GET /containers/{id}/changes` | Files that differ from the image. `Kind` is 0 for changed, 1 for added and 2 for deleted. |
| `GET /containers/{id}/export` | The container’s filesystem as a tar stream. |
| `POST /containers/{id}/attach?stream=1&stdout=1&stderr=1` | Subscribe before start or while running. Select at least one of `stdin`, `stdout` and `stderr`. Use `stdin=1` only if created with `OpenStdin`. |
| `POST /containers/{id}/resize?h=42&w=113` | Resize the main terminal and update `HostConfig.ConsoleSize` in inspect. Returns 200 on success, 400 without a TTY or 409 if the terminal job is inactive. |

All container operations accept the full ID or the exact current name, including generated names. Container lifecycle requests (including start, stop and removal), inspect, logs, attach, resize and exec creation also accept a unique ID prefix of at least 12 characters. Ambiguous prefixes return 404 without changing any container. Disk size reporting is unsupported. Request [log timestamps](docker-cli.md#container-log-timestamps) with `timestamps=1` or Docker `logs --timestamps`. Use [events](#watch-lifecycle-events) for lifecycle timestamps.

When the host provides `/dev/tty`, terminal programs inside API jobs can open it directly. A process without a controlling terminal cannot use it to reach the daemon’s terminal.

For both container and exec terminals, specify `ConsoleSize` as `[rows, columns]`. Use whole numbers from 1 to 65,535 for each dimension. Omit the initial size or use `[0, 0]` for the 24 × 80 default. A resize request always needs positive `h` and `w` values.

A live log request returns HTTP 200 with chunked transfer encoding. Decode HTTP chunks before reading the output. `tail` applies once, at subscription time. Use `tail=0&follow=1` to skip the snapshot. A job that has not started or has already exited returns the snapshot immediately. Bolt drains the final output before sending the last HTTP chunk. The truncation header describes history at subscription time.

Attach requires `stream=1`, `Connection: Upgrade` and `Upgrade: tcp`. After HTTP 101, write raw input bytes and read new output directly until EOF. Attach does not replay old logs or support custom detach keys. Register the attachment and a `next-exit` or `removed` wait on separate sockets before starting a short job to avoid races. The subscriptions stay with the original job through rename and removal.

With `OpenStdin`, one client at a time can write to the main process. Closing the write half releases that slot while you continue to read output. On a pipe, `StdinOnce` closes the job’s stdin when the first input client disconnects or finishes writing. Otherwise the pipe stays open for another writer. A PTY stays open across disconnects, even with `StdinOnce`. Send Ctrl-P Ctrl-Q to detach the main terminal. This sequence applies only to container attach. An exec client should exit its command normally.

A container waits for its attached clients, as in Docker. If a client stops reading, for example in `docker run IMAGE COMMAND | less`, the container pauses at its next write once the pipe is full and continues when the client does. No output is lost, and other containers are not affected. A client that disconnects releases the container.

Log readers never hold up a container, because followers [read from the disk](docker-cli.md#retention-and-delivery). An idle stream with no pending output has no deadline.

The daemon collects output even without a log reader and [stores it on disk](docker-cli.md#retention-and-delivery).

With a TTY, select `stdout=1` for logs and attach. Both stdout and stderr arrive as a single stream of raw terminal bytes. The content type is `application/vnd.docker.raw-stream`.

Without a TTY, the content type is `application/vnd.docker.multiplexed-stream`. Each frame has a one-byte stream ID (1 for stdout and 2 for stderr), three zero bytes and a four-byte big-endian length followed by the payload. Ordering within each stream is preserved. Interleaving reflects the order in which the daemon read the two pipes.

Removing the record deletes its logs. Anyone with socket access can read job arguments, image and request environment values, and output. Keep credentials out of all three. Launch the daemon with standard input redirected from `/dev/null` as shown above.

## Scheduling and cleanup

- Use a separate Unix connection per concurrent caller. Each connection supports HTTP/1.1 keep-alive and receives responses in request order. A pending wait delays subsequent requests on that connection. Other connections can start, wait on, stop or remove jobs while it waits.
- The single-threaded launcher accepts up to 128 active connections and stores up to 64 container records. Each request has a 16 KiB header limit, a 64 KiB body limit and a 15-second read deadline. Responses have a 15-second write deadline. Up to 96 connections can wait for running jobs, deferred images, live logs, event subscriptions or attached streams. At capacity, further pending waits and streams receive HTTP 503. Stop, kill and restart requests can use additional slots until 112 requests are pending. A job wait has no deadline. Disconnecting a wait client leaves the main job or shared pull active.
- The server reaps finished children even when no client calls wait. Linux process descriptors notify the event loop of exits. If the kernel denies a process descriptor, the server polls that child with nonblocking waitpid. The last exit code remains available until the next launch or removal. A successful wait returns HTTP 200 even for a failed job, so check `StatusCode`.
- Use [start or restart](#restart-a-container) to run a retained container again. Remove finished records you no longer need to release their writable layers and logs.
- Container deletion returns 409 while a job runs unless the caller supplies `?force=1`. The optional `v` boolean from `docker rm -v` leaves named volumes intact. Existing waiters still receive the final status after forced removal. If the kernel holds a killed process, for example because of a dead network mount, the request waits until the process has ended. Other requests are served meanwhile. Future calls for a removed ID return 404.
- Container creation, volume creation, exec creation and exec start accept request bodies. Use `POST /containers/{id}/wait?condition=not-running` for a wait that allows connection reuse. A pending wait with no query sends headers immediately. Its JSON body uses chunked encoding on persistent connections and ends at EOF when the caller requests close. The same handshake lets a client register `?condition=next-exit` or `?condition=removed` before starting a job. The former completes on exit, the latter when the record is removed. A failed start releases next-exit waiters with status 125. Deleting a job before start also reports 125.
- Create and image inspection wait for a deferred image in a separate process. The daemon runs up to four concurrent pulls and shares a single pull across requests for the same tag. A fifth distinct cold tag receives HTTP 503. Each pull has a five-minute deadline, including time spent waiting on a store lock. Failure or timeout returns HTTP 500. Callers can retry. Other connections can continue to inspect cached images and control jobs while a pull runs. Materialize images before a latency-sensitive batch. See [the concurrent benchmark](benchmarking.md) for a same-host comparison.
- SIGINT and SIGTERM shut down the server, terminate jobs and pull process groups, reap the direct children and remove the staging directories and socket it created. A helper process unmounts the writable layers afterwards, which can wait for a busy disk. Containers [stay for the next server](#containers-after-a-server-restart). Abrupt termination can leave a socket path. Verify that no live daemon owns the socket before removing it.

### Offline network cleanup

On some kernels, every fresh network namespace contains several dormant tunnel devices. Linux may stall new jobs while it removes those devices. For bursts of `--network none` jobs, Bolt can briefly hold a file descriptor for each of two out of three networks. Linux reclaims the others normally. The daemon never enters these networks, shares them between jobs or reuses a namespace. Only network handles are retained by this policy. The separate [standby mechanism](#standby-workers-for-sustained-offline-jobs) can hold unused workers and their mount trees.

- On the first offline launch, the daemon checks the job’s network interfaces. If it sees no fallback tunnels it skips retention. Publishing ports, using the standalone CLI and running services through Bolt Compose follow their existing cleanup paths.
- The cap is 128 handles, one eighth of the soft file limit, one sixteenth of each applicable user and network namespace limit, or one per 12 MiB of available memory, whichever is smallest. The memory estimate at detection includes visible cgroup v2 limits. Below 128 MiB of headroom the daemon skips retention. This estimate does not reserve memory. On the tested ARM64 LinuxKit guest, 128 additional isolated networks used about 80 MiB of kernel slab memory. Other kernels may differ.
- The event loop starts releasing handles after 32 ms without a new offline launch, when the cap is reached or after 200 ms from the first retained handle. With standby enabled, repeated slow launches can start this gradual drain earlier. It releases up to eight every 5 ms while quiet, or one per tick during active launches. The deadlines schedule the start of cleanup. Event-loop stalls and kernel reclamation can extend it.
- While draining, Bolt retains no new network handles. Retention resumes only after draining and a 100 ms gap in offline launches. On resource errors the daemon can discard its retained handles immediately. Closing the daemon also releases them.
- Waiting for a job still returns its real exit status after it exits. Removing the record does not wait for the kernel to reclaim every namespace resource. For capacity planning, measure both short bursts and continuous traffic.

### Standby workers for sustained offline jobs

Since dev.26, `bolt serve` can prepare single-use workers when offline launches repeatedly spend time setting up namespaces. Bolt checks [available resources](operations.md#budget-for-standby-workers) before preparing workers. The policy depends on the interfaces detected in a fresh offline network namespace.

| Interfaces | When preparation can start | Maximum unused workers |
| --- | --- | ---: |
| Loopback only | At least eight starts, or four if a started offline container was removed during the burst. The latest start was less than 350 ms ago. Two of the last eight eligible foreground launches took at least 100 microseconds each. | 12 |
| Fallback tunnels | At least eight starts, the latest less than 32 ms ago. Network cleanup has started. Two of the last eight eligible foreground launches taking at least 350 microseconds each can start cleanup early. | 12 |

Loopback-only jobs have no admission pacing or deferred network cleanup. A failed probe cannot enable that policy. The published dev.22 binary waits for at least 64 starts and uses thresholds of 250 and 760 microseconds, with up to four and 32 workers respectively.

The daemon prepares workers for one resolved image, read-only setting and scratch size at a time. A job must use namespace root and `NetworkMode: "none"` with no mounts, per-job resource limits, init process, open stdin or terminal. After a writable job starts, Bolt can still prepare replacements using just the image and filesystem settings. These workers never inherit that job’s saved files. Restarts that restore a layer and other ineligible jobs use the ordinary launcher.

Each worker creates its own namespaces and root filesystem before accepting a command. It runs at most one job as PID 1. Bolt supplies that job’s arguments, environment, working directory, hostname and output pipes at dispatch. If no worker is ready or the encoded command exceeds the internal 32 KiB limit, Bolt can launch the job directly. The API body limit remains 64 KiB. Once Bolt hands off the pipes, it never retries the command. Check the exit status and logs for setup failures.

Bolt processes ready clients before preparing at most one replacement worker per event loop iteration. A matching start can schedule up to two workers within the reserve limits. If preparation fails, Bolt pauses refills and leaves the dispatched job running.

When the reserve expires, Bolt signals unused workers and the cleanup helper, closes their control sockets and checks for their exit on later iterations. The daemon serves ordinary launches while it waits to start a new reserve. Workers already assigned to jobs keep running.

While a fallback tunnel reserve is active, matching start requests can queue in arrival order. The daemon targets one admission per millisecond (every 760 microseconds in dev.22) and allows up to two close together after a gap. A queued start stays tied to the original container ID through a rename. If another client removes the container before dispatch, the queued start returns HTTP 404. Pacing can add queue time and reduce peak throughput. Use [`--no-standby`](operations.md#budget-for-standby-workers) to disable preparation and pacing. The separate [offline network cleanup](#offline-network-cleanup) policy still applies.

## Create options

Bolt implements a subset of the [Docker Engine API v1.44](https://docs.docker.com/reference/api/engine/version/v1.44/). Send a JSON body with Content-Length. Supply a local `Image` tag and a `HostConfig` with a network mode. You may also set `Hostname` and `Domainname` at the top level. The [domain name](networking.md#choose-addresses-names-and-dns-servers) accepts up to 64 ASCII letters, digits, dots, underscores or hyphens. At create time Bolt resolves the tag once and stores the resulting image ID and execution settings with the job. Changing the tag before start leaves existing jobs unchanged.

| Request field | How Bolt selects the value |
| --- | --- |
| `Cmd` | An array of strings replaces the image arguments. Omit it or use `null` or `[]` to inherit the image command when the entrypoint allows it. |
| `Entrypoint` | Omit it or use `null` to inherit the image entrypoint. A nonempty array of strings replaces the entrypoint and discards the default command. Supply the new arguments in `Cmd`. |
| `Env` | An array of `NAME=VALUE` strings. Request values override matching image variables. |
| `Labels` | A [map of string labels](#find-containers-by-label). Omit it or send `null` or `{}` for none. Up to 64 unique keys and 8 KiB of compact JSON. Each key must be 1–256 UTF-8 bytes without control characters or `=`. Empty values are allowed. NUL bytes and duplicate label keys or `Labels` fields return 400. |
| `AttachStdin`, `AttachStdout`, `AttachStderr` | Optional booleans recorded in inspect. The attach request selects the actual streams. Setting `AttachStdin` to true requires `OpenStdin`. |
| `OpenStdin` | Set to true to allow input over an upgraded attach connection. Defaults to false. |
| `StdinOnce` | Set to true to close piped stdin when the first input writer finishes. Requires `OpenStdin`. Defaults to false. |
| `Tty` | Set to true for a private terminal. Bolt supplies `TERM=xterm` if the image and request leave it unset. Defaults to false. |
| `ExposedPorts` | A map from `PORT/tcp` or `PORT/udp` to `{}`. This alone does not publish a port. |
| `StopSignal` | Default stop signal as a string, for example `"HUP"` or `"1"`. Defaults to `SIGTERM`. |
| `StopTimeout` | Default grace period in whole seconds from 0 to 600. Defaults to ten seconds. |
| `User` | A string overrides the image user. Use [a name or number](registry.md#run-as-a-non-root-user) such as `"postgres"` or `"1001:1002"`. Exec uses the container identity unless its own `User` selects another. |
| `NetworkingConfig` | For one [named network](networking.md#share-an-internal-bridge-with-docker), set `EndpointsConfig` with a key matching `NetworkMode`. For example, `{"EndpointsConfig":{"lab":{"Aliases":["server"]}}}` adds a DNS alias on `lab`. An endpoint also accepts `IPAMConfig.IPv4Address`, `MacAddress`, `Links` and `GwPriority`. |
| `MacAddress` | Hardware address on the main network, for older clients. |
| `WorkingDir` | An absolute path overrides the image directory. The fallback is `/`. |

Docker sends `Entrypoint: [""]` for `--entrypoint ""`. This clears both defaults and requires a command. The API also accepts `Entrypoint: []` to clear just the entrypoint and keep the image command if one is available. Bolt passes the combined argument list directly to the executable. It returns HTTP 400 if the result has no executable or if the effective user is unsupported. The API never supplies an implicit shell.

Container inspect shows the effective `Config.Entrypoint` and `Config.Cmd` separately. `Path` is the executable and `Args` contains the remaining arguments.

### Docker clients and their version check

`GET /version` reports `Version` 25.0.0, the Docker Engine release that brought API 1.44, because clients such as Testcontainers for Java refuse servers older than a Docker release they know. Bolt's own version is in `BoltVersion` and in `Components`. `docker info` still shows Bolt's version as the server version.

### Unset fields

Bolt dev.28 and later accept the extra `"containerConfig": null` sent by docker-java on network connect requests. Non-null values are rejected. Use `EndpointConfig` to configure a network attachment.

Every create field of the Docker API may be `null` or hold Docker’s empty value: `false`, `0`, `""`, `[]` or `{}`. Bolt treats these like a missing field. The same applies to a restart policy of `no`, a `json-file` log configuration without options, `PidsLimit` and `MemorySwappiness` of `-1`, `IpcMode` `private` and `Isolation` `default`. `Cmd` and `Entrypoint` are the exception, because an empty array there [clears a default](#create-options). An empty `MaskedPaths` or `ReadonlyPaths` array asks Docker to drop a protection, so Bolt rejects it.

Bolt rejects unsupported values and unknown field names, which catches spelling mistakes that Docker ignores. `ContainerIDFile` is accepted because the Docker CLI writes that file itself.

The create query takes `name` and `platform`. Images are stored for the host’s architecture, so any other platform returns an error. Parameters that repeat a field of the body are ignored, as some Node.js clients send them. Other requests accept a JSON body only if it repeats their query.

| HostConfig field | Accepted value |
| --- | --- |
| NetworkMode | `"none"`, `"host"`, `"container:NAME"`, `"bolt-loopback"`, or the name or ID of an existing network. Omitted, `"default"` and `"bridge"` select the [default bridge](networking.md#use-the-default-bridge-with-docker), which has outbound access. |
| PortBindings, PublishAllPorts | [Host ports](#publish-a-port) for `bolt-loopback`, default bridge or named network jobs. |
| Dns, DnsSearch, DnsOptions | [DNS settings](networking.md#choose-addresses-names-and-dns-servers) for a container on a network. |
| Links | `NAME:ALIAS` strings for the main network. |
| ConsoleSize | Initial terminal size in rows and columns, for example `[30, 100]`. Without `Tty` it has no effect. |
| ReadonlyRootfs | Boolean, false by default. |
| Init | Boolean, false by default. Runs a small [init process](services.md#run-an-init-process) above the command, like `docker run --init`. |
| Binds, Mounts | Optional arrays of [mount specifications](#mount-options). Use strings for `Binds` and objects for `Mounts`. |
| VolumeDriver | Omit, leave empty or use `local`. |
| AutoRemove | Boolean, false by default. Removes the record and frees the name after exit or a failed start. Existing subscriptions keep the final output and status. |
| Memory, MemoryReservation | Integer bytes. The kernel rounds down to whole pages. |
| MemorySwap | Integer bytes for memory and swap together, or `-1` for no swap limit. A positive total requires `Memory` and must be at least that large. |
| NanoCpus | Billionths of a CPU in increments of 10,000, from 10,000,000. For example 375,000,000 grants 0.375 CPU. Excludes `CpuQuota` and `CpuPeriod`. |
| CpuQuota, CpuPeriod | Integer microseconds. The default period is 100,000. After dev.32, `CpuQuota: -1` also clears the CPU cap. |
| CpuShares | Integer from 2 to 262,144. |
| CpusetCpus, CpusetMems | Lists such as `"0-2,4"`. |
| PidsLimit | Integer from 1 to 2,147,483,647 tasks. |
| Ulimits | Array of `{"Name":"nofile","Soft":1024,"Hard":2048}`. |
| ShmSize | Integer bytes for a separate `/dev/shm`. |

On creation, a missing field, `null` or `0` selects the default. On update those values leave existing limits unchanged. `PidsLimit` also accepts `-1` to remove the task limit. Before resolving an image, the server rejects unsupported fields and invalid limits. CPU time, memory and task limits work [without setup in a systemd user session](limits.md#set-up-a-host). A parent-side launch failure, including unavailable controllers, returns HTTP 500. Failures during child setup appear as exit status 125. The server never retries without the requested limits. Inspect returns all limits, and `State.OOMKilled` after the kernel stopped a job for lack of memory.

In builds after dev.32, inspect keeps an explicit CPU quota in `CpuQuota` and reports its effective `CpuPeriod` even if the client omitted the period. Clearing the quota with `-1` leaves any configured period in place and reports `CpuQuota: 0`. Requests using `NanoCpus` alone still report the limit in billionths of a CPU.

## MCP Code Mode

To manage these records from an AI client, connect [MCP Code Mode](mcp.md#connect-the-linux-api-and-compose) to this exact socket. Use `bolt.api.list()` inside a program. Native services have separate IDs.
