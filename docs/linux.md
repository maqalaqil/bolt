# Install Bolt Desktop on Ubuntu

For [remote management](remote.md) in dev.22, open **Environments**. The client uses `/usr/bin/ssh`. The installer grants no inbound access. Provision a separate Linux runtime account to host a shared environment.

In dev.22, open [Settings](desktop.md#desktop-settings) with Ctrl+, to set desktop defaults. Select a container for [configuration and live restart policy changes](desktop.md#container-settings).

Use the Debian package for a desktop installation with an offline Alpine image and a launcher in the applications menu. The package uses the same Qt app and Linux engine as the [portable archive](https://github.com/maqalaqil/bolt/blob/master/docs/desktop.md). Bolt runs as your regular user. It does not install a daemon, start a web server or replace an existing `bolt` command.

| Ubuntu host | Download with its matching `.sha256` file |
| --- | --- |
| x86-64, 22.04 or 24.04 LTS | `Bolt-linux-x86_64.deb` |
| ARM64, 24.04 LTS | `Bolt-linux-aarch64.deb` |

These are the target releases. ARM64 requires glibc 2.39. Your kernel must support rootless user, mount, network and PID namespaces. Installation requires administrator access and may download missing system libraries from Ubuntu. The Alpine starter and local script execution need no network.

## Install or update

Download the package and its checksum from the [Bolt dev.23 prerelease](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.23). In their directory, run the following commands. A checksum detects corruption. Verify the release source before granting package installation privileges.

```sh
file="Bolt-linux-$(uname -m).deb"
sha256sum -c "$file.sha256" && sudo apt install "./$file"
```

Open **Bolt** from the applications menu or run `bolt-desktop` without sudo. On first launch in a fresh account, Bolt imports the included Alpine image as `alpine:demo`. Choose **Run container…** in **Containers**. Review the Alpine image and **Keep running** command, then select **Run**. Follow its clock in **Logs** and choose **Stop…** when done.

Close the app and stop any background containers before upgrading. Install the newer package with the same command. The image store stays in `~/.local/share/bolt` unless you set `BOLT_HOME`. Removing the package leaves the store and user preferences intact.

```sh
sudo apt remove bolt-desktop
```

## Mesh in preview builds

Select **Mesh** or press Ctrl+6 to run the included Stories model offline. Choose **Settings → Start on → Mesh** to open it directly and skip container setup. Use **Runtime → Connect** when you need the container engine.

The [Mesh guide](../mesh/README.md) covers device pairing, model splitting and GPU requirements. Linux uses the vendor’s OpenCL driver or, in development builds after dev.23, the NVIDIA CUDA driver. See [three-computer setup](../mesh/README.md#run-a-large-model-on-three-computers) and [local AI clients](../mesh/docs/api.md). CPU inference works without a GPU. The private helper and notices ship with the desktop app. There is no separate launcher or automatically started worker. Start a worker under **Share this device** only after reviewing the paired devices and incoming permissions. Quitting the app stops that worker. Upgrading or removing the app preserves the identity, permissions and model cache under `$XDG_CONFIG_HOME/BoltMesh` (normally `~/.config/BoltMesh`) or the absolute private directory set in `BOLT_MESH_HOME`. Review the [job policy and cgroup requirements](../mesh/docs/jobs.md) before enabling container jobs.

## What the installer changes

The launcher is `/usr/bin/bolt-desktop`. The frozen Qt app, private engine and starter image live under `/usr/lib/bolt-desktop`. The package also installs a desktop entry, scalable icon, notices and this guide. APT resolves the [Qt display libraries](https://doc.qt.io/qt-6/linux-requirements.html) for X11 and Wayland.

When Ubuntu enforces its [AppArmor user-namespace restriction](https://documentation.ubuntu.com/release-notes/24.04/), the installer loads a profile attached to the single root-owned executable `/usr/lib/bolt-desktop/engine/bolt`. Its only additional permission is `userns,`. The installer checks ownership and write permissions on the executable and its parent directories. The profile does not apply to a user-writable archive, a separate CLI selected in Runtime or the graphical launcher. No system-wide namespace settings are changed.

The profile lives alongside the app at `/usr/lib/bolt-desktop/bolt-desktop-engine`. The installer verifies the same ownership and permission requirements there before linking it from `/etc/apparmor.d/bolt-desktop-engine`. The installer respects an administrator's existing policy or disable marker. On removal it unloads and unlinks its own policy. If a job reports `Operation not permitted`, check the path on the **Runtime** page and ask your administrator about the host's namespace policy. Do not run the app as root.

## Build and verify

On each target architecture, build the [portable desktop package](https://github.com/maqalaqil/bolt/blob/master/docs/desktop.md) with its native static musl engine, included image and license files. Use Python 3.12, binutils and dpkg. Builds with Mesh also require Go 1.27.5 and a C compiler for the native Linux helper. From the checkout root, run the following without sudo.

```sh
python desktop/linux/package.py
dpkg-deb --info "target/desktop/Bolt-linux-$(uname -m).deb"
```

The [hosted installation check](https://github.com/maqalaqil/bolt/blob/master/desktop/tests/check_linux_install.sh) requires a disposable GitHub-hosted Ubuntu runner. It installs the actual package, launches the Qt X11 plugin under Xvfb in a fresh home, opens the Mesh page, verifies offline inference, checks the imported image and an isolated job, then reinstalls and purges the package. It verifies that the original system namespace setting survives. A virtual X server does not test physical displays or native Wayland sessions.

## MCP Code Mode

Open **Runtime → [MCP Code Mode](mcp.md)** and choose **Connect agent**. The Debian installer also provides `/usr/bin/bolt-mcp`. The server uses the included engine. In the Linux CLI archive keep `bolt-mcp` next to `bolt` and use `./bolt-mcp --connect codex` to register it. The server needs glibc and its runtime libraries. The engine remains static.
