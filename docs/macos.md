# Bolt for macOS

## Run a bundled job on Apple Silicon

The packaged app runs trusted shell scripts on **Apple Silicon with macOS 13 or later**. The built-in runtime includes Alpine Linux, its kernel and the Bolt engine. It works offline without Docker Desktop, Lima, a separate VM or an account.

1. Open **Bolt.app**, choose **Built-in** and click **Run job** or press Command-Return. The example prints the Linux architecture and container identity. Look for **Exit 0** above the output.
2. Choose **Examples → Write a temporary file** and run again. This example allows disposable writes.
3. Choose **Examples → Check for previous writes**. A successful result confirms that the new job cannot see the file.
4. Open any entry in **Recent runs** to inspect its script, root access, duration, exit status and output. **Use script** replaces the draft without running it. **Run again** restores the original image and root setting and requires the same runtime and Lima instance.

Use **Quick start** in the sidebar for in-app help. **Bolt → Settings** (Command-comma) adjusts the editor and output font size and toggles session history. Bolt remembers these preferences, the runtime and the Lima instance name. The last 20 runs stay in memory until you clear the list, disable history or quit. The trash button in **Output** clears only the displayed result. Copying output sends it to the system clipboard.

### Isolation and limits

Each built-in job boots a fresh two-vCPU, 512 MiB VM with a read-only system disk, a temporary job disk, no shared host directories and no network interface. It imports a checksum-verified Alpine 3.22.8 archive into memory and runs Bolt as an unprivileged guest user. UID 0 in the output is local to the container. Leave **Read-only root** enabled unless the job needs temporary writes.

The built-in helper passes `fb_tunnels=initns` to its disposable Linux VM. This confines automatically created fallback tunnel devices to the VM’s initial network namespace. The job keeps its own namespace and sees only the inactive loopback interface on the tested kernels. Bolt leaves the host, Docker Desktop and existing Lima instances alone. For a persistent guest dedicated to offline jobs, see [LinuxKit configuration](benchmarking.md#offline-linuxkit-guests).

The editor accepts up to 16 KiB of UTF-8 shell text. The app sends built-in scripts to the helper through standard input, keeping them out of its Mac command line. The shell has no interactive input. Keep secrets out of scripts and output. Use only trusted jobs and images.

The app shows the first 256 KiB of combined output after the command finishes. The guest limits execution to 60 seconds. The helper stops waiting for the VM after 70 seconds. Click **Cancel job** or press Command-period to stop the local guest. The app timer includes VM startup, image import and teardown. For sustained throughput, use the Linux CLI or API in a running guest. The [engine benchmarks](../results/0.2-rc.2/) exclude VM startup.

### Boot files and recovery

The standard bundle contains `Contents/Resources/vmlinuz` and a matching `Contents/Resources/initramfs`. If the app reports incomplete boot files, reinstall the complete app. The built-in helper first honors an explicit `BOLT_KERNEL` absolute path, then uses the bundled kernel. Development builds without a kernel can fall back to `/Applications/Docker.app/Contents/Resources/linuxkit/kernel`. An override must support a direct boot from the guest’s ext4 root disk without an initial RAM disk. Unset an invalid override before launching Bolt again.

### Build the local app

Use Apple Silicon, macOS 13 or later, Xcode command line tools with Swift 5.9 or later, Python 3, Rust with rustup and an ext4 image builder. Install e2fsprogs if `mke2fs` is unavailable. The build needs no Docker service, sudo or persistent VM. From the repository root, choose an unused output path.

```bash
rustup target add aarch64-unknown-linux-musl
# If using Homebrew e2fsprogs, make its sbin directory available.
export PATH="$(brew --prefix e2fsprogs)/sbin:$PATH"
bash macos/package.sh "$PWD/target/Bolt.app"
bash macos/test-offline.sh "$PWD/target/Bolt.app"
```

For offline packaging, cache the Rust dependencies first. Set `BOLT_FIXTURE` to a local copy of `alpine-minirootfs-3.22.8-aarch64.tar.gz` and `BOLT_ALPINE_ISO` to `alpine-virt-3.22.8-aarch64.iso`. The packaging script verifies both SHA-256 digests and builds the boot files, Linux executable, SwiftUI application and virtualization helper. It signs the local build ad hoc by default. Such builds are intended for the build machine. Public binary distribution requires Developer ID signing and notarization.

## Use a running Lima instance

Select **Lima** to work with additional imported images. The SwiftUI companion connects to a running Linux VM through [Lima](https://lima-vm.io/docs/reference/limactl_shell/). It checks the Bolt version, lists local images, launches a short shell job with isolated networking, and displays its output and exit status. It uses no TCP endpoint and never starts, stops or replaces the VM.

## Prepare a Linux guest

Use macOS 13 or later, Xcode command line tools with Swift 5.9 or later and a recent Lima installation. Install Lima if needed with `brew install lima`. Check running instances with `limactl list`. The example uses a guest named `bolt`. Substitute your instance name everywhere, including the **Lima instance** field.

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
