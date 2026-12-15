# Can Bolt run my Docker workflow?

Bolt can run trusted, disposable Linux jobs and supervise local services. **Keep Docker Engine for general Docker Compose projects, multi-network services and images that require a non-root user.** This matrix describes the current source tree. Older release binaries can have fewer features.

Choose the interface before migrating a script.

- **Docker CLI** means `docker --host "unix://$socket" …` against a private [Bolt API socket](api.md#use-the-docker-cli). The server negotiates a subset of Engine API v1.44. Its jobs live only in that server, and stopping it stops them.
- **Native Bolt** means `bolt run`, `bolt compose` or another Bolt command. The native supervisor manages a separate set of services. Pointing a Docker client at Bolt does not make those services appear in `docker ps`.
- **Docker Compose** means the external `docker compose` plugin. It can use the socket's label-based discovery routes. Use [Bolt Compose](compose.md) for the supported project lifecycle.

## Run and inspect jobs

| Workflow | What works | Boundary | Checks |
| --- | --- | --- | --- |
| Run a command and collect its result | Docker CLI foreground and detached `run`, `--rm`, `wait`, `ps`, `inspect`, `rename` and `rm`. Native `bolt run` also works without a daemon. | Docker CLI needs a local tag, `--pull never` for offline use and an explicit network mode. A writable root disappears at exit. The API holds up to 64 container records. | [API lifecycle](../tests/api.rs), [disposable roots](../tests/containers.rs) |
| Pipe data or open a shell | Docker CLI `run -i`, `run -it`, `attach`, detach, reattach, resize and `exec`. Native `bolt exec` and `bolt compose exec` target supervised services. | A TTY merges output streams. Use plain `-i` for binary data. Exec shares the running job's namespaces, files and limits. | [Standard streams](../tests/api/primary.rs), [terminals](../tests/api/terminal.rs), [native exec](../tests/exec.rs) |
| Watch and stop a service | Docker CLI `logs -f`, `logs --tail`, filtered `events`, `kill -s` and `stop -t`. | API logs retain up to 256 KiB and 1,024 stream runs per job. Removal drops the logs. The daemon keeps 256 recent container and volume events in memory. | [Signals](../tests/api/signals.rs), [events](../tests/api/events.rs), [log streams](../tests/api.rs) |
| Identify jobs by labels | Docker CLI `run --label`, inspect, list and event filters. All requested label conditions must match. [Label rules](api.md#find-containers-by-label) cover empty values and reserved event attributes. | Up to 64 keys and 8 KiB of compact JSON per container. Only labels supplied at creation are stored. Image and volume labels are unsupported. | [Docker labels](../tests/api/labels.rs), [event history](../tests/api/events.rs) |
| Find failed jobs in a batch | Docker CLI `ps -a --filter exited=17`, repeated exit codes and [creation-order filters](api.md#names-and-list-filters) using `since` and `before`. Combine with labels or a result limit. | Each boundary refers to one retained container. Both boundaries are excluded. Removed jobs, including completed `--rm` jobs, are absent. | [Job history and Docker CLI](../tests/api/filters.rs) |
| Run many short jobs | Concurrent API clients and native `bolt pool --size N --parallel M --runs R`. Each prepared worker runs one job. | Pools use one command and image, require offline networking and allow at most 64 workers. Automatic API [standby](api.md#standby-workers-for-sustained-offline-jobs) has separate eligibility and cleanup rules. | [Pool](../tests/pool.rs), [offline isolation and cleanup](../tests/api/offline.rs) |

## Build, connect and persist services

| Workflow | What works | Boundary | Checks |
| --- | --- | --- | --- |
| Discover a Docker Compose project | The plugin's `ls --all` and `ps --all` can query existing socket jobs carrying Compose project, service and config-hash metadata. | Discovery alone does not create a project. Docker Compose `up` and `down` through this socket remain outside the supported workflow. | [Real CLI and Compose check](../scripts/check-compose-discovery.sh), [request filters](../tests/api/labels.rs) |
| Launch a web service and worker | [Native Bolt Compose](compose.md) validates YAML, gates startup on dependencies and health, retries exits, supports `up --wait` and stops a stack with `down`. | Validate with `bolt compose config` first. The supported subset requires local tags and accepts one project network. The example uses SQLite on a volume. A separate database service is a [roadmap test](roadmap.md). | [Compose lifecycle](../tests/compose.rs), [health and retries](../tests/lifecycle.rs), [counter stack](../examples/stack/check.py) |
| Load and inspect images | `bolt import` takes a flattened rootfs. [`bolt pull`](registry.md) uses crane for a registry or a single-image Docker save archive. Docker CLI `image inspect` can read a local tag. | The API has no registry pull or push endpoint. A deferred pull downloads the whole image on first use. Only native Linux images using the single mapped root identity can run. | [Registry](../tests/registry.rs), [image settings](../tests/defaults.rs) |
| Build a Dockerfile | [`bolt build`](build.md) and native `bolt compose build` use an existing BuildKit daemon, `buildctl` and crane. | Bolt does not host the Docker build API. The builder controls build-time network access and credentials. Output is a native local tag. | [Build options and opt-in BuildKit test](../tests/build.rs) |
| Persist data | Named local volumes and Linux directory binds via Docker CLI or native Bolt. The API owner must [grant bind access](api.md#share-a-host-directory). | Directory mounts require Linux 5.12 or newer. No file binds, image-to-volume copy or volume drivers beyond local. Only empty, unused volumes can be removed. | [API mounts](../tests/api/mounts.rs), [API volumes](../tests/api/volumes.rs), [native mounts](../tests/mounts.rs) |
| Publish a web port | Docker CLI `--network bolt-loopback -p 127.0.0.1::8080` and `docker port` expose a service on IPv4 localhost. Use `--network none` for offline jobs. | The socket accepts those two network modes. No wildcard host bindings, UDP or Docker network management API. | [Port assignment and release](../tests/api/ports.rs), [relay failure](../tests/api/relay.rs) |
| Connect services by name | [Native networking](networking.md) provides one private bridge with DNS aliases. Opt in to outbound IPv4 via slirp4netns. | Requires nested namespaces and iproute2. Multiple named networks and per-service membership across them remain unsupported. | [DNS, routes and isolation](../tests/network.rs) |
| Limit a job | Optional CPU, memory and task limits use [delegated cgroup v2 controllers](limits.md). Unsupported requests fail before payload execution. | No quotas by default. Exec shares the existing budget and requires `clone3` with `CLONE_INTO_CGROUP` for limited jobs. | [Delegation](../tests/limits.rs), [limited exec](../tests/exec.rs) |
| Save a prepared workspace | [`bolt snapshot` and `bolt clone`](snapshots.md) save files after a successful command and branch the immutable image. | Capture writes a complete flattened archive. It cannot include mounts, live process memory or open connections. | [Capture and branching](../tests/snapshot.rs) |

Use a dedicated unprivileged Linux account with trusted images and callers. Socket access allows control of every API job and all granted directories. Bolt has no independent isolation audit. Review the [security policy](../SECURITY.md) and [host checklist](operations.md) before deployment. On Apple Silicon the [Mac app](macos.md) manages a private offline Linux VM, runs disposable guests or connects to an existing Lima instance. It does not expose a general Docker Desktop endpoint.

## Verify Docker Compose discovery offline

This check uses an existing Linux Bolt binary, a real Docker CLI and the Docker Compose plugin. It requires an unprivileged x86-64 or ARM64 Linux host that can run rootless Bolt jobs, Bash, Python 3, gzip and GNU coreutils. Supply the native Alpine 3.22.8 minirootfs **tar.gz** used by the [pinned fixture](../bench/alpine.sh). The check verifies its SHA-256 before importing it and never downloads a replacement.

Run from the repository root after building Bolt.

```bash
BOLT_BIN="$PWD/target/release/bolt" \
BOLT_FIXTURE="/path/to/alpine-minirootfs-3.22.8-$(uname -m).tar.gz" \
  bash scripts/check-compose-discovery.sh
```

The script starts an isolated Bolt store and Unix socket. It supplies a fresh Docker configuration and targets that socket explicitly for every Docker command. Set `BOLT_TEST_DOCKER_CLI` to select a particular Docker binary. For a plugin installed only in your home directory, set `BOLT_COMPOSE_PLUGIN` to the plugin executable. The check does not read the active Docker context, start a VM or require a Docker daemon.

The fixture uses `docker run` to assign Compose metadata to jobs in two projects and adds an unrelated job bearing only a project label. It checks that `docker compose ls` excludes the unrelated job and that `docker compose ps` selects the right container IDs, names, states and exit status for one project. The script stops the temporary daemon and removes its store on exit. A passing result covers these discovery commands only. For the native project lifecycle, use the separate [web stack check](../examples/stack/README.md).
