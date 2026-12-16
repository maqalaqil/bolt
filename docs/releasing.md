# Release procedure

Use a clean checkout of the intended `master` commit. Keep the version in Cargo.toml, Cargo.lock, the changelog and BoltEngineVersion in sync. Increment the Mac bundle build number. Require successful CI for the chosen commit and inspect the integration logs for both Linux architectures. Use release candidates until the supported workload has been qualified.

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

The final command submits the signed application to Apple. It requires an accepted result, staples the ticket and verifies Gatekeeper assessment before creating the ZIP. Test a quarantined download on a clean Mac. Check [third-party distribution obligations](../THIRD_PARTY.md) and provide the matching guest sources and notices before publishing a bundled binary. For the dev.20, dev.21 and dev.22 prereleases, publish the ad-hoc signed disk image as an explicitly unnotarized preview alongside source and checksums. Warn users that macOS may block the app. Require Developer ID signing and notarization for a standard release.

## Publishing

Verify the exact commit, author, committer and authenticated publishing account. Publish immutable signed version tags. Mark prereleases explicitly and attach only the verified archives, checksums and matching notices. Record the exact platform and executable digest for any fresh benchmark results. For a faulty release, publish a new version and document rollback instead of reusing a tag.

## MCP Code Mode

Building a complete package requires Python 3, curl and Node.js 22 or newer with npm on the build machine. `mcp/package.py` verifies the pinned runtime, installs locked dependencies and embeds the server and sandbox. Include the generated notices. Run `BOLT_TEST_MCP=1 bash scripts/check-linux.sh` and test each packaged server with `python3 mcp/smoke.py /path/to/bolt-mcp`. Add `--run` on a provisioned test host with `alpine:demo` to exercise a real container. Check [client registration](mcp.md) using a disposable account.

## Mesh in Desktop

Use Go 1.27.5 on every build host and a native C compiler on Linux and macOS. Check the included model license, run the [GPU calculation](../mesh/docs/gpu.md) on supported hardware and test the bundled helper with sharing disabled. The standalone Linux CLI archives omit Mesh.

## Windows remote management

After packaging, Windows CI runs the Qt Environments dialog with the archived helper, the Windows OpenSSH client and a temporary loopback SSH peer. It verifies rejection before host trust, key authentication, read-only controls, log retrieval and profile removal. The peer serves fixed responses. Linux integration tests cover the actual policy gateway and engine. The separate WSL 2 job checks installation, local workloads, reconnect and data preservation on uninstall.

To repeat the transport check on Windows, use a development environment with the desktop requirements and `asyncssh==2.24.2`. Run `python desktop/tests/live_remote.py target/desktop/Bolt-windows-x86_64.zip`. The test dependency is installed after packaging and is never shipped with Bolt.
