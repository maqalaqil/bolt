# Bolt Desktop on Windows

Open [Mesh](../mesh/README.md) with Ctrl+6 to generate text offline without starting a container. [GPU sharing](../mesh/docs/gpu.md) is off by default. Compare device fingerprints and grant permissions before sharing. Development builds after dev.23 support [three-computer GGUF inference](../mesh/README.md#run-a-large-model-on-three-computers) and [local AI clients](../mesh/docs/api.md).

Use **Environments** in dev.22 to [manage a remote Linux host](remote.md). This requires Windows OpenSSH Client. Store keys and verified host entries in `%USERPROFILE%\.ssh`. The connection runs outside WSL.

In dev.22, open [Settings](desktop.md#desktop-settings) with Ctrl+, to set desktop defaults. Select a container for [configuration and live restart policy changes](desktop.md#container-settings).

Use the x64 installer on an up-to-date Windows 11 PC or Windows 10 22H2 x64
with current servicing updates. Hardware virtualization and WSL 2 support are
required. An ARM64 Windows host needs a different Linux engine and is outside
this package's support.

## First launch

1. Download `Bolt-windows-x86_64-Setup.exe` and its `.sha256` file from the
   [Bolt dev.23 prerelease](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.23). Compare
   the digest using `Get-FileHash .\Bolt-windows-x86_64-Setup.exe -Algorithm SHA256`.
   An unsigned build can trigger a Windows SmartScreen warning. Verify the
   release origin and the checksum before deciding whether to run it.
2. Run the installer as your normal Windows user and open **Bolt** from Start.
   The app goes in `%LOCALAPPDATA%\Programs\Bolt`. The portable ZIP uses
   the same runtime. Extract its entire `Bolt` folder before launching `Bolt.exe`.
3. If Windows needs WSL, review Bolt's prompt. Confirming asks Windows to run
   its own `wsl.exe --install --no-distribution` installer with administrator
   approval. Windows may need internet access. You choose when to restart.
   The packaged app registers a single sign-in launch after successful setup.
   If sign-in launches are restricted, open Bolt again after restarting.
4. Once WSL 2 is available, Bolt verifies the packaged Linux engine and Alpine
   archive, creates its dedicated guest, and imports `alpine:demo` locally.
   In **Containers**, choose **Run container…**, review **Keep running** and select **Run**. Look for `Hello from Bolt!` in **Logs**, then use **Stop…** when done.

The dedicated guest and starter image need no additional downloads. No
terminal commands, Docker installation, Linux password or existing Linux
distribution are required. Microsoft documents [WSL installation options](https://learn.microsoft.com/en-us/windows/wsl/basic-commands)
and [importing a Linux filesystem](https://learn.microsoft.com/en-us/windows/wsl/use-custom-distro).

## Use Docker tools on Windows

`bolt-engine.exe` in the app folder serves the [Docker API](api.md) of Bolt's guest on a named pipe. Install the Docker CLI yourself. Open Bolt once to set up the guest, then use PowerShell.

```powershell
$bolt = "$env:LOCALAPPDATA\Programs\Bolt\bolt-engine.exe"
& $bolt start
& $bolt status --json
& $bolt context create
docker --context bolt run --rm --pull never --network none alpine:demo uname -a
```

| Command | Behavior |
| --- | --- |
| `bolt-engine start` | Start the API server in the guest and return when it accepts requests. It keeps running after you close the window or quit Bolt. |
| `bolt-engine stop` | End the server and its containers. Images and volumes stay. |
| `bolt-engine restart` | Stop, then start. |
| `bolt-engine status [--json]` | Print `running` or `stopped`. This never starts WSL. |
| `bolt-engine context create` | Add a Docker context named `bolt`. Your current context stays selected. |
| `bolt-engine context use`, `context rm` | Select the context, or remove it. |

For one command only, set `DOCKER_HOST` to `npipe:////./pipe/bolt_engine`. Only your Windows account can open the pipe, and not over the network. One account per PC can serve it at a time. Startup errors are in `engine.log` in `%LOCALAPPDATA%\Bolt\Runtime`.

### Use the engine from other WSL distributions

While the engine runs, every WSL 2 distribution of your Windows account sees its socket. Set the address in the distribution where you use the Docker CLI.

```sh
export DOCKER_HOST=unix:///mnt/wsl/bolt/docker.sock
docker ps
```

Only the root user and the first regular user, with ID 1000, can open the socket. Whoever can use it controls the engine.

### Limits

The same limits as for the [Docker API on Linux](compatibility.md) apply. Windows paths cannot be mounted yet. Containers that the app starts and containers that Docker clients start are listed separately.

## Data and upgrades

- The WSL registration has a unique `Bolt-…` name. Every managed command
  selects it explicitly and uses the ordinary `bolt` account (UID 1000).
  Bolt never requests a change to the default distribution or default WSL
  version. Windows can select the first registered guest as its first default.
  Windows program execution and automatic Windows PATH injection are disabled
  inside this guest. Local drive mappings remain available for file imports.
- `%LOCALAPPDATA%\Bolt\Runtime\runtime.json` records the guest identity.
  Its Linux filesystem lives under the sibling `distro` directory. The
  distribution contains your image store and container data. Avoid moving or
  editing the virtual disk. Keep a backup of the record with your guest backup.
  Use Microsoft's [WSL export command](https://learn.microsoft.com/en-us/windows/wsl/basic-commands#export-a-distribution)
  with the exact guest name if you need a portable backup.
- Install updates over the existing app. Bolt checks the guest identity
  before updating its own executable and starter archive, verifies each
  replacement and preserves existing image tags. The app uninstaller leaves
  the guest and data registered. Reinstalling the app reconnects to them.
- The dedicated guest is local to your Windows account. It shares the WSL
  kernel with other WSL 2 guests. Treat scripts and images as code from a
  trusted source. This setup does not establish a boundary for hostile jobs.

## If setup stops

If administrator approval was declined, reconnect when ready. If Windows
reports that virtualization is unavailable, check firmware virtualization
and Virtual Machine Platform, then restart the PC. Corporate device policy can
block WSL. Microsoft's [troubleshooting guide](https://learn.microsoft.com/en-us/windows/wsl/troubleshooting)
covers those Windows requirements.

For a checksum error, reinstall the complete verified package. For an
interrupted import, reopen Bolt. It checks the existing registration before
retrying. If the identity record is missing, the disk is unregistered, or
the identity check fails, preserve the entire runtime folder. Use
`wsl --list --verbose` to inspect registrations and restore the matching
backup. Unregistering a distribution destroys its data.

## Build and verify

Install Go 1.27.5 on the build machine to package Mesh. Users do not need to install Go.

After building the Windows ZIP with [the desktop packager](../desktop/package.py),
use PowerShell 7.2 or newer with Inno Setup 6.3 or newer installed.

```powershell
pwsh -File desktop/windows/build.ps1
```

The installer and checksum appear beside the ZIP under `target/desktop`.
The [hosted acceptance check](../desktop/tests/live_wsl.ps1) silently installs
that installer in a path containing spaces, invokes the installed app on an
empty Bolt profile, and requires a real job in WSL 2. It then reconnects
through Qt, runs the four examples, exercises container logs and guarded stop,
and checks that uninstall preserves the guest. It runs only on a disposable
GitHub-hosted Windows x64 machine, in its own CI job after the packages are
uploaded. Hosted machines have occasionally frozen while WSL 2 was running.
When that job ends without a log, repeat only that job with
`gh run rerun RUN --failed`. A check that ran and failed prints its reason.
The Windows administrator prompt and post-restart sign-in flow require
separate testing on a clean Windows host.

## MCP Code Mode

Once the managed guest is ready, open **Runtime → [MCP Code Mode](mcp.md)** and choose **Connect agent**. The bundled Windows executable verifies the managed guest identity and runs Bolt as the regular `bolt` user. It never picks a different WSL distribution. WSL starts in the guest home directory and does not inherit a lock on your editor’s workspace. No separate Node.js installation is needed.
