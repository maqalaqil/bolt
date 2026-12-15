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
| `unsupported_user` | Keep the service on a runtime that can honor its user and group. Bolt currently maps only container UID and GID zero. Changing the command cannot bypass this check. |
| `command_required` | Supply an executable in the service configuration or on the command line. Raw imports have no saved command, even when `bolt run` can fall back to `/bin/sh`. |
| `pending_pull` | Use `bolt image inspect TAG` to download the image, then check again. |
| `missing_tag` | Check the local tag spelling or pull the image. |
| `invalid_reference` | Check store permissions and restore or reimport the image if its record or filesystem is damaged. |

The check covers saved user and command settings. It does not verify the executable, working directory, kernel features or application health. Test the workload before switching traffic.

## Image settings and identity

`bolt image inspect TAG` prints one JSON object. Inspecting a deferred tag first downloads the image. The saved `Config` contains `Entrypoint`, `Cmd`, `Env`, `WorkingDir` and `User`. Inspect output can reveal sensitive environment values. Keep credentials out of the image.

| Command | Result |
| --- | --- |
| `bolt run app` | Run the image entrypoint followed by its default arguments. Without an entrypoint, the first argument is the executable. |
| `bolt run app --help` | Replace the image command with `--help`. This example requires an entrypoint. |
| `bolt run --entrypoint /bin/sh app -ec 'pwd'` | Replace the entrypoint and its arguments. The image must contain a shell. |
| `bolt run --entrypoint '' -w / -e MODE=test app /bin/pwd` | Clear the entrypoint, set the directory and one variable, then run the named executable. |

Bolt passes argument arrays directly to the process. An image with neither a command nor an entrypoint needs an explicit executable. A working directory must be absolute and exist inside the job. The last value for a variable wins. Image variables override Bolt’s base environment and job values override image variables.

Bolt maps only container UID and GID zero to the unprivileged caller. The user and group must be empty or identify root (`root` or `0`). A non-root image can be inspected or cloned, but attempts to run it fail even with an explicit command. The importer limits normalized settings to 128 KiB and each argument or environment array to 4,096 entries. Health checks, automatic volumes, exposed ports and stop signals from image metadata are unsupported.

For built and pulled images, `Id` is the SHA-256 of Bolt’s versioned record containing the flattened archive digest and normalized settings. Two images with the same files can share storage and launch differently. `BoltRootFSDigest` identifies the stored archive bytes. `RootFS.Layers` lists the one uncompressed flattened layer. Use the original registry manifest digest to pin a remote source.

A raw `bolt import` and tags from older Bolt versions have no retained defaults. Their ID remains the archive digest. To recover defaults, [back up the store](operations.md#upgrade-and-rollback) and pull or build the image again.

## Offline integration test

With a trusted Alpine x86-64 minirootfs at `alpine.tgz` and crane installed, run from the project root on x86-64 Linux.

```sh
python3 bench/mkimage.py alpine.tgz alpine.tar
BOLT_TEST_DOCKER_ARCHIVE="$PWD/alpine.tar" cargo test --locked --test registry -- --include-ignored
```
