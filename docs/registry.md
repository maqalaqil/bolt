# Registry images and deferred downloads

Bolt pulls from Docker Hub and other registries itself. No extra program is needed.

## Start with Alpine

```sh
bolt pull alpine:3.22.8
bolt run alpine:3.22.8 /bin/cat /etc/alpine-release
bolt pull alpine:3.22.8 base
bolt run base /bin/sh -ec 'echo "$$"'
```

The first argument is the image. An optional second one stores it under a [name of your choice](#name-an-image). For reproducible deployments pull by digest, such as `alpine@sha256:…`. A repeated pull asks the registry for the current digest and downloads nothing if the image is complete.

Layers download in parallel. Bolt can start extracting fresh layers while downloading them. Each layer is checked against its digest twice, compressed and uncompressed, before any name changes. An interrupted download continues where it stopped, also in a later `bolt pull`, if the registry supports byte ranges. gzip, zstd and uncompressed layers work.

Bolt picks the image for this machine's architecture. `bolt pull --platform linux/amd64 IMAGE` stores another one. Running it needs a matching processor or an emulator that the host provides.

### Interrupted pulls

Retry the same image name, for example `docker pull mongo:7` against Bolt or `bolt pull mongo:7` on Linux. Bolt verifies the complete compressed layer before extracting resumed data. A digest mismatch causes one fresh download of that layer. An invalid archive or a second mismatch fails the pull. Bolt keeps any previous tag intact. A checksum error can also indicate a genuinely damaged archive.

If dev.27 returns `404 unknown endpoint` for an image pull, check whether the client pins an older Docker API version. Let the client negotiate v1.44 or use the unversioned `POST /images/create` endpoint. Upgrade to dev.28 or later to use pulls pinned to v1.24 through v1.43.

For Docker API pulls, dev.27 and later send the HTTP status after the pull finishes. Success returns a chunked JSON summary with the digest. Clients receive no live byte updates while waiting, so allow time for slow downloads and extraction. A failed pull returns a non-success status and a JSON `message` even if a layer was already downloading. Check this response before creating a container. The native CLI continues to show live progress.

### Pull on first use

`bolt run IMAGE` pulls an image that is not in the store, as Docker does. `--pull never` fails instead, and `--pull always` asks the registry before every start. Local images never need a network. `bolt pool`, `snapshot` and `clone` only use local images and deferred pulls.

### Private registries

Bolt reads the credentials that `docker login` stores: `auths`, `credHelpers` and `credsStore` in `~/.docker/config.json`, or in the directory named by `DOCKER_CONFIG`. Credential helpers must be on PATH. A failed helper prints a warning and the pull continues without credentials. Keep passwords and tokens out of image names.

Credentials go only to the registry and to the token server that it names, never to the storage host that it redirects to. Bolt refuses a token server or a redirect without encryption if the registry itself uses HTTPS.

### Request limits

Docker Hub and other registries limit how many requests or pulls a client may make. If one answers with HTTP 429 or 503, Bolt says so, waits and continues the same pull.

| Answer | What Bolt does |
| --- | --- |
| `Retry-After` of about a minute or less | Waits that long |
| `Retry-After` of hours, or a used up quota such as Docker Hub's | Fails at once and tells when to try again |
| Neither | Waits 50 milliseconds, then ¼, 1, 4, 16 and 30 seconds |

Pauses that Bolt chooses vary a little, so that many machines do not return at the same moment. After seven attempts or 75 seconds the request fails. All layers of a pull wait together. A mirror that refuses is skipped without a pause. Log in to get the higher limits that many registries give to known users.

Docker 29 repeats manifest and layer requests a few times without a pause and ignores `Retry-After`, so it fails sooner.

### Connections

| Setting | Effect |
| --- | --- |
| System certificates | Trusted from the usual bundle of the distribution, including roots added by your organization. `SSL_CERT_FILE` and `SSL_CERT_DIR` choose others. Systems without a bundle use Mozilla's roots built into Bolt. |
| `HTTPS_PROXY`, `HTTP_PROXY`, `NO_PROXY` | HTTP and HTTPS proxies, with optional `user:password@`. Registries on this machine are always reached directly. |
| Registries on `localhost`, `*.localhost` (pinned to IPv4 loopback) or a loopback address | HTTPS with any certificate, then plain HTTP, as in Docker |

`~/.config/bolt/daemon.json` accepts these keys of Docker's file with the same name. Bolt reads it on every pull. An unknown key is an error.

```json
{
  "insecure-registries": ["registry.lan:5000", "10.0.0.0/8"],
  "registry-mirrors": ["https://mirror.example"],
  "proxies": {
    "https-proxy": "http://proxy.lan:3128",
    "no-proxy": "registry.lan,.corp.example"
  },
  "certificates": ["/etc/company/ca.pem"]
}
```

Mirrors serve Docker Hub images only and are asked in order before Docker Hub itself. `certificates` adds trusted roots for all registries. For one registry, put `*.crt`, `client.cert` and `client.key` files in `~/.config/bolt/certs.d/HOST:PORT/` or `/etc/docker/certs.d/HOST:PORT/`.

## Log in

```sh
bolt login registry.example:5000
bolt login -u ci --password-stdin registry.example:5000 < token.txt
bolt logout registry.example:5000
```

Without a registry the command means Docker Hub. Bolt asks the registry to accept the credentials before it saves them. They go to the credential helper that `~/.docker/config.json` names, or into that file with access for your user only. Docker reads the same file, so one login serves both. `--password` works as in Docker, with a warning, because other users can read it in the process list.

## Push an image

```sh
bolt pull alpine:3.22.8
bolt tag alpine:3.22.8 registry.example:5000/base/alpine:3.22.8
bolt push registry.example:5000/base/alpine:3.22.8
```

The image arrives with its original manifest, so its digest stays the same. Bolt sends only layers that the registry does not have, up to eight at a time, each in one request. The last line of output is the image with its digest. Plain layers of an archive from `docker save` are compressed for the push. Bolt remembers the result, so pushing an unchanged layer again does not pack it again.

A loaded image keeps the digests of its archive too. Bolt makes compressed layers for built and imported images, so the digest of their manifest exists only after a push. A push covers one tag and the platform that is stored.

## Save and load images

```sh
bolt save -o images.tar alpine:3.22.8 app:v1
bolt load -i images.tar
bolt save app:v1 | gzip > app.tar.gz
```

The archive is an OCI layout that `docker load` and other tools also read. An image saved by name keeps that name, and a repository without a tag stands for all its tags. An image saved by ID has no name, and `bolt load` refuses it. Images that came with their layer files keep every digest. For others Bolt writes the layers again. If an image was imported, or pulled by a version that stored one merged tree, the saved image has another ID than the local one.

Loading stores the layer files next to the extracted layers, as a pull does. That takes more disk space and makes a later save or push fast and exact.

## Remove images and free disk space

```sh
bolt rmi app:v1
bolt image prune
bolt image prune --all
bolt system df
bolt history alpine:3.22.8
```

`bolt rmi` removes a name. With the last name of an image, its layers and files go too, except those that another image or a build cache needs. An ID stands for all names of an image and needs `--force` if there are several.

An image stays while something uses it. Every container, stopped ones on the API server included, holds a lock on its image until it is removed. `--force` removes the name even so, and the files follow in a later prune. Docker clients cannot remove the image of a running container at all.

`bolt image prune` removes files that no name needs, such as the layers of an image that a newer pull replaced and unfinished downloads. `--all` also removes every image that nothing uses at that moment. Pulls, loads and builds that run at the same time would lose files, so a prune stops with an error while one is active, and an `rmi` leaves files for the next prune. A damaged record in `$BOLT_HOME/tags` stops both.

`bolt system df` asks the [API server](api.md) how much space images, containers and volumes take and what could be freed. Container sizes are not measured yet and show as zero.

## Search Docker Hub

```sh
bolt search --limit 5 --filter is-official=true nginx
```

Filters are `is-official` and `stars`. Other registries offer no search.

Docker clients use the same functions: `docker push`, `docker login`, `docker search`, `docker save`, `docker load`, `docker image rm` and `docker system df` work through the [API](api.md).

## Defer a download

```sh
bolt pull --lazy alpine:3.22.8 test
bolt run test /bin/sh -ec 'echo "$$"'
```

`--lazy` records the source with no registry request. The first lookup downloads and verifies the **whole image** before starting the job. No per-file streaming is implemented. The first use of a mutable registry tag resolves its then-current content. A deferred local archive uses its canonical path and must remain available and unchanged until that lookup. A lookup includes a run, clone, pool, Compose pull, API container creation or image inspection through either the CLI or API. The [API daemon](api.md#scheduling-and-cleanup) runs up to four first-use pulls in separate processes. Each has a five-minute deadline. CLI pulls run in the foreground without that deadline.

Pending tags live under `$BOLT_HOME/pending`. The image listing shows materialized tags. Concurrent first users of a tag share one successful download. Warm runs use the image store and need no registry access. If a fetch fails, a later lookup can retry. A successful explicit import or eager pull supersedes the pending reference. A lazy registration refuses to replace a materialized tag.

## Name an image

Every command that takes a local image accepts a short name such as `base` or `app:v1` and the full reference that Docker uses.

| Name | Refers to |
| --- | --- |
| `alpine`, `alpine:latest` | The same image, unless you stored both names yourself |
| `docker.io/library/alpine:3.22`, `library/alpine:3.22`, `alpine:3.22` | One entry, listed as `alpine:3.22` |
| `docker.io/team/app:v1`, `team/app:v1` | One entry, listed as `team/app:v1` |
| `registry.example:5000/team/app:v1` | An image from another registry |
| `team/app@sha256:…` | Exact content. A tag next to a digest is ignored, as in Docker. You cannot assign a digest to an image. |

Use lowercase letters, digits and the separators `.`, `_`, `__` and `-` in a path. Short names also accept uppercase letters. A short name has at most 128 bytes, a full one 255. Names are offline. Adding a registry to a name does not contact it.

## Tag a local image

Give an existing image a second name for a test or release.

```sh
bolt image tag base app:trial
bolt tag app:trial app:stable
bolt image ls
bolt image inspect app:stable
```

`bolt tag` and `bolt image tag` pin the source image ID and its startup settings under a new local name. Both names share the immutable files. Importing or pulling a different image into the original name later leaves the new name unchanged. Concurrent writers to the same new name can publish only one alias.

Use an existing materialized source and a fresh target. Bolt rejects occupied targets, including pending downloads. Tagging and listing stay offline. To fetch a pending source first, run `bolt image inspect SOURCE`, or use [`bolt clone`](snapshots.md) to fetch and create one or more names. The source and target are [image names](#name-an-image).

`bolt image ls` and `bolt images` both show one line per materialized tag with its image ID, sorted by tag.

## Work offline

```sh
docker save -o app.tar example/app:latest
bolt pull docker-archive:app.tar app
bolt image inspect app
bolt run app
```

`bolt load -i app.tar`, or `bolt load < app.tar`, loads every image of an archive under the names it contains.

A single-image Docker archive can carry a different Linux CPU architecture. For example, `docker load` on an ARM Mac can import an AMD64 Jib image and push it without rewriting its configuration. Running the image requires a compatible emulator such as Rosetta. Multi-image archives and OCI indexes still use the host platform.

Use `bolt import TAG FILE` instead when FILE is already a flattened rootfs tar, such as a container export. Images built from scratch need no directories of their own. `docker-archive:` accepts the output of `docker save` and OCI layout archives with one image, compressed or not. Bolt checks the platform and every layer digest before the name changes. A failed validation leaves the existing image in place. Plan disk space for the archive and the extracted tree.

Use trusted content only. Format and digest checks do not authenticate the publisher. Keep local archives unchanged throughout a pull.

## Check image compatibility offline

Run `bolt image check TAG [TAG ...]` before migrating services. It reads exact local tags without downloading deferred images, starting containers or printing environment variables and command arguments.

```sh
bolt image check app
bolt image check web worker database
```

The command prints a JSON array in request order. Each record contains `tag`, `id`, `user`, `has_default_command` and `issues`. The user is the saved image setting, including an empty string when the image uses the default identity. Unknown fields are `null`. Exit status is 0 when every issues list is empty, 1 when any tag has issues and 125 for invalid command usage.

| Issue | What to do |
| --- | --- |
| `unsupported_user` | The image's account files do not contain the saved user or group. Choose an existing name or a [number](#run-as-a-non-root-user) for the service. |
| `command_required` | Supply an executable in the service configuration or on the command line. Raw imports have no saved command, even when `bolt run` can fall back to `/bin/sh`. |
| `pending_pull` | Use `bolt image inspect TAG` to download the image, then check again. |
| `missing_tag` | Check the local tag spelling or pull the image. |
| `invalid_reference` | Check store permissions and restore or reimport the image if its record or filesystem is damaged. |

The check looks the saved user up in the image and covers command settings. It does not verify host ID ranges, mapping helpers, stored ownership records, the executable, working directory, kernel features or application health. Test the workload before switching traffic.

## Image settings and identity

`bolt image inspect TAG` prints one JSON object. Inspecting a deferred tag first downloads the image. The saved `Config` contains `Entrypoint`, `Cmd`, `Env`, `WorkingDir`, `User` and [what else the image declares](#volumes-ports-labels-and-checks-of-an-image). Inspect output can reveal sensitive environment values. Keep credentials out of the image.

| Command | Result |
| --- | --- |
| `bolt run app` | Run the image entrypoint followed by its default arguments. Without an entrypoint, the first argument is the executable. |
| `bolt run app --help` | Replace the image command with `--help`. This example requires an entrypoint. |
| `bolt run --entrypoint /bin/sh app -ec 'pwd'` | Replace the entrypoint and its arguments. The image must contain a shell. |
| `bolt run --entrypoint '' -w / -e MODE=test app /bin/pwd` | Clear the entrypoint, set the directory and one variable, then run the named executable. |

Bolt passes argument arrays directly to the process. An image with neither a command nor an entrypoint needs an explicit executable. A working directory must be absolute and exist inside the job. The last value for a variable wins. Image variables override Bolt’s base environment and job values override image variables.

Bolt honors a supported image `User` unless you explicitly select another identity. Changing the executable or arguments leaves the user unchanged. The importer limits normalized settings to 128 KiB and each argument or environment array to 4,096 entries. Labels and other metadata have a limit of 1 MiB.

For built, loaded and pulled images, `Id` is the digest of the original image configuration, the same one that Docker shows. `RootFS.Layers` lists the layers as Docker does. `BoltRootFSDigest` identifies the stored files. Use the manifest digest in `RepoDigests` to pin a remote source.

Images share equal layers on disk, and a pull downloads only layers that the store does not have. An image that an earlier version stored as one tree stays that way. So does an image whose layers depend on each other's directories, which is rare. Nothing needs a migration.

Containers start from one tree, also for images with several layers. After such an image is stored, a background process with idle priority builds that tree from the layers, without copying file contents. Until it is ready, containers mount the layers themselves, which takes about 0.1 to 0.3 ms longer per start.

### Link counts differ from Docker on some file systems

On Btrfs, XFS and other file systems that can share blocks between files, each file of that tree has its own inode, as in Docker. On ext4 and others, the tree hard-links the regular files of the layers, so inside a container `stat` shows two or more links for files that came from an image with several layers, where Docker shows one. Symbolic links, files that are hard links inside the image, and files the container writes show the same count as in Docker everywhere. The extra links point outside the container's file system, so nothing in the container can reach them, and a change to such a file in a container never reaches the image: OverlayFS copies the file first.

Tools that look for hard links only among the files they handle behave as in Docker. Checked with Docker 29 side by side in Ubuntu 24.04 on ext4, in python:3.12-slim and node:22-alpine: `tar` and `cp -a` write the same files and the same hard links, `rsync -aH` copies the same tree, `dpkg --verify`, `apt-get install`, `apk audit` and `apk add` report the same, and `pip install --upgrade`, `npm install` and `git` work. A program that treats every file with more than one link specially, for example `find -links 1`, sees these files differently than in Docker.

A raw `bolt import` and tags from older Bolt versions have no retained defaults. Their ID remains the archive digest. To recover defaults, [back up the store](operations.md#upgrade-and-rollback) and pull or build the image again.

### Volumes, ports, labels and checks of an image

Bolt keeps these Dockerfile instructions with images that this version pulls or builds. Pull older ones again to add them. Earlier versions of Bolt cannot read an image that has any of them.

| Instruction | API containers | `bolt run` and Compose files in `bolt compose` |
| --- | --- | --- |
| `VOLUME` | A new [anonymous volume](mounts.md#let-a-container-have-its-own-volume) with the image's files, unless something else is mounted there | The same |
| `HEALTHCHECK` | Runs as a [health check](api.md#check-the-health-of-a-container). Options of the command replace single values, `--no-healthcheck` turns it off | The same for [services](services.md#health-checks-and-restarts). Not used by foreground jobs |
| `STOPSIGNAL` | Used by `docker stop` and `docker restart` | Used by `bolt stop` and `down`. Replace it with `--stop-signal` or `stop_signal` |
| `LABEL` | Labels of the container, also for filters. Your own win | Not used |
| `EXPOSE` | Shown by inspect. Nothing is published | Not used |

A snapshot and a [pool](pool.md) have no volumes of the image. A declaration that Bolt cannot honor, such as a volume at `/proc`, fails the start with its reason.

## Run as a non-root user

Many service images start as root, take ownership of their data directory and then switch to an account of their own. The official Redis, PostgreSQL, MySQL, MariaDB, MongoDB and ClickHouse images work this way. They run with their default entrypoints once the host delegates a range of user IDs to your account.

```sh
bolt run -d --name cache --network loopback redis
bolt exec cache ps            # redis-server runs as the redis user
bolt exec --user redis cache id
```

Select an identity with `--user USER[:GROUP]` on `bolt run` or `bolt exec`, `user` in Compose, Docker's `--user` option, or `USER` in the image. Both parts accept a name or a number.

| Setting | Identity inside the container |
| --- | --- |
| none | The image's `USER`, otherwise root |
| `postgres` or `70` | That account from the container's `/etc/passwd`, with its primary and supplementary groups and its home directory |
| `postgres:tape` or `70:26` | The same user with only the given group |
| `1234` | A number without an account uses group 0 and home `/` |

Add groups with `--group-add GROUP`, repeated as needed, or `group_add` in Compose. A name must exist in the container's account files. Numbers can be anything from 0 to 65536. `exec` uses the container's user unless you pass another one, and keeps the added groups.

### Prepare the host

Run Bolt as a regular account listed in `/etc/passwd`. The host needs working system `/usr/bin/newuidmap` and `/usr/bin/newgidmap` helpers, plus at least 65536 contiguous subordinate IDs for that account in **each** of `/etc/subuid` and `/etc/subgid`. On Debian and Ubuntu, install the `uidmap` package. New accounts usually receive a range automatically. Otherwise ask the host administrator to allocate non-overlapping ranges with the distribution's account management tools.

Without a delegated range only root can run. Asking for any other user or group stops the launch with an error that names the missing piece, and an entrypoint that calls `chown` or switches users fails with the program's own message. `docker info` and the server log also report this state.

### How identities map to the host

Container ID 0 maps to your account and IDs 1–65536 map to the delegated range. Container root therefore has no more access to host files than you do. It receives Docker's default capability set, which applies only to resources inside the container's namespaces. Other users start without capabilities. Setuid programs and file capabilities in the image work as they do in Docker. They never apply to files on volumes or bind mounts, and they stay off on a host without a delegated range.

The first launch on an account starts one small idle process, `bolt __identity`, that keeps the mapping available to later launches. All containers of the account share it, like the pause process in other rootless engines. It uses no CPU and well under 1 MiB of memory. Stopping it is safe. The next launch starts another. It exits on its own after its record in `/run/user/UID` disappears.

### Change capabilities

| Option | Compose | Effect |
| --- | --- | --- |
| `--cap-add NAME` | `cap_add` | Add a capability such as `NET_ADMIN`, or `ALL` |
| `--cap-drop NAME` | `cap_drop` | Remove a capability, or `ALL` |
| `--security-opt no-new-privileges` | `security_opt` | Turn off setuid programs and file capabilities |
| `--privileged` | `privileged` | Grant every capability, make `/proc` and `/sys` writable and add the host's device nodes |

The options work with `bolt run` and the Docker CLI. `exec --privileged` gives one command every capability without changing the container. Names are accepted with or without the `CAP_` prefix. Bolt rejects unknown names and options instead of ignoring them. An added capability also permits its calls in the [system call filter](security-options.md#system-call-filter), and `--privileged` turns that filter off.

Capabilities apply only inside the container's namespaces, so no option makes a container root on the host. A privileged container can mount a tmpfs or configure its own network. It cannot load kernel modules, set the clock, change host-wide kernel settings, create device nodes or open devices that your account cannot open.

### File ownership

On a Mac with a disk created before dev.30, try the [offline UID check](macos.md#restore-non-root-access-to-the-bundled-image) after starting the updated guest. The automatic repair only covers the matching bundled image.

Import, pull, build and snapshots keep numeric owners, file capabilities and the setuid, setgid and sticky bits. Bolt applies them to the stored image once, on its first launch with a delegated range. Later launches share the result without copying files. Files that containers write to [volumes and bind mounts](mounts.md) also keep their owner, so on the host they belong to an ID from your delegated range. Use the same mapping to inspect or delete such files:

```sh
bolt unshare ls -ln data
bolt unshare rm -rf data
```

`bolt unshare PROGRAM` runs a host command as container root with every mapped ID. It provides no isolation.

For an image imported by an older version, repeat the import, pull or build before selecting a non-root user or relying on file capabilities. Archive owners above 65536 and ownership paths through symlinked directories are unsupported.

With the [API server](api.md#run-a-job) running and `local:demo` imported in that store, the following command prints the mapped identity and removes the job on exit.

```sh
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker -H "unix://$socket" run --rm --pull never --network none \
  --user 1001:1002 local:demo id
```

## Copy images from Docker, OrbStack or Kiri

`bolt import --from ENGINE` copies every tagged image of another engine on this machine into the Bolt store. With `--volumes` it copies the named volumes too.

```console
$ bolt import --from docker --dry-run
app:1  would copy, 152.3 MB
postgres:17  kept, Bolt already has this name
$ bolt import --from docker --image app:1
app:1  copied, sha256:5c1f0e...
```

- `ENGINE` is `docker`, `orbstack`, `kiri` or the path of a Docker-compatible socket. Your account needs access to that socket. `docker` follows a local `DOCKER_HOST`.
- The other engine keeps its images, volumes and containers as they are.
- A name that Bolt already has stays unchanged. `--replace` copies it again.
- `--image NAME` picks images and can be repeated. One failed image is reported, the others are still copied, and the exit status is 1.
- On Linux, the other engine runs on the same host. On a Mac, see [Copy from an engine on a Mac](#copy-from-an-engine-on-a-mac).

Volumes:

```console
$ bolt import --from docker --volume shop_database
volume shop_database  copied
```

- `--volumes` copies all images and all named volumes. `--volume NAME` copies only the volumes you name, and works for an anonymous volume too.
- Files keep their owner, mode, times and links. Devices and pipes are skipped with a message. Owners other than root need [delegated IDs](#run-as-a-non-root-user).
- Bolt refuses a volume that a running container uses, because the copy of a database could be damaged. Stop that container first.
- An engine has no request that reads a volume. Bolt creates a container there that never starts, reads the files through it and removes it. If you kill the import, find that container with `docker ps -a --filter label=bolt.import`.
- A copy that fails leaves no volume behind. A volume that Bolt already has is never replaced.

Containers are not copied. Start them again from your Compose file or your `run` commands.

### Copy from an engine on a Mac

On a Mac, Bolt's engine runs in a Linux VM and must not reach the socket of Docker Desktop, OrbStack or Kiri. `bolt import` on the Mac runs the program `bolt-import` of the app instead: it reads the other engine on the Mac and sends each image and volume to Bolt's API socket through [Bolt's own import routes](api.md#import-images-and-volumes). It accepts the same options as on Linux, plus `--to SOCKET` for Bolt's socket (default: `docker.sock` in `~/Library/Application Support/Bolt/Linux`, or in `BOLT_ENGINE_DIR`).

If reading the source fails during a transfer, Bolt closes the incomplete upload and reports the read error immediately. It opens a new connection for the next transfer.

```console
$ bolt import --from docker --dry-run
app:1  would copy, 152.3 MB
$ bolt import --from orbstack --image app:1 --volume shop_database
app:1  copied, sha256:5c1f0e...
volume shop_database  copied
```

- `bolt import` starts Bolt's engine if it is stopped or asleep. Nothing is stored twice on the Mac: every image and volume streams from the other engine into the VM.
- Before it copies images, `bolt import` compares their size with the free space of the Linux disk and stops with a message if they do not fit.
- The rules above apply: the other engine is only read, running containers that use a volume are refused, and a failed copy leaves nothing behind.

## Scan an image for vulnerabilities

Install [Grype](https://github.com/anchore/grype/releases) on the Linux machine that runs Bolt, then scan a local image.

```bash
bolt scan alpine:demo
bolt scan --only-fixed --fail-on high alpine:demo
bolt scan --json alpine:demo > report.json
```

`--only-fixed` hides findings that have no fixed version yet. `--fail-on` takes `negligible`, `low`, `medium`, `high` or `critical` and makes the command exit with status 2 if it finds that severity or a worse one. `--json` prints Grype's JSON report. Grype's own configuration file and `GRYPE_*` variables still apply.

Bolt keeps a short record of each completed scan. List them, newest first, without scanning again:

```bash
bolt scan --history alpine:demo
```

A record has the time, the image ID, the number of findings per severity, how many of them have a fix, and the versions of Grype and its database. It does not name the findings. Add `--json` for the complete records. Bolt keeps the last 50 of each image name, also after the image is removed, in `scans` in its store.

The scan runs on your machine and the image is not uploaded. Grype downloads its vulnerability database on first use and updates it later. To scan offline, run `grype db update` beforehand and set `GRYPE_DB_AUTO_UPDATE=false`.

Bolt copies the image into a temporary directory in its store for the scan, so it needs free space for one uncompressed copy. The copy is deleted afterwards. If the scan is killed, delete the `.scan-*` directory it left in the store. Grype runs as your account without extra rights. The report shows no entrypoint or image history because Bolt passes only the files.

## Offline integration test

With a trusted Alpine x86-64 minirootfs at `alpine.tgz`, run from the project root on x86-64 Linux.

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
