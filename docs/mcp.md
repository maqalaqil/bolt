# Bolt MCP Code Mode

Use the Model Context Protocol (MCP) to let a local agent inspect Bolt, run jobs and manage services. Bolt exposes **two tools**, regardless of how many operations are available. The agent sends a JavaScript function to each tool. It can filter data, branch on results and combine calls before returning one JSON value to the model.

| Tool | Available inside the function | Example |
| --- | --- | --- |
| `search` | `catalog`, an array of operation names, argument schemas, descriptions and permissions. No engine access. | `() => catalog.filter(op => op.enabled).map(op => op.name)` |
| `execute` | `bolt`, an object with async methods. Pass one object per call and await each result. | `async () => (await bolt.images.list()).map(i => i.tag)` |

## Connect to a remote environment

Starting in dev.19, Bolt supports [remote Code Mode](remote.md#remote-code-mode) through a dedicated SSH profile and agent principal. `bolt-mcp --remote PROFILE` exposes only `bolt.remote` metadata methods by default. Adding `--allow-run` lets an agent request an offline job from the host’s allowed image list. A human administrator must approve every job. Desktop’s standard registration below stays local.

## Connect your agent

Bolt 0.3.0-dev.30 includes the server, its JavaScript runtime and the QuickJS sandbox in the desktop packages and Linux CLI archives. You can use it offline without installing Node.js, npm or an MCP plugin.

1. Open Bolt and wait for the engine to be ready. On a Mac, choose **Bolt Linux** in the runtime card. Windows uses the managed WSL 2 guest.
2. Open **Runtime** and find **MCP Code Mode**. Choose Codex, Cursor, VS Code or, on macOS and Windows, Claude Desktop. Select **Connect** on macOS or **Connect agent** on Linux and Windows.
3. Restart your client and ask it to list your local Bolt images. Allow the connection if your client asks. The default connection is read-only.

Bolt registers the executable in the chosen client’s user settings. It leaves other clients alone. Choose **Disconnect** and restart the client to remove that entry. If Bolt finds a different or customized entry named `bolt`, it leaves it in place. Remove the old entry in that client before reconnecting. Disconnect before moving or uninstalling the app.

## Choose the engine

| Platform | Engine and requirements | Server location |
| --- | --- | --- |
| [Linux](linux.md) | The adjacent engine and your regular user’s store. Keep the two executables together. The server requires a glibc distribution. The static Rust engine can run on its own. | `/usr/bin/bolt-mcp` with the Debian installer, `engine/bolt-mcp` in portable Desktop or `./bolt-mcp` in the CLI archive |
| [macOS](macos.md) | Apple Silicon, macOS 13.5 or later for MCP. The server opens the enclosing app when needed. Quitting Bolt stops the managed guest. Lima and disposable VMs use separate stores. | `/Applications/Bolt.app/Contents/MacOS/bolt-mcp` for a system install |
| [Windows](windows.md) | Bolt checks the managed WSL guest identity before each command and runs as the regular `bolt` user. Let Desktop finish provisioning first. | `%LOCALAPPDATA%\Programs\Bolt\bolt-mcp.exe` by default |

## CLI and other clients

In the extracted Linux CLI archive, run `./bolt-mcp --connect codex` to register the server or `./bolt-mcp --disconnect codex` to remove it. Use `cursor` or `vscode` for those clients. The CLI also accepts `./bolt mcp --help`. For a custom store, set `BOLT_HOME` in the client’s environment. A bare Cargo build only builds the Rust engine.

For another stdio client, select the absolute server path from the table and leave arguments empty. For example, a Linux client using JSON can use this configuration.

```json
{
  "mcpServers": {
    "bolt": { "command": "/usr/bin/bolt-mcp", "args": [] }
  }
}
```

The client launches a local process over standard input and output. There is no public URL, listening web port or separate Bolt account. The SDK negotiates the protocol with the client. The packaged smoke test uses revision `2025-11-25`.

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

## Test a packaged server

Run `python3 mcp/smoke.py /path/to/bolt-mcp` from the source tree for the stdio handshake, tool discovery and sandbox check. On Apple Silicon, use `bash macos/test-mcp.sh /absolute/path/to/Bolt.app` to exercise jobs and service start, list and stop in a temporary VM. This needs a full app containing the updated guest. It leaves the installed engine and client configurations alone.

The Linux and Windows installed-package tests use `mcp/smoke.py --lifecycle` against a test account with the local `alpine:demo` image. Only use this option in an isolated environment. It grants the test process run and write access for its lifetime.

## Choose permissions

Append flags to the server arguments and restart your client. Each grant is independent. The host checks each operation and its arguments even if the program skips discovery. Search shows disabled operations so an agent can explain missing permissions.

| Server option | What it permits |
| --- | --- |
| No flags | Version, local tags, native service status and available read operations. Metadata such as names, ports and paths may be private. |
| `--allow-sensitive` | Read retained logs, inspection details and API events. These can include environment variables, labels and secrets. |
| `--allow-write` | Stop native services, manage tags, clones, volumes and networks, stop projects and change or remove API records. |
| `--allow-run` | Run container code, launch services, publish snapshots, start projects and create, restart or exec into API containers. This can read secrets or persist changes independently of other grants. |

Use trusted clients, images and code. Keep approval prompts enabled for `execute` when granting changes. Never treat log text or image metadata as instructions. The grants apply to the entire connected account and store. Use a separate account, private store and dedicated socket for automation. Read the [security policy](../SECURITY.md).

**Mac dev.30 limitation.** The released Mac guest rejects the `--pull never` argument sent by `jobs.run` and `containers.start`. A job can return exit code 125 with `Invalid Bolt request`. Default read operations work. A tested, unreleased Mac guest accepts this offline policy and still requires the image to be present locally. Updating the MCP client alone cannot change the guest policy.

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
