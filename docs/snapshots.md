# Forking a prepared filesystem

Start with an imported tag named `alpine:demo`. A snapshot runs a setup command and only publishes the new filesystem if the command succeeds and all its descendants exit.

```bash
bolt snapshot alpine:demo seeded /bin/sh -ec 'echo ready > /tmp/state'
bolt clone seeded lab --count 3
bolt run lab-1 /bin/sh -ec 'echo changed > /tmp/state'
bolt run lab-2 cat /tmp/state
bolt run lab-1 cat /tmp/state
```

`bolt snapshot SOURCE NEW_TAG PROGRAM` runs the setup program directly with the source image’s environment and working directory. To use the image entrypoint during setup, use `bolt run --snapshot NEW_TAG SOURCE [args...]`. Both snapshots and clones preserve the source image’s [startup settings](registry.md#image-settings-and-identity). Per-run command, directory and environment overrides stay local to the setup job. Files written by that job can still contain those values.

Both reads return `ready`. Clones share the same immutable base digest. Each run receives its own writable overlay and discards it on exit. To retain changes, explicitly create a new tag.

```bash
bolt run --snapshot edited lab-1 /bin/sh -ec 'echo changed > /tmp/state'
bolt run edited cat /tmp/state
```

## Costs and limits

- Snapshots keep [file owners](registry.md#file-ownership) and can run the command as a non-root user. They cannot use mounts, `--network bridge` or `--network slirp`. This keeps project DNS configuration and external mounts out of captured images.

- `bolt clone SRC DEST` publishes one metadata reference without copying image files. With `--count N`, targets are DEST-1 through DEST-N. The command checks for collisions before publishing. Each alias is atomic. A concurrent writer or an I/O failure can leave a partial batch.
- Snapshot creation archives the merged filesystem and imports it as a new flattened image. The cost grows with the size of the filesystem. Allow disk space for both the temporary archive and extracted image. Only branch creation is metadata-only.
- Snapshot jobs use a supervisor as PID 1. A low task limit must allow at least the supervisor and command. The supervisor waits for all descendants. Background services must shut down before capture.
- Capture includes regular files, symlinks and directories. The runtime recreates /proc and /dev. Other special files abort the snapshot. File ownership is flattened and hard links can become separate copies. Environment variables, memory, network connections and live process state are outside the snapshot.
- Use sanitized, trusted data. Files containing credentials or user data will persist in the image. Shut down a database cleanly inside the setup command before capturing its filesystem.

## MCP Code Mode

[MCP Code Mode](mcp.md) exposes `bolt.images.clone()` and `bolt.images.snapshot()` on Linux and Windows. A snapshot needs the run grant and can persist files written by the job.
