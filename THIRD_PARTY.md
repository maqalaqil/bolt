# Third-party software

Bolt's own code and original artwork use the [MIT license](LICENSE). Other components retain their upstream copyrights and licenses.

## Bundled MCP server

The bundled [MCP server](docs/mcp.md) uses the MIT-licensed Model Context Protocol TypeScript SDK, Zod and quickjs-emscripten with QuickJS in WebAssembly. The npm lockfile in `mcp/` records the dependency versions, licenses and integrity hashes. The single executable embeds Node.js, the SDK, the sandbox and client settings parsers. Preserve the generated `MCP-NOTICES.txt` with the runtime and dependency license texts when redistributing it. The static Rust executable does not link these packages.

## Linux executable

The locked Rust dependency graph is in [Cargo.lock](Cargo.lock). Run `python3 scripts/licenses.py aarch64-unknown-linux-musl` or use the x86_64 target to generate third-party notices for a build. The executable also links the Rust standard library and the musl C runtime. See [Rust's licensing information](https://github.com/rust-lang/rust/blob/master/COPYRIGHT) and [musl's copyright notices](https://git.musl-libc.org/cgit/musl/tree/COPYRIGHT). Distributors should include the notices for the actual toolchain and target they build.

TLS uses rustls and ring. ring contains C and assembly code derived from BoringSSL and OpenSSL. The Mozilla root certificates from webpki-roots are data under CDLA-Permissive-2.0.

## Desktop builds

Linux and Windows builds include the SHA-256 pinned [Alpine 3.22.8 minirootfs](https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/) matching the target architecture. Windows uses this archive to create a private WSL guest with a locked local account. Its changes are in `desktop/windows_runtime.py`. The source archive and package database remain inside the installation.

The Mac build downloads [Alpine Linux 3.22.8 for aarch64](https://dl-cdn.alpinelinux.org/alpine/v3.22/releases/aarch64/) and verifies both inputs against the SHA-256 digests in `macos/engine.sh` before extracting them. It uses the minirootfs and the virtual ISO's ARM64 kernel and matching kernel modules. PySquashfsImage 0.9.0 is a checksum-pinned build tool used to extract those modules. Bolt's own init program replaces the distribution's initial RAM disk. It does not copy any files from Docker Desktop.

Alpine includes separately licensed components, including Linux, BusyBox and musl. Linux is distributed under GPL-2.0-only with the syscall exception. The Alpine package database in the guest lists the installed packages, versions and licenses. The kernel and its modules come from the ISO. See [Alpine's package recipes](https://gitlab.alpinelinux.org/alpine/aports/-/tree/3.22-stable), [source archive](https://distfiles.alpinelinux.org/distfiles/) and the [Linux license](https://www.kernel.org/doc/html/latest/process/license-rules.html).

The [dev.30 prerelease](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.30) includes `Bolt-Alpine-3.22.8-sources.tar.gz` with selected Alpine v3.22.8 package recipes, boot files, kernel configuration, patches and source archives verified against their APKBUILD checksums. See `macos/Offline` and `macos/package.sh` in the matching Bolt source for guest changes.

The public Bolt source tree contains the build instructions and original code. It does not contain Alpine binaries. Before distributing a desktop package, review the licenses of every included package and make the corresponding source, build scripts, modifications and required notices available under their applicable terms. Signing and notarization are separate steps.

## Optional tools

Lima, BuildKit, crane, Docker, iproute2, Kiri Lite and QEMU are independent tools. They are not part of the Bolt source distribution. Benchmark data identifies the versions tested. Product names belong to their respective owners.

## Bolt Mesh

The desktop apps include the Mesh helper and the [TinyStories sample checkpoint and tokenizer](mesh/internal/builtin/README.md) distributed under the [MIT license](mesh/internal/builtin/LICENSE). The matching license and model information ship in the Mesh resources. GPU acceleration uses the host’s Metal, OpenCL or CUDA driver. Optional [Qwen model downloads](mesh/docs/cache.md#download-a-pinned-model) are separate from the application. Review the model publisher’s license before redistributing weights.
