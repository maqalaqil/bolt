# Bolt for macOS

The SwiftUI companion connects to a running Linux VM through [Lima](https://lima-vm.io/docs/reference/limactl_shell/). It checks the Bolt version, lists local images, launches a short shell job with isolated networking, and displays its output and exit status. It uses no TCP endpoint and never starts, stops or replaces the VM.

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

## Launch the app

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

## Verification scope

The Foundation bridge tests run on Linux and macOS. They cover argument boundaries, validation, image selection data, output limits, exit codes and cancellation. SwiftUI parsing was checked on Linux. AppKit and SwiftUI compilation, Lima transport and Apple Silicon execution require a Mac for verification. This is a developer build without a signed or notarized app bundle. The Linux benchmark timings do not measure this UI or the VM connection.
