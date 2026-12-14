# Repeat the Linux VM comparison

This optional harness runs all three engines in a disposable Linux guest. QEMU translates CPU instructions in software. Results are useful for checking the comparison under emulation. Native Linux or Apple Silicon timings can differ greatly, and the ranking can change.

## Requirements

Use a regular account on Debian 13 x86-64. Allow 3 GiB of free memory and at least 2 GiB of free working space on an executable local filesystem. The host needs Bash, Python 3, curl, GNU tar, dpkg-deb, xz-utils, and the common Debian 13 shared libraries required by Python 3.13 and QEMU. The script unpacks pinned versions of QEMU, the Linux kernel and several libraries locally. If a shared library is missing, the Debian runtime dependencies of python3.13 and qemu-system-x86 provide it.

Build the static executable in the project root with Rust and its x86_64-unknown-linux-musl target available.

```bash
cargo build --locked --release --target x86_64-unknown-linux-musl
bash bench/vm/run.sh
```

For a short functional check with an existing Bolt executable, run

```bash
BOLT_BIN=/absolute/path/to/bolt RUNS=1 WARMUPS=0 bash bench/vm/run.sh
```

The host downloads approximately 225 MB of public packages over HTTPS. The SHA-256 hashes in `downloads.lock` pin every archive. The guest has no external network interface. It receives the prepared benchmark and writes back logs and JSON through a temporary shared directory. No host daemon, host container images, or host Docker configuration are used.

## Parameters and output

| Variable | Default | Meaning |
| --- | --- | --- |
| `BOLT_BIN` | `target/x86_64-unknown-linux-musl/release/bolt` | Linux x86-64 executable |
| `RUNS` | 20 | Timed samples per engine per workload |
| `WARMUPS` | 3 | Extra untimed samples before measurement |
| `RESULT_DIR` | Timestamped subdirectory in the current directory | A new directory for the results |
| `BOLT_VM_CACHE` | Temporary | Set a private directory to retain verified downloads between runs |
| `VM_TIMEOUT` | 1800 | Maximum guest run time in seconds |

The run saves `cli.json` for both workloads, `api.json` for /bin/true and `api-shell.json` for the shell workload. Each report contains individual timings and summaries. The run also saves the console and daemon logs. All three JSON reports must indicate success. For a meaningful comparison, keep the machine idle and use more than one sample. The timeout covers guest runtime only.

## Configuration

- QEMU 10.0.13 with multi-threaded TCG, two virtual CPUs, a 512 MiB translation cache and 2304 MiB of guest RAM.
- Debian kernel 6.12.117+deb13-amd64 with cgroup v2, OverlayFS, a memory-backed root and no swap.
- Docker Engine 29.10.2 with the classic overlay2 driver, bridge and firewall configuration disabled. Kiri Lite 0.3.3 runs alongside it.
- Each engine uses the same extracted contents of Alpine 3.22.8 for x86-64. The Docker save archive is created by `bench/mkimage.py`. Bolt imports its uncompressed layer directly.
- All three start with an empty image store. Preparation, imports and readiness checks are outside the timed samples. The Docker and Kiri CLI measurements use the same Docker client with distinct Unix sockets. The direct API test avoids this client overhead.
- The benchmark tests run as root inside the disposable guest. Bolt uses its own isolated user namespace. No additional host privileges are requested.
