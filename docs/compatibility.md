# Can Bolt run my Docker workflow?

Bolt runs trusted long-running applications and one-off jobs. A web server or worker can run independently of the launching shell with [detached mode](services.md). Use [Bolt Compose](compose.md) for a stack with startup dependencies and persistent volumes. The Docker API supports an [outbound IPv4 bridge](networking.md#use-the-default-bridge-with-docker) and [multiple networks](networking.md#join-several-networks). Check the host requirements before migrating. The native engine supports [named users, supplementary groups and file ownership](registry.md#run-as-a-non-root-user) with delegated IDs. This matrix describes the current source tree. Older release binaries can have fewer features.

Choose the interface before migrating a script.

- **Docker CLI** means `docker --host "unix://$socket" …` against a private [Bolt API socket](api.md#use-the-docker-cli). The server supports a subset of Engine API v1.24 to v1.44 and negotiates the newest version. Stopping the server ends running processes. When it reopens the same store, Bolt restores retained containers and applies their [restart policies](api.md#restart-policies).
- **Native Bolt** means `bolt run`, `bolt compose` or another Bolt command. The native supervisor manages a separate set of services. Pointing a Docker client at Bolt does not make those services appear in `docker ps`.
- **Docker Compose** means the external `docker compose` plugin. It can [manage offline services](#run-a-docker-compose-project-offline), [connect services by name](networking.md#share-an-internal-bridge-with-docker) and [publish a local web service](#publish-a-web-service-with-docker-compose) through the same socket as the Docker CLI.

## What can I do in Bolt Desktop?

The local Containers view controls native background services in the selected runtime. It lists active services, including those started with `bolt run -d` in the same store. **Stop** ends a native desktop service and discards its temporary files and logs. On macOS, switch to [Docker and Compose](macos.md#docker-containers-in-the-app) to manage Docker API containers separately. Stopping a retained API container keeps its files and logs.

| Task | Desktop | Where to do more |
| --- | --- | --- |
| Manage remote Linux hosts (dev.22) | [Environments](remote.md) lists API containers and native services over SSH. Manage API lifecycles, approved projects, images, volumes and networks within your role. | Requires a provisioned Linux gateway and private Bolt socket. Docker contexts, arbitrary Docker daemons and remote desktop sharing are unsupported. |
| Run an image | Set command, hostname, working directory, environment, read-only access, [user and group](registry.md#run-as-a-non-root-user) and no-new-privileges. | Linux ID mapping and host prerequisites still apply. |
| Connect services | Choose offline, loopback, bridge or slirp on supported Linux runtimes. Publish TCP and UDP ports. | Use [Compose](compose.md) for multi-service DNS and project configuration. |
| Stop or restart | Stop a running service or [change its restart policy live](services.md#change-a-running-services-restart-policy). | Use the [Docker API](api.md#restart-a-container) for manual in-place restart of retained API jobs. |
| Diagnose a problem | Configure health checks. Follow, search and copy recent logs. | Use [`bolt exec`](services.md) to run a command inside an existing service. |
| Manage data and resources | Configure named volumes, Linux binds, scratch and [delegated quotas](limits.md) at launch. | Use the CLI for [volume management](mounts.md). Changing these fields requires a new container. |

The [settings controls](desktop.md#container-settings) require dev.19 or later. In the [managed Mac guest](macos.md#isolation-and-limits) the desktop app can use a limited set of commands and starts jobs offline. [Docker clients on the Mac](macos.md#use-docker-tools-on-the-mac) reach the whole Docker API of that guest. Use a separate Linux host or guest for the other CLI workflows above. See [Linux and Windows](desktop.md) for runtime selection and shutdown behavior.

## Run and inspect jobs

| Workflow | What works | Boundary | Checks |
| --- | --- | --- | --- |
| Inspect the server | [`docker info`](docker-cli.md#inspect-a-bolt-server) reports Bolt’s version, counts of containers and distinct local images, and Linux system measurements. | Created jobs count as stopped. CPU and memory totals describe the Linux host or guest. The response omits the hostname, storage path and registry settings. | [Server counts and privacy](../tests/api/info.rs) |
| Run a command and collect its result | Docker CLI foreground and detached `run`, `--rm`, `wait`, `ps`, `inspect`, `rename` and `rm`. Native `bolt run` also works without a daemon. | Docker CLI needs a local tag, `--pull never` for offline use and an explicit network mode. Native one-off jobs discard scratch files at exit. The API retains them with the container record. The API holds up to 64 container records. | [API lifecycle](../tests/api.rs), [disposable roots](../tests/containers.rs) |
| Use an existing Docker client | Containers created by the Docker CLI, Compose and the Docker SDKs for Python, Go and Node.js, which send [every unset option](api.md#unset-fields) explicitly. | Select a network mode yourself. An option that Bolt lacks returns an error with its name. | [Recorded requests](../tests/api/clients.rs) |
| Keep a container running | Docker Compose `restart` and Docker CLI `run --restart` with `always`, `unless-stopped` and [`on-failure:N`](api.md#restart-policies), also across server restarts. | Needs a running Bolt server. Your service manager must start it after a reboot. | [Restart policies](../tests/api/policy.rs) |
| Restart a container | [Docker CLI `start` and `restart`](api.md#restart-a-container) and `docker compose restart` keep the ID, writable layer and recent logs. | Excludes auto-remove jobs. Dynamic ports can change. Containers also [stay after a server restart](api.md#containers-after-a-server-restart) with [stored logs](docker-cli.md#retention-and-delivery). | [Restart behavior](../tests/api/restart.rs), [server restarts](../tests/api/durable.rs), [Compose](../scripts/check-compose-discovery.sh) |
| Copy and compare files | Docker CLI [`cp`, `diff` and `export`](docker-cli.md#copy-files-and-compare-a-container) on created, running and stopped containers, including volumes for `cp`. | No `commit`. Containers with a writable layer limit must run before you copy files into them. Extended attributes other than file capabilities are lost when you copy out of a container. | [Files](../tests/api/files.rs) |
| Run service images and non-root users | Images whose entrypoint starts as root, changes ownership and switches accounts, such as the official Redis and PostgreSQL images. Select [names or numbers](registry.md#run-as-a-non-root-user) with `--user`, `--group-add`, `exec --user`, Compose `user` and `group_add` or an image default. | Requires mapping helpers and delegated IDs. IDs go up to 65536. | [Service images](../tests/users.rs), [ownership and access](../tests/registry.rs), [Docker CLI](../tests/api/users.rs) |
| Change container privileges | [`--cap-add`, `--cap-drop`, `--privileged`](registry.md#change-capabilities) and `--security-opt no-new-privileges` in `bolt run`, Docker CLI and Compose, plus `exec --privileged`. | Capabilities apply inside the container's namespaces only. Privileged containers cannot load modules, create device nodes or open devices that your account cannot open. | [Native](../tests/users.rs), [Docker CLI](../tests/api/users.rs) |
| Protect kernel files | Docker's [masked and read-only paths](security-options.md#kernel-files) by default, `systempaths=unconfined`, and [`apparmor=PROFILE`](security-options.md#apparmor-and-selinux) for a loaded profile, in `bolt run`, Docker CLI and Compose. | No AppArmor profile by default, unlike Docker Engine. `label=disable` is the only SELinux option. The API refuses custom path lists. | [Native](../tests/security.rs) |
| Run OCI bundles | [`bolt oci`](oci.md) with the commands `create`, `start`, `state`, `kill`, `delete` and `run` of an OCI runtime. | Needs a user namespace. No terminals, hooks, cgroup limits or `exec` yet, so Docker Engine and containerd cannot use it. | [Bundles](../tests/oci.rs) |
| Filter system calls | Docker's default seccomp profile, [custom profiles and `unconfined`](security-options.md#system-call-filter) in `bolt run`, Docker CLI and Compose. | vsock and kernel keys stay blocked with every option. io_uring needs a custom profile. No `SCMP_ACT_NOTIFY`. | [Native](../tests/security.rs), [Docker CLI](../tests/api/security.rs) |
| Pipe data or open a shell | Docker CLI `run -i`, `run -it`, `attach`, detach, reattach, resize and `exec`. Native `bolt run -it` opens a shell in a new job. `bolt exec` and `bolt compose exec` target supervised services. | A TTY merges output streams. Use plain `-i` for binary data. Exec shares the running job's namespaces, files and limits. | [Standard streams](../tests/api/primary.rs), [terminals](../tests/api/terminal.rs), [native exec](../tests/exec.rs) |
| Read and follow logs | Docker CLI `logs -f`, `--tail`, `--since`, `--until`, [`--timestamps`](docker-cli.md#container-log-timestamps) and [`--details`](docker-cli.md#log-options) work together. Logs stay until you remove the container, also after a server restart. `--log-opt` sets `max-size`, `max-file`, `labels` and `env`. | Five files of 20 MiB per container by default. Drivers `json-file`, `local` and `none` only. The files have Bolt's own format. | [Log streams](../tests/api.rs), [timestamp replay and follow](../tests/api/log_timestamps.rs), [stored logs](../tests/api/stored_logs.rs) |
| Read recent native service output | [`bolt logs --tail N NAME`](services.md) and [`bolt compose logs --tail N [SERVICE]`](compose.md) return up to N lines per service. | Snapshot from retained output. A running supervisor must support the option. | [Service lifecycle](../tests/lifecycle.rs) |
| Watch and stop a service | Docker CLI filtered `events`, `kill -s` and `stop -t`. | The daemon keeps 256 recent container and volume events in memory. | [Signals](../tests/api/signals.rs), [events](../tests/api/events.rs) |
| Identify jobs by labels | Docker CLI `run --label`, inspect, list and event filters. All requested label conditions must match. [Label rules](api.md#find-containers-by-label) cover empty values and reserved event attributes. | Up to 64 keys and 8 KiB of compact JSON per container. Bolt stores labels supplied at creation. Images do not supply labels. [Volume labels](mounts.md#volume-labels) belong to the volume itself. | [Docker labels](../tests/api/labels.rs), [event history](../tests/api/events.rs) |
| Find failed jobs in a batch | Docker CLI `ps -a --filter exited=17`, repeated exit codes and [creation-order filters](api.md#names-and-list-filters) using `since` and `before`. Combine with labels or a result limit. | Each boundary refers to one retained container. Both boundaries are excluded. Removed jobs, including completed `--rm` jobs, are absent. | [Job history and Docker CLI](../tests/api/filters.rs) |
| Find jobs by image or port | Docker CLI [`ps` filters](api.md#names-and-list-filters) include `ancestor` for a local tag or image ID, `network` for a mode or network ID, `publish` for a live host port and `expose` for a container port. | Flattened images have no layer ancestry. A tag selects its current image ID. Port filters accept numbers or ranges, with `/udp` for UDP. Combining `publish` and `expose` matches either. | [Discovery filters](../tests/api/filters.rs) |
| Clean up a batch | Docker CLI [`container prune`](api.md#remove-completed-containers) accepts label inclusion, label exclusion and a creation cutoff such as `--filter until=24h`. | Only jobs with an observed exit are removed. Pruning discards logs and releases leases. Images, volumes and never-started jobs remain. The API always reports zero disk bytes reclaimed. | [Pruning and waiters](../tests/api/prune.rs), [shared artifacts](../tests/api/docker_flow.rs) |
| Run many short jobs | Concurrent API clients and native `bolt pool --size N --parallel M --runs R`. Each prepared worker runs one job. | Pools use one command and image, require offline networking and allow at most 64 workers. Automatic API [standby](api.md#standby-workers-for-sustained-offline-jobs) has separate eligibility and cleanup rules. | [Pool](../tests/pool.rs), [offline isolation and cleanup](../tests/api/offline.rs) |

### Docker client checks

On ARM64 Linux, Testcontainers for Node.js 12.2.3, Java 2.0.5, Go 0.45.0 and Python 4.15.0 started Alpine, transferred files both ways and executed commands through the Bolt socket. These checks ran with Ryuk enabled and with it disabled. [Sharing the API socket](api.md#let-a-container-control-the-engine) gives the cleanup container control of that engine. Use a dedicated test store. Java also uses label-filtered network cleanup when Ryuk is disabled.

The same setup ran a local shell workflow with `act` 0.2.99 and opened a bind-mounted workspace with Dev Containers CLI 0.93.0, including a post-create command and `exec`. These checks cover local images and a trusted workspace. They do not cover every action, extension or Compose project.

## Build, connect and persist services

| Workflow | What works | Boundary | Checks |
| --- | --- | --- | --- |
| Run an offline Docker Compose project | The plugin supports `ls`, `up -d`, `ps`, `logs`, `exec -T`, `run -T --rm` and `down` with [local images and a named volume](#run-a-docker-compose-project-offline). | Use `network_mode: none` for offline services. Use short `depends_on` for start order. Build, pull and health gating through the plugin remain unsupported. | [Real CLI and Compose check](../scripts/check-compose-discovery.sh), [project filters](../tests/api/labels.rs) |
| Publish a Docker Compose service | [`docker compose port`](#publish-a-web-service-with-docker-compose) shows the port assigned to a running service. | Publish on project networks or with `network_mode: bolt-loopback`, where each service has its own loopback. | [Local HTTP check](../scripts/check-compose-discovery.sh) |
| Check images before migration | [`bolt image check TAG [TAG ...]`](registry.md#check-image-compatibility-offline) reports startup issues as JSON without pulling or executing images. | Only checks local references, configured users and default commands. It does not test host mappings or file access. | [Image checks](../tests/registry.rs) |
| Reach other machines | `docker run IMAGE` joins the [default bridge](networking.md#use-the-default-bridge-with-docker) with outbound IPv4 TCP, UDP and `ping`. | Requires kernel nf_tables modules. No IPv6 or other IP protocols. Destinations see a connection from the host. | [Outbound traffic](../tests/api/outbound.rs) |
| Connect Docker services | [`docker network create`](networking.md#share-an-internal-bridge-with-docker), `ls`, `inspect`, `rm`, [`prune`](api.md#clean-up-unused-networks) and Compose networks support private DNS and aliases. `--internal` removes outbound access. | [Several networks](networking.md#join-several-networks) per container, also changed live. [Subnets, fixed addresses, links, DNS servers and bridge options](networking.md#choose-addresses-names-and-dns-servers). [Host and container networks](networking.md#share-a-network-with-the-host-or-a-container). No IPv6. Built-in modes isolate each job. | [Networks](../tests/api/networks.rs), [Addresses](../tests/api/addresses.rs), [Compose bridge](../examples/docker-bridge.yaml) |
| Clean up volumes | [`docker volume prune --all`](mounts.md#prune-volumes) accepts label filters and reports the reclaimed space. | Unused volumes are deleted with their data. Without `--all` only anonymous volumes are selected. | [Volume lifecycle](../tests/api/volumes.rs) |
| Launch a web service and worker | [Native Bolt Compose](compose.md) validates YAML, gates startup on dependencies and health, retries exits, supports `up --wait` and stops a stack with `down`. | Validate with `bolt compose config` first. `up` needs local image tags, accepts one project network and [refuses unsupported settings](compose.md#settings-that-bolt-cannot-run-yet). The example uses SQLite on a volume. A separate database service is a [roadmap test](roadmap.md). | [Compose lifecycle](../tests/compose.rs), [health and retries](../tests/lifecycle.rs), [counter stack](../examples/stack/check.py) |
| Validate project inputs | Native [`bolt compose config`](compose.md#compose-file-format) reads the Compose file format with variables, `.env`, profiles, [several files](compose.md#several-files), `extends`, `include` and all short forms, and prints the result as YAML or JSON. | `config` also accepts settings that Bolt [cannot run yet](compose.md#settings-that-bolt-cannot-run-yet) and prints a warning. `up` refuses them. | [Compose inputs and output](../tests/compose.rs) |
| Load and inspect images | `docker pull` and [`bolt pull`](registry.md) fetch from any registry with Docker's credentials, mirrors and proxy settings. `docker run` and `bolt run` pull a missing image. `bolt pull` also loads a single-image Docker or OCI archive, and `bolt import` a flattened rootfs. [`docker push`, `login`, `search`](registry.md#push-an-image), [`save` and `load`](registry.md#save-and-load-images) and `import` have the same names in Bolt. Docker CLI `image inspect` accepts a local tag, image ID or unique prefix of at least 12 digits. | Pulls and pushes cover one tag at a time. A deferred pull downloads the whole image on first use. Use Linux images for the host architecture and a supported user. | [Pulls](../tests/pull.rs), [pushes](../tests/push.rs), [archives](../tests/images.rs), [registry](../tests/registry.rs), [image settings](../tests/defaults.rs) |
| Free disk space | Docker CLI and native [`rmi`, `image prune`, `history` and `system df`](registry.md#remove-images-and-free-disk-space). Equal layers are stored once and stay until the last image that needs them is gone. | Running and stopped containers keep their image. A prune refuses to run during a pull, load or build. `system df` does not measure containers. | [Removal](../tests/images.rs) |
| List local images | Docker CLI [`image ls`](docker-cli.md#list-and-tag-local-images-through-the-docker-cli) supports `reference` and `dangling` filters. Native `bolt image ls` lists local tags. | The API lists only tagged images and omits sizes and upstream creation times. Image scans for listing, `info` and ID lookup stop at 256 tags or 2 MiB of matching metadata. | [Image listing](../tests/api/image_list.rs) |
| Add a local image tag | Docker CLI [`image tag`](docker-cli.md#tag-a-local-image) accepts a local name, image ID or unique ID prefix of at least 12 hex digits. An omitted destination tag defaults to `:latest`. Native [`bolt tag SOURCE TARGET`](registry.md#tag-a-local-image) uses exact names. | Both require a downloaded or imported source and an unused destination. [Full names](registry.md#name-an-image) with a registry and namespaces are accepted. | [Docker tagging](../tests/api/image_list.rs), [tag publication](../tests/registry.rs) |
| Build a Dockerfile | [`bolt build`](build.md) and native `bolt compose build` use Bolt's own builder, with multiple stages, heredocs, `.dockerignore`, `RUN --mount`, secrets, SSH agents, other platforms, a cache that can move between machines, and parallel stages. Files, owners, modes, startup settings and history match Docker's builder in [comparison builds](build.md#compared-with-docker). | Registry caches need an existing BuildKit daemon and `buildctl`. Docker clients build through [Buildx or the classic endpoint](docker-cli.md#build-an-image-through-the-docker-api). Through Buildx, `--push`, OCI archives and cache exports are refused. Output is a native local tag. | [Builder tests](../tests/native_build.rs), [options and BuildKit test](../tests/build.rs), [Docker client tests](../tests/api/build.rs) |
| Watch a container's health | [`--health-*` options](api.md#check-the-health-of-a-container), `docker ps --filter health=`, the log in inspect and `health_status` events. | Checks are not reported as exec events. | [API health checks](../tests/api/health.rs) |
| Persist data | Named local volumes and binds of Linux directories and [single files](mounts.md#mount-a-single-file) via Docker CLI or native Bolt. The API owner must [grant bind access](api.md#share-a-host-directory). | Mounts require Linux 5.12 or newer. Empty volumes [start with the image's files](mounts.md#start-a-volume-with-files-from-the-image). [Anonymous volumes](mounts.md#let-a-container-have-its-own-volume) go with `--rm` and `rm -v`. `--volumes-from`, volume subpaths and [`rslave` propagation](mounts.md#host-mounts-inside-a-source) work. `shared` propagation needs host privileges and is refused. The [API socket](api.md#let-a-container-control-the-engine) needs a grant. [`--tmpfs`](mounts.md#keep-files-in-memory) keeps files in memory. No volume drivers beyond local. | [API mounts](../tests/api/mounts.rs), [API volumes](../tests/api/volumes.rs), [native mounts](../tests/mounts.rs) |
| Name a host folder or NFS export | [`volume create -o type=none -o o=bind -o device=/path`](mounts.md#show-a-host-folder-as-a-volume), `volume-opt` in `--mount` and `DriverOpts` in the API. | API servers need a bind grant for the folder. [NFS](mounts.md#nfs) works only for exports that the host has mounted, because Linux does not let a rootless program mount them. No `type=tmpfs`, `size` or other filesystems. | [Driver options](../tests/volume_options.rs), [grants](../tests/api/volume_options.rs) |
| Require existing project data | Native Bolt Compose accepts [`external: true`](compose.md#external-volumes) with an optional `name`. Without `name`, Bolt looks up the declaration key without a project prefix. | The volume must exist in the local Bolt store. A missing reference stops `up` before any build or launch. Retries never create the volume. Use `:ro` for read-only access. | [External volume checks](../tests/compose.rs) |
| Identify persistent caches | Docker CLI and native Bolt both support [`volume create --label project=demo`, `volume inspect` and `volume ls --filter label=project=demo`](mounts.md#volume-labels). | Reusing a name preserves its labels. All label filters must match. Native listing accepts only label filters. The API also supports name, driver and dangling filters. | [API volume labels](../tests/api/volumes.rs), [native volumes](../tests/mounts.rs) |
| Publish ports | Docker CLI `-p`, `-P` and `docker port` with [addresses, ranges, free ports and UDP](api.md#publish-a-port). | No SCTP. `-P` covers ports named with `--expose`, not those that an image declares. | [Port assignment and release](../tests/api/ports.rs), [relay failure](../tests/api/relay.rs) |
| Connect services by name | [Native networking](networking.md) provides one private bridge with DNS aliases. Opt in to outbound IPv4. | Requires nested namespaces. Multiple named networks and per-service membership across them remain unsupported. | [DNS, routes and isolation](../tests/network.rs) |
| Pause, update and monitor | Docker CLI [`pause`, `unpause`, `update`, `stats` and `top`](api.md#pause-a-container) on API containers, with or without limits. | Pause and update need cgroup v2 delegation. Without a cgroup, memory in `stats` leaves out tmpfs files and cached pages. `top` supports `-ef`, `aux` and `-o`. | [API tests](../tests/api/limits.rs) |
| Limit a job | Memory, swap, CPU, cpuset, task, ulimit and `/dev/shm` [limits](limits.md) with Docker's options. Memory, CPU time and task limits need no setup in a systemd user session. Unsupported requests fail before payload execution. | No limits by default. Needs cgroup v2. CPU sets need the [cpuset controller](limits.md#set-up-a-host), which systemd does not delegate by default. Ulimits cannot exceed the account's hard limits. Block I/O, kernel memory and real-time CPU limits are unavailable. | [Delegation](../tests/limits.rs), [limited exec](../tests/exec.rs) |
| Save a prepared workspace | [`bolt snapshot` and `bolt clone`](snapshots.md) save files after a successful command and branch the immutable image. | Capture writes a complete flattened archive. It cannot include mounts, live process memory or open connections. | [Capture and branching](../tests/snapshot.rs) |

Use a dedicated unprivileged Linux account with trusted images and callers. Socket access allows control of every API job and all granted directories. Bolt has no independent isolation audit. Review the [security policy](../SECURITY.md) and [host checklist](operations.md) before deployment. On Apple silicon, the [Mac app](macos.md) includes a Linux VM with a [private Docker API socket](macos.md#use-docker-tools-on-the-mac). The app can also run disposable guests or connect to an existing Lima instance.

## Run a Docker Compose project offline

Start [the Bolt API](api.md#run-a-job) with a trusted Alpine root filesystem imported as `local:demo`. On Linux, use the Docker CLI and Compose plugin from a second terminal in the repository root. Choose an unused project name and volume. The [example](../examples/compose-offline.yaml) writes a marker to the project’s `cache` volume.

```bash
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
offline() {
  docker --host "unix://$socket" compose -p bolt-lifecycle -f examples/compose-offline.yaml "$@"
}
offline up -d --pull never --no-build
offline ps
offline logs --no-color
offline exec -T reader cat /data/status
offline run -T --rm --no-deps --pull never reader cat /data/status
offline down -t 1
```

Look for `writer-ready` and `reader-ready`. The writer starts first. The reader mounts the same volume read-only and waits for the file because startup order alone cannot guarantee readiness. The two `cat` commands print `bolt-ready`, first inside the running reader and then in a temporary container. Neither service needs a network. Repeating `up` with the same configuration reuses the running containers.

Both example processes sleep for five minutes after printing their messages. They stop earlier if you run `down` or shut down the Bolt server. The named volume `bolt-lifecycle_cache` survives both operations. For service DNS, [declare an internal default network](networking.md#share-an-internal-bridge-with-docker). Bolt rejects Docker’s implicit outbound network. Use [native Bolt Compose](compose.md) for health checks and restart policies.

## Publish a web service with Docker Compose

With the same Linux server and Alpine tag, run the [localhost example](../examples/compose-localhost.yaml). Use an unused project name. An offline setup job writes a message to the `site` volume. The web service depends on that job with `condition: service_completed_successfully`, mounts the result read-only and listens on port 8080 in the Bolt-specific `network_mode: bolt-loopback`. Bolt assigns an available TCP port on the Linux host.

```bash
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
local_web() {
  docker --host "unix://$socket" compose -p bolt-localhost -f examples/compose-localhost.yaml "$@"
}
local_web up -d --pull never --no-build --wait --wait-timeout 10
address=$(local_web port web 8080)
curl --noproxy '*' --retry 3 --retry-connrefused -fsS "http://$address/"
```

Expect `hello Bolt`. With no health check, `--wait` confirms that the process is running. The HTTP request verifies that it can serve traffic. The web service runs until it exits, you take the project down or the server stops. The named volume `bolt-localhost_site` survives `down`. Running the setup job again overwrites the example message.

Use `local_web restart -t 1 web` to [restart the web service in place](api.md#restart-a-container). Query the port again after restart. To repeat setup with fresh container files, recreate the containers. This replaces their IDs and can assign a different host port. Keep persistent data in named volumes or approved bind mounts. The following commands recreate the demo, check the new endpoint and stop the project.

```bash
local_web stop -t 1 web
local_web up -d --force-recreate --pull never --no-build --wait --wait-timeout 10
address=$(local_web port web 8080)
curl --noproxy '*' --retry 3 --retry-connrefused -fsS "http://$address/"
local_web down -t 1
```

A binding without an address [accepts connections from other machines](api.md#publish-a-port), as with Docker. Other users of the same Linux host may be able to reach the published port. For a shared network between services, see the [Docker Compose bridge example](networking.md#share-an-internal-bridge-with-docker).

## Verify Docker Compose offline

This check uses an existing Linux Bolt binary, a real Docker CLI and the Docker Compose plugin. It requires an unprivileged x86-64 or ARM64 Linux host that can run rootless Bolt jobs, Bash, Python 3, gzip, GNU coreutils and iproute2. The bridge test needs nested namespaces and kernel bridge and veth support. Supply the native Alpine 3.22.8 minirootfs **tar.gz** used by the [pinned fixture](../bench/alpine.sh). The check verifies its SHA-256 before importing it and never downloads a replacement.

Run from the repository root after building Bolt.

```bash
BOLT_BIN="$PWD/target/release/bolt" \
BOLT_FIXTURE="/path/to/alpine-minirootfs-3.22.8-$(uname -m).tar.gz" \
  bash scripts/check-compose-discovery.sh
```

The offline, localhost and internal bridge checks passed on Linux ARM64 with Docker CLI 28.5.1 and 29.10.2, each paired with Compose 2.40.3, 5.1.1 and 5.8.1. Linux CI uses Compose 5.1.1.

The script starts an isolated Bolt store and Unix socket. It supplies a fresh Docker configuration and targets that socket explicitly for every Docker command. Set `BOLT_TEST_DOCKER_CLI` to select a particular Docker binary. For a plugin installed only in your home directory, set `BOLT_COMPOSE_PLUGIN` to the plugin executable. The check does not read the active Docker context, start a VM or require a Docker daemon.

The [bridge project](../examples/docker-bridge.yaml) checks service and alias lookup, published HTTP, in-place restart and network cleanup. Set `BOLT_TEST_USERMAP=1` on a [configured host](registry.md#run-as-a-non-root-user) to run the two services as different users and check file ownership after restart.

The fixture uses `docker run` to assign Compose metadata to jobs in two projects and adds an unrelated job bearing only a project label. It checks that `docker compose ls` excludes the unrelated job and that `docker compose ps` selects the right container IDs, names, states and exit status for one project. The localhost check verifies the HTTP status and body before and after a forced recreation and checks that the web container ID changed. The script stops the temporary daemon and removes its store on exit. It also runs the two-service example, checks that a second launch reuses the same containers, reads both logs, tests `exec` and a disposable `run`, and verifies that the data and unrelated jobs survive `down`. For the native project lifecycle, use the separate [web stack check](../examples/stack/README.md).

## MCP Code Mode

[MCP Code Mode](mcp.md) lets agents combine operations across these interfaces. The bundled server keeps native, Compose and API records separate. It does not require Docker Engine.
