# Bolt Desktop for Linux and Windows

Use the local Linux engine to run a shell script, choose an image or manage background services. The desktop opens no web server and needs no account. On Apple silicon, use the [native Mac app](https://github.com/maqalaqil/bolt/blob/master/docs/macos.md).

## Open the app

Choose a package built for your system and compare its SHA-256 digest with the published checksum from a trusted source. The archives contain the app and its Qt and Python libraries. Keep the extracted directory together. The app runs as your regular user.

### Linux

Choose the archive matching `uname -m`. The Linux builds target x86-64 and ARM64 (`aarch64`). Use a glibc-based desktop with X11 or Wayland libraries for Qt. The ARM64 package requires glibc 2.39 or later. The engine needs GNU coreutils at `/usr/bin/timeout` and a kernel and distribution policy that allow rootless containers. See the [Linux setup guide](https://github.com/maqalaqil/bolt/blob/master/docs/operations.md) if containers fail to start.

```sh
archive="Bolt-linux-$(uname -m).tar.gz"
sha256sum -c "$archive.sha256"
tar -xzf "$archive"
./Bolt/Bolt
```

If the app connects but launching a job reports `Operation not permitted`, check the host’s policy for unprivileged user namespaces. On Ubuntu 24.04, an administrator can grant the [documented AppArmor permission](https://documentation.ubuntu.com/release-notes/24.04/) to a trusted, root-owned installation of the Linux Bolt CLI. Select that executable in **Runtime**. Keep the system-wide restrictions enabled. The desktop app never installs a profile or modifies host policy.

Bolt checks `~/.local/bin/bolt`, `/usr/local/bin/bolt`, `/usr/bin/bolt`, then your PATH and the engine included with the package. To choose a different trusted executable, open **Runtime**, select **Browse** and click **Connect**. The connected path and version appear on this page.

### Windows

Set up [WSL 2](https://learn.microsoft.com/windows/wsl/install) with a Linux distribution and a regular Linux user. Check its version with `wsl --list --verbose`. Use a standard WSL 2 kernel and a distribution with GNU coreutils. In PowerShell, verify the hash before extracting the archive and opening the app.

```powershell
Get-FileHash .\Bolt-windows-x86_64.zip -Algorithm SHA256
Get-Content .\Bolt-windows-x86_64.zip.sha256
Expand-Archive .\Bolt-windows-x86_64.zip -DestinationPath .
.\Bolt\Bolt.exe
```

1. In **Runtime**, enter a distribution name or leave it blank to use your WSL default.
2. Choose **Connect** to start that distribution. Bolt checks `~/.local/bin/bolt`, `/usr/local/bin/bolt` and `/usr/bin/bolt` inside Linux.
3. If you have no installed CLI, select **Use bundled engine in WSL for this session** and connect again. This runs the packaged x86_64 Linux binary from the Windows drive. The app uses `wslpath` and needs an executable mount. It installs nothing.

If your drive disallows execution, install the verified Linux CLI in `~/.local/bin/bolt` inside WSL and leave the checkbox clear. Keep the image store in the Linux filesystem. Choose archives on a drive WSL can read. WSL 1 and Windows containers are unsupported.

## First run

1. Open **Images**. Select **Get Alpine** to download Alpine Linux 3.22.8 from the Alpine CDN. Bolt checks its SHA-256 digest before importing it as `alpine:demo`. For offline setup, choose **Import archive** and select a trusted Linux root filesystem tar or gzip-compressed tar with `/bin/sh` for the engine architecture. Give it an unused local tag.
2. Review the tag before confirming. An import replaces any pending lazy pull for that tag, including `alpine:demo` for **Get Alpine**. The app checks the local image list for an existing tag. Avoid concurrent changes to that tag while importing.
3. Choose an image and click **Use in workspace**. Review the **Environment** starter and select **Run script** or press Ctrl+Enter. A successful run shows the Linux kernel, user details and exit code 0.
4. Try **Temporary file** and then **Clean filesystem**. The first script allows temporary writes. The second checks that the file disappeared.

**Run history** keeps up to 20 runs in memory. Search the script, image or output, then select **Use script** to review a copy. Check the engine, image and file access before running. Clear history or quit to discard these records. Use Ctrl+N, Ctrl+O and Ctrl+S to create, open or save a script. Ctrl+1 through Ctrl+5 switch pages. F1 opens Quick start.

## Manage containers

Open **Containers** with Ctrl+4. The page shows active background containers started with Bolt Desktop or `bolt run -d` in the same Linux account and store. The list refreshes every three seconds while the page is open. Search by name, image, PID or status. Compose projects and Docker API jobs have separate controls.

If the list is empty, choose **Run live demo…**. Confirm the selected image and runtime to watch a read-only container print the time for 15 seconds. Try **Stop…** before it exits. Your workspace script and file access settings stay unchanged. The demo needs a shell, `date` and `sleep` in the selected image.

To start your own background container, follow these steps.

1. Enter a long-running script such as `while true; do date; sleep 5; done` in **Workspace**. Choose an image with a shell.
2. Click **Start container…** in **Workspace** or **Containers**. Give the container a unique name, review the script and settings and confirm. The container can outlive the window. For a short command that exits immediately, use **Run script** to capture its output in **Run history**.
3. Select a row to open **Logs**. **Follow** refreshes the selected log snapshot every three seconds. Turn it off to pause. **Refresh** updates the list and the selected logs manually. Search filters by line. **Copy** copies the visible text.
4. Choose **Inspect** to see the supervisor ID, Linux PID, image, start time, status, restarts, network, file access and published TCP ports. A health result or exit code appears when available.
5. Save any output you need and choose **Stop…**. Check the name and ID before confirming. Stopping the container discards its logs and temporary files. Under WSL the container runs inside the selected Linux distribution and depends on that distribution staying up.

Bolt sends the supervisor ID with each log or stop request. A replacement container with the same name has a different ID, so a stale request fails safely. Older clients and supervisors may only support a basic list. Upgrade the Linux CLI and recreate older containers to enable the full controls. A log snapshot can omit earlier lines after the supervisor's buffer fills.

## Execution limits

Use trusted scripts and images. Bolt calls the local CLI with an argument list and runs `/bin/sh -ec` inside the container. Scripts can appear in process listings. Keep secrets out of scripts and output. Jobs use isolated networking, no interactive input, and a read-only root by default. Temporary writes disappear on exit. The editor accepts up to 16 KiB of UTF-8 script text. Standard output and errors appear together after completion, capped at 256 KiB.

Foreground jobs have a 60-second Linux timeout with a two-second grace period. Ctrl+period cancels the active request. A WSL job can continue until the guest timeout. Cancelling a container command may leave a detached job running. Check **Containers** before retrying. The app does not manage WSL shutdown.

## Build and check a package

Use 64-bit Python 3.12 in a virtual environment on the target operating system. From the repository root, run the following in the activated environment.

```sh
python -m pip install -r desktop/requirements-build.txt
python -m unittest discover -s desktop/tests -v
python desktop/app.py --smoke-test
python desktop/app.py
```

The smoke check opens the interface offscreen with no job, download or WSL startup. On Linux, staging the CLI at `target/desktop-engine/bolt` enables a test against the real executable in a temporary store. With `BOLT_BIN` and `BOLT_FIXTURE` pointing to the Linux executable and a verified native Alpine archive, run `python desktop/tests/live_linux.py` to exercise the starters and a real background container through the desktop controls.

To include the engine, set `BOLT_BIN` to the absolute path of a verified Linux Bolt binary for the target CPU. Windows packages use the Linux x86-64 binary for WSL 2. Place its original `licenses` directory beside the binary. Omit the variable for a client that requires an installed engine. Run `python desktop/package.py`. It builds a directory with separate shared libraries, includes notices, tests the frozen app offscreen, then writes the archive and checksum under `target/desktop/`. Review the included `NOTICES.md` before redistribution.

Before publishing, extract the archive on a clean desktop and follow the first-run steps above. Check an intentional nonzero exit, cancellation, container start and stop, and reconnecting after a missing engine. A headless test alone cannot establish support for a particular host kernel, display driver or WSL configuration.
