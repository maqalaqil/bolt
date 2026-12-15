# Bolt for macOS

## Run a bundled job on Apple Silicon

Open **Bolt.app**, keep **Built-in** selected and click **Run job** or press Command-Return. The default script prints the Linux architecture and container identity. Select **Examples → Write a temporary file** to try a disposable write. Every run gets a new guest. A second run cannot see the previous file. The built-in mode is for short, trusted shell jobs on the bundled Alpine image.

This mode uses Apple Virtualization and the existing ARM64 kernel at `/Applications/Docker.app/Contents/Resources/linuxkit/kernel`. It does not start Docker Desktop, contact its daemon or read Docker images. The kernel is not included in the app. If your installation lacks a compatible kernel, use the Lima option below. The app is locally signed for development and has no Developer ID signature or notarization.

Each job boots a two-vCPU, 512 MiB Linux VM with a read-only system disk, a temporary job disk, no shared host directories and no network interface. The guest imports the checksum-verified Alpine 3.22.8 archive into RAM and runs Bolt as an unprivileged guest user. UID 0 in the output is local to the container. The helper returns the job’s exit code and up to 256 KiB of output. The guest limits execution to 60 seconds and the host stops waiting after 70 seconds. Cancelling closes the helper and ends the disposable VM. Scripts can appear in local process arguments, so keep secrets out of the editor.

The app timer includes VM startup, import and teardown. For sustained throughput, use the Linux CLI or API inside a running guest. The [engine benchmarks](../results/0.2-rc.1/) exclude VM startup.

### Build the local app

Use Apple Silicon, macOS 13 or later, Xcode command line tools, Rust with rustup and an ext4 image builder. Install e2fsprogs if `mke2fs` is unavailable. The build needs no Docker service, sudo or persistent VM. From the repository root, choose an unused output path.

```bash
rustup target add aarch64-unknown-linux-musl
# If using Homebrew e2fsprogs, make its sbin directory available.
export PATH="$(brew --prefix e2fsprogs)/sbin:$PATH"
bash macos/package.sh "$PWD/target/Bolt.app"
bash macos/test-offline.sh "$PWD/target/Bolt.app"
```

Set `BOLT_FIXTURE` to a previously downloaded Alpine 3.22.8 aarch64 minirootfs tar.gz for offline packaging. The script verifies its digest, embeds the static ARM64 Linux executable, builds the SwiftUI application and signs the guest helper locally with the virtualization entitlement. The Linux kernel stays outside the bundle.

## Use a running Lima instance

Select **Lima** to work with additional imported images. The SwiftUI companion connects to a running Linux VM through [Lima](https://lima-vm.io/docs/reference/limactl_shell/). It checks the Bolt version, lists local images, launches a short shell job with isolated networking, and displays its output and exit status. It uses no TCP endpoint and never starts, stops or replaces the VM.

## Prepare a Linux guest

Use macOS 13 or later, Xcode command line tools with Swift 5.9 or later and a recent Lima installation. Install Lima if needed with `brew install lima`. Check running instances with `limactl list`. The example uses a guest named `bolt`. Substitute your instance name everywhere, including the window's **Lima VM** field.

If you want a new guest on a Mac with Apple's Virtualization framework, [Lima's start command](https://lima-vm.io/docs/reference/limactl_start/) can create one. This optional step allocates a new Linux VM.

```bash
limactl start --name=bolt --vm-type=vz template:debian
limactl shell --workdir=/ bolt uname -m
```

Use a Debian 13 guest or another Linux distribution with Bash, tar, curl, GNU coreutils, a C linker, stable Rust 1.85+ and the Linux features listed in the project README. Verify Rust inside the VM with `limactl shell --workdir=/ bolt cargo --version`. If needed, install the guest build tools with `sudo apt install build-essential ca-certificates curl` inside Debian and follow the [Rust installation instructions](https://www.rust-lang.org/tools/install) for the guest user. A kernel policy denying user namespaces or rootless OverlayFS will prevent job launch.

## Install the guest CLI and an Alpine image

Run these commands from the repository root on the Mac.

```bash
bash macos/install-guest.sh bolt
bash macos/import-alpine.sh bolt
```

The first script streams Cargo.toml, Cargo.lock and src into a new temporary directory in the guest, builds with Cargo and installs the binary at the guest user's `~/.local/bin/bolt`. It refuses to replace an existing binary. To upgrade, move the existing binary aside in the guest first. Both guest setup scripts run without sudo. The guest needs network access for Cargo downloads and the Alpine fixture.

The build follows the Linux guest's CPU architecture. Apple Silicon users should see `aarch64` and Intel users `x86_64` with native guests. The second script checks the matching Alpine 3.22.8 minirootfs SHA-256, imports it as `alpine:demo` and runs a read-only smoke test. It leaves a pre-existing tag unchanged. Use a dedicated guest and trusted images only.

## Launch the Lima client from source

```bash
cd macos
swift test
swift run -c release BoltCompanion
```

The companion searches for limactl at /opt/homebrew/bin/limactl and /usr/local/bin/limactl. For a custom path, export `BOLT_LIMACTL="$(command -v limactl)"` first.

1. Enter the running instance name and click **Connect**.
2. Select **alpine:demo**. Keep **Read-only root** checked for the example.
3. Click **Run job** or press Command-Return. Look for the guest architecture and exit 0.
4. Uncheck **Read-only root** to try a disposable write such as `echo ready > /tmp/result && cat /tmp/result`. A subsequent job receives a clean root filesystem.

The app runs `/bin/sh -ec` inside the selected container. It provides no interactive stdin. A guest timeout requests termination after 60 seconds and forces it two seconds later. **Cancel client** ends the local Lima command. A remote job may continue until the guest timeout. The app displays the first 256 KiB of combined output after each command ends. Commands and payloads may appear in process arguments, so keep secrets out of the editor.

## Verification scope for Lima

The Foundation bridge tests run on Linux and macOS. They cover argument boundaries, validation, image selection data, output limits, exit codes and cancellation. The development build and offline guest were exercised on Apple Silicon. The Lima bridge has automated tests. An end-to-end Lima connection still needs an installed and running Lima instance.
