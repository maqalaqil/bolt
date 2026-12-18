# Share directories and persist job data

Use a **bind mount** to expose an existing Linux directory or a single file to a job. Use a **named volume** when Bolt should manage a directory across runs. Both can be writable, even when the rest of the container is read-only. Native jobs discard temporary writes when they exit. [Docker API restarts](api.md#restart-a-container) retain the writable layer until removal or daemon shutdown. Use a volume for data that must survive either event.

**Share only directories you trust the job to access.** Writable mounts let jobs change and delete real files. With a [mapped user](registry.md#run-as-a-non-root-user), check access for the corresponding host IDs. Read-only mounts still expose file contents and may contain live Unix sockets. Keep credentials, runtime sockets and private data out of shared trees. Use a dedicated account and review every mount in a Compose file. See the [security policy](../SECURITY.md).

The [Docker API](api.md#use-named-volumes) uses the same volume store. An API container holds a lease from creation until its record is removed, including while stopped. To pass a host directory through the socket, first [grant access to the directory](api.md#share-a-host-directory) when starting `bolt serve`.

## Give a job read-only input and persistent output

Start on Linux with an imported Alpine tag named `local:demo`. Choose a fresh volume name for each independent run. The following commands hash a host file, then read the result from another job.

```sh
project=$(mktemp -d) || exit 1
printf '%s\n' 'Hello from the host' > "$project/input.txt"
cache="checks-$(basename "$project")"
bolt volume create "$cache"
bolt run --rm -v "$project:/workspace:ro" -v "$cache:/results" \
  -w /workspace local:demo /bin/sh -ec 'sha256sum input.txt > /results/input.sha256'
bolt run --read-only --mount "type=volume,src=$cache,dst=/mnt,readonly" \
  local:demo /bin/cat /mnt/input.sha256
bolt volume ls
bolt volume inspect "$cache"
```

To remove just the example data, run the following in the same shell.

```sh
bolt run -v "$cache:/results" local:demo /bin/rm /results/input.sha256
bolt volume rm "$cache"
rm "$project/input.txt"
rmdir "$project"
```

## Specify a mount

Place mount flags before the image tag. Repeat them for up to 64 targets. These two forms give the same read-only access to the current directory.

```sh
bolt run -v "$(pwd -P):/work:ro" local:demo /bin/ls /work
bolt run --mount "type=bind,source=$(pwd -P),target=/work,readonly" local:demo /bin/ls /work
```

- `-v` and `--volume` accept `SOURCE:/target[:OPTIONS]` with options separated by commas. `ro` or `rw` sets the mode, volumes also take `nocopy` and binds [`rslave`](#host-mounts-inside-a-source). `z`, `Z`, `cached`, `delegated` and `consistent` are accepted and change nothing, except that `z` and `Z` are refused on hosts with SELinux. A source that starts with `/`, `./` or `../` selects a host path. A name selects a local volume. The default mode is `rw`. Use the long form for a path containing a colon.
- `--mount` accepts a comma-separated list of fields. Choose `type=bind`, `type=volume` (default) or [`type=tmpfs`](#keep-files-in-memory), `source` or `src`, and `target`, `dst` or `destination`. The optional flags `readonly` or `ro` and, for volumes, `volume-nocopy` accept `true` or `false`. Volumes also take `volume-subpath`, `volume-label` and `volume-driver=local`, binds take [`bind-propagation` and `bind-recursive`](#host-mounts-inside-a-source). Put a field with a comma in double quotes, as in `'type=bind,"src=/a,b",dst=/c'`.
- A missing bind source becomes a new directory with `-v`, as in Docker. With `--mount` it is an error. A source cannot contain the Bolt store or lie inside it, also not through another mount of the same filesystem. [Compose](compose.md) resolves `.` and `./subdir` relative to its project directory.
- Targets must be absolute. Bolt creates missing targets in the disposable layer, also with `--read-only`. The image never changes. Mounted data hides any existing contents until the job exits. An empty volume [receives those contents](#start-a-volume-with-files-from-the-image).
- A target can lie inside another mount. Bolt attaches the outer one first, in whatever order you list them. If the inner target is missing, an empty directory or file appears in the outer directory or volume, as with Docker. A read-only outer mount must already contain it. The same target cannot be used twice.
- Symlinks of the image in a target, such as `/var/run`, are followed inside the container and never lead to the host. Symlinks in a bind source are resolved on the host before any check. Symlinks in `volume-subpath` stay inside the volume.
- `.`, `..` and repeated slashes in paths are resolved by name before any other check. Bolt rejects the filesystem root, paths at or under `/dev`, `/proc` or `/sys` and device nodes. Mounts cannot be used with snapshots. Permissions on the underlying filesystem still apply.

## Mount a single file

The source can be a file or a Unix socket. The target must then be a file, or be missing. Directories and files cannot replace each other.

```sh
bolt run --rm -v "$PWD/app.conf:/etc/app/app.conf:ro" local:demo /bin/cat /etc/app/app.conf
```

A file mount follows the file, not its name. Many editors save by replacing the file, and a running job then keeps the old version until it starts again. Mount the directory instead if a job must see such changes. A file mounted at `/etc/resolv.conf` replaces the one that Bolt supplies on bridged networks.

## Host mounts inside a source

Other filesystems that the host has mounted below a bind source are visible in the container. `nosuid`, `nodev` and a read-only mode cover them too. `bind-recursive=writable` keeps them writable below a read-only mount. `bind-recursive=disabled` works only if there are none, because Linux does not let an unprivileged user uncover what lies beneath a mount.

A container sees the mounts that exist when it starts. With `-v /media:/media:rslave` or `bind-propagation=rslave`, it also sees those that the host adds or removes later. `private`, `rprivate` (the default) and `slave` are accepted, where `slave` acts like `rslave`. `shared` and `rshared` stop the start with an error. A container without host privileges can never add mounts to the host.

## Start a volume with files from the image

When a container starts with an **empty** volume, Bolt copies what the image has at the mount target into it, as Docker does. The copy keeps owners, modes, times, links, file capabilities and extended attributes of users. The volume's own directory gets the owner and mode of the image's directory, so a database image can write to a new volume as its own user. If the image has nothing at the target, the directory belongs to root with mode 755.

```sh
bolt run --rm -v site:/usr/share/nginx/html nginx ls /usr/share/nginx/html
```

- A volume with any file in it is never changed, and neither is a bind mount. A restarted container keeps its volume as it is, even if empty.
- Containers that start together with the same empty volume wait until one of them has finished the copy.
- An unfinished copy is never used as data. If Bolt is interrupted, the next start repeats or completes it. A directory named `.bolt-copy-in-progress` in the volume is reserved for this.
- Use `nocopy` or `volume-nocopy` to keep the volume empty. Sockets are left out. A device node at the target stops the start with an error.

## Let a container have its own volume

Leave out the source, as in `-v /data` or `--mount type=volume,dst=/data`, to give a container a new volume under a generated name. It starts with the image's files like any other volume and keeps its data on disk instead of in memory. An image can [declare such volumes](registry.md#volumes-ports-labels-and-checks-of-an-image) itself.

- A native job or service deletes its anonymous volumes when it ends. A [pool](pool.md) refuses them, because its jobs would share one.
- An API container keeps them while its record exists, also across restarts. `docker run --rm` and `docker rm -v` delete them with their data. `docker rm` without `-v` leaves them behind.
- They carry the label `com.docker.volume.anonymous`, as in Docker. `docker volume prune` without `--all` deletes exactly the unused volumes with this label. `docker volume create` without a name sets it too.

## Keep files in memory

`--tmpfs /target[:OPTIONS]` mounts an empty filesystem in memory. Its files are gone when the container stops, and they never reach the disk unless the host swaps. This suits secrets, sockets and scratch files next to a read-only root.

```sh
bolt run --rm --read-only --tmpfs /tmp --tmpfs /run:size=16m,mode=755 local:demo \
  /bin/sh -ec 'echo scratch > /tmp/file; cat /tmp/file'
```

- Options are separated by commas. `size` takes bytes, a number with `k`, `m` or `g`, or a percentage of the host's memory. Without it the limit is half of that memory. `nr_inodes`, `mode`, `uid` and `gid` set the number of files, the permissions and the owner. `exec`, `suid`, `ro`, `noatime`, `nodiratime` and `strictatime`, and their opposites, work as in Docker. The last of several conflicting options wins.
- The defaults are `nosuid,nodev,noexec`. A missing target gets mode 1777. An existing folder passes on its own mode, and its files are hidden.
- The long form is `--mount type=tmpfs,dst=/target` with the optional fields `tmpfs-size`, `tmpfs-mode` and `readonly`.
- Used memory counts towards [`--memory`](limits.md). A container that fills a large tmpfs can reach its limit.
- `dev` and the options that share mounts with the host stop the start with an error, because Bolt runs without a host administrator. `uid` and `gid` must be [mapped identities](registry.md#run-as-a-non-root-user).

## Host requirements

Mounts require Linux 5.12 or newer with [open_tree](https://man7.org/linux/man-pages/man2/open_tree.2.html), [mount_setattr](https://man7.org/linux/man-pages/man2/mount_setattr.2.html) and [move_mount](https://man7.org/linux/man-pages/man2/move_mount.2.html) enabled. Bolt pins sources and targets, applies `nodev`, `nosuid` and the requested read-only flag before attachment, and preserves stricter host mount flags. A kernel or policy that denies a required operation causes setup to fail before the job command runs.

## Manage local volumes

Bolt creates a missing volume at launch, including for a read-only mount. A later setup failure can leave the volume in the store. Use [labels](#volume-labels) to track ownership and [prune volumes](#prune-volumes) to clean up. Names must start with an ASCII letter or digit. They may also contain dots, underscores and hyphens, up to 128 bytes.

| Command | Behavior |
| --- | --- |
| `bolt volume create NAME` | Create a private directory or reuse the existing one. |
| `bolt volume ls` | Print one name per line, in lexical order. |
| `bolt volume inspect NAME` | Print a JSON array with the name, labels, local driver and its options, scope and absolute mountpoint. |
| `bolt volume prune [-a] [-f]` | Delete unused [anonymous volumes](#let-a-container-have-its-own-volume), or with `-a` all unused volumes, **with their data**. `--filter label=KEY[=VALUE]` and `--filter label!=KEY[=VALUE]` narrow the choice. Bolt asks first unless `-f` is given. |
| `bolt volume rm [-f] NAME...` | Delete volumes **with all of their data**. Refuse a volume that a Bolt job or container is using. `-f` ignores missing names. |

Data lives under `$BOLT_HOME/volumes/NAME`. The default store is `$HOME/.local/share/bolt`. Writes bypass the scratch-layer size limit. Monitor free space, stop writers before backup and coordinate concurrent writers at the application level. `--rm` only discards the job's scratch state. Volumes survive job failure and Compose shutdown.

## Show a host folder as a volume

Compose files and scripts often give a folder a volume name with the options of Docker's local driver. Bolt accepts them in `volume create`, in `--mount` as `volume-opt=KEY=VALUE` and through the API.

```sh
mkdir -p "$HOME/project-data"
bolt volume create -o type=none -o o=bind -o device="$HOME/project-data" project-data
bolt run -v project-data:/data local:demo ls -l /data
```

- The folder must exist when a job starts, and its path must be absolute. An empty folder [receives the image's files](#start-a-volume-with-files-from-the-image), as in Docker, unless it is mounted read-only. Use `volume-nocopy` to leave it empty.
- `o` accepts `bind`, `rbind`, `ro` and `rw`. `nosuid` and `nodev` are always in effect. With `ro` no container can write, whatever its own mount says.
- It has the limits of a bind mount. An API server needs a [grant for the folder](api.md#share-a-host-directory), checked again for every container.
- `volume rm` and `volume prune` delete the name only. **The folder and its files stay.** Creating a volume that exists keeps its options.

### NFS

Linux lets only a host administrator mount NFS, so Bolt cannot connect to a server by itself. It uses an export that the host has mounted already, for example through `/etc/fstab`. The usual options then work unchanged.

```sh
bolt volume create -o type=nfs -o o=addr=192.0.2.10,rw,nfsvers=4 -o device=:/export/media media
```

Bolt looks for a mount of that server and path, or of a folder above it, each time a job starts. Without one the job fails and names the export to mount. The server must be written as in the host's mount, or by the address it uses. Protocol settings such as `nfsvers`, `soft` or `timeo` are accepted, but the host's mount decides them. `ro` applies to the container.

Volumes of `type=tmpfs` are refused. Use [`--tmpfs`](#keep-files-in-memory) for files in memory. `size` would need a disk quota and is refused too.

## Volume labels

Use labels to find a project’s caches and other persistent data. The native CLI works without a daemon.

```sh
bolt volume create --label project=demo --label cache demo-cache
bolt volume ls --filter label=project=demo --filter label=cache
bolt volume inspect demo-cache
```

Repeat `--label` for each unique key. A bare key gets an empty value. The CLI also accepts `-l` for labels and `-f` for filters. Native `volume ls` supports label filters only. It prints matching names in alphabetical order.

With the [local API](api.md#run-a-job) running on the same store, point the Docker CLI at Bolt in a second shell.

```sh
export BOLT_HOME="${BOLT_HOME:-$HOME/.local/share/bolt}"
socket="unix://$BOLT_HOME/run/bolt.sock"
docker --host "$socket" volume create --label project=demo --label cache demo-cache
docker --host "$socket" volume ls --filter label=project=demo --filter label=cache
docker --host "$socket" volume ls --format '{{.Labels}}'
docker --host "$socket" volume inspect demo-cache
```

Volume events report the local driver. Use list or inspect to read volume labels.

The API accepts a string map in `Labels` on `POST /volumes/create`. Omitting the field, passing `null` or sending an empty map creates an unlabeled volume. Reusing an existing name preserves its labels, even when a later command supplies different labels. Implicit creation during a mount creates an unlabeled volume.

Both clients require every label condition to match. A key alone checks presence, `key=` checks for an empty value and `key=value` checks for an exact value. Only the first equals sign separates the key from the value.

`GET /volumes` accepts label filters as arrays or as objects with values set to `true`. You can combine these with `driver`, `name` and `dangling` filters. For example, use the following JSON as the URL-encoded `filters` query parameter.

```json
{"label":["project=demo","cache"],"dangling":["true"]}
```

Bolt allows up to 64 unique label keys and 8 KiB of compact JSON per volume. Keys must be 1–256 bytes and may contain neither control characters nor `=`. Values may be empty and must be free of NUL bytes. Anyone with socket or store access can read labels. Keep secrets out of them.

## Storage and deletion

Back up both `$BOLT_HOME/volumes/` and `$BOLT_HOME/volume-labels/` together. The second directory appears when the first labeled volume is created. Only the data directory is mounted into a container. Existing volumes without a metadata file still work.

If a label file is malformed or repeats a key, Bolt refuses to inspect, remove or prune that volume. Stop clients writing to the store and restore the matching label file from a trusted backup. Check the result with `bolt volume inspect NAME` before retrying cleanup. Deleting the label file would remove any protection provided by label filters.

Only the local driver is supported, with the options for [host folders](#show-a-host-folder-as-a-volume). Remove an unused volume with `docker --host "$socket" volume rm demo-cache` or `bolt volume rm demo-cache`. **Both delete its data and labels without asking.** A failed removal of a busy volume preserves everything, even with `--force`. Stopped containers can still hold a volume until they are removed.

A removed volume first moves to `$BOLT_HOME/volume-trash/` in one step, which frees its name at once. Its files are then deleted from there. The API answers a removal without waiting for that. If the deletion is interrupted, the next `bolt serve` completes it. A running server logs the path of files that it could not delete and tries again, first after a second and later every five minutes. Links in a volume are deleted and never followed.

## Prune volumes

Use the Docker CLI against the [Bolt socket](api.md#run-a-job). List unused volumes for a project first, then review the names before confirming the prune. The second command removes matching volumes **and their data** unless they carry the `keep` label.

```sh
socket="unix://${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker --host "$socket" volume ls --filter dangling=true --filter label=project=demo
docker --host "$socket" volume prune --all --filter label=project=demo --filter 'label!=keep'
```

Without `--all`, Docker requests only [anonymous volumes](#let-a-container-have-its-own-volume). With `--all`, an unfiltered prune removes every unused volume in this store. `--force` skips the confirmation prompt. It cannot bypass active leases.

Created, running and exited containers hold leases until their records are removed. Leases held by other Bolt processes also prevent deletion.

`POST /volumes/prune` accepts an empty body and URL-encoded `filters` such as `{"all":["true"],"label":["project=demo"],"label!":["keep"]}`. Every inclusion condition must match. A volume matching all exclusion conditions is protected. The response lists `VolumesDeleted` and, once the files are deleted, reports the size of their contents as `SpaceReclaimed`. If some files could not be deleted, it returns HTTP 500 instead of a number. The volumes are gone, and the server keeps trying to delete the files. A file with several names counts once. Each removal emits a volume `destroy` event.

Invalid filters return HTTP 400 before deletion. A scan exceeding 1,024 entries fails before deletion with HTTP 500. A later storage error can interrupt the operation after some removals. If this happens, list the remaining volumes before retrying.

## MCP Code Mode

On Linux and Windows, [MCP Code Mode](mcp.md) can list named volumes. Creating and removing volumes requires write access. Programs cannot supply arbitrary host bind paths.
