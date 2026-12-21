<p align="center">
  <a href="https://boltrun.dev/"><img src="assets/bolt-banner.svg" width="100%" alt="Bolt"></a>
</p>

<h1 align="center">Bolt · Rootless Linux containers for services and CI</h1>

<p align="center">
  <a href="#desktop-apps"><strong>Download</strong></a> ·
  <a href="#linux-quick-start">Linux CLI</a> ·
  <a href="https://boltrun.dev/docs/start/">Docs</a> ·
  <a href="#docker-compatibility">Docker compatibility</a> ·
  <a href="https://boltrun.dev/benchmarks/">Benchmarks</a> ·
  <a href="https://boltrun.dev/engineering/">Engineering</a>
</p>

<!-- guide:start -->
Bolt is an open-source container engine written in Rust. Run a database for a project, keep a web service online, or give every CI job a fresh filesystem. Use the desktop app, the Linux CLI or an [AI agent](#mcp-code-mode). Bolt runs without Docker Engine.

## Desktop apps

The [dev.30 prerelease](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.30) includes the engine, an offline Alpine image, [Bolt Mesh](mesh/README.md) and MCP Code Mode. Pick your platform and verify the [SHA-256 checksum](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.30/SHA256SUMS) before installing.

| Platform | Download | Runtime |
| --- | --- | --- |
| [macOS](docs/macos.md) | [Apple Silicon app ZIP · dev.30](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.30/Bolt-macOS-arm64.zip) · [Source ZIP · dev.30](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.30/Bolt-macOS-arm64-source.zip) | Built-in Linux VM |
| [Windows](docs/windows.md) | [x64 installer](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.30/Bolt-windows-x86_64-Setup.exe) | Managed WSL 2 guest |
| [Ubuntu](docs/linux.md) | [x86-64 DEB](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.30/Bolt-linux-x86_64.deb) · [ARM64 DEB](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.30/Bolt-linux-aarch64.deb) | Native Linux |

The dev.30 Apple Silicon app is signed with Developer ID and notarized by Apple. [Verify the Mac ZIP](docs/macos.md) before installing. Extract the app ZIP and drag Bolt into Applications. The Windows and Linux builds are unsigned.

**Try it offline.** Open **Containers → Run container**, keep `alpine:demo` and **Keep running**, then click **Run**. Select the row to watch the clock print a line every five seconds. Click **Stop** when you’re done.

![Bolt Desktop showing a running container and its live logs](assets/bolt-containers.png)

Closing the window leaves background services running while their Linux host stays up. Quitting the managed Mac app shuts down its VM and containers.

## New in dev.30

- **[Run Alpine as a non-root user after an upgrade](docs/macos.md#restore-non-root-access-to-the-bundled-image).** On startup, Bolt Linux restores missing ownership records when the original image matches the bundled archive. Custom tags and pending pulls stay intact.
- **[Diagnose a failed launch](docs/registry.md#file-ownership).** If another image lacks ownership records, the Docker API tells you to import or pull it again.

## Earlier improvements

- **[Run local Kubernetes labs](docs/kubernetes.md#docker-api-nodes).** Floci can provision a K3s node, PostgreSQL, Valkey and a registry on Apple Silicon. Trusted controllers still need [socket access for one boot](docs/macos.md#let-a-trusted-container-control-bolt).
- **[Build and push across architectures](docs/registry.md).** Load an AMD64 Jib image on an ARM Mac and push it to a local registry. Running AMD64 code on that Mac requires Rosetta.
- **[Clean up by short ID](docs/api.md).** Use the unique 12-character ID from `docker ps` to stop or remove a container. Ambiguous prefixes leave containers untouched.

- **[Start sibling containers on Mac](docs/macos.md#let-a-trusted-container-control-bolt).** Enable the engine socket for one boot. Floci 2.2.0 now detects the shared network automatically.
- **[Reduce cleanup delays](docs/benchmarking.md#source-build-c9d92a9).** Bolt combines filesystem sync requests and limits how many CPUs wake up after a batch of mount closures. The long-run test shows both the improvement at p99 and the cost at p99.9.
- **[Pull images with older clients](docs/registry.md#interrupted-pulls).** Docker API versions v1.24 through v1.43 now return the same pull result as v1.44.

- **[Recover a damaged download](docs/registry.md#interrupted-pulls).** Retry the same pull. Bolt checks a resumed layer before unpacking and downloads it again if the saved bytes fail verification.
- **[Catch pull failures in Docker clients](docs/api.md#use-the-docker-cli).** A failed pull now returns an HTTP error even if the registry had already sent layers. Successful pulls report the result after extraction.
- **[Check image size](docs/docker-cli.md#list-and-tag-local-images-through-the-docker-cli).** `docker image inspect --format '{{.Size}}' IMAGE` reports the extracted size in bytes, using the same measurement as `docker image ls`.


- **[Keep containers across restarts](docs/api.md#containers-after-a-server-restart).** Bolt restores retained containers, files, logs and networks. Set [restart policies](docs/api.md#restart-policies) with Docker or Compose.
- **[Copy files](docs/docker-cli.md#copy-files-and-compare-a-container)** with `docker cp`, even when the container is stopped. Save, load, remove and [push images](docs/registry.md#push-an-image) with Docker or Bolt.
- **[Manage Docker and Compose on Mac](docs/macos.md#docker-containers-in-the-app).** View projects, read logs and control services. [Import local images and volumes](docs/registry.md#copy-from-an-engine-on-a-mac) from Docker Desktop, OrbStack or Kiri.
- **[Run a local Kubernetes cluster](docs/kubernetes.md)** on a supported Linux host. Load images from the Bolt store with `bolt k8s load`.
- **[Build through Docker clients](docs/docker-cli.md#build-an-image-through-the-docker-api)** and [connect containers to multiple networks](docs/networking.md#join-several-networks). See the [compatibility matrix](docs/compatibility.md) for tested clients and remaining limits.

**Publishing a port through the Docker API without a host address exposes it on all host addresses.** Start the API with `bolt serve --publish-ip 127.0.0.1` for loopback-only defaults. Native Bolt CLI and Compose defaults remain local.

If you use dev.21 or dev.22, upgrade before pulling or loading images. This release includes the [permissions fix from dev.23](https://github.com/maqalaqil/bolt/security/advisories/GHSA-24rv-jprh-pp9g). See the [changelog](CHANGELOG.md) for all changes.

## What’s included

If you’re upgrading from dev.18 or earlier, stop containers, Compose projects and `bolt serve` before installing. Start them again to apply the [security fixes](https://github.com/maqalaqil/bolt/security/advisories/GHSA-mvxc-5g7q-vxxv).

- **[Bolt Mesh](mesh/README.md)** runs a story model offline, shares GPU compute with approved devices and splits compatible models across up to eight machines.
- **[Compose](docs/compose.md)** merges multiple files, selects services and their dependencies, and saves project variables. [Profiles](docs/compose.md#profiles) now work with `up`.
- **[Native image pulls](docs/registry.md)** download layers in parallel, resume transfers and use registry credentials without crane.
- **[Docker clients](docs/compatibility.md)** can connect through a [Mac socket](docs/macos.md#use-docker-tools-on-the-mac) or a [Windows named pipe](docs/windows.md#use-docker-tools-on-windows). Use [`bolt attach`](docs/docker-cli.md#use-bolt-instead-of-the-docker-cli) for running containers.
- **[Storage](docs/mounts.md)** adds single-file mounts, nested mounts and temporary filesystems. **Removing or pruning a volume now deletes its data.** Back up important volumes before upgrading.
- **[OCI bundles](docs/oci.md)** run through `bolt oci`. [Resource limits](docs/limits.md) use the systemd user manager where available.
- **[Remote environments](docs/remote.md)** let you inspect and manage Linux containers over SSH from Mac, Linux or Windows. Review production changes and AI jobs with a second team member.
- **[Desktop settings](docs/desktop.md#desktop-settings)** let you choose the opening screen, log preferences and defaults for new containers. [Change a running service’s restart policy](docs/services.md#change-a-running-services-restart-policy) without interrupting it.
- **[`bolt doctor`](docs/operations.md#check-the-host-with-bolt-doctor)** checks the Linux host before your first run. `bolt diag report` writes a local diagnostic file that omits logs, command lines and environment values.
- **[Container isolation](docs/security-options.md)** now includes a default seccomp filter and a private terminal for foreground runs launched from a terminal.
- **[`bolt bench`](docs/benchmarking.md#measure-your-own-machine)** measures container starts on your own machine, alone or next to another engine.
- **[Docker-style commands](docs/docker-cli.md#use-bolt-instead-of-the-docker-cli)** such as `bolt inspect`, `start`, `rm` and `events` manage the containers of the Bolt API without the Docker CLI.
- **[`bolt scan`](docs/registry.md#scan-an-image-for-vulnerabilities)** finds known vulnerabilities in a local image with Grype.

[View the changelog](CHANGELOG.md) · [Follow open pull requests](https://github.com/maqalaqil/bolt/pulls)

## Linux quick start

Use a regular account on x86-64 or ARM64 Linux with [user namespaces and OverlayFS](docs/operations.md#preflight). Build with stable Rust. The example [pulls Alpine](docs/registry.md) from Docker Hub.

```bash
git clone https://github.com/maqalaqil/bolt.git
cd bolt
cargo build --locked --release
export PATH="$PWD/target/release:$PATH"
bolt doctor
bolt pull alpine:3.22.8 alpine:demo
bolt run --read-only alpine:demo /bin/cat /etc/alpine-release
```

You should see the Alpine version. If you already have a trusted root filesystem, replace the pull with `bolt import alpine:demo /path/to/rootfs.tar.gz`.

## Run a background service

Serve a page on a free localhost port. Bolt restarts the process up to three times if it fails.

```bash
bolt run -d --name preview --restart on-failure:3 -p 8080 alpine:demo \
  /bin/sh -ec '
    while true; do
      printf "HTTP/1.0 200 OK\r\n\r\nHello from Bolt\n" | nc -l -p 8080 >/dev/null
    done'
bolt ps
curl --retry 5 --retry-connrefused --noproxy '*' -fsS "http://$(bolt port preview 8080)/"
bolt stop preview
```

A [background service](docs/services.md) survives closing the terminal. A host reboot ends supervision. Each retry gets a fresh writable layer, so use a [named volume](docs/mounts.md#manage-local-volumes) for persistent data.

## Run a local web stack

The [sample project](examples/stack/) builds a Python image from a [Dockerfile](docs/build.md), initializes SQLite, and runs a worker and a web server. Follow the [stack walkthrough](examples/stack/) to see how health checks, startup order and persistent data work together.

## Docker compatibility

Bolt supports a [subset of Docker and Compose](docs/compatibility.md). Manage each workload through the interface that started it. Check the compatibility matrix for networking, storage and restart behavior before migrating.

| Workload | List | Read logs | Stop |
| --- | --- | --- | --- |
| Native service | `bolt ps` | `bolt logs NAME` | `bolt stop NAME` |
| [Compose project](docs/compose.md) | `bolt compose ps` | `bolt compose logs SERVICE` | `bolt compose down` |
| [Docker CLI on Bolt](docs/docker-cli.md) | `docker ps` | `docker logs NAME` | `docker stop NAME` |

### Local API

For the Docker row, [start the Bolt API and point the client at its private socket](docs/api.md#use-the-docker-cli) first. Otherwise Docker commands act on your current Docker context. Stopping `bolt serve` stops its API containers. Containers on the socket can [reach other machines](docs/networking.md#use-the-default-bridge-with-docker) unless you select `--network none`.

**Mac dev.30** · For trusted tools that create sibling containers, start a stopped engine with `bolt engine start --allow-api-socket`. Mount Bolt’s Docker context socket at `/var/run/docker.sock`. See the [Mac instructions and tested Floci override](docs/macos.md#let-a-trusted-container-control-bolt). This grants full engine control even with `:ro`. The grant expires when you stop the engine and is off by default.

## Mesh in Bolt Desktop

Open [Mesh](mesh/README.md) to run the included story model offline, send approved jobs to Linux workers or [split inference across up to eight devices](mesh/docs/sharding.md). Pair devices by fingerprint and opt into [GPU sharing](mesh/docs/gpu.md) with Metal, OpenCL or CUDA. No worker starts automatically. The included five-layer model supports up to five devices. Each device needs a matching model and tokenizer on disk.

[Run a large model on three computers](mesh/README.md#run-a-large-model-on-three-computers) with GGUF imports, verified Qwen downloads, opt-in discovery and automatic layer placement. Each computer loads its own layers into a separate memory budget. Use [Metal, OpenCL or CUDA](mesh/docs/gpu.md) where supported and connect a client through the [local chat API](mesh/docs/api.md).

## MCP Code Mode

Open **Runtime → MCP Code Mode**, connect a supported client and restart that client. The bundled server starts with read-only access. Use `search` to discover operations and `execute` to combine them. For example, list unhealthy services by name.

```js
async () => (await bolt.containers.list())
  .filter(c => c.health === "unhealthy")
  .map(c => c.name)
```

[Connect an agent](docs/mcp.md) · [Choose permissions](docs/mcp.md#choose-permissions)

## Repeat the benchmarks

Each score counts comparisons where Bolt had higher throughput or lower latency. We measured cached Alpine containers with networking disabled on Ubuntu ARM64. The fixed pool combines three rounds. Three additional rounds check how often the lead holds.

| Build | Fixed pool vs. Kiri Lite | Fixed pool vs. Docker | Led in all six rounds vs. Kiri Lite / Docker |
| --- | ---: | ---: | ---: |
| [Source c9d92a9](results/c9d92a9/) | 84/84 | 84/84 | 84/84 · 84/84 |
| [Source e5494e1](results/e5494e1/) | 84/84 | 84/84 | 82/84 · 84/84 |
| [Release dev.27](results/0.3-dev.27/) | 84/84 | 84/84 | 83/84 · 84/84 |
| [Source 04fa30f](results/04fa30f/) | 84/84 | 84/84 | 83/84 · 84/84 |
| [Release dev.25](results/0.3-dev.25/) | 70/84 | 84/84 | 67/84 · 84/84 |

**Source c9d92a9** led all 84 comparisons against each engine in [each of six rounds](results/c9d92a9/). That’s **504/504 against Kiri Lite** and **504/504 against Docker**. Several metrics share the same jobs. The dev.30 downloads include the changes. Scores refer to the tested source build.

With one client running sustained shell jobs, pooled p99 was **3.606 ms for Bolt** and **7.753 ms for Kiri Lite**. In the separate [6,400-job test](results/c9d92a9/README.md#longer-uninterrupted-jobs), p99 improved in all six pairs against dev.27, from **5.476 to 4.627 ms** pooled. Longer stalls were more frequent. Of 38,400 jobs per build, 176 exceeded 10 ms, up from 114 on dev.27. The p99.9 rose from 17.656 to 26.267 ms.

[Explore the results](https://boltrun.dev/benchmarks/) · [Reproduce the tests](docs/benchmarking.md) · [Raw data](results/)

## Engineering notes

- [Why a warm container start went cold](https://boltrun.dev/engineering/container-startup-latency/) follows a missing worker refill from the API trace to a fix in Rust.
- [What survives a container restart?](https://boltrun.dev/engineering/container-restarts/) compares a fresh job, a named volume and a Docker API restart with a two-line counter.
- [Read-only container checks with MCP Code Mode](https://boltrun.dev/engineering/mcp-code-mode/) returns a short health report without reading logs.

## Documentation

| Goal | Guides |
| --- | --- |
| Prepare images | [Registries](docs/registry.md) · [Dockerfiles](docs/build.md) · [Snapshots](docs/snapshots.md) |
| Run workloads | [Services](docs/services.md) · [Networking](docs/networking.md) · [Storage](docs/mounts.md) · [Parallel workers](docs/pool.md) · [Kubernetes](docs/kubernetes.md) |
| Operate Bolt | [Host checks](docs/operations.md) · [Resource limits](docs/limits.md) · [Isolation](docs/security-options.md) · [OCI bundles](docs/oci.md) |
| Contribute | [Development](CONTRIBUTING.md) · [Roadmap](docs/roadmap.md) · [Releases](docs/releasing.md) |

Use trusted images and a dedicated unprivileged account. Bolt has no independent isolation audit and sets no CPU, memory or process quotas by default. Read the [security policy](SECURITY.md) before deploying.

[MIT license](LICENSE) · [Third-party software](THIRD_PARTY.md)
