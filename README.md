<p align="center"><img src="assets/bolt.svg" alt="Bolt" width="126" height="126"></p>

<h1 align="center">Bolt</h1>
<p align="center"><strong>Run a Linux job. Keep the result. Discard the container.</strong></p>
<p align="center">
  <a href="https://github.com/maqalaqil/bolt/actions/workflows/ci.yml"><img alt="Build and tests" src="https://github.com/maqalaqil/bolt/actions/workflows/ci.yml/badge.svg?branch=master"></a>
  <a href="LICENSE"><img alt="License MIT" src="https://img.shields.io/badge/license-MIT-14765d"></a>
</p>
<p align="center">
  <a href="#linux-quick-start">Linux CLI</a> · <a href="#desktop-apps">Desktop apps</a> · <a href="docs/compatibility.md">Docker compatibility</a> · <a href="docs/api.md">API</a> · <a href="results/0.3-dev.17/">Benchmarks</a> · <a href="docs/operations.md">Operations</a> · <a href="CHANGELOG.md">Changelog</a>
</p>

Bolt is a rootless container runner written in Rust for **trusted Linux jobs and local development services**. Run a command without a daemon, prepare parallel workers for a batch, or start a web service with a persistent database. A private Unix socket supports a subset of the Docker Engine API.

**0.3.0-dev.17** on `master` is a development build. The [published 0.2.0-rc.2 binaries](https://github.com/maqalaqil/bolt/releases/tag/v0.2.0-rc.2) predate service support. Build from source for the examples below.

Bolt is MIT licensed. Use a dedicated unprivileged account, trusted images and private storage. The runtime has no independent isolation audit and sets no CPU, memory or process quota by default. Read the [security policy](SECURITY.md) and [deployment checklist](docs/operations.md) before running real workloads.

## Desktop apps

Bolt opens on [**Containers**](assets/bolt-home.png). Click **Run container**, leave the bundled `alpine:demo` image on **Keep running** and click **Run**. Select the new row to follow its logs, inspect the container or stop it. The starter prints the time every five seconds until you stop it.

You can also click **Run** beside an image in **Images**. Bolt uses the image’s configured command when available. Choose **Custom command** to override it. **Scripts** and **History** are separate views for short tasks.

The desktop packages include the engine and Alpine image. Desktop jobs use isolated networking. You can get started without installing Docker Desktop or Lima.

![Bolt showing the container list and live logs on macOS](assets/bolt-containers.png)

| System | How jobs run | Get started |
| --- | --- | --- |
| macOS on Apple Silicon | A private Linux VM using Apple Virtualization | [Build and open Bolt.app](docs/macos.md) |
| Linux x86-64 or ARM64 | Native rootless engine with Ubuntu packages | [Install Bolt on Linux](docs/linux.md) |
| Windows x86-64 | A dedicated WSL 2 guest managed by Bolt | [Install Bolt on Windows](docs/windows.md) |

The [CI workflow](https://github.com/maqalaqil/bolt/actions/workflows/ci.yml?query=branch%3Amaster) builds Ubuntu installers, a Windows installer and portable development archives with SHA-256 checksums. Open a successful run and download the artifact for your platform. These builds are unsigned. For a local build, follow the [desktop build guide](docs/desktop.md#build-and-check-a-package).

### Running an image on macOS

[![Reviewing an image and container name before launch](assets/bolt-run.png)](docs/macos.md)

On Apple Silicon, Bolt Linux uses a bundled kernel and private disk. Imported images persist when you quit. Running containers stop when you quit the app. Use **Images** to import a trusted ARM64 root filesystem. **Runtime** also offers **Isolated Linux** for disposable VMs or [an existing Lima instance](docs/macos.md#optional-external-lima-instance). Upgrades keep your previous choice.

For a one-off task, open [**Scripts**](assets/workspace.png), enter a shell command or choose an example and press **Command-Return**. Review the output and exit status in **History**, which keeps up to 20 results in memory.

## Linux quick start

Build with stable Rust on Linux x86-64 or arm64. The demo checks the SHA-256 of a pinned Alpine minirootfs, runs two jobs to verify that writes disappear and times 30 launches per workload. It uses a temporary store. It needs Bash, curl, gzip, sha256sum and Python 3.9+.

```bash
git clone https://github.com/maqalaqil/bolt.git
cd bolt
cargo build --locked --release
bash demo.sh
```

Use Linux with unprivileged user namespaces, PID, network, mount, IPC and UTS namespaces, procfs, tmpfs, close_range and rootless OverlayFS. The demo chooses a matching, pinned Alpine image on both supported architectures. Parallel batches need Linux process descriptors. Live exec and [health checks](docs/services.md#health-checks-and-restarts) need Linux 5.8 or newer with pidfd-based `setns`. Resource-limited exec also requires `clone3` with `CLONE_INTO_CGROUP`. Directory mounts need Linux 5.12 or newer. Connected services require nested user namespaces. [Bridge networking](docs/networking.md) also needs Linux 5.12 or newer and iproute2. Outbound access uses slirp4netns. Use the [operations guide](docs/operations.md) to check the host, configure resource budgets and plan rollback.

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

`--wait` returns after the worker commits its first update and the web service passes an HTTP check. Both retry up to three times after a process failure. Run `bolt compose up --wait` again to see the counter resume from the named volume. Use `bolt compose down` to stop it. See [Compose](docs/compose.md) for startup ordering and port limits. For a single background job use [`bolt run -d`](docs/services.md). Add `-p 8080` to request a free loopback port and use `bolt port NAME 8080` to read its address. The Compose equivalents are `ports: [8080]` and `bolt compose port SERVICE 8080`. In a project, [network aliases](docs/networking.md) let a service answer to more than one DNS name.

### Run commands in a live service

Use [`bolt exec`](docs/services.md#run-a-command-inside-a-service) to read or change a running container’s files. For example, with a local Alpine tag named `alpine:demo`, write a file through a pipe and read it back from a second command.

```sh
bolt run -d --name lab alpine:demo /bin/sleep 120
printf '%s\n' 'ready' | bolt exec -i -w /tmp lab /bin/sh -ec 'cat > state'
bolt exec lab /bin/cat /tmp/state
bolt stop lab
```

For an interactive shell, run `bolt exec -it lab /bin/sh` before stopping the job. Use `bolt compose exec -it worker /bin/sh` in a running Compose project or `-T` for scripts. For containers started through the Bolt socket, use [`docker exec`](docs/api.md#execute-a-command-in-a-running-container). Commands share the service’s filesystem, network and resource limits. Use fresh containers when jobs need independent state.

### Connect two services

With a local Alpine tag named `alpine:demo` and iproute2 on the Linux host, try the [private bridge example](examples/bridge.yaml).

```sh
bolt compose -f examples/bridge.yaml up --exit-code-from client
```

The client resolves `web` by name and prints `hello bridge`. Neither service has an outbound route or a published port. Use [network settings](docs/networking.md) to enable outbound IPv4 explicitly.

### Docker compatibility

On Linux, point the Docker CLI at a private Bolt socket. [Check your workflow](docs/compatibility.md) before switching. Docker Compose can discover projects and services with `ls` and `ps` when containers carry the expected labels. Use `bolt compose` for the supported project lifecycle. The [Docker CLI guide](docs/api.md#use-the-docker-cli) covers foreground and detached runs, `--rm`, `logs -f`, interactive shells, piping input, detaching and reattaching, resizing terminals, sending signals and graceful shutdown. With a running server and an imported local tag, try a short job.

```sh
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
printf 'hello from Bolt\n' | docker -H "unix://$socket" run --rm -i --network none --pull never local:demo cat
docker -H "unix://$socket" run --rm -it --network none --pull never local:demo /bin/sh
```

Exit the shell with `exit` or Ctrl-D. To reconnect later, give the job a name with `--name lab` before the image tag, detach with Ctrl-P followed by Ctrl-Q, then use `docker -H "unix://$socket" attach lab`.

You can also [watch container and volume events](docs/api.md#watch-lifecycle-events), [reuse a named volume](docs/api.md#use-named-volumes) or [share selected host directories](docs/api.md#share-a-host-directory). For a local web server, use `--network bolt-loopback -p 127.0.0.1::8080` and look up its address with [`docker port`](docs/api.md#publish-a-local-tcp-port).

The adapter requires a native local tag and an explicit network mode. Choose `none` for offline jobs or `bolt-loopback` for a private local listener. Use Bolt Compose for a project bridge, service DNS or outbound networking. Keep Docker for workflows that need multiple networks per service, non-root image users or the full Compose and Engine APIs.

### Run an image with its defaults

After [building](docs/build.md) or [pulling](docs/registry.md) an image, inspect its saved command, environment, working directory and user. For example, after building the stack above, you can check the image or run a different Python command.

```sh
bolt image inspect bolt-stack:local
bolt run --entrypoint python3 bolt-stack:local --version
```

`bolt run TAG` uses the image's entrypoint and default arguments. Arguments after `TAG` replace `CMD`. Use `--entrypoint PROGRAM` to replace the entrypoint and discard the default arguments. Override individual variables with `-e NAME=VALUE` and the directory with `-w /path`. Bolt rejects execution if the image requests a user outside its single root mapping.

**Upgrading from an older build?** Existing tags keep their old behavior. Pull or build them again to capture the defaults. Back up the store first. See [upgrade and rollback](docs/operations.md#upgrade-and-rollback).

## Prepare once and fork a job

The registry example requires [crane](docs/registry.md). An existing flattened tar can also be imported directly. Use a new tag for each snapshot and clone.

```bash
export PATH="$PWD/target/release:$PATH"
bolt pull alpine:3.22.8 alpine:demo
bolt snapshot alpine:demo prepared /bin/sh -ec 'echo ready > /tmp/state'
bolt clone prepared lab --count 3
bolt run lab-2 /bin/cat /tmp/state
bolt pool --size 8 --parallel 4 --runs 200 prepared /bin/true
bolt compose -f examples/compose.yaml up
```

| Capability | Scope in this build |
| --- | --- |
| [Prewarmed jobs](docs/pool.md) | Run up to 64 independent jobs at once. Every run consumes a clean child. The report separates dispatch from total work. |
| [Filesystem snapshots](docs/snapshots.md) | Capture a successful job as a flattened image, then make metadata-only branches. |
| [Registry and archive pulls](docs/registry.md) | Fetch and validate a complete image through crane. The lazy option defers the full transfer until first use. |
| [Dockerfile builds](docs/build.md) | Use an existing BuildKit daemon and import a validated native image with crane. |
| [Directory mounts](docs/mounts.md) | Share selected host directories and keep data on named volumes across runs. |
| [Compose](docs/compose.md) | Validate batch jobs or supervise services, order dependencies, inspect output and stop the project. |
| [Background services](docs/services.md) | Publish TCP ports on the Linux host’s IPv4 loopback address. |
| [Networking](docs/networking.md) | Private per-service addresses and DNS on one Linux bridge. Optional outbound IPv4 through slirp4netns. |
| [Resource limits](docs/limits.md) | Optional delegated cgroup v2 CPU, memory and task limits. |
| [Mac companion](docs/macos.md) | SwiftUI front end with managed and disposable Linux guests on Apple Silicon and optional Lima integration. |

## Reading performance results

### Bolt 0.3.0-dev.17

Bolt led **81/84 pooled comparisons against Kiri Lite** and **84/84 against Docker**. Across the three individual runs, Bolt won 77 of the same comparisons every time against Kiri Lite and all 84 every time against Docker.

Each column counts strict leads for sustained traffic across two commands at one, two, four and eight concurrent API clients.

| Peer | Jobs/s | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: | ---: |
| Kiri Lite | 8/8 | 8/8 | 8/8 | 8/8 | 5/8 |
| Docker | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |

Bolt won both comparisons that favored Kiri in dev.16. Four-client shell p99 fell from 43.632 ms to 7.632 ms for Bolt. Kiri recorded 15.176 ms in this run. The single-client no-op maximum was 10.964 ms for Bolt and 62.778 ms for Kiri. Leaving out the third guest reverses that result.

Kiri won three other sustained maximums, for no-ops with two and four clients and the shell with four clients. All three slowest Bolt jobs occurred in the first guest. The pooled score against Kiri fell from 82/84 in dev.16 to 81/84.

The [140,400-job report](results/0.3-dev.17/) includes raw timings, results for each guest and an offline verifier. We tested the packaged Linux ARM64 engine on one Apple M4 Max in nine fresh LinuxKit 6.12.76 guests with cached Alpine images and job networking disabled. Image imports, VM boot and desktop startup are outside the timings.

<details>
<summary>Earlier results from dev.16, dev.15 and previous builds</summary>

### Bolt 0.3.0-dev.16

Bolt led **82 of 84 pooled comparisons against Kiri Lite** and **84 of 84 against Docker**. Each score combines three guests per series. The individual results varied.

Each column counts strict leads for sustained traffic across two commands at one, two, four and eight concurrent API clients.

| Peer | Jobs/s | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: | ---: |
| Kiri Lite | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Docker | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |

Bolt had the lower two-client no-op maximum in all three guests. Across 3,600 requests per engine, the slowest took **12.902 ms for Bolt** and **19.101 ms for Kiri**. In dev.15, Kiri led that comparison.

Kiri won two pooled comparisons. The four-client shell p99 was 15.914 ms for Kiri and 43.632 ms for Bolt in the short tests. The sustained single-client no-op maximum was 15.378 ms for Kiri and 22.616 ms for Bolt. Docker won one comparison in the first short-job guest.

The [140,400-job report](results/0.3-dev.16/) includes raw timings, results for each guest and an offline verifier. We tested the packaged Linux ARM64 engine on one Apple M4 Max in nine fresh LinuxKit 6.12.76 guests with cached Alpine images and job networking disabled. Image imports, VM boot and desktop startup are outside the timings.

### Bolt 0.3.0-dev.15

Bolt led **44/44 short-job comparisons against Kiri Lite** and **44/44 against Docker**. Under sustained load, Bolt led **39/40 against Kiri Lite** and **40/40 against Docker**. These scores pool three fresh guests per series. The individual sustained results against Kiri were 38/40, 38/40 and 39/40.

Each column counts strict leads for sustained traffic across two commands at one, two, four and eight concurrent API clients.

| Peer | Jobs/s | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: | ---: |
| Kiri Lite | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Docker | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |

Kiri led on the slowest two-client no-op at **11.032 ms** against Bolt’s **20.074 ms**. The previous loss on the two-client shell workload did not repeat. A single delay can decide a maximum. The dev.15 import changes are outside the timed workload.

The [140,400-job report](results/0.3-dev.15/) includes raw timings, results for each guest and an offline verifier. We tested the packaged Linux ARM64 engine on one Apple M4 Max in nine fresh LinuxKit 6.12.76 guests with cached Alpine images and job networking disabled. Image imports, VM boot and desktop startup are outside the timings.

### Bolt 0.3.0-dev.14

Bolt led **44/44 short-job comparisons against Kiri Lite** and **44/44 against Docker**. Under sustained load, Bolt led **39/40 against Kiri Lite** and **40/40 against Docker**. These scores pool three fresh guests per series.

Each column counts strict leads for sustained API traffic across two commands and four client counts.

| Peer | Jobs/s | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: | ---: |
| Kiri Lite | 8/8 | 8/8 | 8/8 | 8/8 | 7/8 |
| Docker | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |

Bolt led in all three repeats of both no-op cases where Kiri had the lower maximum in dev.13. With one client, the slowest no-op took 6.332 ms for Bolt and 8.975 ms for Kiri. With four clients the maxima were 10.724 ms and 13.257 ms respectively.

Kiri had the lower pooled maximum for **two-client shell jobs** at 9.525 ms against Bolt’s 34.077 ms. The individual sustained runs against Kiri scored 40/40, 39/40 and 39/40. The second run’s loss was the one-client shell maximum.

The [140,400-job report](results/0.3-dev.14/) includes all nine guests, raw samples, maximum latencies, omissions and an offline verifier. All runs used one Apple M4 Max, the default LinuxKit 6.12.76 kernel, cached Alpine images and disabled job networking. Desktop startup and image downloads are outside the timings. A single stall can decide a maximum.

### Bolt 0.3.0-dev.13

Bolt led **44/44 short-job comparisons against Kiri Lite** and **44/44 against Docker** in [three fresh guests](results/0.3-dev.13/stock/). Every guest and every two-guest subset had the same result. With eight API clients, no-op p99 was 9.15 ms for Bolt, 24.02 ms for Kiri and 116.01 ms for Docker.

Longer blocks contained 1,200 jobs per engine. Each column counts strict leads across two commands at one, two, four and eight clients.

| Sustained API load | Jobs/s | Median | p95 | p99 | Maximum |
| --- | ---: | ---: | ---: | ---: | ---: |
| vs Kiri Lite · three guests | 8/8 | 8/8 | 8/8 | 8/8 | 6/8 |
| vs Docker · one guest | 8/8 | 8/8 | 8/8 | 8/8 | 8/8 |

Kiri had a lower worst-case time in two no-op cases, at one and four clients. The sustained Docker test ran once. All ten guests ran on one Apple M4 Max with the default LinuxKit kernel, cached Alpine images and networking disabled. The [159,600-job report](results/0.3-dev.13/) includes raw samples, the prior-build controls, the two maximum-latency losses and an offline checker. Desktop startup and image downloads are outside the timings.

### Bolt 0.3.0-dev.12

On default LinuxKit, Bolt led **44/44 pooled short-job comparisons** against Kiri Lite 0.3.3 across [five guests](results/0.3-dev.12/head-to-head/). The score stayed at 44/44 when we omitted any one guest. Pooled eight-client no-op p99 was 18.14 ms for Bolt and 31.57 ms for Kiri.

Three individual guests scored 44/44 and two scored 43/44. Kiri won eight-client no-op p99 in trial 2 and eight-client shell p99 in trial 5. Both slowdowns are included in the [raw results](results/0.3-dev.12/head-to-head/#all-ties-and-losses).

We also ran uninterrupted blocks of **1,200 jobs**. The table counts wins against Kiri across two commands and four client counts. We alternated builds across three pairs of fresh guests. Each guest ran one Bolt build and Kiri.

| Sustained load | Throughput | Median | p95 | p99 |
| --- | ---: | ---: | ---: | ---: |
| Bolt dev.12 | 8/8 | 8/8 | 8/8 | 5/8 |
| Bolt dev.11 control | 8/8 | 8/8 | 7/8 | 2/8 |

The new build recorded lower p99 in all eight cases, down 13% to 56% against dev.11. Throughput rose in five cases and fell in three, with the largest decline at 6.3% for the eight-client shell job. Kiri also ran faster in the dev.12 guests, so host conditions may explain some of the difference. See the [charts, raw observations and per-guest results](results/0.3-dev.12/). All trials ran on one Apple M4 Max. We timed only Bolt and Kiri for dev.12.

### Bolt 0.3.0-dev.11

We tested Bolt 0.3.0-dev.11 across **six fresh LinuxKit guests and 50,400 timed jobs** on one Apple M4 Max. Each row pools three trials of the same executable. Scores count the comparisons in which Bolt had lower latency or higher throughput.

| LinuxKit 6.12.76 | Pooled vs Kiri Lite | Per trial vs Kiri Lite | Pooled vs Docker | Per trial vs Docker |
| --- | ---: | --- | ---: | --- |
| [Default settings](results/0.3-dev.11/stock/) | 43/44 | 44/44, 42/44, 44/44 | 44/44 | 44/44, 44/44, 44/44 |
| [`fb_tunnels=initns`](results/0.3-dev.11/) | 44/44 | 44/44, 44/44, 44/44 | 44/44 | 44/44, 44/44, 44/44 |

| LinuxKit | Pooled result | Bolt 0.3.0-dev.11 | Kiri Lite 0.3.3 | Docker 29.10.2 |
| --- | --- | ---: | ---: | ---: |
| Default | Serial API no-op median | 1.206 ms | 2.311 ms | 52.588 ms |
| Default | Serial API shell median | 1.305 ms | 2.415 ms | 54.224 ms |
| Default | Two clients, shell p99 | 4.7188 ms | 15.2943 ms | 102.6146 ms |
| Default | Eight clients, no-op jobs/s | 1,657.4 | 562.2 | 79.3 |
| Default | Eight clients, shell jobs/s | 1,422.3 | 601.4 | 78.7 |
| Tuned | Serial API no-op median | 0.964 ms | 2.011 ms | 50.319 ms |
| Tuned | Serial API shell median | 1.054 ms | 2.122 ms | 51.379 ms |
| Tuned | Two clients, shell p99 | 2.3534 ms | 3.5623 ms | 72.9804 ms |
| Tuned | Eight clients, no-op jobs/s | 2,354.7 | 796.8 | 87.7 |
| Tuned | Eight clients, shell jobs/s | 2,383.3 | 685.0 | 89.6 |

On default LinuxKit, Bolt improved from [38/44 in dev.10](results/0.3-dev.10/stock/) to **43/44** against Kiri Lite. It now leads on all six p99 comparisons it lost previously. Kiri led on eight-client shell p99 at **23.11 ms** against **28.32 ms** for Bolt. One of nine Bolt blocks accounted for the slowdown. All nine count toward the result.

[Five more guests](results/0.3-dev.11/head-to-head/) timed only Bolt and Kiri on default LinuxKit. Bolt led 43/44 across 28,000 jobs, including eight-client shell p99. This time Kiri led on eight-client no-op p99 at 27.87 ms against 49.45 ms for Bolt. The Docker daemon still ran. Removing its jobs changed the spacing between blocks, so we report this comparison separately.

### Sustained API load

Each row counts how often Bolt beat Kiri across eight combinations of workload and concurrency. Each test used a fresh guest and a 500 ms pause between blocks. These checks are separate from the 44 comparisons above.

| LinuxKit | Jobs per block | Throughput | Median | p95 | p99 |
| --- | ---: | ---: | ---: | ---: | ---: |
| [Default, three blocks](results/0.3-dev.11/stress/) | 100 | 8/8 | 8/8 | 8/8 | 8/8 |
| [Default, one block](results/0.3-dev.11/stress/) | 1,200 | 8/8 | 8/8 | 6/8 | **0/8** |
| [Tuned, one block](results/0.3-dev.11/tuned-stress/) | 1,200 | 8/8 | 8/8 | 8/8 | **8/8** |

For offline workers in a dedicated LinuxKit VM, see [how to check and configure fallback tunnels](docs/benchmarking.md#offline-linuxkit-guests). The setting applies to all engines in the guest. With LinuxKit defaults, Bolt [defers some network cleanup](docs/api.md#offline-network-cleanup) during bursts. Reclaiming those resources can overlap later jobs. One sustained run per setting cannot separate the effect of kernel tuning from changes in host load.

### Earlier results

The [three dev.9 trials](results/0.3-dev.9/) scored 44/44 against both peers. An [earlier dev.9 executable](results/0.3-dev.9/initial-build/) scored 43/44 against Kiri and 44/44 against Docker. The [five-trial study of dev.6](results/0.3-dev.6-confirmation/) and the single trials of [dev.7](results/0.3-dev.7/) and [dev.8](results/0.3-dev.8/) each recorded 44/44 against both peers. Results for different executables remain separate.

The earlier [three tuned trials](results/0.3-dev.6-linuxkit/) scored 43/44, 44/44 and 44/44 against Kiri. With LinuxKit defaults, Bolt scored [38/44](results/0.3-dev.6-linuxkit/stock/) after [37/44 in the first run](results/0.3-dev.6/linuxkit/). Kiri led the remaining p99 comparisons. On the [bundled Alpine kernel](results/0.3-dev.6/), the earlier three combined trials scored 44/44 against both peers.

Every job used a fresh container with the same cached Alpine layer, disabled networking and RAM-backed storage on a four-vCPU ARM64 Linux VM. API timing covers creation through removal acknowledgement. CLI timing includes process startup and output capture. These figures exclude VM startup, the Mac interface, pulls, builds, service readiness and network traffic. The engines have different features and isolation controls. See the [method](docs/benchmarking.md), [guest configuration](docs/benchmarking.md#offline-linuxkit-guests) and [release candidate results](results/0.2-rc.2/).

</details>

## Run your own job

Supply a native-architecture, flattened tar or tar.gz, such as a trusted Alpine minirootfs or a Docker container export. It must have real /dev, /proc and /tmp directories and a /bin directory or symlink. A multi-layer docker save archive is a different format. Use [bolt pull](docs/registry.md) for a registry or a Docker save archive. A raw `bolt import` has no startup metadata. The CLI falls back to `/bin/sh` for those tags, while Compose and the API require an executable.

```bash
export PATH="$PWD/target/release:$PATH"
export BOLT_HOME="$HOME/.local/share/bolt"
bolt import local:demo /path/to/rootfs.tar.gz
bolt images
bolt run --rm --network none --hostname lab -w /tmp -e NAME=developer local:demo \
    /bin/sh -ec 'echo "Hello $NAME from $(hostname), PID $$" && echo done > /tmp/marker'
bolt run --read-only local:demo /bin/sh -ec 'test ! -e /tmp/marker'
bolt run --trace --scratch-mb 64 local:demo /bin/true
```

By default the CLI discards changes on exit. Use --snapshot TAG to save a successful job’s filesystem. The default network has no active interface. Enable private loopback with --network loopback or publish a local TCP port with -p 127.0.0.1:18080:8080. Bolt starts with HOME, PATH and HOSTNAME, applies image variables, then applies your explicit values. Standard input, output and error come from the caller. Use -v /absolute/directory:/workspace:ro for a host directory or -v cache:/data for a persistent volume. Mounts and bridged network modes cannot be combined with snapshots.

| Outcome | Exit code |
| --- | --- |
| Command finished | Command exit code |
| Terminated by signal | 128 plus the signal number |
| Launcher or setup error | 125 |
| Could not execute program | 126 |
| Program not found | 127 |

## What the runtime does

1. Import hashes the archive, validates the required paths, extracts it once, then atomically updates the tag. File ownership is flattened to the importing user. Tags use letters, digits, underscore, period, colon and dash. Use a private local filesystem for the store.
2. By default a fork-like Linux clone creates a new child and six namespaces. Monitored jobs request a process descriptor with clone3 and fall back to clone plus pidfd_open when necessary. Loopback services in one Compose project share a network namespace. Each API job has its own network namespace. Bridged services keep separate namespaces connected by virtual Ethernet interfaces. UID 0 and GID 0 inside map to the caller outside. The job becomes PID 1, except during snapshot capture when the archive supervisor takes that role.
3. The child makes mount propagation private. Writable jobs use OverlayFS with fresh tmpfs upper and work directories. The writable layer defaults to 128 MiB. Read-only jobs use a private read-only bind mount, except when a bridge needs a disposable overlay for DNS configuration. It adds read-only procfs and selected devices.
4. The child changes root with pivot_root, detaches the old root, clears capabilities, sets no_new_privs, closes inherited file descriptors above 2 and executes the command. The parent waits for it. The kernel releases private mounts with the namespace.

The runtime uses a single-threaded parent. Do not call the raw clone path from a multithreaded server. Short jobs should avoid spawning background processes. The payload must handle its own PID 1 duties. There is no independent init process. For detached CLI jobs and Compose projects, [graceful shutdown](docs/services.md#graceful-shutdown) sends SIGTERM to running services and waits one second by default. Set `--timeout` on `bolt stop` or `bolt compose down` to choose a different deadline.

## Local API

Run the daemon in a private directory. The socket is created with mode 0600. Supply an unused path and keep the process in the foreground to inspect output.

```bash
export BOLT_HOME="${BOLT_HOME:-$HOME/.local/share/bolt}"
mkdir -p -m 700 "$BOLT_HOME/run"
bolt serve --socket "$BOLT_HOME/run/bolt.sock" </dev/null
```

For bursts of offline API jobs, Bolt can [defer some network cleanup](docs/api.md#offline-network-cleanup) on Linux kernels that create fallback tunnel devices. This trades temporary kernel memory for fewer startup stalls. Each job gets its own network and filesystem.

During sustained traffic, the daemon can also [prepare single-use workers](docs/api.md#standby-workers-for-sustained-offline-jobs) for the same image. This can shorten slow launches at the cost of extra processes, memory and lower peak throughput. Pass `--no-standby` to `bolt serve` to disable preparation and pacing.

The [local API](docs/api.md) handles up to 128 HTTP clients in one nonblocking event loop. Use separate connections for overlapping jobs. Up to 96 connections can wait for exit, pull an image or stream events or output while other clients continue to start, stop or remove jobs. Up to four first-use image pulls run outside the event loop. Requests for the same tag share one pull. Each pull has a five-minute deadline. Preload images before timing. The server retains up to 64 records until removal. Restarting clears them. SIGINT and SIGTERM stop children and remove the socket. After an abrupt crash, verify that the old daemon exited before removing a stale socket. The prefix /v1.44 is optional.

| Request | Behavior |
| --- | --- |
| GET or HEAD /_ping | Negotiate the Docker API version |
| GET /version | Report Bolt and API versions |
| GET /info | [Inspect the server](docs/engine-info.md), container states and local image count |
| GET /events | Stream lifecycle events and replay up to 256 recent entries with time and object filters |
| GET /volumes or /volumes/{name} | List or inspect local named volumes and [filter by label](docs/volumes.md) |
| POST /volumes/create | Create a local volume with optional labels or reuse an existing volume |
| DELETE /volumes/{name} | Remove an empty, unused volume |
| GET /containers/json | List running records, include stopped jobs with `?all=1` or [filter by image, network, TCP port, volume, label and more](docs/api.md#names-and-list-filters) |
| POST /containers/prune | [Remove completed records](docs/api.md#remove-completed-containers) filtered by label or creation time |
| GET /containers/{id}/json | Inspect the command, state, limits and exit code |
| GET /containers/{id}/logs | Read or follow output with optional [timestamps](docs/log-timestamps.md) |
| POST /containers/{id}/attach | Stream live output and optionally send input. Interactive terminals merge stdout and stderr |
| GET /images/json | [List local images](docs/image-list.md) with tags and container counts |
| POST /images/{name}/tag | [Tag a local image](docs/image-list.md#tag-a-local-image) by name or ID |
| GET /images/{name}/json | Inspect a local image by tag or unique ID and read its execution settings and flattened layer digest |
| POST /containers/create | Set an optional `?name=NAME`. Set `Image` and `HostConfig.NetworkMode` to a local tag or image ID and either `none` or `bolt-loopback`. Configure [mounts, ports, command, stdin, terminal, stop settings and limits](docs/api.md#create-options) |
| POST /containers/{id}/rename | Change the name with `?name=NEW` while keeping the original ID |
| POST /containers/{id}/start | Launch the job. Setup and command errors appear in the wait status |
| POST /containers/{id}/exec | Create an [exec command](docs/api.md#execute-a-command-in-a-running-container) for a running container |
| POST /exec/{id}/start | Stream command output with optional stdin, open a terminal or run a non-TTY command detached |
| POST /containers/{id}/resize or /exec/{id}/resize | Resize a live terminal with `?h=ROWS&w=COLS` |
| GET /exec/{id}/json | Check the command’s state and exit code |
| POST /containers/{id}/wait | Return StatusCode on exit or subscribe before start with `condition=next-exit` or `condition=removed` |
| POST /containers/{id}/stop | Allow a graceful exit, then force termination. Defaults to SIGTERM and one second |
| POST /containers/{id}/kill | Send a signal by name or number using `?signal=INT`. Defaults to SIGKILL |
| DELETE /containers/{id} | Remove the record. Use ?force=1 to terminate a running child |

For container routes, use the full ID or exact current name. Exec session routes require the full exec ID. Create requests must have Content-Length. Bolt checks request syntax before fetching a deferred image and verifies the resulting command and user after resolving the tag. An unknown local tag returns 404. A failed deferred pull returns 500. The daemon retains up to 256 KiB of output per job in memory. Inspect and logs expose potentially sensitive information to anyone with socket access. Keep the socket in a private directory. The daemon redirects its own stdin to `/dev/null`. The benchmark client's [source](bench/api_control.py) shows the complete request sequence.

## Build and test

See the [contributor guide](CONTRIBUTING.md) for the native integration suite and [release procedure](docs/releasing.md) for static archives and Mac signing.

Use current stable Rust on Linux. The ARM64 release candidate was built with Rust 1.97.1 and the musl target. Run the namespace tests with a trusted native Alpine root filesystem.

```bash
cargo build --release --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
BOLT_TEST_ROOTFS=/absolute/path/to/alpine-minirootfs.tar.gz \
    cargo test --locked --test api --test containers --test pool --test limits --test compose --test mounts --test snapshot -- --ignored
python3 -B -m unittest discover -s bench -p 'test_*.py'
```

Rebuild the static executable with the following commands.

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --release --locked --target x86_64-unknown-linux-musl
BOLT_BIN="$PWD/target/x86_64-unknown-linux-musl/release/bolt" bash demo.sh
```

## Repeat the benchmarks

To recreate the emulated test on Debian 13 x86-64, use the pinned [VM procedure](bench/vm/README.md). The emulated run downloads the required packages, boots a disposable offline guest, and requires no existing container services.

```bash
bash bench/vm/run.sh
```

To measure performance with both Docker and Kiri Lite already running on the same Linux x86-64 or arm64 machine, set the two local socket paths as needed. This procedure loads a benchmark image tagged bolt-local:bench into each daemon if missing and leaves that image available. Use dedicated local test engines. It starts a temporary Bolt server, verifies image identity, rotates engine order for API trials, shuffles CLI trials and writes JSON and an offline HTML report into a new results directory. The [native benchmark](docs/benchmarking.md) also measures concurrent lifecycle throughput and p95 and p99 latency. Default settings are 100 jobs per block and five warmups per client.

```bash
DOCKER_SOCKET=/run/docker.sock KIRI_SOCKET=/run/kiri/docker.sock bash bench/native.sh
```

For a separate Bolt-only timing with an already imported bolt-local:bench tag, use the following.

```bash
BOLT_CMD=target/release/bolt python3 bench/compare.py --engines bolt --runs 200 --warmups 10 --output native.json
```

## Project resources

[Contributing](CONTRIBUTING.md) · [Report a security issue](SECURITY.md) · [Roadmap](docs/roadmap.md) · [MIT license](LICENSE) · [Third-party software](THIRD_PARTY.md)
