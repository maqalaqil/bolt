# Bolt Desktop on Windows

Open [Mesh](../mesh/README.md) with Ctrl+6 to generate text offline without starting a container. [GPU sharing](../mesh/docs/gpu.md) is off by default. Compare device fingerprints and grant permissions before sharing. Bolt dev.33 supports [three-computer GGUF inference](../mesh/README.md#run-a-large-model-on-three-computers) and [local AI clients](../mesh/docs/api.md).

Use **Environments** to [manage a remote Linux host](remote.md). This requires Windows OpenSSH Client. Store keys and verified host entries in `%USERPROFILE%\.ssh`. The connection runs outside WSL.

Open [Settings](desktop.md#desktop-settings) with **Ctrl+,** to set desktop defaults. Select a container for [configuration and live restart policy changes](desktop.md#container-settings).

Use the x64 installer on an up-to-date Windows 11 PC or Windows 10 22H2 x64
with current servicing updates. Hardware virtualization and WSL 2 support are
required. An ARM64 Windows host needs a different Linux engine and is outside
this package's support.

## First launch

1. Download `Bolt-windows-x86_64-Setup.exe` and its `.sha256` file from the
   [Bolt dev.33 prerelease](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.33). Compare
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
- Before updating an active installation, save work and stop your services.
  Run `& "$env:LOCALAPPDATA\Programs\Bolt\bolt-engine.exe" stop` if you started
  the Docker endpoint. In dev.33 the named pipe server closes
  the relay input and waits for the Linux server to finish. If shutdown
  cannot be confirmed, check `engine.log` and the endpoint status before
  installing. Do not terminate unrelated WSL guests.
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
retrying. The dev.33 build retries temporary Windows sharing locks on
the registration file and marks a new guest ready only after engine and
starter setup complete. If the identity record is missing, the disk is unregistered, or
the identity check fails, preserve the entire runtime folder. Use
`wsl --list --verbose` to inspect registrations and restore the matching
backup. Unregistering a distribution destroys its data.

## Build and verify

Install Go 1.27.5 on the build machine to package Mesh. Users do not need to install Go.

For new Windows MCP builds, install the Windows SDK's x64
[SignTool](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool).
The packager checks PATH and the standard versioned Windows Kits 10 directories.
It verifies the pinned Node.js archive, prepares a separate unsigned copy
with `signtool remove /s`, then embeds the server in that copy. It rejects a
nonempty PE certificate directory on either the template or the generated
helper. This avoids carrying stale Node.js certificate metadata into a new
application. The build step needs no signing key. End users need no SDK.

After building the Windows ZIP with [the desktop packager](../desktop/package.py),
use PowerShell 7.2 or newer with Inno Setup 6.3 or newer installed.

```powershell
pwsh -File desktop/windows/build.ps1
```

The installer and checksum appear beside the ZIP under `target/desktop`.
The [hosted acceptance check](../desktop/tests/live_wsl.ps1) silently installs
that installer in a path containing spaces, invokes the installed app on an
empty Bolt profile, and requires a real job in WSL 2. It then reconnects
through Qt, runs the four examples and exercises container logs, guarded stop
and MCP jobs and services. The dev.33 tests also compare the
[Docker API container view](desktop.md#inspect-docker-api-containers) with the Windows named pipe
before and after stop, start and restart. The suite checks a named volume across an engine restart,
simulates an interrupted setup with an outdated guest executable and a missing
installed file, reruns the same installer and confirms that the original volume
survives uninstall and reinstall. Before launching Bolt after installation,
repair or reinstall, the test checks every installed payload file against the
checksum-verified portable ZIP. The test runs only on a disposable
GitHub-hosted Windows x64 machine, in its own CI job after the packages are
uploaded. Hosted machines have occasionally frozen while WSL 2 was running.
When that job ends without a log, repeat only that job with
`gh run rerun RUN --failed`. A check that ran and failed prints its reason.
Test the administrator prompt, post-restart sign-in, a real previous-version
upgrade and rollback separately on a clean Windows host.

### Signing a stable Windows release

The published dev.33 packages and ordinary CI builds are unsigned. For a
stable public build, run the signing step on a trusted Windows x64 host with
Inno Setup and the Windows SDK's `signtool.exe` on PATH. Use the thumbprint
of a trusted code signing certificate in the current user's Personal store
and the provider's HTTPS RFC 3161 timestamp URL. The key stays with the
Windows certificate provider. Do not put a private key or password on the
command line.

```powershell
pwsh -File desktop/windows/build.ps1 -StableRelease -SigningThumbprint $thumbprint -TimestampUrl $timestampUrl
```

Use only the outputs under `target/desktop/signed-VERSION` for that release.
This path signs the desktop, engine, Mesh and MCP executables before
creating the ZIP, and asks Inno Setup to sign Setup and its uninstaller.
It verifies the expected publisher, embedded Authenticode signature and
timestamp on the four executables and Setup before publishing the folder
with fresh checksums. A catalog signature alone fails the build.
Missing signing inputs or a failed verification stop the build.

### Verify a signed release on a Windows PC

Use [the read-only verifier](../desktop/windows/verify.ps1) from a trusted
checkout with PowerShell 7.2 or newer. Put Setup and the matching portable ZIP
in the same folder. Set `$release` to that folder. Obtain `$thumbprint` (40 hex
digits) from the expected publisher and `$setupHash` and `$zipHash` (64 hex
digits each) from trusted release records. Computing those values from the
downloads would let a substituted package choose its own identity.

Before running Setup, check the installer alone.

```powershell
pwsh -NoProfile -NonInteractive -File desktop/windows/verify.ps1 -ReleaseDirectory $release -SigningThumbprint $thumbprint -InstallerSha256 $setupHash -InstallerOnly
```

After installation, run the full check. Add `-InstallDirectory $folder` for
an installation outside `%LOCALAPPDATA%\Programs\Bolt`.

```powershell
pwsh -NoProfile -NonInteractive -File desktop/windows/verify.ps1 -ReleaseDirectory $release -SigningThumbprint $thumbprint -InstallerSha256 $setupHash -ZipSha256 $zipHash
```

The script checks Windows trust, an embedded Authenticode signature, the
expected publisher certificate and a timestamp certificate on Setup, the
four installed Windows executables and `unins000.exe`. It compares every
file in the approved ZIP with its installed copy, including the Qt libraries,
Python extensions, WSL mapping helper, Linux engine and Alpine archive.
Inno Setup adds its own signed uninstaller and bookkeeping files
(`unins000.dat` and optionally `unins000.msg`). Any other file outside the ZIP
or a link inside the installation blocks verification. Investigate unexpected
files before starting the app. The script reads the archive in place and never
starts Bolt, Setup, the uninstaller or WSL. A nonzero exit blocks promotion.
The unsigned dev.33 preview will fail.
See [Microsoft's signature checks](https://learn.microsoft.com/en-us/powershell/module/microsoft.powershell.security/get-authenticodesignature),
[SignTool](https://learn.microsoft.com/en-us/windows/win32/seccrypto/signtool)
and [Inno Setup signing](https://jrsoftware.org/ishelp/topic_setup_signtool.htm).

Record these separate checks on physical x64 hardware before promotion.

1. On a clean test PC without WSL, decline the setup prompt and confirm
   installation waits. Add `-ResumeState Cleared` to the full verification
   command to confirm Bolt has no pending sign-in command. Reopen Bolt and
   approve Microsoft's WSL installation prompt. When Bolt reports that it
   will reopen, run the full check with `-ResumeState Scheduled` before
   restarting Windows. It requires a RunOnce entry naming exactly this
   installation's quoted `Bolt.exe` without arguments. After restarting,
   observe Bolt finish setup at sign-in and repeat the check with
   `-ResumeState Cleared`. Windows can remove the entry even if the app
   fails to start, so check both. If policy prevents scheduling, record
   that limitation and verify manual launch separately.
2. Run a starter job and keep a named volume with known data. Restart the
   engine and verify the volume. Stop the engine and close Bolt before
   rerunning the same verified Setup to repair the app. Repeat the full
   file check before reopening Bolt, then verify the same volume again.
3. On a separate test installation with the previous release, repeat the
   [database upgrade and rollback](#check-a-windows-database-upgrade) with a
   stopped backup. Record the Windows build, WSL version, artifact hashes,
   signature results and any failed steps. Keep credentials out of the report.

## MCP Code Mode

Once the managed guest is ready, open **Runtime → [MCP Code Mode](mcp.md)** and choose **Connect agent**. The bundled Windows executable verifies the managed guest identity and runs Bolt as the regular `bolt` user. It never picks a different WSL distribution. WSL starts in the guest home directory and does not inherit a lock on your editor’s workspace. No separate Node.js installation is needed.


## Check a Windows database upgrade

The [WSL 2 upgrade job](../desktop/tests/upgrade_wsl.py) runs on a fresh GitHub-hosted Windows x64 runner with WSL available. It checks the pinned dev.33 installer digest, installs that version and writes a record to PostgreSQL 16 as a non-root service. It backs up the stopped store, installs the proposed build and compares the installation with the candidate ZIP and the running guest with its packaged engine. It adds a second record and checks both records after a process crash and engine restart.

Rollback runs the dev.33 installer against a separate copy of the backup. The job requires Desktop startup to pass and the same database to contain only its original record. It writes a different second record to the restored database, then reopens the upgraded store with the candidate and checks that only its own two records are present. The original backup remains untouched.

This job terminates its own WSL distribution between installations. It refuses to run on personal machines. It cannot check first-time WSL elevation or a real PC reboot.
