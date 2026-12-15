# Build a local image from a Dockerfile

`bolt build` asks an existing [BuildKit](https://github.com/moby/buildkit#building-a-dockerfile-with-buildctl) daemon to build one Linux image for the current CPU architecture. Bolt imports the result under a local tag. Running that tag afterwards uses only Bolt.

## Before building

Install `buildctl` from the [BuildKit releases](https://github.com/moby/buildkit/releases) and [crane](registry.md) on the Linux machine running Bolt. Use a trusted BuildKit daemon. Set `BUILDKIT_HOST` if the daemon uses a different socket from the default. Verify both tools with the same unprivileged account that runs Bolt.

```sh
buildctl debug workers
crane version
```

The builder must support the native platform, either `linux/amd64` or `linux/arm64`. Bolt does not install or start the daemon. A Docker Engine socket alone does not provide a standalone BuildKit endpoint.

**Only build trusted projects.** BuildKit controls build-time execution, network access, registry credentials and caching. Bolt's runtime restrictions apply to the later job. Review the Dockerfile and its frontend, pin base images by digest for reproducible builds, and exclude private files with `.dockerignore`. Build arguments can appear in process listings, logs and cache metadata. Keep secrets out of them.

## Build and run

Create a new project directory outside `BOLT_HOME`. The following example needs registry access from the builder.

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

The three runs print `hello from Bolt`, the Alpine release and `/app`, respectively. Use a fresh tag to keep an existing image. If BuildKit exits unsuccessfully or archive validation fails, the previous tag remains unchanged.

## Options and limits

| Option | Behavior |
| --- | --- |
| `-t TAG`, `--tag TAG` | Required. Choose one local tag, for example `app:dev`. Registry paths with slashes are unsupported. |
| `-f FILE`, `--file FILE` | Defaults to `Dockerfile` in the context. Explicit paths are relative to the caller's working directory. Supply a regular file. Bolt also forwards a sibling `FILE.dockerignore` when present. |
| `--build-arg NAME=VALUE` | Repeat for each argument. Use a shell-style variable name and supply the value explicitly. |
| `--target STAGE` | Build a selected stage of a multi-stage Dockerfile. |
| `--pull` | Ask BuildKit to check the registry for updated base images. A digest pin still selects that exact image. |
| `--no-cache` | Ask BuildKit to skip its build cache for this invocation. |
| `CONTEXT` | One local directory. Keep the store and the context separate. Neither can contain the other. |

Use `bolt build --pull --no-cache -t app:dev .` to [refresh base images and rebuild the stages](https://docs.docker.com/build/building/best-practices/#rebuild-your-images-often). Each switch defaults to off and accepts an explicit value such as `--pull=false`. The last setting for each switch wins. Without `--pull`, BuildKit uses its default image resolution policy and may still contact a registry.

Bolt stages a single Docker archive in its private store, uses crane to validate and flatten it, and checks the target platform before publishing the local image. Allow disk space for the archive, uncompressed tar and extracted files. BuildKit manages its own cache separately. This command has no push or multi-platform export mode.

The same [image limitations](registry.md#work-offline) apply to builds and pulls. The image needs real `/dev`, `/proc`, `/tmp` directories and a `/bin` directory or symlink. Bolt keeps the Dockerfile's runtime defaults alongside the filesystem. Use `bolt image inspect TAG` to check them before launch.

* With no command, `bolt run TAG` runs the image's `ENTRYPOINT` and `CMD` together. Arguments after the tag replace `CMD` and keep the entrypoint.
* `--entrypoint PROGRAM` selects another executable and clears the default arguments. Use `--entrypoint ''` with a command after the tag to clear the entrypoint entirely.
* `-e NAME=VALUE` overrides a single image `ENV` value. `-w /path` overrides `WORKDIR`. The directory must exist in the container.
* For a non-root image, use a numeric Dockerfile setting such as `USER 1001:1002`. Verify [host ID mappings and file ownership](registry.md#run-as-a-non-root-user) before deployment. Named accounts and a nonzero UID without a GID remain unsupported.

See the [three-service example](../examples/stack/) for a single Dockerfile with different Compose commands.

## Verify the integration offline

From a source checkout, point `BOLT_TEST_ROOTFS` at a trusted native Alpine minirootfs tar or tar.gz. With both tools on the path and a working daemon, run the following test. It builds a multi-stage Dockerfile from scratch with `ADD`, `COPY`, an ignore rule, a build argument and a `RUN` step. It runs the image through Bolt with its Dockerfile defaults and then with explicit overrides. This test needs neither Docker Engine nor a base image pull.

```sh
BOLT_TEST_BUILDKIT=1 BOLT_TEST_ROOTFS=/path/to/alpine.tar.gz \
  cargo test --locked --test build -- --ignored --nocapture
```

The ordinary `cargo test --locked --test build` suite exercises argument handling, helper failures, cleanup and publication using local test doubles.

## MCP Code Mode

Prepare images before running [MCP jobs](mcp.md). The companion does not accept arbitrary host build contexts or Dockerfile paths.
