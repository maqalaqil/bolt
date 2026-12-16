# Build a local image from a Dockerfile

`bolt build` builds a Dockerfile with Bolt's own engine. It needs no daemon, no BuildKit and no Docker. Each step runs in the same rootless container as `bolt run`, its files become one image layer, and unchanged steps come from the cache of the next build. Running the tag afterwards works offline.

## Before building

Use a regular Linux account with [delegated user and group IDs](registry.md#run-as-a-non-root-user). Base images that are not in the local store are [pulled](registry.md), and `RUN` steps reach the network through [slirp4netns](networking.md).

**Only build projects that you would also run.** A `RUN` step is as isolated as a Bolt container. It cannot see your files, processes or local services, but it has outbound network access. Exclude private files with `.dockerignore`. Build arguments appear in the image history, so pass passwords and tokens as [secrets](#secrets-and-ssh-keys) instead.

## Build and run

Create a new project directory outside `BOLT_HOME`. The following example pulls its base image once.

```sh
(
set -eu
project=$(mktemp -d)
trap 'rm -rf -- "$project"' EXIT
cat > "$project/Dockerfile" <<'DOCKERFILE'
FROM alpine:3.22.8@sha256:49340b346798875b5592e5d420241f2f9cfba5f47e62ebb1446a1b34734e898f AS app
ARG GREETING
WORKDIR /app
RUN printf '%s\n' "$GREETING" > message
ENTRYPOINT ["/bin/cat"]
CMD ["message"]
DOCKERFILE

bolt build -t greeting:local --target app --build-arg 'GREETING=hello from Bolt' "$project"
bolt image inspect greeting:local
bolt run --read-only greeting:local
bolt run --read-only greeting:local /etc/alpine-release
bolt run --read-only --entrypoint /bin/pwd greeting:local
)
```

The three runs print `hello from Bolt`, the Alpine release and `/app`, respectively. Use a fresh tag to keep an existing image. If a step fails, the previous tag remains unchanged.

## Options and limits

| Option | Behavior |
| --- | --- |
| `-t TAG`, `--tag TAG` | Required. Repeat it to give the image several names, for example `app:dev`. |
| `-f FILE`, `--file FILE` | Defaults to `Dockerfile` in the context. Explicit paths are relative to the caller's working directory, and `-` reads standard input. A sibling `FILE.dockerignore` replaces the context's `.dockerignore`. |
| `--build-arg NAME[=VALUE]` | Repeat for each argument. Without a value, it comes from the environment variable of that name, if there is one. |
| `--target STAGE` | Build a selected stage of a multi-stage Dockerfile. |
| `--platform linux/ARCH` | Build for [another platform](#other-platforms). One per build. |
| `--label NAME=VALUE` | Add a label to the image. |
| `--secret`, `--ssh` | Lend [secrets and SSH keys](#secrets-and-ssh-keys) to the steps that ask for them. |
| `--network default`, `none` | With `none`, no step has network access. |
| `--cache-from`, `--cache-to` | Read or write the cache in [a directory](#move-the-cache-between-machines). |
| `--pull` | Check the registry for updated base images. A digest pin still selects that exact image. |
| `--no-cache` | Run every step again. |
| `-q`, `--quiet` | Print only the image ID. A failed build still shows its output. |
| `--iidfile FILE` | Write the image ID to a file. |
| `--builder NAME` | `auto` is the default. `native` never hands the build to BuildKit. `buildkit` always does. |
| `CONTEXT` | One local directory. Keep the store and the context separate. Neither can contain the other. |

Use `bolt build --pull --no-cache -t app:dev .` to [refresh base images and rebuild the stages](https://docs.docker.com/build/building/best-practices/#rebuild-your-images-often). Each switch defaults to off and accepts an explicit value such as `--pull=false`. The last setting for each switch wins.

## Instructions

The engine supports every Dockerfile instruction, multiple stages, heredocs, `.dockerignore`, `COPY --from`, `--chown`, `--chmod` and `--link`, and the predefined platform arguments. Only the stages that the target needs are built, and stages that do not depend on each other run at the same time.

A step is taken from the cache when its instruction, the layers before it, the build arguments that it can see and the content, mode and names of the copied files are all the same. File times do not matter, as in Docker.

### Mounts for one step

`RUN --mount` gives a step files that do not become part of the image:

| Type | What the step sees |
| --- | --- |
| `cache` | A directory that stays for later builds, such as a package manager's downloads. `sharing` can be `shared`, `private` or `locked`. |
| `bind` | Files of the context, another stage or an image. Writes are possible with `rw` and are thrown away. |
| `tmpfs` | An empty directory in memory. |
| `secret`, `ssh` | See below. |

```dockerfile
RUN --mount=type=cache,target=/root/.npm npm ci
```

### Secrets and SSH keys

```sh
bolt build -t app:dev --secret id=token,src=token.txt --ssh default .
```

```dockerfile
RUN --mount=type=secret,id=token TOKEN=$(cat /run/secrets/token) ./fetch
RUN --mount=type=ssh git clone git@example.com:team/library.git
```

A secret comes from a file with `src=FILE` or from a variable with `env=NAME`. It exists in memory, only while its step runs, and never reaches the image, the cache or the history. A step whose only change is the value of a secret is taken from the cache, as in Docker. An SSH agent stays outside too. Steps can list its keys and sign with them, but not add or remove any.

### Other platforms

`--platform linux/amd64` on an ARM64 machine selects base images for that platform. `RUN` steps then need an emulator that the host has registered in `binfmt_misc`, and Bolt says so if there is none. Stages that start with `FROM --platform=$BUILDPLATFORM` run at full speed.

### Move the cache between machines

```sh
bolt build -t app:dev --cache-from type=local,src=cache --cache-to type=local,dest=cache .
```

The directory holds the layers of the final image. Add `mode=max` to keep those of every stage. Another machine, such as the next CI job, can then skip the same steps. A missing or damaged cache makes a build slower, but never makes it fail.

### Free the space of the cache

```sh
bolt builder du
bolt builder prune --filter until=168h
bolt builder prune --all
```

`du` lists the layers that build steps left, the directories of [cache mounts](#mounts-for-one-step) and the contexts that clients sent. `SHARED` layers also belong to an image, so removing them from the cache frees nothing. `prune` keeps those unless you add `--all`. `--filter until=AGE` removes only what no build has used for that time, and `--max-used-space 5GB` removes the oldest entries until the rest fits. The next build runs the affected steps again.

Once a day, after a build, Bolt does the same on its own when the cache takes more than a tenth of the disk, but at least 2 GiB. Removing an image never removes cached layers. A prune stops with an error while a build, pull or load is running.

### What BuildKit is still used for

These features are not built in. With `--builder auto`, Bolt prints one line with the reason and uses BuildKit instead:

* `ADD` from a URL or Git repository, and archives other than tar and tar.gz
* `COPY --parents`, `--exclude` and `ADD --checksum`, `--keep-git-dir`, `--unpack`
* `RUN --device`, and custom `# syntax` frontends
* caches in a registry or another service

BuildKit needs a running daemon and `buildctl` from its [releases](https://github.com/moby/buildkit/releases). Set `BUILDKIT_HOST` if the daemon uses a different socket from the default. It then controls build-time network access, registry credentials and its own cache.

## Compared with Docker

Twelve Dockerfiles were built with Docker 29 and with Bolt on Linux ARM64: projects in Node.js, Go, Python, Rust, Java and PHP, and six that cover edge cases of `COPY`, `ADD`, `ARG`, `USER`, `WORKDIR`, heredocs and deletions. The final images had the same file names, content, owners, modes and links, the same startup settings and the same history text. The comparison leaves out what commands write differently on every build: package manager caches and databases, logs, account files in `/etc` and root's home directory. File times of commands and image IDs differ too.

There is no command to build for several platforms at once or to clear the build cache yet, and a context cannot come from standard input.

The same [image limitations](registry.md#work-offline) apply to builds and pulls. Bolt keeps the Dockerfile's runtime defaults alongside the filesystem. Use `bolt image inspect TAG` to check them before launch.

* With no command, `bolt run TAG` runs the image's `ENTRYPOINT` and `CMD` together. Arguments after the tag replace `CMD` and keep the entrypoint.
* `--entrypoint PROGRAM` selects another executable and clears the default arguments. Use `--entrypoint ''` with a command after the tag to clear the entrypoint entirely.
* `-e NAME=VALUE` overrides a single image `ENV` value. `-w /path` overrides `WORKDIR`. The directory must exist in the container.
* `USER` accepts a name or number. Bolt looks names up in the image's account files at launch. Set up [host ID mappings](registry.md#run-as-a-non-root-user) for images that use more than root.

See the [three-service example](../examples/stack/) for a single Dockerfile with different Compose commands.

## Verify the integration offline

From a source checkout, point `BOLT_TEST_ROOTFS` at a trusted native Alpine minirootfs tar or tar.gz. The engine needs nothing else:

```sh
BOLT_TEST_USERMAP=1 BOLT_TEST_ROOTFS=/path/to/alpine.tar.gz \
  cargo test --locked --test native_build -- --ignored
```

For the BuildKit fallback, with `buildctl` on the path and a working daemon, run the following test. It builds a multi-stage Dockerfile from scratch with `ADD`, `COPY`, an ignore rule, a build argument and a `RUN` step. It runs the image through Bolt with its Dockerfile defaults and then with explicit overrides. This test needs neither Docker Engine nor a base image pull.

```sh
BOLT_TEST_BUILDKIT=1 BOLT_TEST_ROOTFS=/path/to/alpine.tar.gz \
  cargo test --locked --test build -- --ignored --nocapture
```

The ordinary `cargo test --locked --test build` suite exercises argument handling, helper failures, cleanup and publication using local test doubles.

## MCP Code Mode

Prepare images before running [MCP jobs](mcp.md). The companion does not accept arbitrary host build contexts or Dockerfile paths.
