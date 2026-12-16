# Run a Compose project

Use `bolt compose up -d` for long-running applications. Check the project with `bolt compose ps` and stop it with `bolt compose down`. **Batch mode** runs finite commands one at a time. **Service mode** runs independent commands concurrently under a local supervisor. Both require trusted images, commands and callers on Linux. Review build contexts, published ports and writable mounts before starting a project.

When moving a Docker Compose project, start with `bolt compose config`. Check how each service uses [image defaults](#image-defaults-and-overrides). Declare a [project bridge](networking.md) for service-name addresses. Review each service’s network policy, readiness checks and retry budget. Recreate a running project with `down` followed by `up`.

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
  bolt compose up --build --wait --wait-timeout 30
  trap 'bolt compose down' EXIT
  bolt compose ps
  curl -fsS http://127.0.0.1:18080/
  sleep 2
  curl -fsS http://127.0.0.1:18080/
  bolt compose exec -T -w /data worker /bin/ls -l counter.db
  bolt compose logs --tail 20 web
)
```

The second response should show a larger `ticks` value. The exec command lists the database file inside the running worker. The subshell stops the project on exit. Running `bolt compose up -d` again in that directory reuses the database. To check startup, persistence across restarts and port cleanup automatically, run `python3 examples/stack/check.py` from the repository root with port 18080 free. The check uses a temporary store.

## Choose a command

Use `bolt compose -f FILE COMMAND` or `--file FILE`. Without a path Bolt looks in the working directory for `compose.yaml`, `compose.yml`, `docker-compose.yaml` and `docker-compose.yml`, in that order. Use the same file and `BOLT_HOME` for subsequent control commands.

| Command | Behavior |
| --- | --- |
| `config` | Validate the document offline and print normalized YAML, including inline environment values and `env_file` paths. Values from those files stay out of the output. Host permissions, images and available ports are checked later. |
| `config --services` | Print the dependency order with lexical tie-breaking. Concurrent jobs may finish in a different order. |
| `config --images` | Print one local image tag per service in the same order as `--services`. Shared tags appear once for each service using them. |
| `config --volumes` | Print the declared volume keys in alphabetical order, including unused declarations. An explicit `name` or a generated project prefix does not change the output. |
| `config --quiet` or `config -q` | Validate without printing the project. Success returns 0. Errors go to stderr and return 125. |
| `build` | Build each declared local context and import its image under the specified tag. |
| `pull` | Resolve each unique tag, fetching full images for [deferred aliases](registry.md). Existing local tags stay unchanged. |
| `up` | Build missing declared images, resolve all tags and check the resulting commands before launching any service in the foreground. Add `--build` to rebuild declared images first. |
| `up -d` | Start a supervised project in the background. `--detach` is equivalent. The command prints the project key after startup. |
| `up --wait` | Detach after checks pass. `--wait-timeout SECONDS` implies `--wait` and accepts 1–3600 whole seconds. The default is 120. Both conflict with `--exit-code-from`. |
| `up --exit-code-from SERVICE` | Run in the foreground and stop the stack when that service exits. A failing sibling can also end the run. Use this for integration tests. |
| `ps` | List pending, running, restarting and exited services with health and retry counts while the supervisor is active. |
| `port SERVICE CONTAINER_PORT[/tcp]` | Read the active supervisor’s published loopback addresses for a service port, one per line. |
| `logs [--tail N] [SERVICE]` | Read captured output for one or all detached services. Foreground output goes directly to the terminal. |
| `exec [-T or -t] [-i] [-e NAME=VALUE] [-w PATH] SERVICE PROGRAM [args...]` | Run a command inside one running service. Use `-it` for an interactive terminal or `-i` for piped input. `-T` explicitly selects the default pipe mode. |
| `down [-t SECONDS]` | Send SIGTERM to all running services and allow one second by default before SIGKILL. Use `-t` or `--timeout` with 0–600 whole seconds for the [shared shutdown deadline](services.md#graceful-shutdown). Zero forces immediate cleanup. Images and named volumes remain. |

`bolt compose logs --tail 20` prints up to 20 retained lines **per service**, grouped under service names. Add a service name to read just its output without a heading. The [log retention and line limits](services.md#supervision-and-cleanup) match `bolt logs`. Zero still checks the target and prints nothing, including headings.

Choose at most one `config` flag. Every mode validates the entire project, including referenced environment files, before producing output. Use `bolt compose config -q` in CI to avoid printing inline environment values. Validation runs without fetching or building images or creating volumes.

The [exec options](services.md#run-a-command-inside-a-service) work with both detached and foreground service projects. Exec uses the active supervisor’s configuration. Editing the YAML does not change running jobs. A pending service, a completed initializer or an offline sequential batch cannot accept exec commands.

### Dependency and exit behavior

A plain foreground `up` keeps the original sequential behavior for offline jobs. Each command must succeed before the next one starts. The first nonzero exit ends the batch. Configuration and launch errors return 125. There is no supervisor or control socket in this mode.

Bolt selects service mode for `-d`, `--wait`, `--exit-code-from`, an explicit `service_started` dependency, an enabled health check or restart policy, or loopback, bridge or slirp networking. A short `depends_on: [web]` then orders startup only. Choose an explicit condition when success matters.

```yaml
depends_on:
  init:
    condition: service_completed_successfully
  web:
    condition: service_healthy
