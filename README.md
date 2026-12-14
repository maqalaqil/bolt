# Bolt 0.1.0

Bolt runs short-lived Linux jobs from a local root filesystem. The CLI launches one fresh child directly. The optional service accepts a small subset of the Docker Engine API over a private Unix socket. Both paths share the same Rust launcher.

The [benchmark results](results/README.md) include the raw samples and test configuration. All three engines ran in the same emulated Linux guest. A separate run measures Bolt by itself on the outer Linux host.

## Try it in under a minute

On x86-64 Linux, first build with Rust. Then run the demo as a regular user.

```bash
cargo build --locked --release
BOLT_BIN="$PWD/target/release/bolt" bash demo.sh
```

The demo uses the selected executable, downloads and checks a pinned Alpine minirootfs, runs two isolated jobs, then times 30 launches for each workload. It deletes its temporary store when it exits. It needs Bash, curl, gzip, sha256sum and Python 3.9+. For offline use set `BOLT_FIXTURE` to the matching Alpine 3.22.8 x86-64 minirootfs tar.gz.

The kernel must support user, PID, network, mount, IPC and UTS namespaces, procfs, tmpfs, close_range and rootless OverlayFS with userxattr. Linux 6.12 and 6.18 were tested. Managed or nested hosts may restrict these features. The launcher fails if setup is denied. Use a Linux VM when the host OS lacks those kernel facilities. macOS does not run this binary directly.

**Use only trusted images and commands under a dedicated, unprivileged account.** This prototype has no per-container cgroup CPU, RAM or PID quotas, custom seccomp policy, or independent security audit. The scratch filesystem limit only bounds the writable layer. Never expose the service to untrusted callers.

## Run your own job

Supply a native-architecture, flattened tar or tar.gz, such as a trusted Alpine minirootfs or a Docker container export. It must have real /dev, /proc and /tmp directories and a /bin directory or symlink. A multi-layer docker save archive is a different format. The importer does not fetch from registries or process image entrypoints.

```bash
export BOLT_HOME="$HOME/.local/share/bolt"
target/release/bolt import local:demo /path/to/rootfs.tar.gz
target/release/bolt images
target/release/bolt run --rm --network none --hostname lab -w /tmp -e NAME=developer local:demo \
    /bin/sh -ec 'echo "Hello $NAME from $(hostname), PID $$" && echo done > /tmp/marker'
target/release/bolt run --read-only local:demo /bin/sh -ec 'test ! -e /tmp/marker'
target/release/bolt run --trace --scratch-mb 64 local:demo /bin/true
```

The CLI always discards changes when a job ends. Only isolated networking is available. The network namespace has no external interface. The command receives explicit environment values plus HOME, PATH and HOSTNAME. Standard input, output and error come from the caller. There is no TTY allocation, port mapping, host volume sharing, detached CLI mode, Dockerfile builder, Compose support or persistent database snapshot feature.

| Outcome | Exit code |
| --- | --- |
| Command finished | Command exit code |
| Terminated by signal | 128 plus the signal number |
| Launcher or setup error | 125 |
| Could not execute program | 126 |
| Program not found | 127 |

## What the runtime does

1. Import hashes the archive, validates the required paths, extracts it once, then atomically updates the tag. File ownership is flattened to the importing user. Tags use letters, digits, underscore, period, colon and dash. Use a private local filesystem for the store.
2. A single fork-like Linux clone creates a new child and six namespaces. UID 0 and GID 0 inside map to the caller outside. The job itself becomes PID 1.
3. The child makes mount propagation private and mounts an OverlayFS view above the image, using fresh tmpfs upper and work directories. The writable layer defaults to 128 MiB. It adds read-only procfs and selected devices.
4. The child changes root with pivot_root, detaches the old root, clears capabilities, sets no_new_privs, closes inherited file descriptors above 2 and executes the command. The parent waits for it. The kernel releases private mounts with the namespace.

The runtime uses a single-threaded parent. Do not call the raw clone path from a multithreaded server. Short jobs should avoid spawning background processes. The payload must handle its own PID 1 duties. There is no independent init process or graceful shutdown manager.

## Local API

Run the daemon in a private directory. The socket is created with mode 0600. Supply an unused path and keep the process in the foreground to inspect output.

```bash
mkdir -p -m 700 "$BOLT_HOME/run"
target/release/bolt serve --socket "$BOLT_HOME/run/bolt.sock" </dev/null
```

The daemon accepts one HTTP/1.1 client at a time. It supports the following subset, with an optional /v1.44 prefix. Calls are synchronous. Waiting on a long job will block other requests. The server retains up to 64 in-memory records until clients remove them. A restarted server has no prior state. Reuse of a stale socket filename requires removing the old socket after verifying the prior process has exited.

| Request | Behavior |
| --- | --- |
| GET /version | Report Bolt and API versions |
| GET /images/{tag}/json | Return the archive ID and uncompressed layer digest |
| POST /containers/create | Accept Image, Cmd and HostConfig with NetworkMode set to none. Also accepts Env, Hostname and WorkingDir |
| POST /containers/{id}/start | Launch the job. Setup and command errors appear in the wait status |
| POST /containers/{id}/wait | Wait for exit and return StatusCode |
| POST /containers/{id}/stop or /kill | Immediately send SIGKILL if still running |
| DELETE /containers/{id} | Remove the record. Use ?force=1 to terminate a running child |

Create requests must have Content-Length. The daemon inherits the caller's standard streams and provides no attach, log or input API. Use the CLI for interactive output. The benchmark client's [source](bench/api_control.py) shows the complete request sequence.

## Build and test

Use current stable Rust on Linux. The bundled x86-64 musl binary was built with Rust 1.100.1. 

```bash
cargo build --release --locked
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
BOLT_TEST_ROOTFS=/absolute/path/to/alpine-minirootfs.tar.gz \
    cargo test --locked --test containers -- --ignored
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

To measure native performance with both Docker and Kiri Lite already running on the same Linux x86-64 machine, set the two local socket paths as needed. This procedure loads a benchmark image tagged bolt-local:bench into each daemon if missing and leaves that image available. Use dedicated local test engines. It starts a temporary Bolt server, verifies image identity, rotates engine order for API trials, shuffles CLI trials and writes JSON into a new results directory. Default native settings are 100 samples and 5 warmups per engine and workload.

```bash
DOCKER_SOCKET=/run/docker.sock KIRI_SOCKET=/run/kiri/docker.sock BOLT_BIN="$PWD/target/release/bolt" bash bench/native.sh
```

For a separate Bolt-only timing with an already imported bolt-local:bench tag, use the following.

```bash
BOLT_CMD=target/release/bolt python3 bench/compare.py --engines bolt --runs 200 --warmups 10 --output native.json
```
