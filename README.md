<p align="center"><img src="assets/bolt.svg" alt="Bolt" width="126" height="126"></p>

<h1 align="center">Bolt</h1>
<p align="center"><strong>Rootless Linux containers for long-running applications and one-off jobs.</strong></p>
<p align="center">
  <a href="https://github.com/maqalaqil/bolt/actions/workflows/ci.yml"><img alt="Build and tests" src="https://github.com/maqalaqil/bolt/actions/workflows/ci.yml/badge.svg?branch=master"></a>
  <a href="LICENSE"><img alt="License MIT" src="https://img.shields.io/badge/license-MIT-292b30"></a>
</p>
<p align="center">
  <a href="#linux-quick-start">Linux CLI</a> · <a href="#run-a-background-service">Services</a> · <a href="#desktop-apps">Desktop apps</a> · <a href="docs/compatibility.md">Docker compatibility</a> · <a href="docs/api.md">API</a> · <a href="docs/mcp.md">MCP Code Mode</a> · <a href="results/0.3-dev.17/">Benchmarks</a> · <a href="docs/operations.md">Operations</a> · <a href="CHANGELOG.md">Changelog</a>
</p>

Run a web server in the background, supervise a stack with workers and persistent data, or launch a fresh container for each CI task. Bolt has a Rust CLI and desktop apps for macOS, Linux and Windows.

**Can Bolt replace Docker?** For supported local workflows, yes. Bolt runs services without Docker Engine. It implements part of the Docker API and Compose specification. Check the [compatibility matrix](docs/compatibility.md) before migrating, especially for multiple networks or automatic recovery after a daemon restart.