```

The dependent waits for `init` to exit successfully and for `web` to pass its check. Use `service_started` when executing the program is sufficient. A dependency gates the first launch only. A later failure or restart does not restart its dependents. Bolt rejects cycles, unknown names, `service_healthy` without an enabled check and completion dependencies on services that restart even after success.

### Health checks and retries

Here is the web service policy from the [counter example](../examples/stack/compose.yaml).

```yaml
restart: "on-failure:3"
healthcheck:
  test: ["CMD", "python3", "/counter.py", "check-web"]
  interval: 2s
  timeout: 2s
  start_period: 5s
  start_interval: 250ms
  retries: 3
```

A `CMD` list executes a program directly. A string or `["CMD-SHELL", "command"]` uses `/bin/sh -c`. Escape literal dollar signs with `$$`. To disable a check, use `disable: true` or `test: ["NONE"]` alone. See [health checks and restarts](services.md#health-checks-and-restarts) for defaults, task limits and delay rules.

`up -d` waits for each service to start, including prerequisites for pending dependents. `up --wait` also requires all checked services to be healthy, all other long-running services to be running and all `service_completed_successfully` prerequisites to have exited successfully. An unhealthy required service, an unexpected final exit or a deadline failure tears down startup. The startup budget begins after builds and image resolution. Network setup and cleanup can delay the final response.

Once running, an unhealthy service can recover on the next successful check. Only a process exit triggers `restart`. Choose `"no"` (default), `on-failure`, `"on-failure:N"` for a positive retry limit, `always` or `unless-stopped`. A retry replaces just that service. `--exit-code-from` observes the selected service’s first exit even if it has a retry policy.

A nonzero exit with no retries left stops the project. A successful one-shot job can exit while other services keep running. When all jobs finish, the supervisor exits and its logs disappear. Use foreground mode for a batch expected to finish quickly. See [service controls and shutdown](services.md) for log retention and stop behavior.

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

Offline `config` cannot check image metadata. After applying defaults, `up` checks that every service specifies a program and that the requested user is supported. An empty command line or an unsupported effective user stops the project before any service starts. The runtime checks whether a program exists and can execute when it launches that service.

## Supported Compose fields

A document can contain `services`, optional `volumes` and one optional project network under `networks`, up to 256 services and 1 MiB of YAML. Unsupported fields fail validation.

- Each service needs a local `image` tag. See [image defaults and overrides](#image-defaults-and-overrides) for `command` and `entrypoint`. A `build` string specifies a local context relative to the Compose directory or an absolute path. Only one service may define the build for a shared tag.
- `environment` accepts a string map or an array of explicit `NAME=VALUE` strings. Quote numbers and booleans. Use `$$` for a literal dollar sign, such as `$$RESULT` for the job's shell. Bolt does not expand host variables.
- `env_file` accepts a project-relative path or an ordered list of [environment files](#environment-files).
- `cap_add`, `cap_drop`, `privileged` and `security_opt: [no-new-privileges]` [change capabilities](registry.md#change-capabilities) of one service. `security_opt: [seccomp:FILE]` selects a [system call filter](security-options.md#system-call-filter).
- `user` overrides an image user with a name or number, such as `postgres` or `"1001:1002"`. `group_add` lists extra groups. Both require [delegated Linux IDs](registry.md#run-as-a-non-root-user). Services on the same bridge can use different IDs. An offline setup job can run alongside bridged services in the same project.
- `working_dir` must be an absolute directory available inside the job after mounting. `hostname` and `read_only` match `bolt run`. Set `cpus`, `pids_limit` and `mem_limit` such as `64m` or `1g` with [delegated cgroup v2 controllers](limits.md).
- Service `volumes` use short syntax, such as `["./src:/workspace:ro", "data:/data"]`. Bind sources may be absolute or start with `./`. A single `.` selects the project directory. See [mount restrictions](mounts.md).
- Declare named volumes at the top level. With `volumes: {data: {}}`, the stored name is `compose-<hash>_data`. The hash is the first 20 hexadecimal digits of SHA-256 over the absolute Compose file path with its parent directory resolved. Moving or renaming the file changes the project key. Use `volumes: {data: {name: shared-data}}` to deliberately share a stable volume across projects or CLI jobs.

### External volumes

Use [`external: true`](https://docs.docker.com/reference/compose-file/volumes/#external) when a project requires existing data. With the same `BOLT_HOME` used to run the project, check the volume with `bolt volume inspect shared-data`. For a new empty volume, create it explicitly with `bolt volume create shared-data`.

```yaml
services:
  reader:
    image: alpine:demo
    command: [ls, /data]
    volumes: ["data:/data:ro"]
