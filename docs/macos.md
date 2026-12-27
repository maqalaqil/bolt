# Bolt for macOS

Open [Mesh](../mesh/README.md) with Command+6 to generate text offline without starting a container. [GPU sharing](../mesh/docs/gpu.md) is off by default. Compare device fingerprints and grant permissions before sharing. Bolt dev.33 supports [three-computer GGUF inference](../mesh/README.md#run-a-large-model-on-three-computers) and [local AI clients](../mesh/docs/api.md).

Choose **Environments** in Bolt Desktop to [manage a remote Linux host](remote.md) through the Mac’s system SSH client. This connection runs outside the private VM. Closing the app leaves remote workloads running.

The complete Apple silicon app includes the Linux engine, an Alpine image, a kernel and a private virtual machine. On macOS 13 or later, **Bolt Linux** starts automatically on a fresh install. The first launch needs no account, downloads or configuration. The app keeps your previous runtime choice when upgrading. For Linux and Windows, see the [desktop guide](desktop.md).

## Start here

Download the [Apple Silicon app ZIP · dev.33](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.33/Bolt-macOS-arm64.zip) and its [SHA-256 file](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.33/Bolt-macOS-arm64.zip.sha256). The dev.33 app is signed with Developer ID and notarized by Apple. The notarization ticket is attached to the app. The separate [source ZIP](https://github.com/maqalaqil/bolt/releases/download/v0.3.0-dev.33/Bolt-macOS-arm64-source.zip) is for [building locally](#build-the-local-app).

In the download folder, run `shasum -a 256 -c Bolt-macOS-arm64.zip.sha256`. If the checksum passes, extract the ZIP with Archive Utility and drag **Bolt** into **Applications**. Keep macOS security checks enabled.

1. Open **Bolt.app**. The app opens on **Containers**. The runtime card at the bottom of the sidebar shows **Bolt Linux** and then **Ready**. If you previously chose another runtime, click the card, select **Bolt Linux** and click **Done**.
2. Choose **Run container…**. Leave the image set to `alpine:demo`, accept the suggested name or enter your own, and choose **Run**. The bundled Alpine image has no startup command, so Bolt offers **Keep running**. No script is required.
3. Bolt selects the new container. Watch **Logs** for a greeting and the time in UTC every five seconds. Choose **Inspect** for details. When finished, choose **Stop…**, check the name and confirm. Save any logs you need first.
4. Open **Images** to inspect another image or choose **Run…** alongside it. **Scripts** is optional and works well for short commands.

## Choose a runtime

| Runtime | What it does | When it stops |
| --- | --- | --- |
| **Bolt Linux** | Starts the included Linux VM, lists and imports images, runs scripts and manages background containers. | Closing the window or switching runtimes leaves the VM running. Quitting Bolt stops the VM and all its containers. Imported images stay on disk. |
| **Isolated Linux** | Boots a fresh offline VM and the bundled Alpine image for each script. | The VM disappears after each run. This is the earlier **Built-in Linux** choice. |
| **Lima** | Connects to an optional, existing Linux VM with its own CLI and image store. | The app leaves that VM and its background containers running when you quit. |

### Background containers

Open **Containers** with Command-1. The published dev.33 app has separate **Bolt** and **Docker and Compose** lists. See [desktop and CLI capabilities](compatibility.md#what-can-i-do-in-bolt-desktop) before choosing a launch method.

**In the next Mac build**, **All** shows active native services alongside Docker API containers, including stopped ones, in Bolt Linux. Filter by **Bolt** or **Docker and Compose**. The **Managed by** column distinguishes Native CLI, Bolt API and Compose. Selecting a row targets its owner and full ID, even if another container has the same name. Lima shows only native services. Isolated Linux continues to show short jobs.

| Pane | What to check |
| --- | --- |
| **Logs** | Native services support **Follow**. API logs load on request as a snapshot of up to 1,000 lines. Choose **Read logs** again to refresh. Search and copy apply to the displayed lines. Treat logs as private. |
| **Inspect** | Check the image, owner, ID, state and restart information. The API also reports the configured user and automatic removal setting. |
| **Network** | See the network mode and published ports. The API distinguishes exposed ports without a host mapping and shows available endpoint addresses, DNS names and aliases. |
| **Storage** | Check root filesystem access, whether stopping discards files and the native mount count. The API also displays volume names, mount destinations and available access modes. Host source paths and environment variables are omitted. |

The table shows the first host binding and a count of additional mappings. Search includes ports and Compose projects. Choose **Sort Bolt** to sort native services by name, image, status or start time. Compose groups stay together. Expand the details panel for longer output.

Choose **Run container…** from Containers or Images, or choose **Run…** beside a specific image. This starts a native service. To create [Docker API containers](#docker-containers-in-the-app), use a Docker client connected to Bolt. The review sheet lets you choose an image, edit the generated name and decide how the container should start. Names can contain up to 128 ASCII letters, numbers, dots, underscores or hyphens and must begin with a letter or number.

| Option | Behavior |
| --- | --- |
| **Image command** | Selected when the image supplies a startup command. Review the saved entrypoint and command arrays. The engine uses the original arguments directly, including spaces and empty arguments. |
| **Keep running** | Selected for images without a command. Prints the time every five seconds until stopped. The image needs `/bin/sh`, `date` and `sleep`. Expand **Show command** to review it. |
| **Custom command** | Runs your text with `/bin/sh -ec` instead of the image command. The container exits when the command finishes. |

The launch sheet defaults to a read-only filesystem. Uncheck **Read-only filesystem** to allow temporary changes. Networking starts off. Use the [container settings tabs](desktop.md#container-settings) for process options, environment, storage, networking, resource limits and health checks. In Bolt Linux, loopback is confined to the container and named volumes stay on the private Linux disk. Click **Run** to start the container. The app checks the image digest and startup settings again before launching. These checks and the final launch are separate CLI calls. Avoid changing the tag from another process during review or launch.

Background containers have no 60-second execution limit. If a short command exits before the list refreshes, Bolt reports the exit. Use **Run script** under Scripts to keep a short command’s output and exit code.

- Select a running container and open **Settings** to inspect its configuration or change its restart policy. Use **New from image…** to review a separate launch.
- By default the list refreshes every three seconds while the page is open. Search by name, ID, image, PID, status or health. In dev.33, click **Name**, **Image**, **Status** or **Started** to sort. Click again to reverse the order.
- Select a row for **Logs** or use the row’s log button. **Follow** scrolls to the latest output at the selected refresh interval. Turn it off to pause. **Refresh** or Command-R reads the latest output. Search filters by line and **Copy** copies the visible text. Expand the details pane for more room.
- **Inspect** shows the supervisor ID, Linux PID, image tag, start time, status, restarts, network, file access, published TCP ports and available health or exit status.
- Copy any output you need before choosing **Stop…**. Confirm the name, runtime and ID. Stopping discards the container’s logs and temporary files. Check the list after an interrupted request before retrying.

Log and stop requests include the supervisor ID. If another container takes the same name, Bolt rejects the stale request. The live list only includes jobs that still exist. A log snapshot may omit older lines after the supervisor’s buffer fills. See the [service guide](services.md).

### Images and storage

The dev.33 Mac app can display native services whose images use a registry path or a SHA-256 digest. The native script picker and archive import still require a short local tag.

**Images** starts with `alpine:demo`. Select **Import archive…** to add a trusted ARM64 Linux root filesystem tar or tar.gz up to 512 MiB. Use a flattened filesystem with `/bin/sh`, such as a container export. Multi-layer Docker save archives need conversion before import. Choose an unused local tag, review the filename and confirm. The app sends only the selected file into the guest. It never mounts your Mac folders. No script runs during import.

**Refresh** reloads the list. **Inspect** shows the image configuration and digest. Settings can contain secrets, so review them before sharing. Choose **…** beside an image to copy its digest or **Open in Scripts** to use it with the editor. Bolt Linux has no registry connection. This app supports adding, inspecting and selecting images. It does not yet remove imported tags or resize the disk.

The managed VM defaults to two virtual CPUs and 1 GiB of memory. Change these under **Bolt → Settings → Resources**. Changes take effect at the next VM start. Quitting Bolt ends all managed containers. The VM uses a private sparse Linux disk of up to 64 GiB, or [the size you choose](#size-of-the-linux-vm), in `~/Library/Application Support/Bolt/Linux/`. Keep free space for the archive and its extracted filesystem. The app never recreates an existing disk as a recovery step. To back up the store, quit Bolt, wait for Linux to shut down and copy the complete private folder. Keep the backup private. If another copy of Bolt is using the store, close it before retrying. Do not alter the disk while the VM is running.

### Isolation and limits

The managed guest reaches the network through the Mac, behind its address translation. Nothing on the network can connect to the guest. macOS itself resolves names for containers, so the name servers of a VPN work there too. Jobs from the app stay offline. Your [home folder](#share-mac-folders) is available for mounts. The app connects to its unprivileged guest agent over a private virtual socket. It sends script text over standard input to the signed helper. Scripts run in the foreground with a 60-second guest timeout. For scripts, Bolt invokes `/bin/sh -ec` with the script as one argument, disables networking and uses a read-only root by default. Choose **Temporary writes** to allow changes until that job stops. The editor accepts up to 16 KiB of UTF-8 script text. Jobs have no interactive input. The app shows combined standard output and errors as the command flushes them and retains at most 256 KiB per result. Use trusted scripts and images and keep secrets out of the editor and logs.

### Scripts and history

Open **Scripts** and choose **Examples** to load a starter script. Review **Environment** and choose **Run script** or press Command-Return. Look for the Linux architecture, user, Alpine release and **Exit 0**. Try **Temporary file**, then **Clean filesystem** to see temporary changes disappear. **Exit codes** demonstrates a nonzero exit.

**Run container…** on this page copies the current draft and file setting into the launch sheet as a custom command. Launching from Containers or Images leaves the draft out of the request, even when the editor has unsaved changes.

Open **History** to review the script, image, runtime, file access, duration, output and exit status. **Use script** loads a copy. **Run again** needs the same runtime, Lima instance if applicable, and image tag. Background container logs stay on the Containers page while the container exists.

### Editing and controls

| Action | Shortcut |
| --- | --- |
| Create a script, open a UTF-8 file, or save a copy | Command-N, Command-O, Command-S |
| Open Containers or Images | Command-1, Command-2 |
| Open Scripts, History or Runtime | Command-3, Command-4, Command-5 |
| Refresh the container list and logs or refresh images | Command-R |
| Run the current script or stop the client | Command-Return, Command-period |
| Toggle the sidebar | Control-Command-S |
| Open settings | Command-comma |

Opening a file loads an in-memory copy. It never starts a job. Check the script before running it. The amber dot marks unsaved edits. Bolt asks before replacing edited text with another script. The draft stays in memory when you close the window. Quitting with unsaved edits offers Save a Copy, Cancel or Discard Changes. The original file stays untouched unless you explicitly choose it in the save dialog.

Use the **Image** menu above the editor to switch images. **Files** controls whether the script can make temporary changes. Both options apply to the next run.

Drag between the editor and output to resize the panes. Double-click the divider to reset it, or use the arrows in Output to expand the result. **Clear** removes only the displayed result. **Copy** sends it to the system clipboard. Open **Quick start** in the sidebar for a short walkthrough.

**Bolt → Settings** (Command+,) opens [desktop settings](desktop.md#desktop-settings) for appearance, text size, history, opening page, container defaults, VM resources, logs and agent connections. Changes save automatically. Bolt remembers these preferences, the pane split, the chosen runtime and the Lima instance name. The last 20 runs stay in memory until you clear the list, disable history or quit. If Lima was previously selected and is no longer installed, the complete Apple silicon app starts Bolt Linux without changing your saved choice.

## Find the right view

The **Bolt** filter lists native services. If it looks empty, switch to **Docker and Compose** to check the [Docker API store](#docker-containers-in-the-app).

![The native Containers tab with the Run alpine:demo button in dev.30](../assets/bolt-home.png)

Use **Scripts** for a one-off check. The example below uses the bundled image with networking off and a read-only filesystem.

![The dev.30 Scripts editor showing the bundled environment check](../assets/bolt-run.png)

## Use Docker tools on the Mac

In dev.33, the guest retries smaller writes when a socket runs out of buffer space. If even small writes keep returning `ENOBUFS` for five seconds without progress, the relay closes the connection. Check the container’s state before repeating a command that may already have run. Ordinary transfers have no new time limit.

Bolt Linux also serves the [Docker API](api.md) on a private Unix socket. Any Docker client on the Mac can use it. Install the Docker CLI yourself, Bolt does not include it. The `bolt` command is in the app bundle.

```sh
bolt=/Applications/Bolt.app/Contents/Resources/bin/bolt
if [ ! -x "$bolt" ]; then bolt="$HOME/Applications/Bolt.app/Contents/Resources/bin/bolt"; fi
"$bolt" engine start
"$bolt" engine status --json
"$bolt" context create
docker --context bolt run --rm --pull never --network none alpine:demo uname -a
```

| Command | Behavior |
| --- | --- |
| `bolt engine start` | Start Linux in the background and return when it accepts requests. It keeps running after you close the terminal or quit the app. |
| `bolt engine stop` | Stop all containers and Linux. Images and volumes stay on disk. |
| `bolt engine restart` | Stop all containers and Linux, then start a new VM. Only containers with an applicable restart policy start automatically. |
| `bolt engine set` | Save [CPUs, memory, swap and disk size](#size-of-the-linux-vm) for the next start. |
| `bolt engine status [--json]` | Print `stopped`, `starting`, `running` or `stopping` without starting anything. JSON adds the process ID, boot time, CPUs, memory and the Docker endpoint. |
| `bolt context create` | Add a Docker context named `bolt`. Your current context stays selected. |
| `bolt context use`, `bolt context rm` | Select the context, or remove it and return to `default` if it was selected. |

Nothing changes your Docker configuration until you run `bolt context`. To try Bolt for one command only, set `DOCKER_HOST` to the address that `bolt engine status` prints.

The socket is `docker.sock` in `~/Library/Application Support/Bolt/Linux/`. Only your Mac account can open the folder and the socket. Whoever can use the socket controls the engine, so do not share it. `BOLT_ENGINE_DIR` selects another private data folder. Its path and `/docker.sock` must fit in 103 bytes, the macOS limit for sockets.

The app and the command use the same engine. If the app started Linux, quitting the app stops it. If `bolt engine start` did, the app connects to it and leaves it running. Startup errors are in `engine.log` in the data folder.

[Docker API limits](compatibility.md) apply. Retained containers, files and logs survive restarts when you use the same engine disk.

### Check MCP access

On macOS 13.5 or later, connect a client from **Runtime → MCP Code Mode**. Start with the [read-only connection check](mcp.md#choose-permissions). The dev.33 guest accepts offline MCP jobs and services with run permission. Restart the updated guest and reconnect clients after upgrading from dev.30. The client and the guest enforce separate checks.

### Restore non-root access to the bundled image

An older disk can contain the original Alpine files without the ownership information Bolt needs to run as another user. In dev.29, the same image may work as root and fail with `could not launch job` when you specify `--user`.

Starting in dev.30, Bolt Linux checks the bundled `alpine:demo` import at startup. If its ownership record needs rebuilding, Bolt verifies the archive digest before restoring it. A different image under that name, a configured image or a pending pull is left alone. Other affected images need a [fresh import or pull](registry.md#file-ownership).

With the Docker CLI connected to Bolt, verify the repair offline. Expect UID and GID 1001.

```sh
docker --context bolt run --rm --pull never --network none --user 1001:1001 alpine:demo id
```

For the original dev.29 Apple Silicon image, you can repair the running engine without restarting containers. This example checks both the installed image ID and the download against the digest pinned in [the Mac build](../macos/engine.sh). It stops if either differs.

```sh
(
  set -eu
  digest=36091efacd083c1cf5a8c837272530bff4fc72db1fbfdef559f52de0d890bca4
  work=$(mktemp -d)
  trap 'rm -f "$work/alpine.tgz" && rmdir "$work"' EXIT
  curl -q -fsSL --proto '=https' -o "$work/alpine.tgz" \
    https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/aarch64/alpine-minirootfs-3.22.8-aarch64.tar.gz
  (cd "$work" && echo "$digest  alpine.tgz" | shasum -a 256 -c -)
  test "$(docker --context bolt image inspect -f '{{.Id}}' alpine:demo)" = "sha256:$digest"
  docker --context bolt import "$work/alpine.tgz" alpine:demo
  docker --context bolt run --rm --pull never --network none --user 1001:0 alpine:demo id
)
```

The final command should print `uid=1001` and `gid=0`. It does not require access to the Docker socket from inside the container.

### Let a trusted container control Bolt

**Available since dev.28.** Use the installed app and the `bolt` Docker context created above.

Some tools, including Floci and Testcontainers, start sibling containers through a Docker socket. By default the Mac engine refuses to mount its API socket. **A container with this mount controls the entire engine, even with `:ro`.** It can read volumes and use your shared Mac folders. Enable this only for trusted projects and clients.

Start a stopped engine with `bolt engine start --allow-api-socket`. If it is running, check your workloads first. Restarting stops all containers, including unrelated ones.

```sh
bolt=/Applications/Bolt.app/Contents/Resources/bin/bolt
if [ ! -x "$bolt" ]; then bolt="$HOME/Applications/Bolt.app/Contents/Resources/bin/bolt"; fi
docker --context bolt ps
# Only when it is safe to interrupt the listed workloads
"$bolt" engine restart --allow-api-socket
"$bolt" engine status --json
docker --context bolt run --rm --pull never --network none \
  -v /var/run/docker.sock:/var/run/docker.sock alpine:demo \
  sh -c 'printf "GET /_ping HTTP/1.1\r\nHost: bolt\r\nConnection: close\r\n\r\n" | nc -w 5 local:/var/run/docker.sock'
```

Look for `"apiSocketAllowed":true` in the status and an HTTP 200 response. In Compose, mount `/var/run/docker.sock:/var/run/docker.sock` only on the controller. If your tooling derives the path from the Docker endpoint, run it in a shell pointed at Bolt.

```sh
unset DOCKER_CONTEXT
export DOCKER_HOST="$(docker context inspect bolt --format '{{.Endpoints.docker.Host}}')"
docker compose up -d
```

Bolt accepts the exact Mac proxy path, `/var/run/docker.sock` or `/run/docker.sock` as the source. It mounts its own Linux socket directly. Mounting the Mac folder does not forward the socket. A controller running as a non-root user can retain group 0 or use Compose `group_add: ["0"]`. This does not enable host PID access or a TCP listener.

**Starting in dev.29**, Bolt sets `container=bolt` for containers granted the engine socket unless their image or client already sets it. This makes Floci look up sibling containers on the shared network. See [nested Kubernetes nodes](kubernetes.md#docker-api-nodes) for the host requirements.

For **Floci 2.2.0 on dev.29 and later**, use your existing Compose file with the shared network and socket mount. Remove any override that was only needed to set `container=bolt` on dev.28. Check `docker --context bolt ps` for sibling containers, then use the cluster’s kubeconfig and `kubectl get nodes` to confirm the local node is Ready.

Check the application through its published ingress as well. In the [dev.33 test](../results/0.3-dev.33/), all 14 local nodes were ready, but one first request timed out.

If pods are evicted, check `kubectl describe node` for `DiskPressure` and check free space on the Mac as well as in the VM. A sparse virtual disk can advertise more capacity than the Mac has free. Expanding it cannot free space on the Mac.

The grant lasts for this VM boot. Remove the controllers and use `bolt engine restart` without the flag when safe to revoke the grant. Retained containers that request the socket cannot start again without permission.

### Publish ports

`docker run -p 8080:80` opens port 8080 on the Mac. The engine asks the Mac for each address before the container starts:

- A port that another Mac program already uses fails the start with Docker's message. `-p 80` and `-P` pick a port that is free on the Mac.
- TCP and UDP work, on IPv4 and IPv6, also ranges such as `-p 8000-8010:8000-8010`. A port closes when its container ends or the engine stops.
- The address follows the engine's rules for [published ports](api.md#publish-a-port). Name one, such as `-p 127.0.0.1:8080:80`, to keep a port local to the Mac.
- macOS lets ordinary users open TCP ports below 1024 only on every address. For a narrower address Bolt listens on every address and drops clients that used another one. UDP has no such filter, so Bolt refuses a UDP port below 1024 on a single address.

Starting in dev.29, publish a local registry on a fixed TCP port such as `-p 127.0.0.1:5000:5000`. Bolt also listens on that port on the VM’s IPv4 loopback when the Mac address is omitted, `0.0.0.0` or `127.0.0.1` and the port is at least 1024. The port must be free on both sides. The engine can then push to `registry.localhost:5000`. Inside a container, loopback still belongs to that container’s network namespace.

#### If a port stays busy after removal

For a TCP port such as 4566, compare the container list, the process listening on the Mac and the engine PID.

```sh
docker --context bolt ps -a --format '{{.Names}}  {{.Status}}  {{.Ports}}'
lsof -nP -iTCP:4566 -sTCP:LISTEN
bolt engine status --json
```

If the engine owns the listener without a matching container, record the output before restarting. When it is safe to interrupt **all** workloads, run `bolt engine restart` and repeat the checks. The VM PID should change. A container that starts automatically may reclaim a port. A plain restart also clears the Docker socket grant for the previous boot.

In dev.33, `bolt engine status` exits with an error if the control socket does not answer while the VM still owns the store. Starting a replacement also fails in this state. Save `engine.log` and retry once the engine is responsive. The guest sends an explicit release message for each published port. This also covers removing a container before its relay starts. On a shared bridge, removing a service closes its listeners and keeps the other services available. See the [port reuse tests](releasing.md#mac-stress-and-endurance-tests). If the engine does not answer a stop request, Bolt checks the VM's disk lock and retries once while the lock is held. If it cannot verify shutdown, restart returns an error. Check the engine log before retrying.

Containers reach the internet through the Mac, also while a VPN is connected: Linux asks the Mac for names.

### Size of the Linux VM

```sh
"$bolt" engine set --cpus 4 --memory 8 --swap 2 --disk 100
"$bolt" engine restart
```

| Option | Default | Range |
| --- | --- | --- |
| `--cpus` | 2 | 1 to 16, and at most the CPUs of the Mac |
| `--memory` | 1 GiB | 1 to 32 GiB |
| `--swap` | 0 | 0 to 64 GiB |
| `--disk` | 64 GiB | 4 to 2048 GiB. It can only grow. |

For a larger local build, for example, use `bolt engine set --cpus 4 --memory 6 --disk 64` and then `bolt engine restart` when it is safe to stop all containers. An older 4 GiB disk keeps its original limit until you expand it. A sparse 64 GiB disk does not reserve that much space. Check `storageRoomBytes` in `bolt engine status --json` for the current host storage budget.

If a build or pull reports `No space left on device`, check `df -h "$HOME"` as well as `bolt engine status --json`. A 64 GiB virtual disk can still run out of space when the Mac is full. Removing an image may leave shared layers in use, and the Mac may reclaim disk blocks later. Free space on the Mac before retrying. Increasing the virtual disk limit alone cannot add host storage.

Give any of the options. The others keep their values. `status --json` lists the saved values under `settings` and the sizes in use beside them. When the app starts Linux, the CPUs and memory come from the app's settings. Swap and disk size are shared. You can also change them under **Settings → Resources**.

Both disks are sparse files, so the Mac only stores what Linux has written. Space that images, containers and volumes leave behind returns to the Mac within seconds.

A new disk gets its full size before Linux first starts. Disks from before 0.3.0-dev.23 stay at 4 GiB until you choose a larger size. A disk you enlarge grows once, at the next start, before Linux runs any container; that start takes GROWCOST longer. Growing keeps all images and volumes. Earlier Bolt versions cannot open a disk of another size.

Linux stops storing more while the Mac has less than 2 GiB of free space. Programs in containers then get `No space left on device`, and everything already stored stays intact. `df` in a container shows the space that is really available. Free some space on the Mac and continue without a restart. The first start needs 2.5 GiB.

With swap, a container with a memory limit can move memory to the swap disk before it reaches the limit.

### Use the SSH agent of the Mac

A container can use the keys in your SSH agent without seeing them. Mount the agent's socket and name it in `SSH_AUTH_SOCK`.

```sh
docker --context bolt run --rm -v /run/host-services:/run/host-services \
  -e SSH_AUTH_SOCK=/run/host-services/ssh-auth.sock my-image ssh-add -l
```

The engine uses the agent that `SSH_AUTH_SOCK` named when you started it. A container with this mount can sign with every key in the agent for as long as it runs, so mount it only into containers you trust. Containers without the mount cannot reach the agent.

### Memory

Linux uses Mac memory only as containers need it, up to the size in **Settings → Resources**. macOS gets used memory back when Linux sleeps or stops, not while it runs.

### Docker containers in the app

In the source build, Bolt checks the selected container’s full ID, state, process and automatic removal setting again after you confirm a change. If the selection or process changed, refresh and review the action again. A project action checks the list of members before starting. It applies changes one at a time and stops on the first error. Changes already made remain in effect.

![Mac development build on macOS 27.2 with a sample project and the Storage tab open](../assets/bolt-container-storage.png)

**In dev.33**, the sidebar has pages for containers, images, volumes and networks. On **Containers** and **Images**, choose **Docker and Compose** to see what Docker clients created. **Bolt** shows the images and background containers of Bolt itself.

![Bolt dev.30 showing the studio Compose service group and two standalone containers](../assets/bolt-containers.png)

Containers of a Compose project are grouped. Start, stop or remove one container or the whole project, and read the last 1,000 lines of a container's output. Removing anything asks first. Removing a project keeps its named volumes.

**In the next Mac build**, choose an API container to inspect it. Select **Start** for a created or exited container, **Stop** for a running or restarting container, or **Restart** for a running container with automatic removal disabled. Confirm the target before continuing. A project action includes eligible members hidden by the search field. The first failed command ends the group action. Check the refreshed list before retrying.

Stopping a retained API container preserves its writable layer and logs. A restart can change dynamically assigned ports. With automatic removal enabled, exit removes the container, writable files and logs. Named volumes survive removal. Native services have a different lifetime. **Stop** removes their temporary files and logs.

The following screenshots show the same sample project in the dev.30 Apple Silicon app. **Images → Docker and Compose** lists tags and sizes for the Docker API store. The sidebar badge counts native Bolt images separately.

![Docker and Compose images with tags, short IDs and sizes](../assets/bolt-images.png)

**Volumes** lists persistent storage. The studio services use separate volumes for assets and reports.

![Bolt volumes for preview content, studio assets and reports](../assets/bolt-volumes.png)

**Networks** shows the built-in networks and the two internal bridges used here. Both project networks have internet access disabled.

![The preview and studio bridge networks in Bolt Desktop](../assets/bolt-networks.png)

Set `BOLT_ENGINE_DIR` to use another private data folder, as for `bolt engine`.

While Bolt is open, its menu bar item shows whether Linux is running, sleeping or stopped, and starts or stops it. Turn it off in **Settings → General**.

### Sleep when unused

After 60 seconds without clients, containers and open ports, Linux sleeps. macOS gets its memory back and `bolt engine status` prints `sleeping`. The next Docker command wakes it. Asking for the status does not.

Containers keep Linux awake, also when they do nothing. So does a client that stays connected, such as `docker events`. The desktop app asks for its container list regularly, so Linux sleeps only while the app is closed.

Sleep needs macOS 14 or later. If macOS refuses to load the saved memory, as it does while the screen is locked, Linux starts again instead. Nothing ran in it, and its files are on its disk. While asleep, the memory of Linux is in `memory.state` in the private data folder, with the same protection as its disk. Set `BOLT_ENGINE_IDLE` to another number of seconds before `bolt engine start`, or to `0` to stay awake.

### Share Mac folders

Docker clients can mount folders below your home folder, `/tmp` and `/var/folders`.

```sh
docker --context bolt run --rm --pull never --network none -v "$PWD:/work" -w /work alpine:demo ls -l
```

- Files keep your Mac account as owner. A container sees them as its root user. Changes are visible on both sides at once.
- Linux programs that watch files learn about changes made on the Mac. Only folders that a running container has mounted are watched. A change arrives as a modification, also for new files. If thousands of files change at once, some events can be lost, so restart the watcher after a large checkout.
- Anyone who can use the Docker socket can read and change all files in these folders that you can. Links and device files from the Mac folder cannot grant more access than your account has.
- Put databases and dependency folders with many small files into volumes. They are faster there than in a shared folder.

### Build native Java images with Jib

**Since dev.31.** On Apple Silicon, Maven Jib can build an x86-64 image even when the Docker engine runs on ARM64. If the JVM needs Rosetta, startup may compete with other services for a limited CPU budget. To choose a Linux ARM64 base before Jib sends the image to Docker, use the Mac CLI from the dev.33 app.

From a trusted Maven project with a multi-architecture base, a JDK, the Maven wrapper, Jib and the Docker CLI, run the following with the Bolt engine running. The example uses Jib Maven plugin 3.5.2.

```sh
bolt jib -- ./mvnw jib:dockerBuild -Dimage=example:arm64
docker --context bolt image inspect example:arm64 --format '{{.Os}}/{{.Architecture}}'
```

Expect `linux/arm64`. You can also wrap a build script that calls Maven, for example `bolt jib -- ./lab up`. Run trusted scripts only. The command gives the child access to Bolt's local Docker socket. [Mounting the socket inside a container](#let-a-trusted-container-control-bolt) still requires separate permission at engine start.

Bolt sets `DOCKER_HOST` to the selected Bolt engine, clears Docker context and TLS overrides, and appends `-Djib.from.platforms=linux/arm64` to `MAVEN_OPTS` for that process tree. It leaves the parent shell and Docker configuration alone. The child command's exit status passes through. A missing socket, conflicting `DOCKER_DEFAULT_PLATFORM` or explicit Jib platform in the arguments or Java/Maven environment stops the command.

Use this only when you intend to override the project's Jib platform. Check that the base image and any native libraries support ARM64. A script that clears Maven options or reuses an existing image may skip the setting. Request a fresh build or a new tag and inspect it. Existing images keep their architecture. Dockerfiles, Gradle and ordinary launches are unchanged. See the [dev.33 release results](../results/0.3-dev.33/) and the earlier [build comparison](../results/fd7704e/) for the first-request checks.

### Run x86-64 images

On a Mac with Rosetta, containers can run x86-64 Linux programs. `bolt engine status --json` shows whether Linux found it under `rosetta`. Bolt never installs Rosetta. To do that yourself, run `softwareupdate --install-rosetta` and restart the engine. Native ARM64 images start faster, so prefer them where they exist.

Import an x86-64 root filesystem in the app or through the helper. Pulling images for another architecture is not available yet.

## Run one isolated job per VM

Choose **Isolated Linux** in **Runtime**, then open **Containers** with Command-1. Choose **Run live demo…** and confirm to watch a new line appear every second for 15 seconds. This read-only Alpine job leaves your editor draft untouched and replaces its displayed output. To watch your own script, click **Run script** in **Scripts** and return to **Containers**.

Select the running row to watch output. **Follow** scrolls to the most recent lines. Turn it off to read earlier output while new text arrives. Search for matching lines, use **Copy** for the visible text or select **Stop job** to end the VM. The app keeps output received before cancellation. The **Scripts** button takes you back to the editor.

When a job finishes, its VM and scratch storage disappear. With session history enabled, select a previous isolated run to review its output. **Run details** shows the script, image, file access and result. **Run again** starts a fresh VM. Clear **History** to remove these records. Choose **Change runtime…** and select Bolt Linux for background containers.

### Isolated guest limits

Each isolated job boots a fresh two-vCPU, 512 MiB VM with a read-only system disk, a temporary job disk, no shared host directories and no network interface. It imports a checksum-verified Alpine 3.22.8 archive into memory and runs Bolt as an unprivileged guest user. UID 0 in the output is local to the container. Leave **Files** set to **Read only** unless the job needs temporary writes.

The isolated helper passes `fb_tunnels=initns` to its disposable Linux VM. This confines automatically created fallback tunnel devices to the VM’s initial network namespace. The job keeps its own namespace and sees only the inactive loopback interface on the tested kernels. Bolt leaves the host, Docker Desktop and existing Lima instances alone. For a persistent guest dedicated to offline jobs, see [LinuxKit configuration](benchmarking.md#offline-linuxkit-guests).

The editor accepts up to 16 KiB of UTF-8 shell text. The app sends isolated scripts to the helper through standard input, keeping them out of its Mac command line. The shell has no interactive input. Keep secrets out of scripts and output. Use only trusted jobs and images.

The app displays combined standard output and errors as the guest sends them, retaining the first 256 KiB. Commands that buffer output may wait until exit to flush it. The guest limits execution to 60 seconds. The helper stops waiting for the VM after 70 seconds. Click **Stop job** or press Command-period to stop the local guest. The app timer includes VM startup, image import and teardown. For sustained throughput, use the Linux CLI or API in a running guest. Both the [dev.22 Ubuntu ARM64 benchmarks](../results/0.3-dev.22/) and [Mac LinuxKit measurements](../results/0.3-dev.21/) exclude VM startup.

### Boot files and recovery

The standard bundle contains `Contents/Resources/vmlinuz` and a matching `Contents/Resources/initramfs`. If the app reports incomplete boot files, reinstall the complete app. The isolated helper first honors an explicit `BOLT_KERNEL` absolute path, then uses the bundled kernel. Development builds without a kernel can fall back to `/Applications/Docker.app/Contents/Resources/linuxkit/kernel`. An override must support a direct boot from the guest’s ext4 root disk without an initial RAM disk. Unset an invalid override before launching Bolt again.

## Build the local app

For a full package, install Go 1.27.5 for Mesh and Node.js 22 or newer with npm and curl on the build machine. The [bundled server](mcp.md) runs without those tools on the user’s computer.

Use Apple Silicon, macOS 13 or later, Xcode command line tools with Swift 5.9 or later, Python 3, Rust with rustup and an ext4 image builder. With Xcode 27 or later, also run `rustup component add llvm-tools`. Install e2fsprogs if `mke2fs` is unavailable. The build needs no Docker service, sudo or persistent VM. From the repository root, choose an unused output path.

```bash
rustup target add aarch64-unknown-linux-musl
rustup component add rust-docs
# If using Homebrew e2fsprogs, make its sbin directory available.
export PATH="$(brew --prefix e2fsprogs)/sbin:$PATH"
bash macos/package.sh "$PWD/target/Bolt.app"
bash macos/test-offline.sh "$PWD/target/Bolt.app"
bash macos/test-managed.sh "$PWD/target/Bolt.app"
bash macos/test-docker.sh "$PWD/target/Bolt.app"
bash macos/test-mcp.sh "$PWD/target/Bolt.app"
bash macos/test-ports.sh "$PWD/target/Bolt.app"
bash macos/dmg.sh "$PWD/target/Bolt.app" "$PWD/target/Bolt-macOS-arm64.dmg"
```

To reuse downloaded guest media, cache the Rust dependencies first. The MCP packaging step also needs access to the pinned runtime and npm packages. Set `BOLT_FIXTURE` to a local copy of `alpine-minirootfs-3.22.8-aarch64.tar.gz`, `BOLT_ALPINE_ISO` to `alpine-virt-3.22.8-aarch64.iso` and `BOLT_SQUASHFS_WHEEL` to `PySquashfsImage-0.9.0-py2.py3-none-any.whl`. The wheel is used only during packaging to extract matching virtual socket drivers from the ISO. The packaging script verifies all three SHA-256 digests and builds the boot files, Linux executable, SwiftUI application and virtualization helper. It signs the local build ad hoc by default. The preview uses this local signature. A standard Mac release requires Developer ID signing and notarization.

### Check a packaged Mac app

Run the checks from a checkout matching the candidate. Use the app extracted from the [verified release ZIP](releasing.md#verify-the-downloaded-mac-zip). Each runtime check uses its own temporary engine or disposable guest. Run them one at a time so the port and disk tests have enough resources. Close other test tools that use ports starting at 27900.

```sh
app="$HOME/Applications/Bolt.app"
swift test --package-path macos
python3 -B macos/test-jib.py "$app"
for check in offline managed docker mcp ports pages settings shares ssh api-socket outbound rosetta disk sleep; do
  bash "macos/test-$check.sh" "$app" || exit 1
done
```

The suite uses the Docker CLI, Swift and Rust. The outbound check contacts Apple. The x86-64 check needs Rosetta and downloads a pinned Alpine image. The disk test simulates low space on a separate sparse disk. The sleep test puts its private guest to sleep. Neither requires restarting the Mac.

For import, point `BOLT_IMPORT_SOURCE` at a disposable ARM64 Docker socket and run `bash macos/test-import.sh "$app"`. It creates and removes test images, volumes and a container on that engine. Use a separate test engine with no personal workloads. Run the [database upgrade and rollback](operations.md#rehearse-a-mac-database-upgrade-and-rollback) and [stress and endurance tests](releasing.md#mac-stress-and-endurance-tests) separately.

### Build only the engine

`bash macos/engine.sh "$PWD/target/Engine.app/Contents"` builds the VM, its boot files and the signed helper without the desktop app. Use the full app for release checks that require bundled Desktop helpers.

### Measure cold starts

`bench-boot.py` alternates cold starts of several builds and keeps every sample. Each build gets its own temporary data folder.

```sh
python3 macos/bench-boot.py 40 before=/path/to/old/Bolt.app after="$PWD/target/Bolt.app"
```

Set `BOLT_GUEST_DEBUG=1` to print the kernel log when you run `BoltGuest managed FOLDER` yourself. The console makes that start slower.

### Measure container starts

`bench-docker.py` runs short containers through the API of several engines in alternating order. Each container has a unique name and is removed. The image must already exist in each engine.

```sh
python3 macos/bench-docker.py 100 "bolt=$HOME/Library/Application Support/Bolt/Linux/docker.sock=alpine:demo"
```

## Optional external Lima instance

Choose **Runtime** and select **Lima** to work in your own VM. The SwiftUI companion connects to a running Linux VM through [Lima](https://lima-vm.io/docs/reference/limactl_shell/). It checks the Bolt version, lists local images, launches a short shell job with isolated networking, and displays its output and exit status. It uses no TCP endpoint and never starts, stops or replaces the VM.

## Prepare a Linux guest

Use macOS 13 or later, Xcode command line tools with Swift 5.9 or later and a recent Lima installation. Install Lima if needed with `brew install lima`. Check running instances with `limactl list`. The example uses a guest named `bolt`. Substitute your instance name everywhere, including the **Lima instance** field.

If you want a new guest on a Mac with Apple's Virtualization framework, [Lima's start command](https://lima-vm.io/docs/reference/limactl_start/) can create one. This optional step allocates a new Linux VM.

```bash
limactl start --name=bolt --vm-type=vz template:debian
limactl shell --workdir=/ bolt uname -m
```

Use a Debian 13 guest or another Linux distribution with Bash, tar, curl, GNU coreutils, a C linker, stable Rust 1.87+ and the Linux features listed in the project README. Verify Rust inside the VM with `limactl shell --workdir=/ bolt cargo --version`. If needed, install the guest build tools with `sudo apt install build-essential ca-certificates curl` inside Debian and follow the [Rust installation instructions](https://www.rust-lang.org/tools/install) for the guest user. A kernel policy denying user namespaces or rootless OverlayFS will prevent job launch.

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
2. Click **Done**, open **Scripts** and choose **alpine:demo** from the **Image** menu. Leave **Files** set to **Read only**.
3. Click **Run script** or press Command-Return. Look for the guest architecture and exit 0.
4. Choose **Temporary writes** to try a disposable write such as `echo ready > /tmp/result && cat /tmp/result`. A subsequent job receives a clean root filesystem.

For scripts, the app explicitly overrides the image entrypoint with `/bin/sh` and passes `-ec` and the script as separate arguments. Choose an image with a compatible shell. It provides no interactive stdin. A guest timeout requests termination after 60 seconds and forces it two seconds later. **Cancel client** ends the local Lima command. A remote job may continue until the guest timeout. The app retains the first 256 KiB of combined output from the client. Commands and payloads may appear in process arguments, so keep secrets out of the editor.

For background containers follow the [Containers steps](#background-containers) above. An older Lima guest CLI or supervisor may support only a basic list. Update that CLI and recreate older containers to enable verified log and stop requests.

## Verification scope for Lima

The Foundation bridge tests run on Linux and macOS. They cover argument boundaries, validation, image selection data, output limits, exit codes and cancellation. The development build and offline guest were exercised on Apple Silicon. We also exercised the Swift bridge on Apple Silicon with Lima 2.3.1 and a fresh Debian 13.8 ARM64 guest using Apple Virtualization, two virtual CPUs, 1 GiB of RAM and no shared directories. The test checked the packaged Linux executable, image selection, all four examples, a read-only filesystem, literal script arguments, output limits, detached startup, process listing, logs, stop and cleanup. This covers the bridge and guest on that configuration. Other Lima versions and guest distributions still need testing.

## MCP Code Mode

Open the runtime card at the bottom of the sidebar, choose **Bolt Linux** and use **[MCP Code Mode](mcp.md) → Connect**. Restart the selected client. The bundled server requires macOS 13.5 or newer and uses the same managed VM, images and containers as the app. The server can launch Bolt on demand. Quitting Bolt shuts down the guest.
