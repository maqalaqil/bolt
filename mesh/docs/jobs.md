# Distribute independent Bolt jobs

A controller on macOS, Windows or Linux can assign independent replicas to paired Linux workers. Each worker chooses which jobs to offer. A worker receives a template name and a random task ID. It never accepts a command, image, path, environment variable or resource override from the caller.

Linux ZIPs include the static `bolt` engine next to `bolt-mesh`. Place them in a private directory and use the full path to that engine in the policy below. Local container execution requires a native Linux Bolt engine and a delegated cgroup v2 subtree with CPU, memory and process controllers. A Mac or Windows controller can schedule containers on a Linux worker. Its managed guest does not automatically become a worker.

## Prepare a worker

1. Use a dedicated, unprivileged Linux account. Keep the executable, account, its parent directories and the worker store under administrator control. Set up [cgroup delegation](../../docs/limits.md) and export an absolute `BOLT_CGROUP_PARENT` when starting the worker. A missing controller or insufficient delegation prevents launch.
2. Import a trusted, architecture-compatible root filesystem into a dedicated, private Bolt store. Verify the source separately. For example, replace the archive and executable paths below.

   ```sh
   umask 077
   export BOLT_HOME="$HOME/mesh-store"
   mkdir -p "$BOLT_HOME"
   /opt/bolt/bolt import alpine:demo /path/to/verified-alpine.tar.gz
   /opt/bolt/bolt image inspect alpine:demo
   ```

3. Create `jobs.json` in the Mesh state directory. Use mode `0600`. Copy the complete `Id` from the inspection into `image_id`. Replace the example store path and the placeholder digest. This file is optional. Removing it and restarting the worker disables container jobs.

   ```json
   {
     "bolt": "/opt/bolt/bolt",
     "store": "/home/worker/mesh-store",
     "templates": [
       {
         "name": "check",
         "image": "alpine:demo",
         "image_id": "sha256:REPLACE_WITH_64_LOWERCASE_HEX_DIGITS",
         "argv": ["/bin/echo", "ready"],
         "cpus": 1,
         "memory_mib": 128,
         "timeout_seconds": 15
       }
     ]
   }
   ```

4. Start the worker with a resource budget that covers the template. Pair only trusted controllers and grant `jobs` for execution and `status` for discovery. Every controller with job access can invoke every enabled template and read its standard output. Keep secrets out of images, commands and output. This is a separate permission from Bolt Desktop SSH approvals. Do not enable it on a host that requires approval for every action.
5. Use the same template name for equivalent tasks on other workers. Pin each worker's own native image. Changes to local configuration take effect after restart.

The executable must be an absolute path to a regular Bolt binary owned by the worker or root. Neither the binary nor the store and tag directories may be writable by the group or others. The worker reads a local Bolt v1 tag record and checks the pinned identity. It snapshots that reference into a fresh local tag before launch. Retagging the original does not change a running task. A pin protects against a changed reference. The host must protect the extracted files and all store writers. Never share this store with untrusted clients or registry jobs.

## Placement and failure behavior

A dispatch supports 1 to 256 replicas and up to 32 concurrent slots, subject to each worker's available whole CPU cores and memory. Workers completing a task can take another queued replica. Each worker checks admission again at launch. Budget changes can cause a refusal even after selection.

Each task uses a read-only root, no network, no added mounts, no capabilities, no new privileges and a 64-task process limit. The worker replaces the image entrypoint with the local argument list. Set an absolute container executable, a positive whole CPU count, a memory limit in MiB and a timeout of 1 to 120 seconds. The worker request deadline is also 120 seconds, including setup. Cancellation or timeout terminates the foreground launcher and its process group. Standard output is capped at 32 KiB per replica. Stderr is withheld to protect host details. Treat all returned output as untrusted data.

An accepted ID is claimed on disk before launch. A crash or lost response can leave the outcome unknown. The controller never retries that ID automatically or transfers it to another worker. Inspect the affected host before starting a replacement. Each new invocation uses fresh IDs. Deduplication is local to a worker and the authenticated certificate fingerprint. Renaming a peer preserves its claims. A new certificate has a separate scope.

A worker retains up to 65,536 claims in its private `job-claims` directory. When full it refuses new jobs. To retire a journal, stop the worker, end access for previous senders, reconcile outstanding tasks and archive the directory offline before restarting. Clearing records removes protection against replay of those IDs. A crash may also leave a temporary `mesh-` tag in the dedicated store. Review stale tags after stopping the worker. Jobs produce no persistent container and no shared filesystem.
