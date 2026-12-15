# Registry images and deferred downloads

Bolt accepts Docker Hub names, private registry references and single-image Docker save archives. Pulling requires [crane](https://github.com/google/go-containerregistry/tree/main/cmd/crane) on PATH. The integration was tested with v0.22.1 on Linux x86-64 and ARM64. With a current Go installation, install it as your regular user.

```sh
go install github.com/google/go-containerregistry/cmd/crane@v0.22.1
export PATH="$(go env GOPATH)/bin:$PATH"
crane version
```

Alternatively, use the matching Linux binary and checksum from the [upstream release](https://github.com/google/go-containerregistry/releases/tag/v0.22.1). Install it in the environment running Bolt. For a service, configure the service account's PATH and credential helper.

## Start with Alpine

```sh
bolt pull alpine:3.22.8 base
bolt run base /bin/cat /etc/alpine-release
bolt pull --lazy alpine:3.22.8 test
bolt run test /bin/sh -ec 'echo "$$"'
```

The first argument identifies the source and the second is a local tag. For reproducible deployments use a trusted digest, such as the output of `crane digest --full-ref alpine:3.22.8`. Crane handles authentication through its normal Docker credential configuration. Keep access tokens and passwords out of references.

`--lazy` records the source with no registry request. The first lookup downloads and verifies the **whole image** before starting the job. No per-file streaming is implemented. The first use of a mutable registry tag resolves its then-current content. A deferred local archive uses its canonical path and must remain available and unchanged until that lookup. A lookup includes a run, clone, pool, Compose pull, API container creation or image inspection through either the CLI or API. The [API daemon](api.md#scheduling-and-cleanup) runs up to four first-use pulls in separate processes. Each has a five-minute deadline. CLI pulls run in the foreground without that deadline.

Pending tags live under `$BOLT_HOME/pending`. The image listing shows materialized tags. Concurrent first users of a tag share one successful download. Warm runs use the image store and require no crane installation or registry access. If a fetch fails, a later lookup can retry. A successful explicit import or eager pull supersedes the pending reference. A lazy registration refuses to replace a materialized tag.

## Tag a local image

Give an existing image a second name for a test or release.

```sh
bolt image tag base app:trial
bolt tag app:trial app:stable
bolt image ls
bolt image inspect app:stable
```

`bolt tag` and `bolt image tag` pin the source image ID and its startup settings under a new local name. Both names share the immutable files. Importing or pulling a different image into the original name later leaves the new name unchanged. Concurrent writers to the same new name can publish only one alias.

Use an existing materialized source and a fresh target. Bolt rejects occupied targets, including pending downloads. Tagging and listing stay offline. To fetch a pending source first, run `bolt image inspect SOURCE`, or use [`bolt clone`](snapshots.md) to fetch and create one or more names. The source and target are Bolt local tags, up to 128 ASCII characters. Start with a letter or digit and use letters, digits, periods, underscores, colons or hyphens. Registry paths containing slashes are unsupported as local names.

`bolt image ls` and `bolt images` both show one line per materialized tag with its image ID, sorted by tag.

## Work offline

```sh
docker save -o app.tar example/app:latest
bolt pull docker-archive:app.tar app
bolt image inspect app
bolt run app
```

Use `bolt import TAG FILE` instead when FILE is already a flattened rootfs tar, such as a container export. Pull validates a single-image archive with crane, checks Linux and the current architecture, then uses crane to merge layers before importing the result. Plan disk space for the compressed image, flattened tar and extracted tree. The flattened tree and startup settings become visible together. A failed validation leaves the existing tag in place.

Use trusted content only. Format and digest checks do not authenticate the publisher. Bolt requires /dev, /proc and /tmp directories and /bin as a directory or symlink. Some minimal images lack those paths. Keep local archives unchanged throughout a pull.

## Check image compatibility offline

Run `bolt image check TAG [TAG ...]` before migrating services. It reads exact local tags without downloading deferred images, starting containers or printing environment variables and command arguments.

```sh
bolt image check app
bolt image check web worker database
```

The command prints a JSON array in request order. Each record contains `tag`, `id`, `user`, `has_default_command` and `issues`. The user is the saved image setting, including an empty string when the image uses the default identity. Unknown fields are `null`. Exit status is 0 when every issues list is empty, 1 when any tag has issues and 125 for invalid command usage.

| Issue | What to do |
| --- | --- |
| `unsupported_user` | Use a verified numeric [UID and GID](#run-as-a-non-root-user) for the service. An unsupported name or incomplete identity fails at launch unless you explicitly choose a supported user. |
| `command_required` | Supply an executable in the service configuration or on the command line. Raw imports have no saved command, even when `bolt run` can fall back to `/bin/sh`. |
| `pending_pull` | Use `bolt image inspect TAG` to download the image, then check again. |
| `missing_tag` | Check the local tag spelling or pull the image. |
| `invalid_reference` | Check store permissions and restore or reimport the image if its record or filesystem is damaged. |

The check covers saved user syntax and command settings. It does not verify host ID ranges, mapping helpers, stored ownership records, the executable, working directory, kernel features or application health. Test the workload before switching traffic.

## Image settings and identity

`bolt image inspect TAG` prints one JSON object. Inspecting a deferred tag first downloads the image. The saved `Config` contains `Entrypoint`, `Cmd`, `Env`, `WorkingDir` and `User`. Inspect output can reveal sensitive environment values. Keep credentials out of the image.

| Command | Result |
| --- | --- |
| `bolt run app` | Run the image entrypoint followed by its default arguments. Without an entrypoint, the first argument is the executable. |
| `bolt run app --help` | Replace the image command with `--help`. This example requires an entrypoint. |
| `bolt run --entrypoint /bin/sh app -ec 'pwd'` | Replace the entrypoint and its arguments. The image must contain a shell. |
| `bolt run --entrypoint '' -w / -e MODE=test app /bin/pwd` | Clear the entrypoint, set the directory and one variable, then run the named executable. |

Bolt passes argument arrays directly to the process. An image with neither a command nor an entrypoint needs an explicit executable. A working directory must be absolute and exist inside the job. The last value for a variable wins. Image variables override Bolt’s base environment and job values override image variables.

Bolt honors a supported image `User` unless you explicitly select another identity. Changing the executable or arguments leaves the user unchanged. The importer limits normalized settings to 128 KiB and each argument or environment array to 4,096 entries. Health checks, automatic volumes, exposed ports and stop signals from image metadata are unsupported.

For built and pulled images, `Id` is the SHA-256 of Bolt’s versioned record containing the flattened archive digest and normalized settings. Two images with the same files can share storage and launch differently. `BoltRootFSDigest` identifies the stored archive bytes. `RootFS.Layers` lists the one uncompressed flattened layer. Use the original registry manifest digest to pin a remote source.

A raw `bolt import` and tags from older Bolt versions have no retained defaults. Their ID remains the archive digest. To recover defaults, [back up the store](operations.md#upgrade-and-rollback) and pull or build the image again.

## Run as a non-root user

Bolt accepts an explicit numeric `UID:GID` pair with both numbers from 1 to 65536. Use the image's intended IDs. For example, a service configured for `1001:1002` runs with UID 1001, primary GID 1002 and no supplementary groups. Its exec commands and health checks use the same identity. If neither the image nor the command sets a user, Bolt uses namespace root, mapped to the unprivileged launcher. Explicit `root`, `0` and pairs of those names are also supported. Account names other than root, single nonzero UIDs and mixed zero/nonzero pairs fail instead of guessing group membership.

On the Linux host, run Bolt as a regular account listed in `/etc/passwd`. For a non-root payload, the host needs working system `/usr/bin/newuidmap` and `/usr/bin/newgidmap` helpers plus at least 65536 contiguous subordinate IDs delegated to that account in **each** of `/etc/subuid` and `/etc/subgid`. Have the host administrator allocate non-overlapping ranges using the distribution's account management tools. No mapping helpers are needed for the default root identity.

```sh
bolt run --user 1001:1002 base /bin/sh -ec 'id -u; id -g'
bolt run --read-only -u 1001:1002 base id
```

A non-root launch maps container ID zero to the caller and IDs 1–65536 to the delegated ranges. Bolt verifies the mappings before startup. It restores file owners in the private overlay, including for a read-only job, and then drops groups, switches IDs and clears capabilities. This can consume scratch space for files copied into the overlay. The shared image and mounted host files retain their original host ownership. Grant the mapped account only the access it needs for persistent data. The default `HOME` for a non-root process is `/` unless the image or job supplies one.

Set `user: "1001:1002"` on a Compose service or use Docker's `--user` option. With the [API server](api.md#run-a-job) running and `local:demo` imported in that store, the following command prints the mapped identity and removes the job on exit.

```sh
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker -H "unix://$socket" run --rm --pull never --network none \
  --user 1001:1002 local:demo id
```

### Ownership and networking limits

Imports retain numeric ownership in `$BOLT_HOME/owners/`. The importer leaves setuid and setgid bits disabled. For an older image without this metadata, repeat the import, pull or build before launching as non-root. Missing mappings and unsupported ownership return a startup error. Archive owners outside the mapped range, non-root-owned hard links and ownership paths through symlinked directories are unsupported. Non-root jobs cannot create filesystem snapshots. For native CLI and Bolt Compose workloads, mapped users can join [a private network](networking.md). A networked stack with any non-root service requires delegated IDs before the supervisor starts its first job, including offline setup jobs.

For Docker API clients, [internal bridge networks](networking.md) created with working ID mappings can also run non-root jobs. In the [two-service example](../examples/docker-bridge.yaml), add `user: "1001:1002"` under both `web` and `reader` and keep `internal: true`. Each job has a separate user namespace inside the bridge owner's namespace. Networks created without working mappings support only root jobs. If you add mappings later, remove the containers and recreate the network before starting non-root services.

## Offline integration test

With a trusted Alpine x86-64 minirootfs at `alpine.tgz` and crane installed, run from the project root on x86-64 Linux.

```sh
python3 bench/mkimage.py alpine.tgz alpine.tar
BOLT_TEST_DOCKER_ARCHIVE="$PWD/alpine.tar" cargo test --locked --test registry -- --include-ignored
```

On a Linux host configured for [non-root users](#run-as-a-non-root-user) and [bridge networking](networking.md), use a trusted native Alpine minirootfs to test file access, exec, mixed-network Compose services, read-only launches and recovery of missing ownership metadata. This test does not contact a registry.

```sh
BOLT_TEST_USERMAP=1 BOLT_TEST_ROOTFS="$PWD/alpine.tgz" \
  cargo test --locked --test registry mapped_users_keep_archive_permissions_and_exec_identity -- --ignored
```

## MCP Code Mode

With [MCP Code Mode](mcp.md), list materialized images on every supported platform. Linux and Windows also expose offline compatibility checks, local tags and snapshots.
