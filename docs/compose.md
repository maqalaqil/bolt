# Run a Compose project

Use `bolt compose up -d` for long-running applications. Check the project with `bolt compose ps` and stop it with `bolt compose down`. **Batch mode** runs finite commands one at a time. **Service mode** runs independent commands concurrently under a local supervisor. Both require trusted images, commands and callers on Linux. Review build contexts, published ports and writable mounts before starting a project.

When moving a Docker Compose project, start with `bolt compose config`. It reads the same file format as Docker Compose and warns about anything that `bolt compose up` [cannot run yet](#settings-that-bolt-cannot-run-yet). Check how each service uses [image defaults](#image-defaults-and-overrides). Declare a [project bridge](networking.md) for service-name addresses. Review each service’s network policy, readiness checks and retry budget. Recreate a running project with `down` followed by `up`.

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

Bolt [builds the image itself](build.md) and pulls the pinned base image on the first build. Run these commands on the Linux host from the repository root.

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

Without options, Bolt looks for `compose.yaml`, `compose.yml`, `docker-compose.yml` and `docker-compose.yaml`, in that order, in the working directory and then in each parent directory. It also reads a `compose.override.yaml` or `docker-compose.override.yaml` next to that file. These options go before the command, as in `bolt compose -p demo up`.

| Option | Behavior |
| --- | --- |
| `-f FILE` or `--file FILE` | Use this Compose file, or standard input for `-`. Repeat the option to [merge more files](#several-files). |
| `-p NAME` or `--project-name NAME` | Set the [project name](#project-name). |
| `--env-file FILE` | Read [variables](#variables) from this file instead of `.env`. Repeat the option for more files. Later files win. |
| `--profile NAME` | Include services with this [profile](#profiles) in the project. Repeat the option for more profiles. |
| `--project-directory DIR` | Resolve relative paths and find `.env` in this directory instead of the one that contains the Compose file. |

Use the same options and `BOLT_HOME` for subsequent control commands.

| Command | Behavior |
| --- | --- |
| `config` | Validate the project offline and print it with every short form written out, including inline environment values and `env_file` paths. Values from those files stay out of the output. A warning on stderr names the first setting that `up` would refuse. Host permissions, images and available ports are checked later. |
| `config --format json` | Print JSON instead of YAML. |
| `config --no-interpolate` | Leave `${NAME}` references as written. |
| `config --services` | Print the dependency order with lexical tie-breaking. Concurrent jobs may finish in a different order. |
| `config --images` | Print one image name per service in the same order as `--services`. Shared names appear once for each service using them. |
| `config --volumes` or `config --networks` | Print the declared keys in alphabetical order, including unused declarations. An explicit `name` or a generated project prefix does not change the output. |
| `config --profiles` | Print every profile named in the file. |
| `config --quiet` or `config -q` | Validate without printing the project. A valid project returns 0, even if `up` cannot run it yet. Errors go to stderr and return 125. |
| `build [OPTIONS] [SERVICE...]` | Build each service with a `build` definition. Name services to build only those and the images that they copy from. You can [override build settings](#override-build-settings) for one invocation. |
| `pull [SERVICE...]` | Resolve each unique tag, fetching full images for [deferred aliases](registry.md). Existing local tags stay unchanged. |
| `up` | Build missing declared images, resolve all tags and check the resulting commands before launching any service in the foreground. Add `--build` to rebuild declared images first. |
| `up SERVICE...` | Start only the named services and everything in their `depends_on`. A named service needs no active profile, but its dependencies do. Add `--no-deps` to leave the dependencies out. A running project must be stopped before `up` can start other services. |
| `env [ls \| set NAME[=VALUE]... \| rm NAME...]` | Keep [variables](#variables) for this project. |
| `up -d` | Start a supervised project in the background. `--detach` is equivalent. The command prints the project key after startup. |
| `up --wait` | Detach after checks pass. `--wait-timeout SECONDS` implies `--wait` and accepts 1–3600 whole seconds. The default is 120. Both conflict with `--exit-code-from`. |
| `up --exit-code-from SERVICE` | Run in the foreground. When the selected service succeeds, stop its siblings using their [shutdown periods](#service-shutdown). A final failure in any service triggers immediate cleanup. |
| `ps` | List pending, running, restarting and exited services with health and retry counts while the supervisor is active. |
| `port SERVICE CONTAINER_PORT[/tcp\|/udp]` | Read the active supervisor’s published host addresses for a service port, one per line. |
| `logs [--tail N] [SERVICE]` | Read captured output for one or all detached services. Foreground output goes directly to the terminal. |
| `exec [-T or -t] [-i] [-e NAME=VALUE] [-w PATH] SERVICE PROGRAM [args...]` | Run a command inside one running service. Use `-it` for an interactive terminal or `-i` for piped input. `-T` explicitly selects the default pipe mode. |
| `down [-t SECONDS]` | Stop all services using their [shutdown periods](#service-shutdown). Pass `-t` or `--timeout` with 0–600 whole seconds to override every service. Zero forces immediate cleanup. Images and named volumes remain. |

`bolt compose logs --tail 20` prints up to 20 retained lines **per service**, grouped under service names. Add a service name to read just its output without a heading. The [log retention and line limits](services.md#supervision-and-cleanup) match `bolt logs`. Zero still checks the target and prints nothing, including headings.

Choose at most one of the list options and `--quiet`. Every mode validates the entire project, including referenced environment files, before producing output. Use `bolt compose config -q` in CI to avoid printing inline environment values. Validation runs without fetching or building images or creating volumes.

The [exec options](services.md#run-a-command-inside-a-service) work with both detached and foreground service projects. Exec uses the active supervisor’s configuration. Editing the YAML does not change running jobs. A pending service, a completed initializer or an offline sequential batch cannot accept exec commands.

### Override build settings

In builds from source after dev.32, you can refresh an image for CI without editing the Compose file. For a service named `web` whose Dockerfile declares `ARG VERSION`, run

```sh
bolt compose build --pull --no-cache --build-arg VERSION=1.4.2 web
```

The flags apply to the selected builds and any images they need from `additional_contexts` entries that use `service:NAME`. They leave the project file, stored variables and running containers unchanged.

- Add [`--print`](build.md#preview-a-compose-build) to preview the effective Bake JSON offline. The output includes resolved build arguments. Keep it out of public logs.
- `--pull` checks the registry for updated base images. A pinned digest still selects the same image.
- `--no-cache` rebuilds every required stage. It conflicts with [`build.no_cache_filter`](build.md#rebuild-selected-stages-with-bolt). Bolt checks the selected builds for conflicts before starting the first one. An explicit `--pull=false` or `--no-cache=false` leaves the project setting in effect.
- Repeat `--build-arg NAME=VALUE` to override `build.args`. The last value for a name wins. `NAME=` supplies an empty string. `--build-arg NAME` reads the [project environment](#variables). If the name is missing, Bolt omits that argument so the Dockerfile default can apply.

Build argument values can appear in image history and build output. Use [secret mounts](build.md#secrets-and-ssh-keys) for credentials.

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

Without `healthcheck`, a service uses the check that its image declares, and `stop_signal` defaults to the signal of the image. Single settings such as `interval` replace only that value. A check in the image alone does not turn a plain foreground `up` into service mode.

A `CMD` list executes a program directly. A string or `["CMD-SHELL", "command"]` uses `/bin/sh -c`. Escape literal dollar signs with `$$`. To disable a check, use `disable: true` or `test: ["NONE"]` alone. See [health checks and restarts](services.md#health-checks-and-restarts) for defaults, task limits and delay rules.

`up -d` waits for each service to start, including prerequisites for pending dependents. `up --wait` also requires all checked services to be healthy, all other long-running services to be running and all `service_completed_successfully` prerequisites to have exited successfully. An unhealthy required service, an unexpected final exit or a deadline failure tears down startup. The startup budget begins after builds and image resolution. Network setup and cleanup can delay the final response.

Once running, an unhealthy service can recover on the next successful check. Only a process exit triggers `restart`. Choose `"no"` (default), `on-failure`, `"on-failure:N"` for a positive retry limit, `always` or `unless-stopped`. A retry replaces just that service. `--exit-code-from` observes the selected service’s first exit even if it has a retry policy.

A nonzero exit with no retries left stops the project. A successful one-shot job can exit while other services keep running. When all jobs finish, the supervisor exits and its logs disappear. Use foreground mode for a batch expected to finish quickly. See [service controls and shutdown](services.md) for log retention and stop behavior.

### Service shutdown

Set `stop_grace_period` on a service to give it time to finish writes after its [stop signal](services.md#graceful-shutdown). For example, a worker can use `stop_grace_period: 3s` while a database in the same project uses `stop_grace_period: 1m`. Both clocks start together. After three seconds Bolt sends SIGKILL to a surviving worker while the database keeps its full minute.

The default is ten seconds. Durations up to ten minutes are supported, including fractions such as `500ms`. Zero skips the stop signal and forces cleanup. `bolt compose down -t 20` replaces all configured periods with twenty seconds. The supervisor uses the settings from startup even if you edit the project file later. These periods apply to supervised shutdown, including SIGTERM or SIGINT to the supervisor. A plain sequential batch has no supervisor.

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

Both fields accept an array or one string. Bolt splits a string into words with shell quoting rules, as in `command: serve --title "My site"`, and starts no shell. A shell operator such as `&&` or `|` cuts the string there, as in Docker Compose, and Bolt warns about it. Quote numbers and booleans in an array. Invoke a shell explicitly for shell syntax, for example `entrypoint: [/bin/sh, -c]` with `command: ['echo "$$HOME"']`. Service `environment` values override matching image variables. An explicit `working_dir` replaces the image working directory.

A root filesystem loaded with `bolt import` has no image command. Supply an executable in `command` or `entrypoint` for these tags. Bolt never supplies an implicit shell for Compose jobs.

Offline `config` cannot check image metadata. After applying defaults, `up` checks that every service specifies a program and that the requested user is supported. An empty command line or an unsupported effective user stops the project before any service starts. The runtime checks whether a program exists and can execute when it launches that service.

## Compose file format

`bolt compose config` accepts the [Compose file format](https://docs.docker.com/reference/compose-file/): short and long syntax for ports, volumes, builds and other fields, YAML anchors and `<<` merges, `x-` extensions, numbers and booleans as environment values, and durations and sizes in every Docker unit. An unknown field is an error. The old `version` field has no effect and prints a warning.

A project can have up to 256 services. Each YAML file can be up to 1 MiB.

Bolt differs from Docker Compose in these cases.

- `config` leaves values from `env_file` out of its output. Docker Compose prints them.
- An unquoted value with leading zeros, such as `CODE: 0440`, stays `0440`. Docker Compose reads it as an octal number and passes `288`.
- A one-letter volume name, as in `a:/data`, is a named volume. Docker Compose reads it as a Windows drive.

### Project name

The name comes from the first of these that is set: `-p`, the `COMPOSE_PROJECT_NAME` variable, the `name` field, and the name of the project directory. Bolt changes the last two to lowercase and drops characters other than letters, digits, `-` and `_`. A name from `-p` or the variable must already have that form.

Commands such as `ps` and `down` find a running project by this name. Two projects in directories with the same name therefore need different names. If another Compose file started the project, for example because you moved or copied the directory, these commands stop with a message that names that file. Use `-p NAME` to control the project anyway. `up` never replaces a running project. A named volume is stored as `NAME_KEY`, such as `demo_data`.

Earlier versions identified a project by the path of its Compose file and stored volumes as `compose-<hash>_KEY`. If one of them still runs your project, `ps`, `logs`, `port`, `exec` and `down` control it without `-p`. `up` asks you to run `down` first. Run these commands from the same Compose file path as before. Bolt keeps using an old volume when it exists and the new name does not, unless `-p` selects another name.

If you moved or renamed the Compose file while an earlier version still runs it, Bolt cannot connect the two. `up` then refuses to start when the old project uses one of the same volumes or bind sources, or when one of its services is restarting and Bolt cannot tell. It warns otherwise. The message contains the command that stops the old project.

### Variables

Bolt replaces variables in values, not in keys. They come from the environment of the `bolt` command and then from `.env` in the project directory. If you run a command from a directory below the project, a `.env` there wins over the project’s. Use `--env-file` to read other files instead.

| Form | Result |
| --- | --- |
| `$NAME` or `${NAME}` | The value. An unset variable gives an empty string and a warning. |
| `${NAME:-text}` or `${NAME-text}` | `text` if the variable is unset. With the colon, also if it is empty. |
| `${NAME:?text}` or `${NAME?text}` | Stop with `text` as the error in the same cases. |
| `${NAME:+text}` or `${NAME+text}` | `text` if the variable is set. With the colon, it must also have a value. |
| `$$` | A literal dollar sign, such as `$$RESULT` for a variable of the container's shell. |

`text` can contain further references.

Bolt can also keep variables for one project, so you need not repeat them or write a file. Every later `bolt compose` command on that project uses them. A variable of your shell wins over a kept one, and a kept one wins over `.env` and `--env-file`.

```sh
bolt compose env set TAG=1.4 REGION=eu
bolt compose env set API_KEY   # takes the value from your shell
bolt compose env               # prints the names
bolt compose env rm TAG
```

`bolt compose env ls --json` also prints the values. They are plain text in a file under `BOLT_HOME` that only your account can read, so use another place for secrets that need encryption. They stay after `down`. `bolt compose env rm --all` removes them. They cannot change the project name or set `COMPOSE_` variables. Running services keep their values until you start the project again.

### Several files

Use `bolt compose -f compose.yaml -f production.yaml up`, or list the files in `COMPOSE_FILE` with a colon between them. `COMPOSE_PATH_SEPARATOR` sets another separator. Relative paths in all of these files start at the directory of the first one. Several YAML documents in one file merge in the same way.

Values in later files win. Maps such as `environment` and `labels` merge by name, and lists such as `cap_add` grow. `ports` merge by address and port, and `volumes`, `devices`, `secrets` and `configs` by their path in the container. `command`, `entrypoint` and a health check’s `test` are replaced. Mark a value with `!reset` to remove what earlier files set, or with `!override` to replace it instead of merging.

```yaml
services:
  web:
    ports: !override ["127.0.0.1:9000:80"]
    depends_on: !reset []
```

`extends: base` starts a service from the settings of another one in the same file. `extends: {file: common.yaml, service: base}` takes it from another file. Paths in that file start at its own directory.

`include: [database/compose.yaml]` adds the services, networks and volumes of another project. Its relative paths start at its own directory. It sees your [variables](#variables) and then those of its own `.env`. The long form accepts several files in `path`, a `project_directory` and an `env_file`. Your own files can change an included service.

A project can read up to 256 files through `include` and `extends`.

### Profiles

Use `bolt compose --profile debug config --services` to review the selection, then `bolt compose --profile debug up` to start it. Naming a service explicitly also selects that service even if its profile is inactive.

A service with `profiles: [debug]` is inactive until you enable the profile with `--profile debug` or `COMPOSE_PROFILES=debug`. Separate several names in the variable with commas. `*` enables every profile. A service cannot depend on an inactive one unless the dependency has `required: false`.

### Service settings

- Each service needs an `image`, a `build`, or both. A service with only `build` gets the image name `PROJECT-SERVICE`. See [image defaults and overrides](#image-defaults-and-overrides) for `command` and `entrypoint`.
- `build` takes a directory, [an address or a Git repository](build.md#build-without-a-local-directory), or a mapping. The mapping supports `context`, `dockerfile`, `dockerfile_inline`, `args`, `target`, `labels`, `tags`, `additional_contexts`, `secrets`, `ssh`, `extra_hosts`, `network` (`default` or `none`), one entry in `platforms`, `no_cache`, `pull`, and `cache_from` and `cache_to` with [`type=local`](build.md#move-the-cache-between-machines). From source after dev.32, [`no_cache_filter`](build.md#rebuild-selected-stages-with-bolt) accepts a stage name or a list of names. With `additional_contexts: {base: "service:NAME"}`, the image of that service is built first. Services can share one image name if their builds are identical.
- `environment` accepts a map or a list of `NAME=VALUE`. A name without a value takes it from your [variables](#variables). If it is unset there, the container does not get it, not even from an `env_file`.
- `env_file` accepts a path or an ordered list of [environment files](#environment-files).
- `init: true` runs a small [init process](services.md#run-an-init-process) above the command.
- `cap_add`, `cap_drop`, `privileged` and `security_opt: [no-new-privileges]` [change capabilities](registry.md#change-capabilities) of one service. `security_opt: [seccomp:FILE]` selects a [system call filter](security-options.md#system-call-filter). A relative path starts at the project directory. It also accepts the other [security options](security-options.md).
- `user` overrides an image user with a name or number, such as `postgres` or `"1001:1002"`. `group_add` lists extra groups. Both require [delegated Linux IDs](registry.md#run-as-a-non-root-user). Services on the same bridge can use different IDs. An offline setup job can run alongside bridged services in the same project.
- `working_dir` must be an absolute directory available inside the job after mounting. `hostname` and `read_only` match `bolt run`. Set `cpus`, `pids_limit` and `mem_limit`, or `deploy.resources.limits`, to [limit resources](limits.md).
- `volumes` accepts bind mounts, named volumes and [anonymous ones](mounts.md#let-a-container-have-its-own-volume) in short and long syntax, and [`type: tmpfs`](mounts.md#keep-files-in-memory), such as `["./src:/workspace:ro", "data:/data"]`. `up` creates a missing source directory of a short bind mount. A source that starts with `~` is in your home directory. The long syntax also takes `nocopy`, `subpath`, `propagation`, `recursive` and `create_host_path`. See [mount restrictions](mounts.md).
- A top-level volume takes `labels` and `driver_opts` with a [host folder or NFS export](mounts.md#show-a-host-folder-as-a-volume). Both apply when the volume is created. A relative `device` starts at the project directory.
- `tmpfs` takes one entry or a list such as `["/run", "/tmp:size=64m"]` and keeps these folders in memory.
- Declare named volumes at the top level. Use `volumes: {data: {name: shared-data}}` to deliberately share a stable volume across projects or CLI jobs.

### CPU time, placement and swap

In builds after dev.32, native Compose applies these service controls in both batch and supervised mode. This example gives the worker up to half a CPU and 32 MiB of swap.

```yaml
services:
  worker:
    image: alpine:demo
    command: [cat, /sys/fs/cgroup/cpu.max, /sys/fs/cgroup/memory.swap.max]
    cpu_period: 50000
    cpu_quota: 25000
    cpu_shares: 512
    mem_limit: 64m
    memswap_limit: 96m
```

Run `bolt compose up` with the [offline example image](#try-an-offline-batch) on a [cgroup v2 host](limits.md#set-up-a-host). Expect `25000 50000` and `33554432`. Bolt refuses to run the worker if Linux cannot apply a requested limit.

- `cpu_quota` sets the CPU time available across all service processes in each `cpu_period`. Both use microseconds. The default period is 100,000. Use either these fields or `cpus`, including its deployment form. A quota of `-1` leaves CPU time uncapped.
- `cpu_shares` sets relative weight when services compete for CPU time. Values range from 2 to 262,144. Optional `cpuset: "0-2,4"` restricts placement to the listed CPUs and needs the delegated `cpuset` controller. Bolt checks [effective placement](limits.md) at startup and rejects a fallback outside the requested list.
- `memswap_limit` sets the total memory and swap budget. A positive total requires `mem_limit` or `deploy.resources.limits.memory`. Set the total equal to the memory limit to disable swap for this service, or use `-1` to leave swap uncapped.

Zero leaves a numeric control at its default. With a memory limit and no explicit swap budget, Bolt allows up to the same amount of swap as memory, subject to host availability.

When you use `docker compose` against Bolt’s [Docker API](api.md), Docker Compose sends these settings as `CpuPeriod`, `CpuQuota`, `CpuShares`, `CpusetCpus` and `MemorySwap` in `HostConfig`. The API takes integer bytes for memory and swap. Use `docker inspect` on the same socket to check the resulting limits. On dev.32 the API rejects `cpu_quota: -1` and reports a standalone positive quota in `NanoCpus`. Builds after dev.32 accept `-1` and report positive quotas in microseconds.

### Memory reservations

Set `mem_reservation: 128m` on a service to ask Linux to protect up to 128 MiB from reclaim when memory is tight. Bolt writes [`memory.low`](limits.md) in the service’s cgroup. This is best-effort protection. Use `mem_limit` for a hard cap.

The equivalent deployment field is `deploy.resources.reservations.memory`. If both spellings appear, their byte counts must agree. A reservation cannot exceed the memory limit. A zero reservation leaves protection unset. CPU reservations still produce a warning.

### Process limits and shared memory

Set `ulimits` and `shm_size` directly on a service. With the [offline example image](#try-an-offline-batch) imported, run this project with `bolt compose up`. It prints the soft and hard limits on open file descriptors (1,024 and 2,048 per process) and the size of the shared memory filesystem (256 MiB).

```yaml
services:
  check:
    image: alpine:demo
    command:
      - sh
      - -ec
      - |
        ulimit -Sn
        ulimit -Hn
        df -k /dev/shm
    shm_size: 256m
    ulimits:
      nofile: {soft: 1024, hard: 2048}
      core: 0
```

A single number sets both the soft and hard limits. Here `core: 0` disables core dumps. Use `-1` for unlimited only where the launching account allows it. Bolt checks the limit names, the soft and hard values and the account’s hard limits before starting any service. The same limits apply to commands started with `bolt compose exec`.

`shm_size` sets the size of the service’s private `/dev/shm` in bytes or [size units](limits.md). A positive size must be at least 4,096 bytes. Omit it or use zero for the 64 MiB default. These settings work in batch and supervised projects without cgroup delegation.

### Settings that Bolt cannot run yet

`up` checks the whole project first. It refuses a setting that it cannot provide, names it, and changes nothing. Examples are service `secrets`, `configs`, `devices`, `tty`, more than one replica, `build.ulimits` and `build.shm_size`.

Settings without an effect in Bolt print a warning and the project runs. These are `annotations`, `attach`, `container_name`, `develop`, `expose`, `labels`, `logging`, `pull_policy`, and the `deploy` settings for a cluster.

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

This example looks up `shared-data` in Bolt’s local volume store. If you omit `name`, Bolt looks up `data` with no project prefix. `config --volumes` still prints the declaration key, `data`. A `driver`, its options and `labels` cannot accompany `external: true`. Aliases for the same stored volume must agree on whether it is external.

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

Write one `NAME=VALUE` assignment per line in UTF-8, optionally after `export`. A line with only a name takes the value from your [variables](#variables). Blank lines and lines starting with `#` are ignored. Use whitespace before an inline `#` comment. Unquoted and double-quoted values can refer to variables, including earlier ones in the same file. Single quotes keep dollar signs literal. Quoted values can span lines. Double quotes support escapes such as `\n` and `\"`. In `raw` mode everything after `=` stays literal, including quotes, spaces, dollar signs and inline comments. `.env` and `--env-file` use the same format. Bolt does not source a shell.

Paths are relative to the project directory and can lead outside it. They must name regular files. `required: false` allows a missing file. Unreadable and malformed files still stop validation before a build or job starts. Each service can read up to 32 files totaling 128 KiB and set up to 4,096 distinct variables from them. The project limit is 1 MiB of file reads, counting repeated references. `config` validates these files and prints their paths. Keep credentials out of inline `environment` values, which appear in `config` output.

### Networking

Services are offline by default. For separate addresses and service-name DNS, use the [bridge example](../examples/bridge.yaml) and [networking guide](networking.md). Set `internal: true` for a private project or `internal: false` to grant all bridge members [outbound IPv4](networking.md#enable-outbound-access). Bolt accepts one bridge per project. Use `network_mode: none` to isolate individual services.

In builds after dev.32, set `hostname: web` and `domainname: example.test` to give a service its own domain. Read it with `cat /proc/sys/kernel/domainname` even when offline. On a private loopback or bridge, Bolt’s generated `/etc/hosts` lists `web.example.test` and `web` together. This leaves DNS search settings and aliases for other services unchanged. Bolt rejects domains longer than 64 bytes or containing anything outside ASCII letters, digits, dots, underscores and hyphens.

Builds after dev.32 also accept `dns_search` and `dns_opt` on a bridged service to customize its `/etc/resolv.conf`. Run this example with `bolt compose up` after importing the [offline example image](#try-an-offline-batch).

```yaml
networks:
  default: {internal: true}
services:
  check:
    image: alpine:demo
    dns_search: [app.test, team.test]
    dns_opt: ["timeout:1", "ndots:2"]
    command: [cat, /etc/resolv.conf]
```

The file lists the project nameserver, `search app.test team.test` and `options timeout:1 ndots:2`. Use a single search domain or a list. Set `dns_search: "."` to clear inherited search domains. With search domains present, Bolt adds `ndots:0` unless you specify `ndots` yourself. Resolver libraries decide which options they honor.

The `dns_search` and `dns_opt` lists each accept up to 32 entries and 1,024 bytes including separators. Each entry must be a nonempty printable ASCII word without spaces or `#`. Bolt rejects resolver settings on offline or loopback services and mounts hiding the configured file.

#### Choose a service’s DNS servers

In builds after dev.32, native Compose accepts `dns` on an explicitly outbound bridge. Set `internal: false` on the project bridge or use `network_mode: slirp` without a declared network. This grants outbound IPv4 access. Keep private bridges internal when services only need local names.

Replace the example addresses with one to three reachable IPv4 DNS servers. Use `bolt compose config` to check the file for warnings before running `bolt compose up`.

```yaml
networks:
  default: {internal: false}
services:
  lookup:
    image: alpine:demo
    dns: [192.0.2.53, 192.0.2.54]
    dns_search: "."
    command: [nslookup, example.org]
```

A single address such as `dns: 192.0.2.53` also works. Bolt’s project resolver stays at `10.0.2.1` in `/etc/resolv.conf`. It answers service names and aliases locally. For other names it tries the selected servers in order on timeout or `SERVFAIL`. If all fail, the lookup fails. Services without `dns` continue using the host’s upstreams. Set `dns_search: "."` to prevent inherited search suffixes from reaching a custom server.

Bolt rejects loopback, link-local, unspecified and multicast addresses, server names, port suffixes and the native project subnet `10.0.2.0/24`. Service addresses can change at startup. For a DNS server running as a peer on an internal bridge, use [Docker Compose against Bolt’s API](networking.md#choose-addresses-names-and-dns-servers) with a fixed peer address.

Use `extra_hosts` for static names in one service’s private `/etc/hosts`. This works even in offline jobs and grants no network access. For example, `extra_hosts: ["db.test=192.0.2.8", "replica.test=[2001:db8::9]"]` adds two entries. You can also write a map and give a name several addresses.

```yaml
services:
  check:
    image: alpine:demo
    extra_hosts:
      db.test: [192.0.2.8, "2001:db8::9"]
    command: [cat, /etc/hosts]
```

Use literal IPv4 or IPv6 addresses. Native Compose rejects `host-gateway`, `extra_hosts` on a service using `network_mode: service:...`, and explicit mounts that hide the hosts file. Images that use a symbolic link for `/etc/hosts` retain their own file.

To give a service another DNS name, use the map form of `networks` on that service. For example, `networks: {backend: {aliases: [api, web.test]}}` joins the declared `backend` bridge and registers both aliases alongside the service name. Each name must be unique on the bridge, ignoring case. Other members can use `networks: [backend]` as usual. See the [lookup example](networking.md#try-the-private-bridge).

**Shared loopback** remains available for existing stacks. A port without a network selection, `network_mode: loopback` or `network_mode: service:web` enables one shared loopback interface. Joining a peer adds a startup dependency. Publish ports on the owner. Connect to `127.0.0.1` and give each server a distinct internal port. Nested peer references and sharing an isolated or bridged owner are rejected.

Choose one mode for connected services. [Published ports](services.md#publish-a-port) without an address use IPv4 localhost. Name an address such as `0.0.0.0` to accept other machines. Set `ports: [8080]` or `ports: ["127.0.0.1::8080"]` on a service for a free host port. After startup, run `bolt compose port web 8080` to find the address for the `web` service. For a fixed endpoint use `ports: ["127.0.0.1:18080:8080"]`. Fixed host ports must be distinct.

## Troubleshooting

- **The counter does not answer.** Run `bolt compose ps` and `bolt compose logs web` from the project directory. Check the host port. For a failing check, run `bolt compose exec -T web python3 /counter.py check-web` to see its error output. If the project exited, run `bolt compose up` in the foreground to see failures.
- **The project is already running.** Inspect it with `ps` and use `down` before starting a replacement. Changes to a file or image do not restart live jobs.
- **Data appears missing.** Check `bolt volume ls`, the store path and the [project name](#project-name). Reuse the original name with `-p` or set the declared volume's `name` to the existing store name.

## MCP Code Mode

To give an agent access to one reviewed project, configure [MCP Code Mode](mcp.md#connect-the-linux-api-and-compose) with an absolute Compose file. The agent cannot supply a different file through a tool call.
