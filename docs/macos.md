# Bolt for macOS

## Run a bundled job on Apple silicon

For Linux and Windows, see the [desktop guide](desktop.md).

The packaged app runs trusted shell scripts on **Apple silicon with macOS 13 or later**. The built-in runtime includes Alpine Linux, its kernel and the Bolt engine. It works offline without Docker Desktop, Lima, a separate VM or an account.

1. Open **Bolt.app**. Check that the sidebar shows **Built-in Linux** and **Ready**. To switch, open **Runtime**, choose **Built-in Linux** and click **Done**. In **Workspace**, review the Environment script and click **Run script** or press Command-Return. The environment example prints the Linux architecture, user and Alpine release. Look for **Exit 0** above the output.
2. Choose **Temporary file** in the sidebar and run again. This example enables temporary writes. Run **Clean filesystem** next to confirm that the second guest cannot see the file.
3. Choose **Exit codes** and run it. Check that **Exit 37** appears with the example error.
4. Open **Run history** and search for a command, image, result or exit status. Select a job to inspect its script, file access, duration and output. **Use script** loads a copy without running it. **Run again** uses the original image and file access setting. It requires the same runtime and Lima instance.

### Editing and controls

| Action | Shortcut |
| --- | --- |
| Create a script, open a UTF-8 file, or save a copy | Command-N, Command-O, Command-S |
| Open Workspace, Run history or Images | Command-1, Command-2, Command-3 |
| Open Containers or Runtime | Command-4, Command-5 |
| Run the current script or stop the client | Command-Return, Command-period |
| Toggle the sidebar | Control-Command-S |
| Open settings | Command-comma |

Opening a file loads an in-memory copy. It never starts a job. Check the script before running it. The amber dot marks unsaved edits. Bolt asks before replacing edited text with another script. The draft stays in memory when you close the window. Quitting with unsaved edits offers Save a Copy, Cancel or Discard Changes. The original file stays untouched unless you explicitly choose it in the save dialog.

Use the **Image** menu above the editor to switch images. **Files** controls whether the script can make temporary changes. Both options apply to the next run.

Drag between the editor and output to resize the panes. Double-click the divider to reset it, or use the arrows in Output to expand the result. **Clear** removes only the displayed result. **Copy** sends it to the system clipboard. Open **Quick start** in the sidebar for a short walkthrough.

**Bolt → Settings** adjusts the appearance and font size and toggles session history. Bolt remembers these preferences, the pane split, the chosen runtime and the Lima instance name. The last 20 runs stay in memory until you clear the list, disable history or quit. If Lima was previously selected and is no longer installed, a complete Apple Silicon build starts with the built-in guest.

### Watch a built-in container

Open **Containers** with Command-4. The built-in runtime runs one workspace job at a time. Choose **Run live demo…** and confirm to watch a new line appear every second for 15 seconds. This read-only Alpine job leaves the workspace script untouched and replaces its displayed output. To watch your own script, click **Run script** in **Workspace** and return to **Containers**.

Select the running row to watch output. **Follow** scrolls to the most recent lines. Turn it off to read earlier output while new text arrives. Search for matching lines, use **Copy** for the visible text or select **Stop job** to end the VM. The app keeps output received before cancellation. The **Workspace** button takes you back to the editor.

When a job finishes, its VM and scratch storage disappear. With session history enabled, select a previous built-in run to review its output. **Run details** shows the script, image, file access and result. **Run again** starts a fresh VM. Clear **Run history** to remove these records. Choose **Use Lima** for containers that stay active after you close the window.

### Isolation and limits

Each built-in job boots a fresh two-vCPU, 512 MiB VM with a read-only system disk, a temporary job disk, no shared host directories and no network interface. It imports a checksum-verified Alpine 3.22.8 archive into memory and runs Bolt as an unprivileged guest user. UID 0 in the output is local to the container. Leave **Files** set to **Read only** unless the job needs temporary writes.