**[0.3.0-dev.18](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.18)** is a development prerelease. It includes MCP Code Mode, [named users and groups](docs/registry.md#run-as-a-non-root-user) on supported Linux hosts, and [capability controls](docs/registry.md#change-capabilities). The published benchmarks cover dev.17.

Bolt is MIT licensed. Use a dedicated unprivileged account, trusted images and private storage. The runtime has no independent isolation audit and sets no CPU, memory or process quota by default. Read the [security policy](SECURITY.md) and [deployment checklist](docs/operations.md) before running real workloads.

## Desktop apps

Bolt opens on [**Containers**](assets/bolt-home.png). Click [**Run container**](assets/bolt-run.png), leave the bundled `alpine:demo` image on **Keep running** and click **Run**. Select the new row to follow its logs, inspect the container or stop it. The starter prints the time every five seconds until you stop it.

You can also click **Run** beside an image in **Images**. Bolt uses the image’s configured command when available. Choose **Custom command** to override it. **Scripts** and **History** are separate views for short tasks.

On `master` (dev.19), open [**Settings**](docs/desktop.md#desktop-settings) for startup, container defaults and logs. **Run container** has tabs for process, storage, network, resources and health checks. Select a running container and open **Settings** to change its restart policy without interrupting it. The dev.18 download predates these controls.

The desktop packages include the engine and Alpine image. [Desktop launches](docs/compatibility.md#what-can-i-do-in-bolt-desktop) start offline. You can get started without installing Docker Desktop or Lima.

![Bolt showing the container list and live logs on macOS](assets/bolt-containers.png)

| System | How jobs run | Get started |
| --- | --- | --- |
| macOS on Apple Silicon | A private Linux VM using Apple Virtualization | [Unnotarized preview and local build](docs/macos.md) |
| Linux x86-64 or ARM64 | Native rootless engine with Ubuntu packages | [Install Bolt on Linux](docs/linux.md) |
| Windows x86-64 | A dedicated WSL 2 guest managed by Bolt | [Install Bolt on Windows](docs/windows.md) |

The [prerelease downloads](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.18) include an **unnotarized Mac preview** that macOS may block. Verify the checksums and review the platform instructions before installing.

The [CI workflow](https://github.com/maqalaqil/bolt/actions/workflows/ci.yml?query=branch%3Amaster) builds Ubuntu installers, a Windows installer and portable development archives with SHA-256 checksums. Open a successful run and download the artifact for your platform. These builds are unsigned. For a local build, follow the [desktop build guide](docs/desktop.md#build-and-check-a-package).

On macOS, quitting the managed app stops its VM and containers. On Linux and Windows, services can outlive the window while the Linux host or WSL guest stays up. The desktop starter runs offline. Use the Linux CLI for the port publishing and Compose examples below.

## Linux quick start

Use a regular account on Linux x86-64 or ARM64 with [user namespaces and OverlayFS](docs/operations.md#preflight). Build with stable Rust. The example uses [crane](docs/registry.md) to download Alpine.

```bash
git clone https://github.com/maqalaqil/bolt.git
cd bolt
cargo build --locked --release
export PATH="$PWD/target/release:$PATH"
bolt pull alpine:3.22.8 alpine:demo
bolt run alpine:demo /bin/cat /etc/alpine-release
```

If something does not start, run [`bolt doctor`](docs/operations.md#check-the-host-with-bolt-doctor). It checks the host and prints what to fix. If you have a trusted Alpine minirootfs archive, use `bolt import alpine:demo /path/to/rootfs.tar.gz` instead of the pull. For a temporary smoke test with a verified download, run `bash demo.sh` from the repository root.

## Run a background service

This example uses Alpine’s netcat to serve a fixed HTTP response on a free localhost port. It needs curl on the host. The command returns once the service starts. Keep the application in the foreground inside its container so Bolt can supervise it.

```sh
bolt run -d --name preview --restart on-failure:3 -p 8080 alpine:demo \
  /bin/sh -ec '
    echo "Serving on port 8080"
    while true; do
      printf "HTTP/1.0 200 OK\r\n\r\nHello from Bolt\n" | nc -l -p 8080 >/dev/null
    done'
bolt ps
endpoint=$(bolt port preview 8080)
for attempt in 1 2 3 4 5; do
  curl --noproxy '*' --max-time 2 -fsS "http://$endpoint/" && break
  sleep 1
done
bolt exec preview /bin/cat /etc/alpine-release
bolt logs preview
```

The server keeps running after the terminal closes. Stop it with `bolt stop preview`. The supervisor can retry a failed process up to three times in this example. It does not restore services after a host reboot. Each attempt starts with fresh scratch storage. Mount a [named volume](docs/mounts.md#manage-local-volumes) for data that should survive restarts.

See [background services](docs/services.md) for health checks, restart policies, log retention and graceful shutdown.

## Run a local web stack

The [three-container example](examples/stack/) builds a Python image from a Dockerfile. A setup job initializes SQLite, a worker increments a counter and a web process serves the value. Install [BuildKit and crane](docs/build.md) on Linux first. The build uses an existing BuildKit daemon. The running stack needs no Docker Engine. Its web service starts from the Dockerfile’s `ENTRYPOINT` and `CMD`. The initializer and worker override just the final argument.

```bash
export PATH="$PWD/target/release:$PATH"
cd examples/stack
bolt compose up --build --wait --wait-timeout 30
bolt compose ps
curl -fsS http://127.0.0.1:18080/
bolt compose logs web
bolt compose down
```

`--wait` returns after the worker commits its first update and the web service passes an HTTP check. Both retry up to three times after a process failure. Run `bolt compose up --wait` again to see the counter resume from the named volume. Use `bolt compose down` to stop it. See [Compose](docs/compose.md) for startup ordering and port limits.

## Docker compatibility

Use the interface that started a container to manage it. Each has its own list of running containers. For the Docker row, set `socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"` after starting the [local API](#local-api).

| Started with | List | Read logs | Stop |
| --- | --- | --- | --- |
| `bolt run -d` | `bolt ps` | `bolt logs NAME` | `bolt stop NAME` |
| `bolt compose up -d` | `bolt compose ps` | `bolt compose logs SERVICE` | `bolt compose down` |
| Docker CLI on the Bolt socket | `docker -H "unix://$socket" ps` | `docker -H "unix://$socket" logs NAME` | `docker -H "unix://$socket" stop NAME` |

The [Docker Compose plugin](docs/compatibility.md#run-a-docker-compose-project-offline) can start, inspect, log and remove offline services on the Bolt socket. It can also [publish a web service on localhost](docs/compatibility.md#publish-a-web-service-with-docker-compose). For a multi-service project, [declare an internal bridge](docs/networking.md#share-an-internal-bridge-with-docker) to enable service names and aliases. With [Linux ID mappings](docs/registry.md#run-as-a-non-root-user), official service images such as Redis and PostgreSQL run unmodified and each service can use its own account. [Restart a container](docs/api.md#restart-a-container) to keep its ID and writable files while the server runs. Use [Bolt Compose](docs/compose.md) for health gates and automatic retries. Before migrating, run [`bolt image check`](docs/registry.md#check-image-compatibility-offline) on your local tags to find unsupported image users and missing startup commands.

## Local API

Run the daemon in a private directory. The socket is created with mode 0600. Supply an unused path and keep the process in the foreground to inspect output.

```bash
export BOLT_HOME="${BOLT_HOME:-$HOME/.local/share/bolt}"
mkdir -p -m 700 "$BOLT_HOME/run"
bolt serve --socket "$BOLT_HOME/run/bolt.sock" </dev/null
```

In another terminal, use the same store and replace `local:demo` with `alpine:demo` if you followed the quick start. Follow the [Docker CLI walkthrough](docs/api.md#use-the-docker-cli). Stopping `bolt serve` stops its containers. Standalone and Compose services use their own supervisors.

## MCP Code Mode

Connect an AI agent to Bolt through the bundled [Code Mode server](docs/mcp.md). The client sees two tools. Use `search` to filter the operation catalog and `execute` to combine calls in one JavaScript function. For example, return only the names of unhealthy services.

```js
async () => (await bolt.containers.list())
  .filter(c => c.health === "unhealthy")
  .map(c => c.name)
```

Open **Runtime → MCP Code Mode**, choose your client and connect. Restart the client for read-only access. Bolt includes the runtime on macOS, Linux and Windows. No Node.js installation or manual config editing is needed for supported clients. The Linux CLI archive also supports `./bolt-mcp --connect codex`.

## Documentation

| Task | Guides |
| --- | --- |
| Connect an AI agent | [MCP Code Mode](docs/mcp.md) · [Access controls](docs/mcp.md#choose-permissions) |
| Run applications | [Services](docs/services.md) · [Compose](docs/compose.md) · [Web stack](examples/stack/) |
| Prepare images | [Pull and import](docs/registry.md) · [Dockerfiles](docs/build.md) · [Snapshots and clones](docs/snapshots.md) |
| Connect and store data | [Networking](docs/networking.md) · [Bind mounts and volumes](docs/mounts.md) |
| Automate work | [Parallel workers](docs/pool.md) · [Engine API](docs/api.md) · [Docker commands](docs/docker-cli.md) |
| Operate safely | [Operations](docs/operations.md) · [Resource limits](docs/limits.md) · [Security](SECURITY.md) |
| Develop Bolt | [Contributing](CONTRIBUTING.md) · [Roadmap](docs/roadmap.md) · [Releases](docs/releasing.md) |

## Repeat the benchmarks

[The dev.17 report](results/0.3-dev.17/) covers 140,400 timed jobs in nine LinuxKit guests on one Apple M4 Max. Bolt led 81 of 84 pooled comparisons against Kiri Lite and 84 of 84 against Docker. Kiri led three maximum latency comparisons. These tests measure container lifecycle costs. They do not measure long-running application throughput or reliability.

[Reproduce the benchmarks](docs/benchmarking.md) · [Previous results](results/) · [Changelog](CHANGELOG.md)

[MIT license](LICENSE) · [Third-party software](THIRD_PARTY.md)
