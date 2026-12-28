# Changelog

## 0.3.0-dev.34 · Prerelease

- Browse Logs, Inspect, Network and Storage for a selected container on [Mac](docs/macos.md) and [Windows or Linux](docs/desktop.md). Check which runtime manages it and what survives a stop before taking action.
- On Mac, filter native and API containers in one list. Bolt checks the selection and process again before it acts on a confirmed container change. On Windows and Linux, review the network mode, mounts and storage lifetime in the Docker API window.
- [Readiness checks](docs/kubernetes.md) enforce the timeout across the entire HTTP attempt. A stalled request reports which stage timed out.
- Use `macos/check-endurance.py --watch` after the first probe to monitor a seven-day run and verify the completed log automatically.
- [Release checks](docs/releasing.md#stable-release-checks) can compare lab and endurance evidence with the tested Mac app. Check a running endurance log without contacting its VM.
- Windows stable builds check for embedded Authenticode signatures on the binaries and installer. A catalog signature alone fails verification.
- [Mac verification](docs/releasing.md#verify-the-downloaded-mac-zip) distinguishes package integrity from a quarantined browser download. [Windows verification](docs/windows.md#signing-a-stable-windows-release) checks the installed file list and optional restart registration.
- Database rehearsals check that writes to restored backups stay out of upgraded stores. Linux and Windows now use dev.33 as the default previous release.
- The dependency audit checks pinned Desktop wheels against PyPI for missing hashes, withdrawn files and active advisories.

## 0.3.0-dev.33 · Prerelease

- Start, stop and restart [Docker API containers in Linux and Windows Desktop](docs/desktop.md#inspect-docker-api-containers). Bolt verifies the full container ID and checks for state changes before acting.
- Preview a [native Compose build](docs/compose.md#override-build-settings) as Bake JSON with `bolt compose build --print`. The preview includes resolved build arguments. Check the output before sharing it.
- Set up to three [DNS servers per service](docs/compose.md#networking) on an outbound native Compose bridge. Private bridges stay isolated. Docker API bridge DNS now rejects IPv4 link-local resolvers, including IPv4 addresses mapped into IPv6.

- Verify effective [CPU and memory node placement](docs/limits.md) at startup and on updates, rejecting grants outside the requested set.
- Set `domainname` per service in [native Compose](docs/compose.md). Override builds with `bolt compose build --pull`, `--no-cache` or `--build-arg` without editing the project.
- Inspect Docker API health, restarts and resource limits in [Linux and Windows Desktop](docs/desktop.md#inspect-docker-api-containers) or with `bolt container status` in the Linux runtime.
- Retry smaller socket writes in the [Mac guest](docs/macos.md#use-docker-tools-on-the-mac) and stop retrying after sustained buffer exhaustion.
- Request a snapshot of the last 100 lines of Docker API logs from Linux or Windows Desktop, or use `bolt container logs` with the full API ID on Linux. The display is limited to 32 KiB.
- Configure per-service `dns_search` and `dns_opt` on a [native Compose bridge](docs/compose.md). Custom servers require outbound access.
- Set CPU quotas, periods, shares, CPU placement and swap limits in [native Compose](docs/compose.md#cpu-time-placement-and-swap). Docker clients can remove a CPU quota with `docker update --cpu-quota=-1`.
- Inspect a local Dockerfile’s [build arguments and mount requirements](docs/build.md#inspect-build-inputs-with-buildx) with `docker buildx build --call=outline .` without executing any steps.
- Rebuild selected stages with [`bolt build --no-cache-filter`](docs/build.md#rebuild-selected-stages-with-bolt) or `build.no_cache_filter` in Bolt Compose.
- List Docker API containers with `bolt container ls -a` on Linux. The [Linux and Windows Desktop view](docs/desktop.md#inspect-docker-api-containers) can filter the list by state, port or Compose project and copy container IDs.

## 0.3.0-dev.32 · Prerelease

- Filter `docker image ls` by image labels and request shared layer sizes with [the image list API](docs/docker-cli.md#list-and-tag-local-images-through-the-docker-cli).
- Configure [native Compose](docs/compose.md) services with static `extra_hosts`, memory reservations, `ulimits`, `shm_size` and individual `stop_grace_period` values.
- On Linux and Windows, [filter native desktop services](docs/desktop.md) by state, health, ID prefix or published port.
- Rebuild specific Dockerfile stages with [Buildx](docs/build.md) `--no-cache-filter`. List local stages without running them using `docker buildx build --call=targets .`.
- Prepare a clean unsigned Windows MCP template before embedding the server. [Windows release signing](docs/windows.md#signing-a-stable-windows-release) still requires a publisher certificate and a timestamp.

## 0.3.0-dev.31 · Prerelease

- Check the [downloaded Mac ZIP](docs/releasing.md#verify-the-downloaded-mac-zip) against the signing record and validate complete seven-day logs offline.
- Add [`bolt jib`](docs/macos.md#build-native-java-images-with-jib) to request native ARM64 Java images for a Maven build or script on Apple Silicon. Ordinary builds are unchanged.
- Check all 14 [first responses and teardowns](docs/releasing.md#check-the-first-response-in-all-14-environments) independently of the reported totals. Test PostgreSQL recovery with both packaged Linux architectures and verify installed Windows payloads against the approved ZIP.

- Verify desktop dependencies against pinned wheel hashes and include the MCP lockfile in scheduled audits. Added a [Windows acceptance check](docs/windows.md) for the signed installer and installed payloads.
- Keep Linux and Windows Desktop usable after pulling a Docker image by registry path or digest. Display those names in Mac service lists. The Windows upgrade check now covers a store with PostgreSQL pinned by digest.
- On Windows, close the WSL guest input before waiting for shutdown, distinguish a missing control pipe from a failed request and recover interrupted runtime setup. The [Windows release guide](docs/windows.md#signing-a-stable-windows-release) covers the new optional signing path.
- Check the first application response separately from recovery with [the loopback readiness probe](docs/operations.md#local-services). The result includes status and timing without response bodies.
- Release TCP ports when a container is removed during startup, even if another process holds a copy of the listener. On shared bridges, close only the removed service’s listeners.
- On macOS, signal port release explicitly when a container exits and check for removal even under continuous traffic. If a stop request goes unanswered, `bolt engine restart` now verifies shutdown and retries once before reporting a failure.
- Keep the bundled Alpine archive readable by offline Mac jobs even when the build cache is private.
- Accept the offline `--pull never` policy for Mac MCP jobs and services. The guest still rejects requests to download missing images through these commands.

## 0.3.0-dev.30 · Prerelease

- Restore missing ownership records for the matching bundled `alpine:demo` image when Bolt Linux starts on a Mac. Keep custom tags and deferred pulls intact.
- Tell Docker clients when an older image needs to be imported or pulled again to run as a non-root user.

[Mac integration report](results/0.3-dev.30/) · All 14 local environments reached readiness and released the checked ports on teardown. Eight of 13 first product requests returned HTTP 502. All 13 later succeeded, two in separate runs. See the [Mac MCP launch limitation](docs/mcp.md#choose-permissions) before enabling jobs.

## 0.3.0-dev.29 · Prerelease

- Keep the original Linux architecture when loading a single Docker image from a build tool such as Jib.
- Accept unique 12-character Docker container IDs for lifecycle commands, including cleanup with `docker rm -f`.
- Keep existing bridges online when K3s loads bridge filtering on Mac. Support guest access to fixed local TCP ports and local registry aliases under `*.localhost`.
- Accept docker-java’s null driver and mount defaults and identify socket-mounted controllers through `container=bolt`. Existing values take precedence.
- Prepare delegated cgroups and user namespace defaults for [privileged K3s nodes](docs/kubernetes.md#docker-api-nodes) started through the Docker API.
- Retry temporary Windows file locks while packaging MCP and enforce Windows lint checks in CI.

## 0.3.0-dev.28 · Prerelease

- [Mount the engine socket on macOS](docs/macos.md#let-a-trusted-container-control-bolt) for trusted tools that manage sibling containers. The grant defaults to off and expires when the VM stops. Even a read-only socket gives full engine control.
- Support non-root controllers with the socket group and accept docker-java’s null `containerConfig` on network attachment. Floci 2.2.0 created a Valkey sibling and passed SET and GET with `container=bolt`.
- Combine directory sync requests with mount cleanup and limit bursts of closing threads on Linux. [Pre-release source measurements](results/c9d92a9/) showed lower 6,400-job p99 in six matched pairs against dev.27. Stalls over 10 ms increased from 114 to 176 out of 38,400 jobs.
- Route image pulls for clients pinned to Docker API v1.24 through v1.43. They now receive the same pull result as v1.44 clients, including the specific error if a layer cannot be extracted.

## 0.3.0-dev.27 · Prerelease

- Verify [resumed layers](docs/registry.md#interrupted-pulls) before extraction. If the saved part is damaged, Bolt downloads the layer again once. Short reads at the start of a layer no longer hide its compression format.
- Return an HTTP error and a JSON message when a Docker API pull fails during download or extraction. Successful pulls send the layer summary and digest after publication. Push and build progress still streams live.
- Report extracted image size in bytes in [`docker image inspect`](docs/docker-cli.md#list-and-tag-local-images-through-the-docker-cli). Older stores can fill in missing sizes on first inspection.

## 0.3.0-dev.26 · Prerelease

- [Published ports of the Mac engine](docs/macos.md#publish-ports) open on the Mac: TCP and UDP, IPv4 and IPv6, ranges and `-P`. A port that another Mac program uses fails the start, as with Docker.
- [Build from a Git checkout](docs/docker-cli.md#build-an-image-through-the-docker-api) without disabling Buildx Git metadata. Bolt ignores the source hints. Cached builds can reuse digests of recent files in contexts only Bolt writes.
- [Save the default builder](docs/build.md#choose-the-builder) with `bolt builder use auto`, `native` or `buildkit`. An explicit `--builder` overrides it for one build.
- Show missing image sizes in `docker image ls`, accept null health check timings from the Python SDK and report Mac import read failures promptly.
- Reach [Kubernetes LoadBalancer services](docs/kubernetes.md#reach-services-from-the-host) on localhost. The new [bolt node serve](docs/kubernetes-node.md) command provides CRI v1 version, status and selected image operations. Pod and container calls remain unsupported.
- Adjust worker reuse and filesystem cleanup during sustained offline jobs. See the [source measurements and remaining p99 tradeoffs](docs/benchmarking.md#source-build-04fa30f). These measurements predate the release binaries.

## 0.3.0-dev.25 · Prerelease

- Support [label-filtered network cleanup](docs/api.md#clean-up-unused-networks) for Docker clients, including Testcontainers for Java when Ryuk is disabled.
- Retry the exclusive store lock when a helper exits during recovery. A running server still owns the store exclusively.
- Copy images from Bolt's store into the cluster with [`bolt k8s load`](docs/kubernetes.md#use-images-from-bolt), straight into the node without an archive on disk.
- Run a [local Kubernetes cluster](docs/kubernetes.md) with `bolt k8s start`. It is one k3s node in a container without root access, with a `bolt` context for `kubectl`.
- Copy images and volumes from Docker Desktop, OrbStack or Kiri on a Mac with [`bolt import`](docs/registry.md#copy-from-an-engine-on-a-mac), which reads them on the Mac and streams them into Bolt's Linux engine.
- Bolt's API socket accepts images and volumes for [`bolt import` on a Mac](docs/api.md#import-images-and-volumes), through its own routes under `/bolt/import/`.
- Use the [SSH agent of the Mac](docs/macos.md#use-the-ssh-agent-of-the-mac) in containers that mount its socket.
- Connect a container to [several networks](docs/networking.md#join-several-networks), also while it runs, with `docker network connect` and `disconnect`. Each API network now has its own subnet, and containers can share an alias.
- `bolt scan` reads every layer again, and builds use every layer of their base images. In 0.3.0-dev.23 both could see an image with several layers as one layer, once the tree that starts use was ready: a scan then missed removed files, and a build could fail with "the image config does not match its layers".
- `bolt domains serve` opens containers at [`http://NAME.bolt.localhost`](docs/networking.md#open-containers-by-name-in-a-browser) and over HTTPS, with no change to the system. `bolt domains certificate` prints the certificate to trust.
- `docker build` works through Bolt's socket, [with Buildx and with the classic endpoint](docs/docker-cli.md#build-an-image-through-the-docker-api). It runs on Bolt's own engine and starts no BuildKit container.
- Builds accept [`--build-context` and `--add-host`](docs/build.md#options-and-limits), and Docker clients can also lend SSH agents with `--ssh`.
- `ADD` in a Dockerfile downloads from [addresses and Git repositories](docs/build.md), with `--checksum`, `--unpack` and `--keep-git-dir`, and unpacks zstd, xz and bzip2 archives. `COPY` supports `--parents` and `--exclude`.
- Bolt downloads, starts and stops [BuildKit](docs/build.md#what-buildkit-is-still-used-for) on its own for the few builds that still need it. It runs without root and stops after five idle minutes.
- `bolt build` takes its context [from standard input, an address or a Git repository](docs/build.md#build-without-a-local-directory) too.
- Set the CPUs, memory, swap and disk size of the Mac engine with [`bolt engine set`](docs/macos.md#size-of-the-linux-vm). New Linux disks are sparse 64 GiB files that keep 2 GiB of the Mac free; existing disks grow when you choose a larger size.
- Choose [addresses, names and DNS servers](docs/networking.md#choose-addresses-names-and-dns-servers) for Docker networks: `--subnet`, `--ip-range`, `--gateway`, `--aux-address`, `--ip`, `--mac-address`, `--link`, `--gw-priority`, `--dns`, `--dns-search`, `--dns-option`, `--add-host`, `--domainname` and Docker’s bridge options.
- Containers reach services on the host as [`host.docker.internal`](docs/networking.md#reach-a-service-on-the-host). Services on the host’s loopback stay private.
- Start a container on [the host’s network or that of another container](docs/networking.md#share-a-network-with-the-host-or-a-container) with `--network host` and `--network container:NAME`.
- Give a container a [local name](docs/networking.md#open-containers-by-name-in-a-browser) of its own with the label `bolt.domain`, and save the ports of the router with `bolt domains set`.
- The API server keeps answering while the kernel holds a killed process, for example because of a dead network mount. It used to wait for that process.
- `docker start` succeeds for a container that already runs, as in Docker. It failed with "already started".
- Fix: volumes sent through the [import routes](docs/api.md#import-images-and-volumes) failed with "joining the mapped user namespace: Invalid argument" when the server kept its namespace record in the store, as on the Mac and on Linux hosts without `/run/user/UID`. Files of other container users now keep their owners there.
- `bolt build -o DIR` and `docker build -o DIR` [store the files of a build](docs/build.md#get-files-instead-of-an-image) in a directory or a tar archive instead of an image.
- `build` in a Compose file supports [remote contexts, inline Dockerfiles, secrets, SSH agents, labels, more tags, extra contexts and hosts](docs/compose.md#compose-file-format), and images of other services as contexts.
- Builds open private Git repositories over SSH [with your agent](docs/build.md#files-from-an-address), as the context and in `ADD`.
- After Linux on the Mac wakes from sleep, containers get the right time from their first command. Before, the first commands could see the time at which Linux fell asleep.
- More real Docker clients work unchanged: Testcontainers for Java, Node.js and Go, dockerode, the Python and Go SDKs. Bolt accepts the empty or obsolete fields they send (`PortSpecs`, `DiskQuota`, `LxcConf`, an empty `authconfig`, an empty or negative log `tail`, `limit=-1`, `trunc_cmd`, exec requests with nulls, a repeated network ID). `docker version` reports Docker Engine 25.0.0, the release of API 1.44, so that clients which compare versions accept Bolt; Bolt's own version stays in `BoltVersion` and the components. An exec started with a different `Tty` than it was created with keeps its terminal and frames its output as the start asked, as in Docker.
- The Mac app shows [Docker containers by Compose project, images, volumes and networks](docs/macos.md#docker-containers-in-the-app), with start, stop, restart, remove and recent output. A menu bar item shows the state of Bolt Linux and starts or stops it.
- Push images with `bolt push`, save credentials with `bolt login` and find images with `bolt search`. Docker clients can [do the same](docs/registry.md#push-an-image) through the API.
- Remove images with [`bolt rmi` and `bolt image prune`](docs/registry.md#remove-images-and-free-disk-space), move them as archives with `bolt save` and `bolt load`, and see their steps and disk space with `bolt history` and `bolt system df`. Docker clients can do the same, list image dates and sizes, and move existing tags.
- Start API containers again after they exit or the server restarts with [`docker run --restart`](docs/api.md#restart-policies).
- Keep [container logs on disk](docs/docker-cli.md#retention-and-delivery), also across server restarts, instead of the last 256 KiB in memory. Limit them with `--log-opt max-size` and `max-file`, and print labels and variables with `docker logs --details`.
- Find API containers and internal networks again [after a server restart](docs/api.md#containers-after-a-server-restart), with their files and last exit status. Container files are on disk instead of in memory until you remove the container. Only one server can use a store at a time.
- [Copy files](docs/docker-cli.md#copy-files-and-compare-a-container) into and out of containers with `docker cp`, also while they are stopped. Compare a container with its image with `docker diff` and save its files with `docker export`.
- A server restarted after a copy into a container that never ran could lose the copied files: the container's record did not name them if the server saved it while the copy was still creating them. Files copied into a created or stopped container are not synced to disk, as with Docker.

## 0.3.0-dev.24 · Prerelease

- A mount or image volume whose target resolves to the container's root is refused with a clear error, as Docker refuses `/`.
- [Run one large model across three computers](mesh/README.md#run-a-large-model-on-three-computers) in Bolt Desktop. Import quantized GGUF files or download pinned Qwen models, verify devices with pairing codes, check available capacity and split layers automatically. GPU projections support Metal, OpenCL and CUDA. The optional [loopback API](mesh/docs/api.md) supports multi-turn chat and streaming.
- The managed Mac VM runs [x86-64 Linux programs](docs/macos.md#run-x86-64-images) if Rosetta is installed.
- Lend cache directories, secrets, SSH agents and files to single build steps with [`RUN --mount`](docs/build.md#mounts-for-one-step). Secrets never reach the image, the cache or the history.
- `bolt build` also accepts several tags, `--platform`, `--label`, `--network none`, `--quiet`, `--iidfile`, a Dockerfile on standard input and [a cache directory](docs/build.md#move-the-cache-between-machines) that other machines can use.
- A refused upload larger than 4 MiB, such as a big `docker import` on a busy machine, could still end with "broken pipe". Clients now get time to read the reason.
- Privileged containers can [manage cgroups below their own](docs/limits.md), so that programs such as systemd run in them, and get every controller that the host delegates. Commands that `exec` starts while such a container divides its cgroup are retried for up to 200 ms.
- On Btrfs, XFS and other file systems that share blocks, files of images with several layers show one link inside containers, as in Docker. On ext4 they show more, which [tar, rsync, dpkg, apk, pip, npm and git handle as in Docker](docs/registry.md#link-counts-differ-from-docker-on-some-file-systems).
- Linux [sleeps when nothing uses it](docs/macos.md#sleep-when-unused) and wakes for the next command. Needs macOS 14 or later.
- Publish [UDP ports, port ranges and addresses other than localhost](docs/api.md#publish-a-port), also with `-P`. **Through the Docker API, `-p 8080:80` now accepts connections from other machines, as with Docker.** Use `bolt serve --publish-ip 127.0.0.1` to keep such ports local. Native `bolt run` and `bolt compose` still publish on localhost unless you name an address.
- Long command lines in Docker’s process list now show the beginning of the command. Linux guest ID mapping helpers match the distribution’s behavior.
- Pausing a container with hundreds of processes no longer holds up other API clients. The kernel's work moves to a short-lived helper process.
- Connect a container to [several networks](docs/networking.md#join-several-networks), also while it runs, with `docker network connect` and `disconnect`. Each API network now has its own subnet, and containers can share an alias.

## 0.3.0-dev.23 · Prerelease

**Security release. Upgrade from 0.3.0-dev.21 and 0.3.0-dev.22.** A malicious image that those versions pulled or loaded could change the permissions of files that the user owns. See the [security advisory](https://github.com/maqalaqil/bolt/security/advisories/GHSA-24rv-jprh-pp9g).

- Unpacking an image changes directory permissions only inside the image.
- Define [health checks](docs/api.md#check-the-health-of-a-container) with Docker's `--health-*` options and Compose. `docker ps`, its `health` filter, inspect and events report the results.
- Requests on an open connection to a published port no longer wait 40 ms at random. This affected about one request in 20 to a web server that sends its answer in two parts.
- Containers started through the Docker API join a [default bridge](docs/networking.md#use-the-default-bridge-with-docker) with outbound access unless they select a network. `docker network create` and Compose networks are outbound unless marked internal. Use `--network none` to stay offline.
- Bridges and outbound networks no longer use iproute2 or slirp4netns. Bolt configures them itself. Outbound networks need the kernel’s [nf_tables modules](docs/networking.md#enable-outbound-access) instead of TUN.
- Mount [Mac folders](docs/macos.md#share-mac-folders) into containers. Files keep your account as owner and Linux file watchers see changes made on the Mac.
- Pulls [wait and continue](docs/registry.md#request-limits) when a registry answers that it gets too many requests or is not available. If it asks for hours of patience, they fail at once and say so.
- Services of `bolt run -d` and `bolt compose` run the [health check and use the stop signal](docs/services.md#health-checks-and-restarts) of their image. `--no-healthcheck`, `--stop-signal` and `stop_signal` change that.
- Containers use the [volumes, health check, stop signal, labels and ports](docs/registry.md#volumes-ports-labels-and-checks-of-an-image) that their image declares. Pull or build images again to add them. Redis or PostgreSQL then keep their data in a volume of their own, also with a read-only root.
- [Pause, update and monitor](docs/api.md#pause-a-container) API containers with `docker pause`, `unpause`, `update`, `stats` and `top`. They also work for containers that started without limits. Each API container gets a cgroup of its own with the memory and io controllers, which costs 5.3 to 13.4 percent of `bolt serve`'s container starts per second ([why](docs/limits.md)).

## 0.3.0-dev.22 · Prerelease

- Bring images and volumes from Docker Desktop, OrbStack or Kiri with [`bolt import`](docs/registry.md#copy-images-from-docker-orbstack-or-kiri). The other engine keeps its copy.
- Images share [equal layers](docs/registry.md#check-image-compatibility-offline) on disk, and their layers extract in parallel. Images from earlier versions keep working unchanged. **If you go back to an earlier version**, it still runs its own images, but you must [load or pull again](docs/operations.md#images-after-a-rollback) what this version stored.

## 0.3.0-dev.22 · Prerelease

- Reduce long [offline API starts](docs/api.md#standby-workers-for-sustained-offline-jobs) on kernels where a fresh offline network has only loopback. After sustained demand and repeated costly starts, Bolt can prepare up to four single-use workers without pacing admission. It checks available resources before preparing workers. Use `bolt serve --no-standby` to opt out.
- See earlier results of an image with [`bolt scan --history`](docs/registry.md#scan-an-image-for-vulnerabilities), without scanning again.
- [Repeat container benchmarks](docs/benchmarking.md) on fresh Linux ARM64 VMs with CPU idle checks. Measure each API phase separately to investigate slow requests.

## 0.3.0-dev.21 · Prerelease

- The API and Compose keep serving other requests while the systemd user manager sets up [resource limits](docs/limits.md).
- Open [Mesh](mesh/README.md) in Bolt Desktop on macOS, Windows and Linux to run the bundled story model offline or split compatible models across up to eight devices. Sharing and GPU acceleration are off by default. Each worker must approve its peers and grant permissions.
- Start services with [Compose profiles](docs/compose.md#profiles) using `bolt compose --profile debug up`.
- `bolt run` accepts `-i`, `-t` and `-it`, as in Docker. A job in a terminal finds `TERM=xterm` unless you set another value, so that editors work.
- Give containers ten seconds to stop by default, as in Docker, instead of one. This applies to `docker stop`, `bolt stop`, `bolt compose down` and to stopping the server, which used to kill its containers. Set another time with `--stop-timeout` or `-t`.
- `docker exec` works as soon as `docker run -d` or `docker start` returns. It could fail with "still starting".
- Keep all output of `docker run` and `docker attach` when the client reads slowly. The container waits, as in Docker, instead of losing output.
- Write as much as the machine allows instead of 128 MiB per container. Set a limit with [`--scratch-mb`](docs/limits.md#limit-the-writable-layer).
- Remove or replace directories of an image on Linux before 6.6, where it failed with an I/O error. LocalStack 3.8 was affected.
- Resolve `localhost` and the container's hostname in every [connected container](docs/networking.md), and use `/dev/shm` as any user.
- Run images built from scratch and distroless images without `/bin`, `/dev`, `/proc` or `/tmp`.
- `bolt compose` merges [several files](docs/compose.md#several-files) from repeated `-f` options, `COMPOSE_FILE` and `compose.override.yaml`, and supports `extends`, `include`, `!reset` and `!override`.
- Use [full image names](docs/registry.md#name-an-image) such as `registry.example:5000/team/app:v1` in every command, Compose file and Docker client. Docker Hub spellings share one entry.
- Accept the [unset options](docs/api.md#unset-fields) that the Docker CLI, Compose and the Docker SDKs send with every container, also from a terminal and with `--platform` for the host's architecture. Options that Bolt lacks return an error with their name. Clients can ask for any Docker API version from 1.24 to 1.44.
- Use Docker clients on the Mac through a [private socket](docs/macos.md#use-docker-tools-on-the-mac). `bolt engine start`, `stop`, `restart` and `status --json` control Linux without the app. `bolt context create` adds an optional Docker context and never selects it. Containers in the Mac VM now have their own users and resource limits.
- Use Docker clients on Windows through a [named pipe](docs/windows.md#use-docker-tools-on-windows). `bolt-engine start`, `stop` and `status --json` control the engine in WSL 2. `bolt-engine context create` adds an optional Docker context. Other WSL 2 distributions reach the engine through a shared socket.
- After a Compose file moved or was renamed, `bolt compose up` refuses to share volumes or bind sources with the copy of the project that dev.19 or earlier started. It also refuses if it cannot tell.
- Start part of a project with [`bolt compose up SERVICE...`](docs/compose.md#choose-a-command). Dependencies start too, unless you add `--no-deps`. `build` and `pull` also accept service names.
- Mount [single files and sockets](docs/mounts.md#mount-a-single-file), place mounts inside other mounts and mount through image links such as `/var/run`. Paths may contain `.`, `..` and trailing slashes.
- Run a small [init process](docs/services.md#run-an-init-process) above the command with `--init`, `init: true` in Compose or `docker run --init`. It passes signals on and collects orphaned processes.
- Containers with `--cap-drop ALL` start faster. Their [system call filter](docs/security-options.md#system-call-filter) is prepared ahead of time.
- Keep [variables for a Compose project](docs/compose.md#variables) with `bolt compose env set NAME=VALUE`. Later commands use them ahead of `.env`.
- The first start of an image no longer fails at random with "Resource temporarily unavailable" while other containers start. This affected 0.3.0-dev.18 to dev.20, for images whose `/etc/passwd` or `/etc/group` is a link with `..`.
- Containers start about 5 % faster. The release build keeps the code of a start [in one place](bench/start-order/README.md).
- Pull images without crane. `bolt pull`, `docker pull` and the first run of a missing image [download directly](docs/registry.md), with parallel layers, resumed downloads, Docker's credentials, mirrors, proxies and private certificates.
- The Mac engine has outbound network access through the Mac, which also resolves names, so VPN name servers work. Containers stay offline unless you connect them to a network.
- [Limit memory, swap, CPU and processes](docs/limits.md) without host setup on systemd distributions. Docker's options also cover CPU sets, weights, `--ulimit` and `--shm-size`. Jobs see their own limits in `/sys/fs/cgroup`, and API inspect reports `OOMKilled`.
- Empty volumes [start with the image's files](docs/mounts.md#start-a-volume-with-files-from-the-image), including owners and modes, so database images can use new volumes as their own user. Use `nocopy` to prevent it.
- Give a container its own [anonymous volume](docs/mounts.md#let-a-container-have-its-own-volume) with `-v /data`. `--rm` and `docker rm -v` delete it, `docker volume prune` finds forgotten ones.
- Delete unused volumes without a server with [`bolt volume prune`](docs/mounts.md#manage-local-volumes).
- Create volumes that show [a host folder or a mounted NFS export](docs/mounts.md#show-a-host-folder-as-a-volume) with Docker's `type`, `o` and `device` options.
- Give a trusted container the API socket with [`bolt serve --allow-api-socket`](docs/api.md#let-a-container-control-the-engine).
- Use all forms of `--mount` and `-v`: relative and symlinked sources, missing directories, [mounts of the host inside a source](docs/mounts.md#host-mounts-inside-a-source), `rslave`, volume subpaths and labels, and `--volumes-from` through the API.
- Keep files in memory with [`--tmpfs`](docs/mounts.md#keep-files-in-memory) or `--mount type=tmpfs`. Containers with a read-only root no longer need their mount targets in the image.
- **Removing or pruning a volume now deletes its data**, as in Docker. Before, only empty volumes could be removed. Volumes in use stay protected.
- [Check local images](docs/registry.md#check-image-compatibility-offline) before migration and [prune empty, unused volumes](docs/mounts.md#prune-volumes) with Docker label filters.
- Docker clients always see why Bolt refuses an upload such as `docker import`, `docker load` or `docker build`. `docker import` could end with "broken pipe" instead, also for large uploads on a busy machine.
- Run a container under a loaded AppArmor profile with [`--security-opt apparmor=PROFILE`](docs/security-options.md#apparmor-and-selinux).
- Hide and protect the same [kernel files](docs/security-options.md#kernel-files) as Docker. Programs can now write to their own entries in `/proc/self`. Turn this off with `--security-opt systempaths=unconfined`.
- A container that started on a [project network](docs/networking.md) right after another one had ended, or that restarted, could lose its connections. Other containers got “Connection refused”, or connections timed out, mostly on busy machines. All releases since dev.17 are affected.
- Run OCI bundles with [`bolt oci`](docs/oci.md), which has the commands `create`, `start`, `state`, `kill`, `delete` and `run` for tools that call runc.
- Connect to a running container with [`bolt attach`](docs/docker-cli.md#use-bolt-instead-of-the-docker-cli), with terminal size, signals, detach keys and the container's exit status.

## 0.3.0-dev.20 · Prerelease

- Manage [remote Linux environments](docs/remote.md) from all three desktop apps. Use restricted SSH keys, per-person roles, production approvals, remote Code Mode and a shared audit log.
- Find known vulnerabilities in a local image with [`bolt scan`](docs/registry.md#scan-an-image-for-vulnerabilities), which runs Grype.
- Manage API containers and networks [without the Docker CLI](docs/docker-cli.md#use-bolt-instead-of-the-docker-cli): `bolt inspect`, `start`, `restart`, `kill`, `wait`, `rename`, `rm`, `container prune`, `network`, `events` and `info`.
- Measure container starts on your own machine with [`bolt bench`](docs/benchmarking.md#measure-your-own-machine), alone or next to another engine.
- `bolt compose` reads [the Docker Compose file format](docs/compose.md#compose-file-format): variables and `.env`, `name`, anchors and merges, `x-` fields, profiles, build settings, text commands, and short and long ports and volumes. New options are `-p`, `--env-file`, `--profile`, `--project-directory` and `config --format json`. `config` now accepts settings that Bolt cannot run yet and warns about them. `up` still refuses them.
- `bolt compose` now identifies a project by [its name](docs/compose.md#project-name), not by the path of its file. Existing volumes stay in use. A project that an earlier version started stays under control until `down`, and `up` refuses to start a second copy of it.
- Start the managed Mac VM faster. One static program replaces the boot scripts, the kernel prints nothing without a console and the app learns about readiness without polling. Compare two builds with [`macos/bench-boot.py`](docs/macos.md#measure-cold-starts).

## 0.3.0-dev.19 · Security prerelease

Upgrade from dev.18 or earlier. Stop containers, Compose projects and `bolt serve` before upgrading, then start them again. See the [security advisory](https://github.com/maqalaqil/bolt/security/advisories/GHSA-mvxc-5g7q-vxxv).

- Check a host with [`bolt doctor`](docs/operations.md#check-the-host-with-bolt-doctor), which prints the fix for each missing part, and save a report without secrets for a bug with `bolt diag report`.
- Containers now run with Docker's default [system call filter](docs/security-options.md#system-call-filter). Choose another profile or none with `--security-opt seccomp=`.
- A foreground `bolt run` started from a terminal has its [own terminal](docs/security-options.md), so shells inside have working job control and resizing.
- Set [desktop preferences and container defaults](docs/desktop.md#desktop-settings) on macOS, Linux and Windows. Adjust the managed Mac VM's CPU and memory at its next start.
- Configure background jobs before launch and inspect their settings afterward. Change a running native service's [restart policy](docs/services.md#change-a-running-services-restart-policy) from Desktop or with `bolt update --id ID --restart POLICY NAME`.

## 0.3.0-dev.18 · Prerelease

- Add [MCP Code Mode](docs/mcp.md) for local agents. Discover operations with `search` and run JavaScript workflows with `execute`.
- Connect and disconnect supported clients from Desktop with read-only defaults. The server and sandbox ship in the Mac app, Linux and Windows packages and Linux CLI archives. No external Node.js installation is needed.

- Offer an ad-hoc signed, unnotarized [Apple Silicon preview](docs/macos.md) with a local build alternative. macOS may block the download.
- Run unmodified service images such as Redis, PostgreSQL, MySQL, MongoDB and ClickHouse with their default entrypoints on [hosts with delegated IDs](docs/registry.md#run-as-a-non-root-user). Select users and groups by name, add groups with `--group-add` and pick a user for `exec`. File owners survive imports, builds, snapshots and volumes.
- Container root now has Docker's default capabilities inside its own namespaces. Containers also see a read-only `/sys`.
- Explain a missing `uidmap` package when a container needs several users, without a warning on every other launch.
- Change capabilities with [`--cap-add`, `--cap-drop` and `--privileged`](docs/registry.md#change-capabilities), also for `exec` and in Compose. Setuid programs and file capabilities in images now work on hosts with delegated IDs. Turn them off with `--security-opt no-new-privileges`.
- Listen on [ports below 1024](docs/networking.md) as any container user. Images such as `nginx:alpine` run on their standard port.
- Inspect or delete files owned by container users with [`bolt unshare`](docs/registry.md#file-ownership).

## 0.3.0-dev.17

- Connect Docker Compose services by name and alias on an [internal bridge](docs/networking.md#share-an-internal-bridge-with-docker). Publish TCP services on IPv4 localhost.
- [Restart an API container](docs/api.md#restart-a-container) with its existing ID, writable files and log history. Removing the record or stopping the server discards the writable layer.

- Read the last N lines per service with [`bolt logs --tail N`](docs/services.md) and [`bolt compose logs --tail N`](docs/compose.md).
- [Publish localhost services through Docker Compose](docs/compatibility.md#publish-a-web-service-with-docker-compose). Reject ambiguous duplicate labels in restored volume metadata before cleanup.
- Start and remove [offline Docker Compose projects](docs/compatibility.md#run-a-docker-compose-project-offline) on the Bolt socket with local images, ordered startup and shared named volumes.
- [Inspect API networks](docs/networking.md#inspect-networks-with-docker) and [filter container logs by time](docs/docker-cli.md#container-log-timestamps) through the Docker CLI.
- [Reran 140,400 timed jobs](results/0.3-dev.17/) against Kiri Lite and Docker. Bolt led 81 of 84 pooled comparisons against Kiri and all 84 against Docker. Kiri won three sustained maximum-latency comparisons.
- Serve ready API clients before preparing the next single-use worker. Reap unused workers and the cleanup helper between requests when a reserve expires.
- Inspect the server with [`docker info`](docs/docker-cli.md#inspect-a-bolt-server), [inspect and tag local images](docs/docker-cli.md#tag-a-local-image) by name or ID and [show timestamps](docs/docker-cli.md#container-log-timestamps) on retained and live container logs.
- Use [existing external volumes](docs/compose.md#external-volumes) in Bolt Compose. A missing external volume stops startup before any service launches.

## 0.3.0-dev.16 · Unreleased

- [Compare the packaged engine with Kiri and Docker](results/0.3-dev.16/) across 140,400 timed jobs. The two-client no-op maximum favored Bolt in all three guests. Kiri led two other comparisons in the pooled results.
- Respond to repeated slow foreground launches by preparing single-use workers earlier during sustained offline traffic. Keep the existing resource checks and total reserve limit.
- List local images with Docker, find jobs by image, network or TCP port, and [prune completed jobs](docs/api.md#remove-completed-containers) by label and age. Running and never-started jobs remain intact.
- Create and filter [persistent volume labels](docs/mounts.md#volume-labels) from Docker or Bolt. Add [local image tags](docs/registry.md#tag-a-local-image) without pulling or duplicating a filesystem.
- Load ordered service environment files with [Bolt Compose](docs/compose.md). List images and volumes or validate quietly with `compose config`. Use `bolt build --pull` to refresh BuildKit base images.

## 0.3.0-dev.15 · Unreleased

- Start the included engine and Alpine image on first launch. Run scripts and manage background containers directly in the desktop app.
- Open directly to Containers on macOS, Linux and Windows. Start a local image from its row, review its startup command, name the container and follow its logs. Scripts and History have their own views.
- Mac build 3018 uses Apple Virtualization on Apple Silicon. Bolt Linux keeps imported images across restarts and shuts down with the app. Existing Lima and isolated guest preferences are preserved.
- Install the Ubuntu package on x86-64 or ARM64 for desktop integration and a program-specific AppArmor permission where required. The system-wide namespace policy stays in place.
- Install Bolt per user on Windows x64. Bolt provisions a separate WSL 2 guest from the bundled files. If Windows needs WSL, Bolt offers Windows setup with explicit consent and can resume at sign-in after a restart.
- Use `bolt import --if-absent TAG ARCHIVE` to seed an image without replacing a tag or pending pull, even during concurrent launches.
- Compare the packaged ARM64 engine with Kiri Lite and Docker in [nine fresh LinuxKit guests](results/0.3-dev.15/). The report includes individual trials, pooled statistics and all exceptions.

## 0.3.0-dev.14 · Unreleased

- Open Containers on macOS, Linux and Windows to follow, search and copy logs. Inspect a detached job and confirm its identity before stopping it. Try a read-only 15-second demo without changing the open script.
- Stream output from the built-in Mac guest before the command finishes. Mac build 3015 shows the active job and recent results without requiring Lima.
- Find jobs with Docker `ps` filters for exit codes and creation order. Combine `exited`, `since` and `before` with labels and result limits.
- Start a ready offline API job before preparing its replacement. Cancel unused standby workers together on idle shutdown, then reap them all.
- List detached containers with `bolt ps --json`. Use `bolt logs --id ID NAME` or `bolt stop --id ID NAME` to keep a reused name from redirecting an action to a different container.

## 0.3.0-dev.13 · Unreleased

- Redesign the Mac workspace with a clearer run action, starter scripts and a dedicated output panel. Add a quick start guide and keep the connected runtime visible.
- Recompute sustained throughput and latency from raw samples with `bench/check_sustained.py`. The optional strict check includes maxima, ties, each guest and leave-one-out subsets.
- Add desktop apps for Linux x86-64 and ARM64, and Windows x86-64 with WSL 2. Choose an image, try a starter script, review previous runs and manage local services.
- Exercise Docker Compose project and service discovery on a private Bolt socket. See the [compatibility matrix](docs/compatibility.md) for the supported workflows.
- Keep mount teardown off the API thread when the cleanup helper receives a descriptor before the sender closes its copy. Check all preparing workers for readiness, even when the oldest one is still starting.
- Set container labels at creation and filter lists and events by label. Inspect and list responses preserve labels through renames.

## 0.3.0-dev.12 · Unreleased

- Prepare up to 32 single-use workers during sustained offline API loads on Linux kernels with fallback tunnels. Each worker has its own namespaces and root filesystem and runs at most one command.
- Pace matching launches and move some mount cleanup off the API loop. This trades extra memory and potentially lower peak throughput for more predictable latency. Use [`--no-standby`](docs/operations.md#budget-for-standby-workers) to opt out.
- Check resource limits, release idle workers and test concurrent jobs with different images, environments and filesystem permissions. Mac build 3013 includes the updated Linux engine.

## 0.3.0-dev.11 · Unreleased

- Reduce Linux network cleanup stalls during short bursts of offline API jobs. Each job still gets a fresh private network. The daemon temporarily retains some network handles when it detects fallback tunnels and available resources.
- Limit retention by memory headroom, namespace quotas, open file limits and time. Continuous demand switches back to normal cleanup. See the [operating limits](docs/api.md#offline-network-cleanup).
- Test concurrent namespace isolation, scratch state, exit codes, forced removal, idle cleanup and resource pressure. Mac build 3012 bundles the updated engine.

## 0.3.0-dev.10 · Unreleased

- Follow container and volume activity through `docker events`, with filters, time bounds and replay of the latest 256 entries.
- Create, list, inspect and remove local volumes through the Docker socket. Mount them with `-v` or `--mount`. Existing and stopped jobs protect their volumes until removal. Only empty, unused volumes can be deleted.
- Allow the daemon to share specific host directories with `--allow-bind` or `--allow-bind-ro`. Bind mounts remain disabled by default.
- Publish IPv4 TCP services with `--network bolt-loopback -p 127.0.0.1::8080` and check the address with `docker port`. Each job has private loopback and an independent relay.
- Mac build 3011 includes the new engine. Docker socket features are available on Linux. The bundled Mac guest remains offline.

## 0.3.0-dev.9 · Unreleased

- Use `docker run -i` for binary input and `docker run -it` for a shell. Resize the terminal, detach with Ctrl-P then Ctrl-Q, and resume with `docker attach`. `docker exec -it` opens a separate terminal in a running job.
- Forward signals to PID 1 with `docker kill -s` or the foreground Docker client. Set `--stop-signal` and `--stop-timeout` at creation, or override the deadline with `docker stop -t`. Bolt drains the last output while other jobs remain responsive.
- Mac build 3010 bundles the updated engine. The Swift service bridge was tested with a real Lima 2.3.1 instance running Debian 13.8 on Apple Silicon.

## 0.3.0-dev.8 · Unreleased

- Mac build 3009 introduces a light and dark workspace with shell highlighting, script files, resizable output, image selection and searchable session history. Inspect, start and stop detached Linux CLI jobs on an existing Lima VM.
- Run foreground jobs with the Docker CLI, automatically remove finished records with `--rm`, follow logs and attach to stdout and stderr. Main-process stdin and TTY remain unsupported.
- Give a Compose service DNS aliases on its project bridge. Publish a TCP port on an automatically assigned loopback port and look it up with `bolt port` or `bolt compose port`.
- Give services a grace period with `bolt stop` and `bolt compose down`. The default is one second. Use `--timeout` to select 0–600 seconds.

## 0.3.0-dev.7 · Unreleased

- Give a detached API container a name with `docker run --name`. Inspect, control and remove it by name. `docker rename` preserves its ID, existing waiters and exec sessions. Duplicate names return HTTP 409 until the original name is released.
- Filter `docker ps` by name, ID or status. The [API guide](docs/api.md#names-and-list-filters) describes accepted expressions and how to select an exact name.
- Check [benchmark repeatability](docs/benchmarking.md#check-for-a-strict-lead) across fresh guests. The checker lists every individual result and recomputes the comparison after omitting each whole trial. Mac build 3008 includes the dev.7 engine.

## 0.3.0-dev.6 · Unreleased

- Mac build 3007 starts its disposable Linux guest with `fb_tunnels=initns`. The [LinuxKit instructions](docs/benchmarking.md#offline-linuxkit-guests) cover dedicated offline VMs. Benchmark reports record the tunnel policy and keep different settings separate.
- The API checks each container and exec process for exit when its own process descriptor signals. It skips idle log pipes and waits for the startup pipe to close before checking for an exec failure. Kernels without process descriptors retain timed checks.
- Every job still has a fresh filesystem and private namespaces. The daemon drains final output before publishing an exit code.

## 0.3.0-dev.5 · Unreleased

- Start a [Compose stack](docs/compose.md) with `up --wait` and gate dependents on `service_healthy`. The [counter example](examples/stack/) checks the worker’s last committed update and a real HTTP response.
- Set [health checks and restart policies](docs/services.md#health-checks-and-restarts) for detached Linux jobs and Compose services. Retries preserve volume locks, network addresses and bounded logs. Check health and restart counts with `ps`.
- Start slirp4netns alongside bridge and DNS setup. Outbound networking still requires explicit opt-in.
- Run `bolt exec -it` or `bolt compose exec -it` for a private terminal with keyboard input and window resizing. The Engine API still supports pipe-based exec only.

## 0.3.0-dev.4 · Unreleased

- Connect Linux services over a [private bridge](docs/networking.md) with separate IPv4 addresses, per-service ports and project DNS. The [two-service example](examples/bridge.yaml) runs offline with a local Alpine tag.
- Enable outbound IPv4 explicitly with `--network slirp` or a Compose bridge with `internal: false`. Jobs remain offline by default. One project supports one connected network plus isolated jobs.
- Bridged jobs require Linux 5.12 or newer, OverlayFS and iproute2. Outbound access also needs slirp4netns and TUN. The engine supplies a read-only resolver configuration and monitors network helpers through shutdown.

## 0.3.0-dev.3 · Unreleased

- Run commands inside live services with `bolt exec` or `bolt compose exec`. Stream output separately from service logs, pipe input with `-i`, override variables or the working directory for one command and receive its exit code.
- Run `docker exec`, `docker exec -i` and `docker exec -d` through the private [Engine API](docs/api.md#execute-a-command-in-a-running-container). Interactive terminals remain unsupported.
- Join only a running, initialized job. Exec uses its existing filesystem, namespaces and resource budget. Linux 5.8 or newer with pidfd-based `setns` is required. Limited jobs also need `clone3` with `CLONE_INTO_CGROUP`.
- The [counter project](examples/stack/) now checks the live SQLite value from inside the worker before verifying persistence across a restart.

## 0.3.0-dev.2 · Unreleased

- Built and pulled images now retain `ENTRYPOINT`, `CMD`, `ENV`, `WORKDIR` and `USER`. Run them without repeating the command in the CLI, worker pools, Compose or the detached Docker API. Unsupported users fail before execution.
- Inspect defaults with `bolt image inspect TAG`. Two images with identical files can now have different IDs and startup settings while sharing disk space.
- Clones and snapshots preserve image defaults. API containers keep the selected settings when a tag changes. Compose checks the resolved commands and users before starting the project.
- Existing tags still work. Rebuild or pull again for saved defaults. Back up the store before upgrading because older versions cannot read the new references. See [upgrade and rollback](docs/operations.md#upgrade-and-rollback).

## 0.3.0-dev.1 · Unreleased

- Build a native Linux Dockerfile with an existing BuildKit daemon and crane. Compose can build local contexts.
- Share selected host directories and persist application data in named volumes. Mounts require Linux 5.12 or newer.
- Start detached CLI jobs and Compose projects. Inspect status and bounded logs, publish localhost TCP ports and stop the project. The [example](examples/stack/) runs a SQLite initializer, worker and HTTP service.
- Use Docker CLI detached runs, ps, inspect, wait, logs and rm on a private Bolt socket with local images and isolated networking. API jobs now retain bounded output individually. Redirect daemon input from /dev/null.
- Request process descriptors atomically with clone3 for monitored launches. Serial CLI jobs retain their direct launch path.

This is a development build for trusted workloads. The [compatibility notes](README.md#docker-compatibility) describe what still requires Docker.

## 0.2.0-rc.2 · 2026-12-14

- The Apple Silicon app now builds a standalone guest from pinned Alpine media. It runs offline without Docker Desktop or a preconfigured VM.
- The desktop editor adds line numbers, examples, settings, session history, output copying and reruns. The helper accepts scripts over standard input.
- The API handles up to four concurrent first-use image pulls without blocking unrelated jobs. Requests for the same tag share work. Cold pulls time out after five minutes and are cancelled during shutdown.
- Invalid limits, empty executables and unsupported lifecycle options are rejected earlier. Corrupt image layer metadata now produces an error.
- Compose uses the YAML Organization's parser. The unmaintained unsafe-libyaml dependency has been removed.
- The project now includes MIT licensing, a security policy, operational guidance, architecture-specific integration checks and a weekly dependency audit.

The release candidate is intended for trusted, short-lived jobs. See the [support boundaries](SECURITY.md) and [operations guide](docs/operations.md).

## 0.2.0-rc.1

Introduced parallel single-use workers, a concurrent Unix socket API, a read-only fast path, a local Apple Silicon guest and [same-host benchmarks](results/0.2-rc.1/).
