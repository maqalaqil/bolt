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

The [dev.33 prerelease](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.33) includes the engine, an offline Alpine image, [Bolt Mesh](mesh/README.md) and MCP Code Mode. Pick your platform and verify the [SHA-256 checksum](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.33/SHA256SUMS) before installing.

| Platform | Download | Runtime |
| --- | --- | --- |
| [macOS](docs/macos.md) | [Apple Silicon app ZIP · dev.33](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.33/Bolt-macOS-arm64.zip) · [Source ZIP · dev.33](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.33/Bolt-macOS-arm64-source.zip) | Built-in Linux VM |
| [Windows](docs/windows.md) | [x64 installer](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.33/Bolt-windows-x86_64-Setup.exe) | Managed WSL 2 guest |
| [Ubuntu](docs/linux.md) | [x86-64 DEB](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.33/Bolt-linux-x86_64.deb) · [ARM64 DEB](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.33/Bolt-linux-aarch64.deb) | Native Linux |

The dev.33 Apple Silicon app is signed with Developer ID and notarized by Apple. [Verify the Mac ZIP](docs/macos.md) before installing. Extract the app ZIP and drag Bolt into Applications. The Windows and Linux builds are unsigned.

**Try it offline.** In **Containers**, choose **Run container…** and keep `alpine:demo` and **Keep running**. Select **Run**, open the logs and watch the clock print every five seconds. Choose **Stop** when you’re done.

**New in the source build.** Select a container to see who manages it, read logs, inspect its network and check what happens to files when it stops. The [Desktop guide](docs/compatibility.md#what-can-i-do-in-bolt-desktop) explains how to find Docker and Compose containers in the dev.33 downloads.

![Mac development build showing a Compose project and the selected container’s writable layer and named volume](assets/bolt-container-storage.png)

_Storage view rendered on macOS 27.2 with sample containers. [Windows and Linux preview](assets/bolt-container-network.png) · [Mac dev.30 screenshot](assets/bolt-containers.png)_

On macOS, closing the window leaves containers running. Quitting the app shuts down a VM it started. An engine started with `bolt engine start` keeps running until you stop it.

## Release status

The downloads above are prereleases for trusted workloads. The [release checklist](docs/releasing.md#stable-release-checks) describes what we test before promoting a build. See the [dev.33 release notes](CHANGELOG.md#030-dev33--prerelease).

## New in dev.33

- **[Manage Docker API containers](docs/desktop.md#inspect-docker-api-containers)** in Windows and Linux Desktop. Check health, logs and limits, then confirm start, stop or restart for a specific container.
- **[Preview a Compose build](docs/compose.md#override-build-settings)** with `bolt compose build --print`. Inspect resolved arguments and dependencies offline. Keep the output private if it contains sensitive values.
- **[Choose DNS servers per service](docs/compose.md#networking)** on outbound native bridges. Set CPU placement, quotas and swap limits in the same Compose file.
- **[Inspect build inputs](docs/build.md#inspect-build-inputs-with-buildx)** with `docker buildx build --call=outline .` and [rebuild selected stages](docs/build.md#rebuild-selected-stages-with-bolt) with Bolt.
- **[Mac guest](docs/macos.md#use-docker-tools-on-the-mac)** retries smaller writes when socket buffers fill and bounds retries if the relay cannot make progress.

## What works today

| Task | Where to start |
| --- | --- |
| Run a service or a CI job | [Linux CLI](#linux-quick-start) · [Background services](#run-a-background-service) · [Worker pools](docs/pool.md) |
| Move a Docker project | [Compatibility matrix](docs/compatibility.md) · [Compose](docs/compose.md) · [Import images and volumes on Mac](docs/registry.md#copy-from-an-engine-on-a-mac) |
| Build and ship images | [Dockerfiles](docs/build.md) · [Pull and push](docs/registry.md) · [Scan with Grype](docs/registry.md#scan-an-image-for-vulnerabilities) |
| Run local Kubernetes | [K3s on Linux](docs/kubernetes.md) · [Floci on Mac](docs/macos.md#let-a-trusted-container-control-bolt) · [Local CRI limits](docs/kubernetes-node.md) |
| Manage machines | [Desktop settings](docs/desktop.md#desktop-settings) · [SSH environments](docs/remote.md) · [Host checks](docs/operations.md#check-the-host-with-bolt-doctor) |
| Connect AI tools | [MCP Code Mode](#mcp-code-mode) · [Mesh inference](#mesh-in-bolt-desktop) · [Local chat API](mesh/docs/api.md) |

**Mac integration checks.** On one Apple Silicon Mac, [dev.33](results/0.3-dev.33/) started and removed all 14 local Floci and K3s environments. All 210 tracked pods were ready. The first application request passed in 13 environments. In the remaining environment it timed out, returned HTTP 502 on retry and succeeded on the third attempt. A separate run of that environment passed immediately. See the [dev.31 results](results/0.3-dev.31/) for the earlier trials.

**Before migrating**, check the [supported Docker operations](docs/compatibility.md) and back up important volumes. Removing or pruning a volume deletes its data.

**Publishing a port through the Docker API without a host address exposes it on all host addresses.** Start the API with `bolt serve --publish-ip 127.0.0.1` for loopback-only defaults. Native Bolt CLI and Compose defaults remain local.

If you use dev.21 or dev.22, upgrade before pulling or loading images. This release includes the [permissions fix from dev.23](https://github.com/maqalaqil/bolt/security/advisories/GHSA-24rv-jprh-pp9g). See the [changelog](CHANGELOG.md) for all changes.

If you’re upgrading from dev.18 or earlier, stop containers, Compose projects and `bolt serve` before installing. Start them again to apply the [security fixes](https://github.com/maqalaqil/bolt/security/advisories/GHSA-mvxc-5g7q-vxxv).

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

**Mac dev.33** · For trusted tools that create sibling containers, start a stopped engine with `bolt engine start --allow-api-socket`. Mount Bolt’s Docker context socket at `/var/run/docker.sock`. See the [Mac socket and Floci setup](docs/macos.md#let-a-trusted-container-control-bolt). This grants full engine control even with `:ro`. The grant expires when you stop the engine and is off by default.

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

On Mac, update both the app and guest to dev.33 and restart connected clients to use offline jobs and services. Execution requires explicit permission.

## Repeat the benchmarks

The newest comparison below used source revision `c9d92a9`. The dev.30 release has separate [Mac integration results](results/0.3-dev.30/).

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

- [Why a ready Kubernetes node can still return 502](https://boltrun.dev/engineering/k3s-readiness/) separates infrastructure checks from the first application request.
- [Who still owns port 4566?](https://boltrun.dev/engineering/mac-port-release/) follows a published port across the Mac VM boundary.
- [Running Alpine as UID 1001 after a Mac upgrade](https://boltrun.dev/engineering/alpine-ownership/) explains the dev.30 repair and how to test it offline.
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
