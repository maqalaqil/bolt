# Release procedure

Use a clean checkout of the intended `master` commit. Keep the version in Cargo.toml, Cargo.lock, the changelog and BoltEngineVersion in sync. Increment the Mac bundle build number. Require successful CI for the chosen commit and inspect the integration logs for both Linux architectures. Use release candidates until the supported workload has been qualified.

## Stable release checks

Start with the [supported workloads](compatibility.md) and the [security policy](../SECURITY.md). Keep the candidate label until there is evidence for the exact artifacts being offered. These are the acceptance criteria for a first stable release for trusted local development and CI.

| Check | Evidence to retain |
| --- | --- |
| Source and packages | Commit, platform, architecture, SHA-256 digests and successful Check Bolt and Bolt Mesh runs. Verify installation from the packaged files. |
| Upgrade and recovery | Start with the previous release. Confirm a known committed database record after a crash, engine restart and upgrade, then restore a separate stopped backup with the previous version. Never roll back over the only current disk. See the [Linux](operations.md#rehearse-a-linux-database-upgrade-and-rollback), [Windows](windows.md#check-a-windows-database-upgrade) and [Mac PostgreSQL rehearsals](operations.md#rehearse-a-mac-database-upgrade-and-rollback). |
| macOS | Verify the downloaded Developer ID signature, notarization ticket and Gatekeeper assessment on a clean Mac. Boot the actual guest and run the [Mac tests](macos.md), including MCP and concurrent port reuse. |
| Windows | Follow the [signed release procedure](windows.md#signing-a-stable-windows-release). Check first-time WSL elevation, reboot, repair and upgrade on physical Windows hardware. A hosted WSL run only covers a prepared machine. |
| Linux | Check both ARM64 and x86-64 packages, user namespace mappings, container limits, non-root database images and offline launches as a regular user. |
| Readiness | For the 14 local Floci environments record separate infrastructure, first application response, recovery and teardown results. Treat an unexplained first-request failure as open. A retry cannot erase it. |
| Durability under load | Complete 10,000 create/start/remove cycles in each network mode with immediate port reuse. Record a separate seven-day service run without restarts, missed checks or data loss. |
| Security | Review dependency results, permissions and isolation independently. Resolve critical findings and data-loss risks before promotion. Automated checks alone cannot establish isolation for untrusted workloads. |

### Check the first response in all 14 environments

Run one environment at a time. Record VM sizes, node limits, image architectures, build options, artifact hashes and source revisions. Make the first request immediately after the launcher succeeds, before any warm-up or independent application probe. Capture a follow-up response separately. Verify the expected JSON, check the four control routes and record pod and node health. Remove the environment and verify the engine is empty and the ports can be rebound before continuing.

Before starting a Mac run, record SHA-256 digests for the following files under the tested app’s `Contents` directory. Keep the original teardown evidence separately. Report different build targets as separate runs.

| Report field | File |
| --- | --- |
| `guest_sha256` | `Resources/guest.img` |
| `helper_sha256` | `MacOS/BoltGuest` |
| `initrd_sha256` | `Resources/initramfs` |
| `kernel_sha256` | `Resources/vmlinuz` |
| `cli_sha256` | `Resources/bin/bolt` |

Check the sanitized results against the same app extracted from the verified release ZIP.

```sh
python3 -B scripts/check-lab-results.py /path/to/results.json --app /path/to/Bolt.app
```

The checker fails if a component is missing, empty or has a different digest. It also requires exactly one result for each run from 1 to 14, complete pod counts, successful first and subsequent responses, independent verification, clean teardown flags and matching totals. See the [test fixture](../scripts/test_lab_results.py) for the schema and the [dev.33 report](../results/0.3-dev.33/) for an example where all nodes were ready and the first-response check still failed. The [earlier comparison](../results/fd7704e/) includes a passing native build. Omit `--app` to inspect historical reports that lack kernel and CLI hashes. This checks reported outcomes and digest syntax only.

### Mac stress and endurance tests

Use a clean Apple Silicon test host. Keep the Mac on power with the lid open. Closing the lid can put the Mac to sleep even with an idle sleep assertion. If a gap exceeds the limit, preserve the failed log and start a new run with a new output file. Set `app` to the candidate bundle. Both tests create and remove a private VM. They leave the default engine alone.

```sh
app="$PWD/target/Bolt.app"
python3 macos/test-churn.py "$app"
python3 macos/test-churn.py "$app" --network bridge
python3 macos/test-endurance.py "$app" > endurance.jsonl
```

Run the port test separately for dedicated loopback relays and shared bridge listeners. Each run uses the bundled Alpine image and four concurrent workers. Each worker reuses a loopback port and checks it immediately after removal. The endurance test requires the Docker CLI and one CPU, 1 GiB of guest RAM and a sparse 4 GiB disk. Every minute it checks the VM, container and process identities and samples a heartbeat on a named volume. Brief stalls between observations can go undetected. No Docker socket grant is needed. Keep the host awake. A long observation gap fails the test. Save the JSON log and the final exit code. Use `--seconds 30 --interval 5` for a rehearsal only. A rehearsal never produces a seven-day pass.

While the monitor runs, use a second terminal to check progress. Point `app` at the same bundle. The checker reads files only and never contacts the VM.

```sh
python3 -B macos/check-endurance.py endurance.jsonl --app "$app" --progress
```

Progress requires at least one probe, advancing heartbeats and a fresh last observation. The maximum gap is twice the probe interval or 30 seconds, whichever is greater. A future timestamp, stale probe or finished run fails this mode. A successful progress check **does not qualify a release**.

To check automatically after the first probe, leave this command running in a second terminal. It reports progress about once a minute, exits with an error on stale, changed or failed evidence, and exits successfully only after validating the full run. It compares the five runtime files at startup and on completion.

```sh
python3 -B macos/check-endurance.py endurance.jsonl --app "$app" --watch
```

The watcher reads the log without controlling the VM. It cannot prevent a reboot or resume a stopped run. After an interruption, keep the failed log and use a new filename for a fresh seven days.

After the monitor exits successfully, keep its original exit status and run the final check without `--progress`.

```sh
python3 -B macos/check-endurance.py endurance.jsonl --app "$app"
```

The final check requires a single uninterrupted sequence covering the requested duration of at least seven days and a final pass. Both commands compare the starting SHA-256 digests of the guest image, initramfs, kernel, CLI and BoltGuest with the supplied app. Omitting `--app` checks the log and digest format only. The offline checker cannot repeat live process identity checks. Start a fresh log after an interruption and redact local paths and errors before publishing any evidence.

## Linux archives

Use Rust 1.97.1 with its rust-docs component, the two musl targets, Python 3, strings, shasum and tar. The bundled musl notices match the 1.2.5 runtime. Cargo uses the locked dependency graph. The packaging script builds static binaries, assembles licenses and a demo, writes a checksum file and refuses to replace existing archives.

```bash
rustup target add aarch64-unknown-linux-musl x86_64-unknown-linux-musl
bash scripts/package-linux.sh "$PWD/target/release-files"
python3 scripts/check-archive.py target/release-files
```

On a matching Linux machine, extract the archive into an empty directory, enter the extracted folder and run `./bolt --version` followed by `BOLT_BIN="$PWD/bolt" bash demo.sh`. The demo requires network access to fetch Alpine unless `BOLT_FIXTURE` points to the pinned minirootfs. Check the [integration requirements](../CONTRIBUTING.md) and [operations guide](operations.md) before deployment.

## Mac distribution

Build and test on Apple Silicon using the [macOS guide](macos.md). With Xcode 27 or later, the Rust toolchain needs `rustup component add llvm-tools` once. The build stops and says so if it is missing. The default signature supports local development. To prepare a distributable build, configure an Apple Developer ID Application certificate and a [notarytool keychain profile](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution). Never commit a certificate, credential, team secret or notary profile.

```bash
export BOLT_SIGN_IDENTITY='Developer ID Application: YOUR REGISTERED IDENTITY'
export BOLT_NOTARY_PROFILE='YOUR EXISTING KEYCHAIN PROFILE'
bash macos/package.sh "$PWD/target/Bolt.app"
bash macos/test-offline.sh "$PWD/target/Bolt.app"
bash macos/notarize.sh "$PWD/target/Bolt.app" "$PWD/target/Bolt-macOS-arm64.zip"
```

The final command submits the signed application to Apple. It requires an accepted result, staples the ticket and verifies Gatekeeper assessment before creating the ZIP. Check [third-party distribution obligations](../THIRD_PARTY.md) and provide the matching guest sources and notices before publishing a bundled binary. For the dev.20 to dev.23 prereleases, publish the ad-hoc signed disk image as an explicitly unnotarized preview alongside source and checksums. Warn users that macOS may block the app. Require Developer ID signing and notarization for a standard release.

### Verify the downloaded Mac ZIP

On a clean Apple Silicon Mac with Gatekeeper enabled and Xcode providing `xcrun stapler`, download the ZIP in a browser with automatic extraction disabled. Set `BOLT_ZIP_SHA256` to the 64 lowercase hex digits from the trusted signing record. Never derive the expected digest from the download under test.

```bash
zip="$HOME/Downloads/Bolt-macOS-arm64.zip"
bash macos/verify-release.sh --require-quarantine "$zip" "${BOLT_ZIP_SHA256:?Set the trusted ZIP digest}"
```

The verifier requires a nonempty quarantine attribute on the original ZIP and its private copy. If the attribute is missing, download the ZIP again in a browser. Never add quarantine metadata by hand. The verifier hashes the copy before extracting it and checks the bundle and four helpers for arm64 code, strict signatures from Bolt's Developer ID team, signing timestamps and hardened runtime. It validates the stapled ticket and asks Gatekeeper for a fresh notarized Developer ID assessment. It removes the temporary copy without installing or launching Bolt.

Stop on any failure. Keep the output with the release evidence and match the reported engine version to the candidate. Record the test host's clean state and browser separately. A quarantine attribute alone cannot establish either. The [guest and runtime checks](macos.md) still require a separate launch.

For a package integrity check on a build machine, omit `--require-quarantine`. This mode reports the clean download check as pending even if all signature and ticket checks pass. Run `bash macos/test-release.sh` on Apple Silicon to test the rejection paths with local fixtures.

## Publishing

Verify the exact commit, author, committer and authenticated publishing account. Publish immutable signed version tags. Mark prereleases explicitly and attach only the verified archives, checksums and matching notices. Record the exact platform and executable digest for any fresh benchmark results. For a faulty release, publish a new version and document rollback instead of reusing a tag.

## MCP Code Mode

On Windows, use the [SDK build prerequisites](windows.md#build-and-verify).
When cross-building only the `win-x64` helper from macOS or Linux, put
[`osslsigncode`](https://github.com/mtrojnar/osslsigncode) on PATH to prepare
the temporary Node.js template. Both build paths produce an unsigned helper.
Use a native Windows runner for the smoke test and the
[separate signing and verification procedure](windows.md#signing-a-stable-windows-release)
before promoting a stable package.

Building a complete package requires Python 3, curl and Node.js 22 or newer with npm on the build machine. `mcp/package.py` verifies the pinned runtime, installs locked dependencies and embeds the server and sandbox. Include the generated notices. Run `BOLT_TEST_MCP=1 bash scripts/check-linux.sh` and test each packaged server with `python3 mcp/smoke.py /path/to/bolt-mcp`. Add `--run` on a provisioned test host with `alpine:demo` to exercise a real container. Check [client registration](mcp.md) using a disposable account.

## Mesh in Desktop

Use Go 1.27.5 on every build host and a native C compiler on Linux and macOS. Check the included model license, run the [GPU calculation](../mesh/docs/gpu.md) on supported hardware and test the bundled helper with sharing disabled. The standalone Linux CLI archives omit Mesh.

## Windows remote management

After packaging, Windows CI runs the Qt Environments dialog with the archived helper, the Windows OpenSSH client and a temporary loopback SSH peer. It verifies rejection before host trust, key authentication, read-only controls, log retrieval and profile removal. The peer serves fixed responses. Linux integration tests cover the actual policy gateway and engine. The separate WSL 2 job checks installation, local workloads, reconnect and data preservation on uninstall.

To repeat the transport check on Windows, use a development environment with the desktop requirements and `asyncssh==2.24.2`. Run `python desktop/tests/live_remote.py target/desktop/Bolt-windows-x86_64.zip`. The test dependency is installed after packaging and is never shipped with Bolt.
