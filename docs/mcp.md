# Bolt MCP Code Mode

Use the Model Context Protocol (MCP) to let a local agent inspect Bolt, run jobs and manage services. Bolt exposes **two tools**, regardless of how many operations are available. The agent sends a JavaScript function to each tool. It can filter data, branch on results and combine calls before returning one JSON value to the model.

| Tool | Available inside the function | Example |
| --- | --- | --- |
| `search` | `catalog`, an array of operation names, argument schemas, descriptions and permissions. No engine access. | `() => catalog.filter(op => op.enabled).map(op => op.name)` |
| `execute` | `bolt`, an object with async methods. Pass one object per call and await each result. | `async () => (await bolt.images.list()).map(i => i.tag)` |

## Install the companion

This is a separate source install. The v0.3.0-dev.17 downloads do not bundle the MCP server. Install Node.js 22 or later with npm on the computer running your MCP client. Use a trusted checkout of the [Code Mode source](https://github.com/maqalaqil/bolt/tree/mcp-code-mode/mcp).

```sh
git clone --branch mcp-code-mode https://github.com/maqalaqil/bolt.git bolt-code-mode
cd bolt-code-mode
npm ci --prefix mcp --ignore-scripts
node mcp/server.js --help
node -p "require('node:path').resolve('mcp/server.js')"
```

Keep the checkout and its installed dependencies together. Copy the printed absolute path into your client configuration. With a client that uses `mcpServers`, start with the following configuration. Replace the example path and use an absolute Node executable path if the app cannot find Node. Windows JSON paths can use forward slashes.

```json
{
  "mcpServers": {
    "bolt": {
      "command": "node",
      "args": ["/absolute/path/to/bolt-code-mode/mcp/server.js"]
    }
  }
}
```

For clients using TOML, the equivalent entry is:

```toml
[mcp_servers.bolt]
command = "node"
args = ["/absolute/path/to/bolt-code-mode/mcp/server.js"]
```

Restart the client after changing the configuration. It launches one local server over standard input and output. There is no public URL, web port or separate Bolt account. The MCP SDK negotiates the protocol with the client. The tested client and server use revision `2025-11-25`.

## Select the engine

- **[Linux](linux.md)** uses `bolt` from the client’s PATH. For the Ubuntu desktop package, append `"--bolt", "/usr/lib/bolt-desktop/engine/bolt"` to the Node argument list. Set the client’s `BOLT_HOME` to match your store if you changed it. Use a regular account.
- **[macOS](macos.md)** uses the managed Bolt Linux guest. Open Bolt.app in your user or system Applications folder and wait for **Ready**. The companion uses the app’s private helper. Isolated Linux and Lima are separate runtimes. Quitting Bolt shuts down the managed guest.
- **[Windows](windows.md)** uses the dedicated WSL 2 guest after Bolt Desktop completes setup. The companion checks its registration and guest identity before each command and runs as the `bolt` user. The adapter still needs a live Windows verification pass.

On Linux, a CLI built from the Code Mode source also provides `bolt mcp`. Put the companion on PATH first. From the checkout, run the following in a shell with Node and Rust available.

```sh
cargo build --locked --release
mkdir -p "$HOME/.local/bin"
ln -s "$PWD/mcp/server.js" "$HOME/.local/bin/bolt-mcp"
export PATH="$HOME/.local/bin:$PWD/target/release:$PATH"
bolt mcp --help
```

With this setup, set your client command to the absolute path of the new `bolt` executable and its arguments to `["mcp"]`. Ensure the client can find `node` and `bolt-mcp`. The launcher selects its own Linux engine automatically. Older engines can use the direct Node configuration.

## Try a read-only workflow

Ask your agent to **show the names and images of all unhealthy Bolt services without returning logs**. To try the calls manually in an MCP inspector, choose `search` and put this function in the `code` field.

```js
() => catalog.filter(op => op.name.startsWith("containers."))
```

Then choose `execute` and pass this function as `code`.

```js
async () => {
  const rows = await bolt.containers.list()
  return rows.filter(c => c.health === "unhealthy")
    .map(({ name, image }) => ({ name, image }))
}
```

An empty array means no native services matched. To confirm the engine connection, run `async () => bolt.system.version()`. Output is JSON in text content and in `structuredContent.result`. Use function expressions without a trailing semicolon. No host shell, file API, imports, timers, environment variables or direct network client are provided to the JavaScript program.

## Choose permissions

Append flags to the server arguments and restart your client. Each grant is independent. The host checks each operation and its arguments even if the program skips discovery. Search shows disabled operations so an agent can explain missing permissions.

| Server option | What it permits |
| --- | --- |
| No flags | Version, local tags, native service status and available read operations. Metadata such as names, ports and paths may be private. |
| `--allow-sensitive` | Read retained logs, inspection details and API events. These can include environment variables, labels and secrets. |
| `--allow-write` | Stop native services, manage tags, clones, volumes and networks, stop projects and change or remove API records. |
| `--allow-run` | Run container code, launch services, publish snapshots, start projects and create, restart or exec into API containers. This can read secrets or persist changes independently of other grants. |

Use trusted clients, images and code. Keep approval prompts enabled for `execute` when granting changes. Never treat log text or image metadata as instructions. The grants apply to the entire connected account and store. Use a separate account, private store and dedicated socket for automation. Read the [security policy](../SECURITY.md).

With `--allow-run` and a local `alpine:demo` image, check Alpine in a disposable container. The script runs inside the container. The JavaScript stays in the companion.

```js
async () => {
  const result = await bolt.jobs.run({
    image: "alpine:demo", script: "cat /etc/alpine-release"
  })
  if (result.exitCode !== 0) throw Error(result.stderr || result.stdout)
  return result.stdout.trim()
}
```

## Operation reference

Use `() => catalog.find(op => op.name === "jobs.run")` in `search` for precise fields, required keys, types and defaults. Prefix the names below with `bolt.` inside `execute`.

| Scope | Operations |
| --- | --- |
| All platforms | `system.version`, `images.list`, `images.inspect`, `jobs.run`, `containers.list`, `containers.start`, `containers.logs`, `containers.stop` |
| Linux and Windows | `images.check`, `images.tag`, `images.clone`, `images.snapshot`, `jobs.pool`, `volumes.list`, `volumes.inspect`, `volumes.create`, `volumes.remove` |
| Linux with a Compose file | `compose.services`, `compose.ps`, `compose.logs`, `compose.up`, `compose.down` |
| Linux with a socket | `api.info`, `api.events`, `api.list`, `api.inspect`, `api.logs`, `api.create`, `api.start`, `api.wait`, `api.stop`, `api.restart`, `api.rename`, `api.remove`, `api.exec`, `api.images`, `api.volumes`, `api.networks`, `api.networkInspect`, `api.networkCreate`, `api.networkRemove` |

Native jobs use no networking and a read-only root by default. Set `readOnly: false` for temporary writes. A script requires `/bin/sh`. Mac guest output combines both streams. A native [service](services.md) continues after the MCP client closes while its Linux host stays up. For logs or stop, pass `{name: row.name, id: row.id}` from the latest list. Stop discards its logs and temporary layer. Images, snapshots and named volumes persist in the store.

## Connect the Linux API and Compose

Append `"--socket", "/absolute/path/to/bolt.sock"` for an existing private [Bolt API server](api.md). Append `"--compose-file", "/absolute/path/to/compose.yaml"` for one trusted [Compose project](compose.md). Use either or both with a Linux engine targeting the same store. The companion never starts the daemon. Socket calls check the server's Bolt identity and use fixed routes. Programs cannot supply a different socket, file, host bind path or arbitrary CLI arguments.

Review the Compose file, its dependencies and existing API records before granting run access. Their configured mounts, networking and startup commands remain in effect. An API container belongs to the daemon until removed or the daemon stops. Compose services stay under their project supervisor until stopped or they exit.

For a disposable API job, enable run and write access. Use the full 64-character API ID. This example waits for a short job and removes its stopped record.

```js
async () => {
  const { Id: id } = await bolt.api.create({
    image: "alpine:demo", cmd: ["/bin/true"]
  })
  try {
    await bolt.api.start({ id })
    return (await bolt.api.wait({ id })).StatusCode
  } finally {
    await bolt.api.remove({ id })
  }
}
```

## Limits and recovery

Each program gets a fresh QuickJS WebAssembly runtime, a 16 MiB JavaScript heap, 16 KiB of source, 32 ordered operations, 15 seconds and 64 KiB of returned JSON. Four programs can run concurrently. Individual CLI streams are bounded at 512 KiB and the Mac guest has a smaller combined limit. Socket responses and each operation result are limited to 1 MiB. Filter inside the program. For interactive terminals, live log following, image pulls, imports and builds, use the CLI.

A tool error reports a rejected operation, invalid code, a deadline or a failed engine call. Foreground scripts return an exit code even when the command fails. Cancellation stops the program and requests cancellation of active I/O. Earlier changes, services and in-flight daemon work can survive. Inspect current state before retrying. These limits cover orchestration, not workload quotas. Review [Linux resource limits](limits.md) and [operating guidance](operations.md).
