# Bolt Desktop for Linux and Windows

In Bolt Desktop, choose **Environments** to [manage a remote Linux host](remote.md). Profiles, log access and permissions are separate from local runtime settings. Connections use outbound SSH and require a host administrator to provision access.

Use **Containers** for long-running applications. Select a running container to inspect it, read logs or stop it. Use Scripts for short shell jobs and History for their output. The desktop opens no web server and needs no account. On Apple silicon, use the [native Mac app](https://github.com/maqalaqil/bolt/blob/master/docs/macos.md).

## Open the app

The desktop installers include the Linux engine, Alpine 3.22.8, Python and Qt. Download the installer and matching checksum from the [Bolt dev.34 prerelease](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.34). Verify the source and digest before installing a development build. The Linux and Windows builds are unsigned. Portable archives also include the engine and image. Keep all extracted files together.

### Linux

On Ubuntu, install the `.deb` package for your architecture and open **Bolt** from the applications menu. The package manager can install missing system libraries and a narrowly scoped AppArmor permission on hosts that require it. See [Linux installation and removal](https://github.com/maqalaqil/bolt/blob/master/docs/linux.md) for supported versions and checksums.

If you use the portable archive, extract it and launch `Bolt/Bolt` as a regular user. Your desktop must already provide Qt system libraries, GNU coreutils and a kernel policy that permits rootless containers. On Ubuntu with restricted user namespaces, use the installer. Keep system-wide security controls enabled.

Bolt verifies and runs the included engine on startup. **Runtime → Browse** lets you choose another trusted executable. Clear the field and select **Connect** to switch back. Linux uses the regular user's Bolt image store.

### Windows

Run `Bolt-windows-x86_64-Setup.exe` and open **Bolt** from Start. Bolt creates a per-user WSL 2 guest from the packaged files. When Windows needs Linux support, Bolt asks before starting Microsoft's installer. Windows can require an internet connection, administrator approval, hardware virtualization and a restart. Bolt never restarts the computer. See [Windows setup, data storage and recovery](https://github.com/maqalaqil/bolt/blob/master/docs/windows.md).

To use an existing WSL 2 guest, enter its name in **Runtime** and choose **Connect**. The guest must have a regular Linux user and GNU coreutils. Select the bundled engine checkbox if the guest has no installed CLI and the Windows drive allows execution. Clear the distribution name to return to the managed guest.

## Mesh

Open **Mesh** with Ctrl+6 or Command+6 on macOS. The native panel runs the included story model without a container, WSL or a second app. In **Devices**, compare full fingerprints and choose which operations to allow. The sharing tab starts an optional worker and lets you test the local GPU. Quitting Bolt stops the worker. On macOS, closing a window may leave it running. See the [Mesh guide](../mesh/README.md) for routing, GPU requirements and multi-device inference.

## First container

1. Open **Containers**. On a fresh installation, Bolt verifies and imports the bundled `alpine:demo` image offline. It preserves existing tags and pending lazy pulls.
2. Choose **Run container…**. Review the image and editable name. Alpine uses **Keep running** by default because the bundled archive has no startup command. Leave **Read-only filesystem** checked and choose **Run**.
3. The new row opens **Logs**. You should see `Hello from Bolt!` and then a UTC timestamp every five seconds. Choose **Inspect** for the image, status, start time, Linux process ID, container ID, restart count, network, file access and any published ports.
4. Select **Stop…**, review the name and ID, then confirm **Stop container**. Save any output you need first. Stopping discards the logs and temporary files.

The list includes active background containers started with Bolt Desktop or `bolt run -d` in the same account and store. Compose projects and Docker API jobs have separate controls. See [desktop and CLI capabilities](https://github.com/maqalaqil/bolt/blob/master/docs/compatibility.md#what-can-i-do-in-bolt-desktop) before choosing a launch method. A container can outlive the window. On Windows it depends on the selected WSL distribution staying up. Bolt does not shut down WSL.

## Run a different image

In the dev.34 Linux and Windows apps, the local image list accepts registry paths such as `registry.example/team/api:dev` and SHA-256 references such as `postgres@sha256:…` with a full 64-digit digest. Launching these references uses `--pull never`. If the image disappeared, refresh the list. Archive imports still use a short local tag. The dev.30 app can fail to open a store containing these names even when the engine works.

Open **Images** to search local tags and digests. Select **Run…** beside an image. The review dialog reads the selected local image's settings when you open it or change images. You choose when to run.

Bolt checks the local tag, image digest and command again immediately before launch. It stops if the reviewed settings changed. The final check and launch are separate engine requests, so avoid replacing the same tag from another process while launching.

| Command | What runs |
| --- | --- |
| **Image command** | The image's configured entrypoint and arguments, shown as a read-only argument list. This is the default when the image provides a command. Bolt lets the engine apply those settings directly. |
| **Keep running** | A greeting and a clock that continues until stopped. This is the default for an unconfigured archive and requires `/bin/sh`, `date` and `sleep`. |
| **Custom command** | Your own shell commands inside the container using `/bin/sh -ec`. Use **Scripts** for short commands whose output you want to keep after exit. |

Choose **Import archive…** to add a trusted Linux root filesystem tar or gzip archive for the engine architecture. Use an unused local tag. An explicit import can replace a pending lazy pull. **Get Alpine** downloads a verified starter when it is missing and asks for confirmation first. Select a row and **Use in Scripts** to switch the script editor to that image.

## Desktop settings

Open **Settings** in the Linux or Windows sidebar (Ctrl+,), or **Bolt → Settings** on a Mac (Command+,).

- **General** selects the opening page, text size and whether to keep up to 20 recent scripts and their output in memory. Disabling history clears those records. On Mac you can also choose an appearance.
- **Container defaults** sets the initial read-only switch, temporary layer size and restart policy for new background jobs. The defaults are read-only, 128 MiB when writable and no retries. Existing jobs retain their settings.
- **Logs** controls the refresh interval (1–60 seconds), automatic following and how many retained lines to display. Search and copy use that selection. The engine's buffer is unchanged.
- Use **Runtime** for engine selection and agent connections. On [macOS](macos.md), **Resources** sets the next managed VM's CPU and memory budget.

Linux and Windows save per user when you choose **Save settings**. On Mac changes save automatically. **Restore defaults** resets desktop preferences and leaves the engine, images, volumes and agent connections alone.

## Container settings

Choose **Run container…** to configure a new background service. Review each tab before **Run**. Only use trusted images. Keep credentials out of commands and environment fields because other local processes may see arguments.

| Tab | What to choose |
| --- | --- |
| General | Image, unique name, command and read-only or temporary writes. |
| Process | Hostname, [user and group](registry.md#run-as-a-non-root-user), absolute working directory, one `NAME=value` per line and whether to prevent privilege gains. A non-root identity may require delegated IDs in Linux. |
| Network & storage | Start offline, enable container loopback, or choose [bridge or slirp](networking.md) on a prepared Linux runtime. Enter one TCP port or `8080:80` per line to publish on Linux localhost. Use `data:/mnt` for a named volume or `/srv/files:/opt:ro` for a Linux directory. On a read-only root, the target directory must already exist in the image. Paths refer to the host running the engine, including a WSL or Lima guest. [Volume data](mounts.md) survives stop. |
| Resources | Temporary writable layer size in MiB. CPU, memory and task limits require [delegated cgroup controllers](limits.md). A launch fails if enforcement is unavailable. |
| Lifecycle | Restart policy, optional retry limit and shell health command with interval and failure threshold. An unhealthy check alone never restarts a service. |

The managed Mac VM offers offline or loopback networking and named volumes. It has no host port forwarding, Mac folder sharing or per-container CPU, memory and task controls. Isolated Mac jobs use their own fixed limits.

For a running native service, select **Containers → Settings** to inspect configuration and choose **Apply policy**. Set `on-failure:3` for up to three total retries. This [live change](services.md#change-a-running-services-restart-policy) preserves the current process. Other fields require a fresh launch. **New from image…** opens the current local tag for review and leaves the original running. Check the image because tags can change. Re-enter commands, variables, mounts and ports yourself. Do not reuse an occupied port or attach a volume to concurrent writers unless the application supports it.

## Logs and inspection

The **dev.34** container list on Linux and Windows shows the image under each container name, with a **Managed by** column and the selected ID prefix next to the name. **Native CLI** means a detached service in the current store, including a service launched with **Run container…**. The launch review shows the network, root filesystem mode and counts of requested ports and mounts. The separate [Docker API window](#inspect-docker-api-containers) identifies server-owned containers as **Bolt API**.

By default the list refreshes every three seconds while **Containers** is visible. Search by container name, image, status or Linux PID.

In the dev.34 Linux and Windows desktop, **All states** filters native services by exact status or health. For example, **Healthy** excludes unhealthy services. **No health data** includes older supervisors that report no check result. Combine this filter with a search for a supervisor ID prefix, address or port. **Clear filters** resets both controls when nothing matches.

The **Host port** column shows the host port first. For example, `31234:80 +1` means port 31234 on the Linux host or WSL guest maps to container port 80, with one more mapping. UDP mappings include `/udp`. Search checks every mapping and displays the first match. Hover over a cell or open **Inspect** to see all addresses.

Bolt dev.34 adds two tabs to the native container view. **Network** shows the network mode and all published bindings. **Storage** shows whether the root is read only or accepts temporary writes, the configured write limit when available and the number of mounts. These tabs use the same supervisor snapshot as the table. Stopping a native service discards logs and temporary files. Data written to named volumes and bind mounts survives.

Select a row to follow its logs. Turn **Follow** off to pause the log snapshot. **Refresh** updates both the list and selected logs. Search filters individual log lines. **Copy** copies the displayed text. A snapshot can omit earlier lines after the supervisor's buffer fills.

Bolt checks the supervisor ID with every log and stop request. If another container replaces one with the same name, a stale request fails safely. Older clients and supervisors may only support a basic list. Upgrade the CLI and recreate those containers to enable full controls.

## Inspect Docker API containers

In the Linux and Windows dev.34 apps, open **Containers → Docker API…**. Check the runtime and socket shown, then choose **Load containers**. This reads the selected Bolt server once, including stopped and paused containers. Use **Refresh** for a new snapshot. The window never starts a server or changes the Docker context.

- On Linux or in a custom WSL distribution, start [the local API](api.md#run-a-job) in the same store as Desktop. The socket is `$BOLT_HOME/run/bolt.sock`. The default store is `$HOME/.local/share/bolt`.
- In the managed Windows guest, [start the engine](windows.md#use-docker-tools-on-windows) with `bolt-engine start` in PowerShell. The window uses `/mnt/wsl/bolt/docker.sock` inside that guest. If the relay only has a private fallback socket, use the Docker CLI on the Windows pipe. The window never probes another endpoint.

Filter by state or search for a name, image, ID, Compose project or service, address or port. Select a row to see status, full ID and bindings. **Exposed only** means the server reports no current host mapping. Compose project and service names come from labels and can be absent or supplied by the image. **Copy ID** copies the full API ID. Native **Stop** and **Settings** remain separate.

Choose an action for one API container. Check the runtime, container name, image and full ID in the confirmation dialog. Cancel is the default.

| Action | When available | Effect |
| --- | --- | --- |
| **Start…** | Created or exited | Runs the configured command with the existing mounts and permissions. |
| **Stop…** | Running or waiting for an automatic restart | Interrupts the service and cancels pending retries. If auto-removal is enabled, Bolt deletes the container and its writable files on exit. |
| **Restart…** | Running and retained | Requests one [daemon-managed restart](api.md#restart-a-container). Published ports may change. Auto-remove containers cannot restart. |

Desktop checks state before confirmation. The CLI rechecks the ID, state and auto-removal setting before the request. Another client can still change the state during this interval. A replacement with the same name has a different ID and cannot receive the request. Stop and restart use the configured stop signal and grace period. Bolt can force termination after that period.

The list refreshes after a request without fetching logs. A process can exit immediately after launch. If you stop waiting, the connection breaks or the outcome is unknown, refresh and inspect before trying again. Desktop never retries a change automatically.

**Inspect** reads the current state, reported exit and out-of-memory information, health and consecutive failures, restart policy and count, CPU quota, memory and task limits, root filesystem mode, privileged mode and automatic removal. These are configured limits. They do not measure usage or include parent cgroup limits. An unset CPU quota still allows CPU affinity restrictions. Choose **Inspect** again to update the snapshot or **Details** to return to the list summary.

![Windows API storage view with sample containers](../assets/bolt-windows-storage.png)

In dev.34, the Linux and Windows API window adds **Network** and **Storage**. Each click requests a fresh status snapshot for the selected ID.

- **Network** pairs the current network mode with the bindings from the last list snapshot. Use **Refresh** after a restart to check the new ports.
- **Storage** reports the root mode, mount count and whether the container is removed on exit. A retained container keeps its writable files and logs across restarts. Removing it deletes that data. Named volumes and bind mounts persist. Older CLIs can show **Not reported** for the network mode and mount count.

The [local CLI](docker-cli.md#use-bolt-instead-of-the-docker-cli) checks the full ID and returns only selected fields. This status view excludes commands, environment variables, host paths, mount names, custom network names, labels and health-check output. A missing container or a mismatched response clears the result. Refresh the list before retrying.

**Logs** requests the last 100 lines (counted by line feeds) of combined standard output and error once, using the selected container’s full ID. Selecting a row or refreshing the list never requests API logs. Choose the tab again for a new snapshot. **Details**, a selection change, a refresh or closing the window clears the output. Logs can contain secrets. Desktop displays plain text without saving it. The server’s [log retention](api.md#inspect-jobs-and-retrieve-output) still applies.

The view shows up to 32 KiB and flags missing history or clipped text. A response over 512 KiB, a timeout or a removed container leaves the panel without log text. Refresh the list before retrying. For larger output or continuous logs, use a Docker client connected to that server.

The socket itself grants full engine control, so keep it private. The app discards incomplete snapshots. For a container list above 256 KiB, use [`bolt container ls -a --json`](docker-cli.md#use-bolt-instead-of-the-docker-cli) in that Linux runtime. Add `--wsl` when reading the managed Windows engine’s shared socket. If an older custom CLI lacks the command, update it or select the bundled engine.

## Scripts and history

Open **Scripts → Examples → Environment**. Review the source, choose **Run script** or press Ctrl+Enter, and look for the architecture, user details and exit code 0. Try **Temporary file**, then **Clean filesystem** to check that the file disappeared between runs. Choose **Run as container…** to review the current script as a detached custom command.

**History** stores up to 20 foreground runs in memory. Search the script, image or output and select **Use script** to review a copy. Check the engine, image and file access before running. Clear history or quit to discard the records.

| Shortcut | Action |
| --- | --- |
| Ctrl+, | Desktop settings |
| Ctrl+6 | Open Mesh |
| Ctrl+1 through Ctrl+5 | Containers, Images, Scripts, History and Runtime, in order |
| Ctrl+N, Ctrl+O, Ctrl+S | Create, open or save a copy of a script |
| Ctrl+Enter | Run the visible script |
| Ctrl+period | Cancel the active request |
| F1 | Open Quick start |

## Execution limits

Use trusted images and commands. Bolt calls the local CLI with an argument list. Shell scripts can appear in process listings, so keep secrets out of scripts and output. Desktop launches default to offline networking and a read-only root. They have no interactive input. Temporary writes disappear on exit. The editor accepts up to 16 KiB of UTF-8 text. Combined standard output and errors appear after foreground jobs finish, capped at 256 KiB.

Foreground jobs have a 60-second Linux timeout and two seconds of grace. A WSL job can continue until its guest timeout. Detached containers have no 60-second execution limit. Cancelling the launch request can leave the container running. Check **Containers** before retrying.

## Build and check a package

For a full package, install Node.js 22 or newer with npm and curl on the build machine. The [bundled server](mcp.md) runs without those tools on the user’s computer.

Use 64-bit Python 3.12 in a fresh virtual environment on the target operating system. Pip requires a [pinned wheel](../SECURITY.md#release-dependencies) for each dependency. If a hash differs, stop and check the download and platform. From the repository root, run the following in the activated environment.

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
