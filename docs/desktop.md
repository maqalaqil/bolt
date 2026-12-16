# Bolt Desktop for Linux and Windows

Use **Containers** for long-running applications. Select a running container to inspect it, read logs or stop it. Use Scripts for short shell jobs and History for their output. The desktop opens no web server and needs no account. On Apple silicon, use the [native Mac app](https://github.com/maqalaqil/bolt/blob/master/docs/macos.md).

## Open the app

The desktop installers include the Linux engine, Alpine 3.22.8, Python and Qt. Download the installer and matching checksum from the same successful [Bolt workflow run](https://github.com/maqalaqil/bolt/actions/workflows/ci.yml?query=branch%3Amaster). Verify the source and digest before installing a development build. The Linux and Windows builds are unsigned. Portable archives also include the engine and image. Keep all extracted files together.

### Linux

On Ubuntu, install the `.deb` package for your architecture and open **Bolt** from the applications menu. The package manager can install missing system libraries and a narrowly scoped AppArmor permission on hosts that require it. See [Linux installation and removal](https://github.com/maqalaqil/bolt/blob/master/docs/linux.md) for supported versions and checksums.

If you use the portable archive, extract it and launch `Bolt/Bolt` as a regular user. Your desktop must already provide Qt system libraries, GNU coreutils and a kernel policy that permits rootless containers. On Ubuntu with restricted user namespaces, use the installer. Keep system-wide security controls enabled.

Bolt verifies and runs the included engine on startup. **Runtime → Browse** lets you choose another trusted executable. Clear the field and select **Connect** to switch back. Linux uses the regular user's Bolt image store.

### Windows

Run `Bolt-windows-x86_64-Setup.exe` and open **Bolt** from Start. Bolt creates a per-user WSL 2 guest from the packaged files. When Windows needs Linux support, Bolt asks before starting Microsoft's installer. Windows can require an internet connection, administrator approval, hardware virtualization and a restart. Bolt never restarts the computer. See [Windows setup, data storage and recovery](https://github.com/maqalaqil/bolt/blob/master/docs/windows.md).

To use an existing WSL 2 guest, enter its name in **Runtime** and choose **Connect**. The guest must have a regular Linux user and GNU coreutils. Select the bundled engine checkbox if the guest has no installed CLI and the Windows drive allows execution. Clear the distribution name to return to the managed guest.

## First container

1. Open **Containers**. On a fresh installation, Bolt verifies and imports the bundled `alpine:demo` image offline. It preserves existing tags and pending lazy pulls.
2. Choose **Run container…**. Review the image and editable name. Alpine uses **Keep running** by default because the bundled archive has no startup command. Leave **Read-only filesystem** checked and choose **Run**.
3. The new row opens **Logs**. You should see `Hello from Bolt!` and then a UTC timestamp every five seconds. Choose **Inspect** for the image, status, start time, Linux process ID, container ID, restart count, network, file access and any published ports.
4. Select **Stop…**, review the name and ID, then confirm **Stop container**. Save any output you need first. Stopping discards the logs and temporary files.

The list includes active background containers started with Bolt Desktop or `bolt run -d` in the same account and store. Compose projects and Docker API jobs have separate controls. See [desktop and CLI capabilities](https://github.com/maqalaqil/bolt/blob/master/docs/compatibility.md#what-can-i-do-in-bolt-desktop) before choosing a launch method. A container can outlive the window. On Windows it depends on the selected WSL distribution staying up. Bolt does not shut down WSL.

## Run a different image

Open **Images** to search local tags and digests. Select **Run…** beside an image. The review dialog reads the selected local image's settings when you open it or change images. You choose when to run.

Bolt checks the local tag, image digest and command again immediately before launch. It stops if the reviewed settings changed. The final check and launch are separate engine requests, so avoid replacing the same tag from another process while launching.

| Command | What runs |
| --- | --- |
| **Image command** | The image's configured entrypoint and arguments, shown as a read-only argument list. This is the default when the image provides a command. Bolt lets the engine apply those settings directly. |
| **Keep running** | A greeting and a clock that continues until stopped. This is the default for an unconfigured archive and requires `/bin/sh`, `date` and `sleep`. |
| **Custom command** | Your own shell commands inside the container using `/bin/sh -ec`. Use **Scripts** for short commands whose output you want to keep after exit. |

Choose **Import archive…** to add a trusted Linux root filesystem tar or gzip archive for the engine architecture. Use an unused local tag. An explicit import can replace a pending lazy pull. **Get Alpine** downloads a verified starter when it is missing and asks for confirmation first. Select a row and **Use in Scripts** to switch the script editor to that image.

## Logs and inspection

The list refreshes every three seconds while **Containers** is visible. Search by container name, image, status or Linux PID. Select a row to follow its logs. Turn **Follow** off to pause the log snapshot. **Refresh** updates both the list and selected logs. Search filters individual log lines. **Copy** copies the displayed text. A snapshot can omit earlier lines after the supervisor's buffer fills.

Bolt checks the supervisor ID with every log and stop request. If another container replaces one with the same name, a stale request fails safely. Older clients and supervisors may only support a basic list. Upgrade the CLI and recreate those containers to enable full controls.

## Scripts and history

Open **Scripts → Examples → Environment**. Review the source, choose **Run script** or press Ctrl+Enter, and look for the architecture, user details and exit code 0. Try **Temporary file**, then **Clean filesystem** to check that the file disappeared between runs. Choose **Run as container…** to review the current script as a detached custom command.

**History** stores up to 20 foreground runs in memory. Search the script, image or output and select **Use script** to review a copy. Check the engine, image and file access before running. Clear history or quit to discard the records.

| Shortcut | Action |
| --- | --- |
| Ctrl+1 through Ctrl+5 | Containers, Images, Scripts, History and Runtime, in order |
| Ctrl+N, Ctrl+O, Ctrl+S | Create, open or save a copy of a script |
| Ctrl+Enter | Run the visible script |
| Ctrl+period | Cancel the active request |
| F1 | Open Quick start |

## Execution limits

Use trusted images and commands. Bolt calls the local CLI with an argument list. Shell scripts can appear in process listings, so keep secrets out of scripts and output. Desktop launches have networking disabled, no interactive input and a read-only root by default. Temporary writes disappear on exit. The editor accepts up to 16 KiB of UTF-8 text. Combined standard output and errors appear after foreground jobs finish, capped at 256 KiB.

Foreground jobs have a 60-second Linux timeout and two seconds of grace. A WSL job can continue until its guest timeout. Detached containers have no 60-second execution limit. Cancelling the launch request can leave the container running. Check **Containers** before retrying.

## Build and check a package

For a full package, install Node.js 22 or newer with npm and curl on the build machine. The [bundled server](mcp.md) runs without those tools on the user’s computer.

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

## MCP Code Mode

Open **Runtime → [MCP Code Mode](mcp.md)**, choose the client and select **Connect agent**. Restart the client to use the bundled server with read-only access. **Disconnect** removes the generated entry. The server uses the packaged Linux engine or managed WSL guest even if you choose a different engine for Desktop. Bolt never changes client settings on installation.
