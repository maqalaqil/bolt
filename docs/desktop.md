# Bolt Desktop for Linux and Windows

Use the local Linux engine to run a shell script, choose an image or manage background services. The desktop opens no web server and needs no account. On Apple silicon, use the [native Mac app](https://github.com/maqalaqil/bolt/blob/master/docs/macos.md).

## Open the app

The desktop installers include the Linux engine, Alpine 3.22.8, Python and Qt. Download the installer and matching checksum from the same successful [Bolt workflow run](https://github.com/maqalaqil/bolt/actions/workflows/ci.yml?query=branch%3Amaster). Verify the source and digest before installing a development build. The Linux and Windows builds are unsigned. Portable archives also include the engine and image. Keep all extracted files together.

### Linux

On Ubuntu, install the `.deb` package for your architecture and open **Bolt** from the applications menu. The package manager can install missing system libraries and a narrowly scoped AppArmor permission on hosts that require it. See [Linux installation and removal](https://github.com/maqalaqil/bolt/blob/master/docs/linux.md) for supported versions and checksums.

If you use the portable archive, extract it and launch `Bolt/Bolt` as a regular user. Your desktop must already provide Qt system libraries, GNU coreutils and a kernel policy that permits rootless containers. On Ubuntu with restricted user namespaces, use the installer. Keep system-wide security controls enabled.

Bolt verifies and runs the included engine on startup. **Runtime → Browse** lets you choose another trusted executable. Clear the field and select **Connect** to switch back. Linux uses the regular user's Bolt image store.

### Windows

Run `Bolt-windows-x86_64-Setup.exe` and open **Bolt** from Start. Bolt creates a per-user WSL 2 guest from the packaged files. When Windows needs Linux support, Bolt asks before starting Microsoft's installer. Windows can require an internet connection, administrator approval, hardware virtualization and a restart. Bolt never restarts the computer. See [Windows setup, data storage and recovery](https://github.com/maqalaqil/bolt/blob/master/docs/windows.md).

To use an existing WSL 2 guest, enter its name in **Runtime** and choose **Connect**. The guest must have a regular Linux user and GNU coreutils. Select the bundled engine checkbox if the guest has no installed CLI and the Windows drive allows execution. Clear the distribution name to return to the managed guest.

## First run

1. Wait for **Workspace** to show `alpine:demo`. The first launch verifies and imports the bundled archive offline. Setup leaves any existing tag or pending lazy pull in place.
2. Review the **Environment** script and select **Run script** or press Ctrl+Enter. Look for the Linux architecture, user details and exit code 0.
3. Try **Temporary file** and **Clean filesystem**. The first script writes a temporary file. The second checks that the file disappeared.
4. For another image, open **Images → Import archive** and choose a trusted Linux root filesystem tar or gzip archive with `/bin/sh` for the engine architecture. Use an unused tag. Explicit imports can supersede a pending lazy pull. Select **Use in workspace** to switch to that image.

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

Set `BOLT_BIN` to the absolute path of a verified Linux Bolt binary for the target CPU. Windows packages use the Linux x86-64 binary for WSL 2. Place its original `licenses` directory beside the binary. The build downloads a pinned Alpine archive, or you can supply a verified local copy with `BOLT_FIXTURE`. Run `python desktop/package.py`. It builds a directory with separate shared libraries, includes notices, tests the frozen app offscreen, then writes the archive and checksum under `target/desktop/`. Run `python desktop/linux/package.py` to make the Ubuntu installer or `pwsh -File desktop/windows/build.ps1` with Inno Setup 6 installed on Windows. Review the included `NOTICES.md` before redistribution.

Before publishing, extract the archive on a clean desktop and follow the first-run steps above. Check an intentional nonzero exit, cancellation, container start and stop, and reconnecting after a missing engine. A headless test alone cannot establish support for a particular host kernel, display driver or WSL configuration.
