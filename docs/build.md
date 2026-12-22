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
| `-t TAG`, `--tag TAG` | Required, unless `--output` stores the files elsewhere. Repeat it to give the image several names, for example `app:dev`. |
| `-f FILE`, `--file FILE` | Defaults to `Dockerfile` in the context. Explicit paths are relative to the caller's working directory, and `-` reads standard input. A sibling `FILE.dockerignore` replaces the context's `.dockerignore`. |
| `--build-arg NAME[=VALUE]` | Repeat for each argument. Without a value, it comes from the environment variable of that name, if there is one. |
| `--target STAGE` | Build a selected stage of a multi-stage Dockerfile. |
| `--platform linux/ARCH` | Build for [another platform](#other-platforms). One per build. |
| `--label NAME=VALUE` | Add a label to the image. |
| `--build-context NAME=SOURCE` | Use a directory, `docker-image://IMAGE`, an archive's address or a Git repository wherever the Dockerfile says `NAME`, as a stage, a base image or in `--from`. It can be repeated. Other sources need BuildKit. |
| `--add-host NAME:ADDRESS` | Add a name to `/etc/hosts` of every `RUN` step. The image does not keep it. `host-gateway` is refused, because build steps cannot reach this machine. |
| `--secret`, `--ssh` | Lend [secrets and SSH keys](#secrets-and-ssh-keys) to the steps that ask for them. |
| `--network default`, `none` | With `none`, no step has network access. |
| `--cache-from`, `--cache-to` | Read or write the cache in [a directory](#move-the-cache-between-machines). |
| `--pull` | Check the registry for updated base images. A digest pin still selects that exact image. |
| `--no-cache` | Run every step again. |
| `--no-cache-filter STAGE[,STAGE...]` | [Rebuild selected stages](#rebuild-selected-stages-with-bolt) from source after dev.32. |
| `-o DEST`, `--output DEST` | [Store the files](#get-files-instead-of-an-image) of the last stage in a directory or a tar archive. No image is created. |
| `-q`, `--quiet` | Print only the image ID. A failed build still shows its output. |
| `--iidfile FILE` | Write the image ID to a file. |
| `--builder NAME` | `auto` is the default. `native` never hands the build to BuildKit. `buildkit` always does. Without this option, `bolt build` uses the [saved choice](#choose-the-builder). |
| `CONTEXT` | One local directory. Keep the store and the context separate. Neither can contain the other. |

Use `bolt build --pull --no-cache -t app:dev .` to [refresh base images and rebuild the stages](https://docs.docker.com/build/building/best-practices/#rebuild-your-images-often). Each switch defaults to off and accepts an explicit value such as `--pull=false`. The last setting for each switch wins.

## Instructions

The engine supports every Dockerfile instruction, multiple stages, heredocs, `.dockerignore`, `COPY --from`, `--chown`, `--chmod` with numbers or changes such as `u=rwX,go=rX`, `--link`, `--parents` and `--exclude`, and the predefined platform arguments. Only the stages that the target needs are built, and stages that do not depend on each other run at the same time.

A step is taken from the cache when its instruction, the layers before it, the build arguments that it can see and the content, mode and names of the copied files are all the same. File times do not matter, as in Docker.

### List Dockerfile targets with Buildx

With Bolt dev.32, connect [Docker to Bolt](docker-cli.md#buildx) and run the following in a local project with a Dockerfile.

```sh
docker buildx build --call=targets .
```

Buildx lists stages in Dockerfile order and marks the last as the default. To describe a stage named `package`, put a comment such as `# package Assemble the application` directly above its `FROM … AS package`. Use the stage name with `--target` on a subsequent build.

Bolt reads the local Dockerfile through the client session. It does not request secrets, pull base images, execute steps or create an image. The result omits the Dockerfile source and line locations. Remote contexts, custom frontends and `--check` are unsupported here. Listing targets cannot establish whether a build will succeed.

### Inspect build inputs with Buildx

With Bolt built from source after dev.32, use `--call=outline` to check the arguments and mounts needed by a target before building it.

```sh
docker buildx build --call=outline --target package .
docker buildx build --call=outline,format=json --target package .
```

Omit `--target` to inspect the last stage. The outline includes the selected stage and its dependencies, including stages used through `COPY --from` and `RUN --mount=from`. It lists declared build arguments and their values, referenced global arguments, secret and SSH mount IDs and whether each mount is required. Put a comment such as `# FORMAT Archive format` immediately above `ARG FORMAT=tgz` to document it. A bare `ARG` never takes its displayed default from a same-named `ENV`. Treat the output as sensitive if you supplied `--build-arg` values. Use [secret mounts](#secrets-and-ssh-keys) for credentials.

Bolt reads one local Dockerfile without requesting secrets, contacting an SSH agent, pulling images or executing instructions. It cannot see settings or `ONBUILD` triggers from external images. Remote or additional contexts, custom frontends, source bytes and line locations are unsupported. An outline does not check whether the image will build.

### Preview a Compose build

With Bolt built from source after dev.32, use `--print` to see the effective Bake JSON before running a build. In a project with a buildable `web` service, try

```sh
bolt compose build --print --pull --build-arg VERSION=1.4.2 web
```

Read `group.default.targets` for the selected builds and `target.web` for the context, Dockerfile, tags and [build overrides](compose.md#override-build-settings). Omit `web` to include all active buildable services. A `service:base` build context adds the `base` target and becomes `target:base` in the plan. Runtime dependencies alone do not add builds. A selection with only prebuilt images succeeds with empty stdout.

The preview works offline. Bolt loads the project and checks the selected build graph without starting a builder, fetching contexts, reading Dockerfiles from disk, opening secret files or contacting an SSH agent. It cannot verify that a later build will succeed. The version label identifies Bolt. Dots in service names become underscores in target names. A name collision, invalid build graph or unsupported build setting stops the preview before any JSON is written.

**Treat the plan as sensitive.** It includes resolved argument values, paths, inline Dockerfiles, secret references and SSH settings. Use file or environment [secret mounts](#secrets-and-ssh-keys) for credentials. Bolt refuses to preview secrets supplied as inline `content` or secret references containing commas, double quotes or line breaks.

### Rebuild selected stages with Bolt

With Bolt built from source after dev.32, you can rerun a stage that uses a changed secret while keeping cached dependencies. For a Dockerfile with `FROM … AS deps` and `FROM deps AS package`, run

```sh
bolt build --no-cache-filter package -t app:dev .
```

For `bolt compose build`, put the stage names under `build` in `compose.yaml`.

```yaml
services:
  app:
    build:
      context: .
      no_cache_filter: [package]
```

Repeat the flag or pass a comma-separated list to refresh several stages. Bolt ignores case and duplicate names, skips unknown aliases and rejects empty or malformed names. Use either the stage filter or the whole-build switch (`--no-cache` or `build.no_cache: true`). Bolt forwards the same stage names when it uses BuildKit.

### Rebuild selected stages with Buildx

In dev.32, [Docker clients connected to Bolt](docker-cli.md#buildx) can use [`--no-cache-filter`](https://docs.docker.com/reference/cli/docker/buildx/build/#no-cache-filter). For a Dockerfile with `FROM … AS deps` and `FROM deps AS package`, refresh the packaging steps while reusing unchanged dependencies.

```sh
docker buildx build --no-cache-filter package -t app:dev .
```

To refresh both stages, use `--no-cache-filter deps,package`. Bolt matches aliases case-insensitively. A name that matches no stage has no effect. The filter does not select a target or run unreachable stages. Other stages follow normal cache rules and may rebuild when their inputs change. Cache mounts keep their contents. Use `--no-cache` alone to rerun all required stages. The classic Docker endpoint supports only the whole-build switch.

### Files from an address

```dockerfile
ADD --checksum=sha256:DIGEST https://example.com/tool /usr/local/bin/tool
```

`ADD` downloads `http://` and `https://` sources. Bolt keeps the last version and asks the server once per build whether it changed. With `--checksum` a file that is already there needs no request at all, and any other content is an error. `--unpack` extracts a downloaded archive, and `--unpack=false` copies a local one as it is. Archives can be tar files, plain or compressed with gzip or zstd. For bzip2 and xz the host needs the program of that name.

An address that ends in `.git`, or starts with `git://`, `ssh://` or `git@`, is a Git repository: `ADD https://example.com/team/app.git#v1.2:docs /docs` copies the directory `docs` of the tag `v1.2`, with submodules. `--checksum` takes a commit here, and `--keep-git-dir` copies `.git` too. The host needs `git`. It runs without your Git settings and credentials.

A private repository opens with your SSH agent: `bolt build --ssh default .` for `ADD git@example.com:team/app.git /src`. If the repository is the build context itself, Bolt uses the agent in `SSH_AUTH_SOCK` without being asked, as Docker does. A server that is in your `~/.ssh/known_hosts` must have the key from there. Bolt remembers the key of any other server in `BOLT_HOME/build/known_hosts` at the first connection, and refuses the server if its key changes later.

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

### Get files instead of an image

With `-o`, a build ends with files for you, for example a compiled program:

```dockerfile
FROM golang:1.24 AS make
COPY . /src
RUN cd /src && go build -o /app .

FROM scratch
COPY --from=make /app /
```

```sh
bolt build -o out .
```

`out/app` belongs to you, whoever owned it in the build. Files that are there already are replaced, and others stay. `-o type=tar,dest=FILE` writes a tar archive with the original owners, and `-o -` writes it to standard output. A failed build does not touch an existing archive. Device files are left out of a directory, because only root can create them. Other types, such as `oci`, are refused.

### Other platforms

`--platform linux/amd64` on an ARM64 machine selects base images for that platform. `RUN` steps then need an emulator that the host has registered in `binfmt_misc`, and Bolt says so if there is none. Stages that start with `FROM --platform=$BUILDPLATFORM` run at full speed.

### Move the cache between machines

```sh
bolt build -t app:dev --cache-from type=local,src=cache --cache-to type=local,dest=cache .
```

The directory holds the layers of the final image. Add `mode=max` to keep those of every stage. Another machine, such as the next CI job, can then skip the same steps. A missing or damaged cache makes a build slower, but never makes it fail.

### What BuildKit is still used for

These features are not built in. With `--builder auto`, Bolt prints one line with the reason and uses BuildKit instead:

* `RUN --device`, and custom `# syntax` frontends
* caches in a registry or another service

```sh
bolt builder install
bolt builder status
bolt builder stop
```

Bolt manages this BuildKit. The first build that needs it downloads a pinned [release](https://github.com/moby/buildkit/releases) of about 95 MB and checks its digest. `bolt builder install` does that in advance, or takes a downloaded archive: `bolt builder install buildkit-v0.35.2.linux-arm64.tar.gz`. BuildKit runs without root, in Bolt's [user mapping](registry.md#run-as-a-non-root-user) and a private network with outbound access. It stops when no build has used it for five minutes. Until then it takes about 70 MB of memory. Its programs and its cache are in `BOLT_HOME/builder`. After `bolt builder stop` you can delete that directory.

If `buildctl` is in `PATH` or `BUILDKIT_HOST` is set, Bolt uses your own daemon instead.

### Choose the builder

```sh
bolt builder use native
bolt builder status
```

`bolt builder use auto|native|buildkit` saves the builder that `bolt build` and native Compose builds use without `--builder`. The choice is kept in `BOLT_HOME/build/builder`. `bolt builder status` shows it, and `--builder` on one build overrides it. Docker clients always build with Bolt's own engine through the socket. To use BuildKit from them, connect Buildx to it as shown below.

For features that Bolt's endpoint for Docker clients refuses, start the builder and connect Buildx to it:

```sh
docker buildx create --name bolt --driver remote "$(bolt builder start)"
docker buildx build --builder bolt --load -t app:dev .
```

The builder has to run when Buildx connects, so repeat `bolt builder start` after a pause.

## Build without a local directory

`bolt build -` reads a context from standard input, and an address takes the place of the directory too:

```sh
git archive HEAD | bolt build -t app:dev -
bolt build -t app:dev https://example.com/app.tar.gz
bolt build -t app:dev https://example.com/team/app.git#v1.2:server
printf 'FROM alpine\nRUN apk add curl\n' | bolt build -t curl:dev -
```

An archive can be plain or compressed with gzip, bzip2, xz or zstd. Anything else is read as a Dockerfile without any other files. `-f` names a Dockerfile inside the archive or repository, and `-f -` reads it from standard input while the rest comes from the address. After a repository's address, `#v1.2:server` selects a branch, tag or commit and a directory.

Bolt runs the host's `git` without your settings and credentials, so clone a private repository first. `docker build` accepts the same through [Bolt's endpoint](docker-cli.md#build-an-image-through-the-docker-api), and the API's `remote` parameter takes an address. The received files are deleted after the build. Unchanged steps still come from the cache, because it compares content.

## Compared with Docker

Twelve Dockerfiles were built with Docker 29 and with Bolt on Linux ARM64: projects in Node.js, Go, Python, Rust, Java and PHP, and six that cover edge cases of `COPY`, `ADD`, `ARG`, `USER`, `WORKDIR`, heredocs and deletions. The final images had the same file names, content, owners, modes and links, the same startup settings and the same history text. The comparison leaves out what commands write differently on every build: package manager caches and databases, logs, account files in `/etc` and root's home directory. File times of commands and image IDs differ too.

There is no command to build for several platforms at once or to clear the build cache yet.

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
