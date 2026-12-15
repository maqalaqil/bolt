# Run a Compose project

Bolt supports two workflows in one Compose file format. **Batch mode** runs finite commands one at a time. **Service mode** runs independent commands concurrently under a local supervisor. Both require trusted images, commands and callers on Linux. Review build contexts, published ports and writable mounts before starting a project.

When moving a Docker Compose project, start with `bolt compose config`. Check how each service uses [image defaults](#image-defaults-and-overrides). Declare a [project bridge](networking.md) for service-name addresses. Bolt requires an explicit network policy and lacks restart policies and health checks. Recreate a running project with `down` followed by `up`.

## Try an offline batch

From the repository root, import a native Alpine minirootfs and run the [two-job example](../examples/compose.yaml). Substitute your archive path.

```sh
bolt import alpine:demo /absolute/path/to/alpine-minirootfs.tar.gz
bolt compose -f examples/compose.yaml config --services
bolt compose -f examples/compose.yaml up
```

The first job prints `prepared` and writes a temporary file. The second prints `verified` after checking that its fresh, read-only filesystem contains no trace of that write. Neither job has a network connection.

## Run a web service and worker

The [counter project](../examples/stack/) builds one Python image. The web service inherits the image command. The other two services pass `init` or `worker` to the same entrypoint. The `init` job creates a SQLite database on a named volume. After a successful initialization, the worker increments the counter and the web service returns its value over HTTP.

Install [BuildKit and crane](build.md) first. The builder needs access to the pinned base image on the first build. Run these commands on the Linux host from the repository root.

```sh
(
  set -eu
  cd examples/stack
  bolt compose config --services
  bolt compose up --build -d
  trap 'bolt compose down' EXIT
  bolt compose ps
  curl --retry 5 --retry-all-errors --retry-delay 1 -fsS http://127.0.0.1:18080/
  sleep 2
  curl -fsS http://127.0.0.1:18080/
  bolt compose exec -T -w /data worker /bin/ls -l counter.db
  bolt compose logs web
)
```

The second response should show a larger `ticks` value. The exec command lists the database file inside the running worker. The subshell stops the project on exit. Running `bolt compose up -d` again in that directory reuses the database. To check startup, persistence across restarts and port cleanup automatically, run `python3 examples/stack/check.py` from the repository root with port 18080 free. The check uses a temporary store.

## Choose a command

Use `bolt compose -f FILE COMMAND` or `--file FILE`. Without a path Bolt looks in the working directory for `compose.yaml`, `compose.yml`, `docker-compose.yaml` and `docker-compose.yml`, in that order. Use the same file and `BOLT_HOME` for subsequent control commands.

| Command | Behavior |
| --- | --- |
| `config` | Validate the document offline and print normalized YAML, including environment values. Host permissions, images and available ports are checked later. |
| `config --services` | Print the dependency order with lexical tie-breaking. Concurrent jobs may finish in a different order. |
| `build` | Build each declared local context and import its image under the specified tag. |
| `pull` | Resolve each unique tag, fetching full images for [deferred aliases](registry.md). Existing local tags stay unchanged. |
| `up` | Build missing declared images, resolve all tags and check the resulting commands before launching any service in the foreground. Add `--build` to rebuild declared images first. |
| `up -d` | Start a supervised project in the background. `--detach` is equivalent. The command prints the project key after startup. |
| `up --exit-code-from SERVICE` | Run in the foreground and stop the stack when that service exits. A failing sibling can also end the run. Use this for integration tests. |
| `ps` | List launched services and their status while the supervisor is active. |
| `logs [SERVICE]` | Read the in-memory output tail of one or all detached services. Foreground output goes directly to the terminal. |
| `exec [-T] [-i] [-e NAME=VALUE] [-w PATH] SERVICE PROGRAM [args...]` | Run a command inside one running service. Use `-i` for piped input. Bolt always runs without a TTY and accepts `-T` for compatibility. |
| `down` | Stop the supervised project and release its ports and volume locks. Images and named volumes remain. |

The [exec options](services.md#run-a-command-inside-a-service) work with both detached and foreground service projects. Exec uses the active supervisor’s configuration. Editing the YAML does not change running jobs. A pending service, a completed initializer or an offline sequential batch cannot accept exec commands.

### Dependency and exit behavior

A plain foreground `up` keeps the original sequential behavior for offline jobs. Each command must succeed before the next one starts. The first nonzero exit ends the batch. Configuration and launch errors return 125. There is no supervisor or control socket in this mode.

Bolt selects service mode for `-d`, `--exit-code-from`, any `service_started` dependency or any service using loopback, bridge or slirp networking. A short `depends_on: [web]` then orders startup only. Choose an explicit condition when success matters.

```yaml
depends_on:
  init:
    condition: service_completed_successfully
  web:
    condition: service_started
```

The dependent waits for `init` to exit successfully and for `web` to start. **Startup does not establish application readiness.** Have the client retry its first request. Bolt rejects dependency cycles, unknown dependencies and `service_healthy`.

A failing service stops the supervised project. A successful one-shot job can exit while other services keep running. When all jobs finish, the supervisor exits and its logs disappear. Use foreground mode for a batch expected to finish quickly. Detached startup has a 120-second budget once supervision begins, including time spent waiting for required successful exits. Builds and image resolution happen first. See [service controls and shutdown](services.md) for log retention and stop behavior.

## Image defaults and overrides

For a built or pulled image with `ENTRYPOINT ["python3", "-u", "/counter.py"]` and `CMD ["web"]`, these services run different commands from the same image.

```yaml
services:
  web:
    image: counter
  worker:
    image: counter
    command: [worker]
  version:
    image: counter
    entrypoint: []
    command: [python3, --version]
```

- `web` runs `python3 -u /counter.py web`. An omitted field and an explicit `null` both inherit the image default.
- `worker` runs `python3 -u /counter.py worker`. A command array replaces `CMD`. An empty array removes the default arguments and runs the entrypoint alone.
- `version` runs `python3 --version`. Setting `entrypoint` to any array discards the image's `CMD`. An empty array also removes the entrypoint, so supply an executable in `command`.

Both fields require arrays of strings when set. Quote numbers and booleans. Invoke a shell explicitly for shell syntax, for example `entrypoint: [/bin/sh, -c]` with `command: ['echo "$$HOME"']`. Service `environment` values override matching image variables. An explicit `working_dir` replaces the image working directory.

A root filesystem loaded with `bolt import` has no image command. Supply an executable in `command` or `entrypoint` for these tags. Bolt never supplies an implicit shell for Compose jobs.

Offline `config` cannot check image metadata. After applying defaults, `up` checks that every service specifies a program and that each image supports Bolt's single user mapping. An empty command line or an unsupported image `USER` stops the project before any service starts. The runtime checks whether a program exists and can execute when it launches that service.

## Supported Compose fields

A document can contain `services`, optional `volumes` and one optional project network under `networks`, up to 256 services and 1 MiB of YAML. Unsupported fields fail validation.

- Each service needs a local `image` tag. See [image defaults and overrides](#image-defaults-and-overrides) for `command` and `entrypoint`. A `build` string specifies a local context relative to the Compose directory or an absolute path. Only one service may define the build for a shared tag.
- `environment` accepts a string map or an array of explicit `NAME=VALUE` strings. Quote numbers and booleans. Use `$$` for a literal dollar sign, such as `$$RESULT` for the job's shell. Bolt does not expand host variables.
- `working_dir` must be an absolute directory available inside the job after mounting. `hostname` and `read_only` match `bolt run`. Set `cpus`, `pids_limit` and `mem_limit` such as `64m` or `1g` with [delegated cgroup v2 controllers](limits.md).
- Service `volumes` use short syntax, such as `["./src:/workspace:ro", "data:/data"]`. Bind sources may be absolute or start with `./`. A single `.` selects the project directory. See [mount restrictions](mounts.md).
- Declare named volumes at the top level. With `volumes: {data: {}}`, the stored name is `compose-<hash>_data`. The hash is the first 20 hexadecimal digits of SHA-256 over the absolute Compose file path with its parent directory resolved. Moving or renaming the file changes the project key. Use `volumes: {data: {name: shared-data}}` to deliberately share a stable volume across projects or CLI jobs.

### Networking

Services are offline by default. For separate addresses and service-name DNS, use the [bridge example](../examples/bridge.yaml) and [networking guide](networking.md). Set `internal: true` for a private project or `internal: false` to grant all bridge members outbound IPv4 through slirp4netns. Bolt accepts one bridge per project. Use `network_mode: none` to isolate individual services.

**Shared loopback** remains available for existing stacks. A port without a network selection, `network_mode: loopback` or `network_mode: service:web` enables one shared loopback interface. Joining a peer adds a startup dependency. Publish ports on the owner. Connect to `127.0.0.1` and give each server a distinct internal port. Nested peer references and sharing an isolated or bridged owner are rejected.

Choose one mode for connected services. All [published TCP ports](services.md#publish-a-local-tcp-port) must use distinct host ports on IPv4 localhost.

## Troubleshooting

- **The counter does not answer.** Run `bolt compose ps` and `bolt compose logs web` from the project directory. Check the host port and retry the HTTP request after Python starts listening. If the project exited, run `bolt compose up` in the foreground to see failures.
- **The project is already running.** Inspect it with `ps` and use `down` before starting a replacement. Changes to a file or image do not restart live jobs.
- **Data appears missing.** Check `bolt volume ls`, the store path and the Compose filename. Reuse the original project path or set the declared volume's `name` to the existing store name.
