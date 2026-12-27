# Contributing to Bolt

Start with a [bug report or feature request](https://github.com/maqalaqil/bolt/issues/new/choose) for substantial changes. Report security concerns [privately](SECURITY.md). Keep pull requests focused on one behavior and target `master`. Include tests or explain how a reviewer can reproduce your result. Contributions are made under the [MIT license](LICENSE).

## Linux

Use Rust 1.87 or newer and an unprivileged Linux account. The first group of checks runs without a fixture.

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -B -m unittest discover -s bench -p 'test_*.py'
```

`cargo test` also feeds damaged archives, API requests and Compose files to their parsers, always the same ones. Search longer with other inputs after changing a parser. A failure prints the seed that repeats it. Add new requests, archive entries and Compose fields to `src/fuzz/`.

```sh
BOLT_FUZZ_SEED=1000000 BOLT_FUZZ_ROUNDS=200000 cargo test --release fuzz
```

For the integration suite, use a disposable x86-64 or ARM64 Linux host that supports rootless user namespaces and OverlayFS. Install the matching Rust musl target, Bash, Python 3, curl, GNU coreutils, tar, gzip, binutils, iproute2 and util-linux. Check for bridge, veth and [nf_tables](docs/networking.md#enable-outbound-access) support. The script downloads SHA-256 pinned Alpine and crane fixtures into a temporary directory. It also smoke-tests the release binary.

```sh
rustup target add "$(uname -m)-unknown-linux-musl"
bash scripts/check-linux.sh
```

Set `BOLT_TEST_USERMAP=1` when the test account has [subordinate UID and GID ranges and both mapping helpers](docs/registry.md#run-as-a-non-root-user). Linux CI enables these checks. They cover mapped file access, native Compose, Docker exec and two different service identities on an internal bridge across restart. Without that setting the bridge and restart checks still run with namespace root.

The suite includes rootless directory mounts (Linux 5.12+), service DNS, TCP forwarding, outbound routing against a private HTTP fixture, detached service cleanup, health checks, restart backoff, persistent data and interactive exec with terminal resizing and signal handling. Terminal tests require devpts and access to `/dev/ptmx`. It uses the installed Docker CLI when available, pointed at a disposable Bolt socket. The test never contacts a Docker Engine. See the [offline BuildKit test](docs/build.md#verify-the-integration-offline) and [web stack check](examples/stack/) for optional checks with a live builder.

To check actual memory, process and CPU limits, supply [a delegated cgroup parent](docs/limits.md) in `BOLT_TEST_CGROUP_PARENT`. Without delegation, the limit tests check that unsupported requests are refused.

## MCP Code Mode

Building a full app or CLI archive requires Python 3, curl and Node.js 22 or later with npm. Installed builds include their own runtime. See [package verification](docs/releasing.md#mcp-code-mode). Run `npm ci --prefix mcp --ignore-scripts`, `npm test --prefix mcp` and `npm audit --prefix mcp`. On Linux, run `BOLT_TEST_MCP=1 bash scripts/check-linux.sh` for the real engine and SDK client tests. CI enables them on both architectures. Keep the [operation guide](docs/mcp.md) and permission checks aligned with the catalog. Include a denied request and a successful live operation when adding a permission.

## Linux and Windows Desktop

With the [Desktop dependencies](SECURITY.md#release-dependencies) installed, run `python -B desktop/tests/workspace_preview.py target/workspace-preview`. Review the four tabs at 910 × 635 and 1130 × 760 in the native view, then at 740 × 560 and 874 × 680 in the API dialog. The script renders hidden Qt controls using synthetic container records. On Windows it uses the native font backend. It checks for missing glyphs, horizontal scrolling and space for a complete row. It never reads real logs or connects to a server. Each Desktop CI job keeps these previews for three days, separate from its installable packages.

## macOS

Run `swift test --package-path macos`. For UI or guest changes, follow the [app build guide](docs/macos.md) and exercise the packaged helper on Apple Silicon. Check cancellation, read-only roots and failed jobs. Include the macOS version and a screenshot without personal information for interface changes.

## Review expectations

Keep the namespace launcher single-threaded. Explain process ownership, timeouts, shutdown and cleanup for changes involving children, descriptors or temporary files. Document any new public options. Include the host configuration, image identity and raw samples with [performance claims](docs/benchmarking.md). Never commit private images, environment files, signing material or run logs with secrets.

## Keep documentation current

Update the relevant guide and examples in the same change as the behavior. Follow the [repository documentation rules](AGENTS.md). Check the README, command help, and [Docker compatibility matrix](docs/compatibility.md) for affected claims. Explain what you tested, including setup and cleanup for services.

Run `python3 scripts/check-docs.py` from the repository root to check local links and headings in the current guides. Historical results remain tied to the build that produced them.
