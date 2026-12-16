# Build a local image from a Dockerfile

`bolt build` builds a Dockerfile with Bolt's own engine. It needs no daemon, no BuildKit and no Docker. Each step runs in the same rootless container as `bolt run`, its files become one image layer, and unchanged steps come from the cache of the next build. Running the tag afterwards works offline.

## Before building

Use a regular Linux account with [delegated user and group IDs](registry.md#run-as-a-non-root-user). Base images that are not in the local store are [pulled](registry.md), and `RUN` steps reach the network through [slirp4netns](networking.md).

**Only build projects that you would also run.** A `RUN` step is as isolated as a Bolt container. It cannot see your files, processes or local services, but it has outbound network access. Exclude private files with `.dockerignore`. Build arguments appear in the image history, so keep secrets out of them.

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
| `-t TAG`, `--tag TAG` | Required. Choose one local tag, for example `app:dev`. Registry paths with slashes are unsupported. |
| `-f FILE`, `--file FILE` | Defaults to `Dockerfile` in the context. Explicit paths are relative to the caller's working directory. Supply a regular file. Bolt also forwards a sibling `FILE.dockerignore` when present. |
| `--build-arg NAME=VALUE` | Repeat for each argument. Use a shell-style variable name and supply the value explicitly. |
| `--target STAGE` | Build a selected stage of a multi-stage Dockerfile. |
| `--pull` | Check the registry for updated base images. A digest pin still selects that exact image. |
| `--no-cache` | Run every step again. |
| `--builder NAME` | `auto` is the default. `native` never hands the build to BuildKit. `buildkit` always does. |
| `CONTEXT` | One local directory. Keep the store and the context separate. Neither can contain the other. |

Use `bolt build --pull --no-cache -t app:dev .` to [refresh base images and rebuild the stages](https://docs.docker.com/build/building/best-practices/#rebuild-your-images-often). Each switch defaults to off and accepts an explicit value such as `--pull=false`. The last setting for each switch wins.

## Instructions

The engine supports every Dockerfile instruction, multiple stages, heredocs, `.dockerignore`, `COPY --from`, `--chown`, `--chmod` and `--link`, and the predefined platform arguments. Only the stages that the target needs are built, and stages that do not depend on each other run at the same time.

A step is taken from the cache when its instruction, the layers before it, the build arguments that it can see and the content, mode and names of the copied files are all the same. File times do not matter, as in Docker.

These features are not built in yet. With `--builder auto`, Bolt prints one line with the reason and uses BuildKit instead:

* `RUN --mount`, `--network` and `--security`
* heredoc scripts that start with `#!`
* `ADD` from a URL or Git repository, and archives other than tar and tar.gz
* `COPY --parents`, `--exclude` and `ADD --checksum`, `--keep-git-dir`, `--unpack`
* other platforms than the current machine, and custom `# syntax` frontends

BuildKit needs a running daemon and `buildctl` from its [releases](https://github.com/moby/buildkit/releases). Set `BUILDKIT_HOST` if the daemon uses a different socket from the default. It then controls build-time network access, registry credentials and its own cache.

## Compared with Docker

Twelve Dockerfiles were built with Docker 29 and with Bolt on Linux ARM64: projects in Node.js, Go, Python, Rust, Java and PHP, and six that cover edge cases of `COPY`, `ADD`, `ARG`, `USER`, `WORKDIR`, heredocs and deletions. The final images had the same file names, content, owners, modes and links, the same startup settings and the same history text. File times of commands differ between any two builds, and so do image IDs.

There is no command to push, to build for several platforms or to clear the build cache yet.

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