volumes:
  data:
    external: true
    name: shared-data
```

This example looks up `shared-data` in Bolt’s local volume store. If you omit `name`, Bolt looks up `data` with no project prefix. `config --volumes` still prints the declaration key, `data`. Only `name` can accompany `external: true`. Aliases for the same stored volume must agree on whether it is external.

`up` checks every referenced external volume before building images or starting any job. A missing volume fails startup. A service retry also requires the volume to exist. `config`, `build` and `pull` leave the volume store alone. `down` preserves data and [volume labels](mounts.md#volume-labels). Use `:ro` to prevent writes from a service. External ownership alone allows writes.

### Environment files

Use `env_file: ./defaults.env` for one file. List multiple files in the order Bolt should read them. Later assignments replace earlier ones. File values override image defaults, and the service’s `environment` wins over every file, even when it sets a variable to an empty string.

```yaml
services:
  worker:
    image: counter
    command: [worker]
    env_file:
      - ./defaults.env
      - {path: ./local.env, required: false}
      - {path: ./literal.env, format: raw}
    environment:
      LOG_LEVEL: info
```

Write one explicit `NAME=VALUE` assignment per line in UTF-8. Names use letters, digits and underscores and cannot start with a digit. Blank lines and lines starting with `#` are ignored. Use whitespace before an inline `#` comment. Single quotes preserve dollar signs literally. Double quotes support `\n`, `\r`, `\t`, `\"` and `\\`. Use `$$` for a literal dollar in double-quoted and unquoted values. In `raw` mode everything after `=` stays literal, including quotes, spaces, dollar signs and inline comments. Bolt does not source a shell, interpolate host variables or load a project `.env` automatically.

Paths must name regular files inside the Compose file’s directory tree. Absolute paths, `..` components and symlinks are rejected. `required: false` allows a missing file. Unreadable and malformed files still stop validation before a build or job starts. Each service can read up to 32 files totaling 128 KiB and set up to 4,096 distinct variables from them. The project limit is 1 MiB of file reads, counting repeated references. `config` validates these files and prints their paths. Keep credentials out of inline `environment` values, which appear in `config` output.

### Networking

Services are offline by default. For separate addresses and service-name DNS, use the [bridge example](../examples/bridge.yaml) and [networking guide](networking.md). Set `internal: true` for a private project or `internal: false` to grant all bridge members outbound IPv4 through slirp4netns. Bolt accepts one bridge per project. Use `network_mode: none` to isolate individual services.

To give a service another DNS name, use the map form of `networks` on that service. For example, `networks: {backend: {aliases: [api, web.test]}}` joins the declared `backend` bridge and registers both aliases alongside the service name. Each name must be unique on the bridge, ignoring case. Other members can use `networks: [backend]` as usual. See the [lookup example](networking.md#try-the-private-bridge).

**Shared loopback** remains available for existing stacks. A port without a network selection, `network_mode: loopback` or `network_mode: service:web` enables one shared loopback interface. Joining a peer adds a startup dependency. Publish ports on the owner. Connect to `127.0.0.1` and give each server a distinct internal port. Nested peer references and sharing an isolated or bridged owner are rejected.

Choose one mode for connected services. All [published TCP ports](services.md#publish-a-local-tcp-port) use IPv4 localhost. Set `ports: [8080]` or `ports: ["127.0.0.1::8080"]` on a service for a free host port. After startup, run `bolt compose port web 8080` to find the address for the `web` service. For a fixed endpoint use `ports: ["127.0.0.1:18080:8080"]`. Fixed host ports must be distinct.

## Troubleshooting

- **The counter does not answer.** Run `bolt compose ps` and `bolt compose logs web` from the project directory. Check the host port. For a failing check, run `bolt compose exec -T web python3 /counter.py check-web` to see its error output. If the project exited, run `bolt compose up` in the foreground to see failures.
- **The project is already running.** Inspect it with `ps` and use `down` before starting a replacement. Changes to a file or image do not restart live jobs.
- **Data appears missing.** Check `bolt volume ls`, the store path and the Compose filename. Reuse the original project path or set the declared volume's `name` to the existing store name.

## MCP Code Mode

To give an agent access to one reviewed project, configure [MCP Code Mode](mcp.md#connect-the-linux-api-and-compose) with an absolute Compose file. The agent cannot supply a different file through a tool call.