The built-in helper passes `fb_tunnels=initns` to its disposable Linux VM. This confines automatically created fallback tunnel devices to the VM’s initial network namespace. The job keeps its own namespace and sees only the inactive loopback interface on the tested kernels. Bolt leaves the host, Docker Desktop and existing Lima instances alone. For a persistent guest dedicated to offline jobs, see [LinuxKit configuration](benchmarking.md#offline-linuxkit-guests).

The editor accepts up to 16 KiB of UTF-8 shell text. The app sends built-in scripts to the helper through standard input, keeping them out of its Mac command line. The shell has no interactive input. Keep secrets out of scripts and output. Use only trusted jobs and images.

The app displays combined standard output and errors as the guest sends them, retaining the first 256 KiB. Commands that buffer output may wait until exit to flush it. The guest limits execution to 60 seconds. The helper stops waiting for the VM after 70 seconds. Click **Stop job** or press Command-period to stop the local guest. The app timer includes VM startup, image import and teardown. For sustained throughput, use the Linux CLI or API in a running guest. The [engine benchmarks](../results/0.2-rc.2/) exclude VM startup.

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

Open **Runtime** in the sidebar and select **Lima** to work with additional imported images. The SwiftUI companion connects to a running Linux VM through [Lima](https://lima-vm.io/docs/reference/limactl_shell/). It checks the Bolt version, lists local images, launches a short shell job with isolated networking, and displays its output and exit status. It uses no TCP endpoint and never starts, stops or replaces the VM.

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

1. Choose **Runtime** and select **Lima**. Enter the running instance name and click **Connect**.
2. Click **Done**, open **Workspace** and choose **alpine:demo** from the **Image** menu. Leave **Files** set to **Read only**.
3. Click **Run script** or press Command-Return. Look for the guest architecture and exit 0.
4. Choose **Temporary writes** to try a disposable write such as `echo ready > /tmp/result && cat /tmp/result`. A subsequent job receives a clean root filesystem.

The app explicitly overrides the image entrypoint with `/bin/sh` and passes `-ec` and the script as separate arguments. Choose an image with a compatible shell. It provides no interactive stdin. A guest timeout requests termination after 60 seconds and forces it two seconds later. **Cancel client** ends the local Lima command. A remote job may continue until the guest timeout. The app retains the first 256 KiB of combined output from the client. Commands and payloads may appear in process arguments, so keep secrets out of the editor.

### Manage background containers in Lima

Connect to your running Lima VM and select **Containers**. The page lists active containers launched through the app or `bolt run -d` in the same Linux account and store. The app checks their state every three seconds while this page is open. Compose projects and Docker API jobs have separate controls.

1. Choose **Open clock example** if the list is empty, or enter `while true; do date; sleep 5; done` in **Workspace**. Select a local image with a shell.
2. Choose **Start container…** in **Workspace** or **Containers**. Review the script, image and file access, enter a unique name and confirm. The container has no external network and can outlive the window. The 60-second timeout applies to the launch command only.
3. Select a row. **Logs** shows a snapshot of standard output and errors. **Follow** refreshes that snapshot every three seconds. Turn it off to pause, or press Command-R to refresh manually. Search filters by line. **Copy** copies the visible text.
4. **Inspect** shows the supervisor ID, status, Linux PID, image tag, start time, restarts, network, file access and published TCP ports. A health result or exit code appears when available.
5. Copy any logs you want to keep and select **Stop…**. Confirm the container name, VM and ID. Stopping removes the container’s logs and temporary files. Check the list after any interrupted request before trying again.

Log and stop requests include the supervisor ID. If a different container takes the same name, Bolt rejects the stale request. An older CLI or supervisor may only support the basic list. Update the guest CLI and recreate older containers for full controls. See the [Linux service guide](services.md) for shutdown timing, log retention and persistence.

## Verification scope for Lima

The Foundation bridge tests run on Linux and macOS. They cover argument boundaries, validation, image selection data, output limits, exit codes and cancellation. The development build and offline guest were exercised on Apple Silicon. We also exercised the Swift bridge on Apple Silicon with Lima 2.3.1 and a fresh Debian 13.8 ARM64 guest using Apple Virtualization, two virtual CPUs, 1 GiB of RAM and no shared directories. The test checked the packaged Linux executable, image selection, all four examples, a read-only filesystem, literal script arguments, output limits, detached startup, process listing, logs, stop and cleanup. This covers the bridge and guest on that configuration. Other Lima versions and guest distributions still need testing.
