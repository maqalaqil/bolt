# Docker commands on the Bolt socket

For setup and container lifecycle commands, start with [the Docker CLI walkthrough](api.md#use-the-docker-cli). The examples here use a private Bolt socket on Linux.

## Use bolt instead of the docker CLI

These `bolt` commands send the same requests as their Docker counterparts to the server at `$BOLT_HOME/run/bolt.sock`. You need no Docker CLI and no `-H` option. Start [the local API](api.md#run-a-job) first.

| Command | Notes |
| --- | --- |
| `bolt inspect [-f FORMAT] NAME...` | One JSON array, or one formatted line per container. |
| `bolt start NAME...`, `bolt restart [-t SECONDS] NAME...` | Keep the [writable layer](api.md#restart-a-container). |
| `bolt attach [--no-stdin] [--sig-proxy=false] [--detach-keys KEYS] NAME` | Connects this terminal or pipe to a running container and exits with its status. Ctrl-P Ctrl-Q leaves a container with a terminal running. |
| `bolt kill [-s SIGNAL] NAME...` | Sends SIGKILL unless you name another signal. |
| `bolt wait NAME...` | Prints each exit code once the container has stopped. |
| `bolt rename NAME NEW_NAME`, `bolt rm [-f] [-v] NAME...` | `-f` also stops a running container. |
| `bolt container prune -f [--filter KEY=VALUE]...` | Accepts the [prune filters](api.md#remove-completed-containers). Without `-f` it does nothing and exits with status 125. |
| `bolt network create`, `ls`, `inspect`, `rm` | Subject to the [network limits](networking.md#share-an-internal-bridge-with-docker) of the API. |
| `bolt events [--since TIME] [--until TIME] [--filter KEY=VALUE]...` | Follows until you interrupt it. Times are Unix seconds. |
| `bolt info [-f FORMAT]` | Also available as `bolt system info`. |

The container commands also work after `bolt container`. With several names, each is handled in turn. A failure is printed to standard error, the others continue and the exit status is 1. Wrong usage or a server that is not running gives status 125.

`--format` accepts `json` or text with `{{.Field.Name}}` and `{{json .Field}}`, for example `bolt inspect -f '{{.State.Status}}' web`. Other template functions and unknown fields are errors.

These commands manage containers that were created through the API. Services started with `bolt run -d` have [their own commands](services.md#start-inspect-and-stop) and do not appear here.

## Inspect a Bolt server

Start [the local API](api.md#run-a-job), then point the Docker CLI at its private Unix socket. This keeps your current Docker context unchanged.

```bash
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker -H "unix://$socket" info
docker -H "unix://$socket" info --format '{{.ContainersRunning}} running, {{.ContainersStopped}} stopped, {{.Images}} images'
curl --fail --silent --show-error --unix-socket "$socket" http://localhost/v1.44/info
```

Both `GET /info` and `GET /v1.44/info` accept no query parameters or request body. The response describes this Bolt server.

- `Containers` counts records in this server’s job table. `ContainersStopped` includes created jobs awaiting their first start and exited jobs still retained. Bolt reports zero paused jobs. Standby workers and exec processes do not count as containers.
- `Images` counts distinct materialized image IDs using the same scan as `GET /images/json`. Multiple tags can share an ID. Discovery never starts a pull or walks a root filesystem. Invalid references, more than 256 tags or over 2 MiB of references return HTTP 500 to avoid presenting partial counts.
- `ServerVersion` is the Bolt version. `OSType`, `Architecture` and `KernelVersion` describe the Linux runtime. `NCPU` and `MemTotal` give the online CPU count and physical memory in bytes reported by Linux. In a VM these values describe the guest. Job limits can be lower. Unavailable measurements are omitted.

Bolt uses overlay filesystems for writable jobs and reports Swarm as inactive. The API omits the hostname, daemon ID, storage path, registry configuration and image settings. Docker clients may render empty or zero defaults for omitted fields. Use the raw response above to see exactly which fields Bolt supplied.

## Build an image through the Docker API

`docker build` works with Bolt's socket as it is:

```sh
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker -H "unix://$socket" build -t app:dev .
```

Builds run on [Bolt's own build engine](build.md) and share their cache with `bolt build`. No BuildKit container is started. There are two ways in, and both end in the same engine.

### Buildx

The Docker CLI builds through Buildx, which talks to a BuildKit endpoint. Bolt answers the part of that protocol that builds a Dockerfile, with build arguments, labels, `--target`, `--no-cache`, `--pull`, `--secret`, `--ssh`, `--add-host`, `--build-context` with a directory or an image, `--network none`, one `--platform`, `.dockerignore`, the client's registry logins and its progress display. The result goes to Bolt's local images, as with Docker's own builder.

Bolt keeps the files of a project for a week after its last build, in `BOLT_HOME/build/contexts`, so that the next build only transfers what has changed. A file counts as unchanged if its path, mode, size and modification time are the same. Files with a modification time in whole seconds, which is typical for unpacked archives, are always sent again.

Bolt refuses the rest by name instead of ignoring it: `--output` to anything but local images, `--push`, `--cache-to`, source policies such as a `Dockerfile.rego`, several platforms at once, and custom `# syntax` frontends. Images get no attestations. For those, create a separate builder with `docker buildx create`, or use BuildKit directly.

### The classic endpoint

SDKs and test tools that build images use `POST /build`, and so does the Docker CLI with `DOCKER_BUILDKIT=0`. The client sends the context as a plain or gzip-compressed tar archive. The endpoint accepts `t`, `dockerfile`, `buildargs`, `labels`, `target`, `platform`, `nocache`, `pull`, `q`, `networkmode` with `default` or `none`, and registry credentials in `X-Registry-Config`. It ignores `rm` and `forcerm`, because there are no intermediate containers, and says so when it does not use a `cachefrom` source. Any other option with a value is an error. A build stops when its client disconnects. There is no fallback to BuildKit here, so a Dockerfile that [needs it](build.md#what-buildkit-is-still-used-for) fails with the reason.

## Copy files and compare a container

`docker cp`, `docker diff` and `docker export` work on created, running and stopped containers of a [running Bolt API server](api.md#run-a-job). Replace `web` with a container name or ID.

```bash
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker -H "unix://$socket" cp ./site web:/srv
docker -H "unix://$socket" cp web:/var/log/app.log .
docker -H "unix://$socket" diff web
docker -H "unix://$socket" export -o web.tar web
```

- Copies see the container’s volumes and shared directories, and follow links only inside the container. `diff` and `export` leave the content of volumes out, as in Docker.
- A copy keeps the numeric owner from the archive. `docker cp -a` uses your own user and group IDs. If the container has no mapping for an owner, the copy fails with an error.
- Copying into a read-only root or a read-only mount fails.
- A container cannot start while files are being copied into it. The request returns 409.
- Files copied into a created or stopped container are not synced to disk, as with Docker. After a power cut right after the copy, those files can be missing or incomplete; the container and its other files are not affected.
- A container with a [writable layer limit](limits.md#limit-the-writable-layer) keeps its files in memory. Start it before you copy files into it.
- Sockets are left out of copies and exports. File capabilities are included. Other extended attributes are applied when you copy into a container, but left out when you copy out of it or export it.
- At most 32 of these requests run at the same time. Each one runs in its own process, so that a large copy does not delay other requests. A client that stops reading or sending for 30 seconds is disconnected.

## List and tag local images through the Docker CLI

With [Bolt serving a private socket](api.md#use-the-docker-cli), list downloaded and imported tags without pulling anything.

```sh
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker -H "unix://$socket" image ls --format '{{.Repository}}:{{.Tag}}  {{.ID}}'
docker -H "unix://$socket" image ls --filter 'reference=local:*' --quiet --no-trunc
```

`GET /images/json` groups matching tags in `RepoTags` by the [immutable local image ID](registry.md#image-settings-and-identity). The `Containers` count includes all records in this daemon that reference that ID, even if a tag has changed since the container was created. A deferred pull appears only after it has published the local tag. Use `bolt images` for exact local names when a tag does not follow Docker naming conventions.

- `reference` accepts a repository, a full name, or a pattern with `*` and `?`, which never match a slash. Character ranges in brackets are unsupported. Multiple patterns are alternatives. For example, `local` matches both `local:demo` and `local:test`. A matching image lists only the tags that passed the filter.
- `dangling=true` returns an empty array. Only tagged images are available. `all=1` lists the same images because Bolt has no intermediate build stages.
- Use the [same filter encoding as container lists](api.md#names-and-list-filters). Unknown filters, invalid patterns and requests for shared byte counts return HTTP 400.

The store does not record upstream creation dates or image sizes. These fields are absent in the response. Docker may show a default date or zero bytes in unformatted output. The example above displays only known fields.

To bound work on the API thread, the list request scans at most 256 tag files and allows up to 2 MiB of matching reference metadata. Exceeding either limit returns HTTP 500 without a partial list. Use `bolt images` for larger stores or inspect an individual tag.

### Tag a local image

With the same socket and the [imported Alpine image](api.md#use-the-docker-cli), choose a fresh name such as `worker`. Omitting the destination tag creates `worker:latest`.

```sh
docker -H "unix://$socket" image tag local:demo worker
docker -H "unix://$socket" image tag worker:latest worker:review
docker -H "unix://$socket" image inspect --format '{{.Id}}' worker:review
docker -H "unix://$socket" run --rm --pull never --network none worker /bin/echo tagged
```

Both new names pin the same image ID, files and startup settings. Replacing `local:demo` later leaves both aliases unchanged. Tagging stays offline and never overwrites an existing tag or a pending download.

When the Docker API receives a bare name such as `worker` for inspect, container creation, tagging or an `ancestor` filter, an exact local name takes precedence. An exact pending download also blocks fallback. Otherwise Bolt can use an already downloaded `worker:latest`. Specify `worker:latest` explicitly to select it when both names exist. [Native Bolt tagging](registry.md#tag-a-local-image) uses the exact names you supply.

`POST /images/{source}/tag?repo=worker&tag=review` returns HTTP 201 on success. The repository can include a registry and namespaces, for example `registry.example:5000/team/worker`. See [image names](registry.md#name-an-image) for the spellings that share one entry and the length limits.

Tagging, inspecting and creating a container also accept a local image ID or an unambiguous prefix of 12 to 64 hexadecimal digits, optionally prefixed with `sha256:`. An ID lookup scans all local tags under the same limits as the list request. Multiple tags for one ID count as one match. Inspecting by ID returns all matching local names in `RepoTags`. Inspecting by name returns the matched name, including an implicit `:latest` when applicable.

Invalid names or options return HTTP 400. A missing or pending source returns 404. An ambiguous ID or occupied destination returns 409. If another writer holds the destination lock, Bolt returns 503 so the client can retry.

## Container log timestamps

Use Docker’s `logs --timestamps` (or `-t`) against a [running Bolt API server](api.md#run-a-job). Replace `report-job` with a container name or ID.

```bash
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker -H "unix://$socket" logs --timestamps --since 30m --until 5m --tail 20 report-job
docker -H "unix://$socket" logs -t --follow --tail 0 report-job
```

The first command prints up to 20 retained lines from between 30 and 5 minutes ago. The second skips history and follows new output until the container exits. Add `--until` with a future date to stop following at a deadline even if the job is silent. A stopped container returns its snapshot immediately.

The [Docker CLI](https://docs.docker.com/reference/cli/docker/container/logs/) converts relative durations and calendar dates to Unix timestamps using the client clock. Use an explicit zone such as `Z` for UTC. The server compares both bounds with the time it read each block of output. The bounds are inclusive and work without `--timestamps`. A line written across a boundary can appear as a fragment.

Each line starts with a UTC timestamp in RFC 3339 format with nine fractional digits and one space.

```text
2026-06-01T12:34:56.123456789Z job started
```

Bolt records the time when the daemon reads the first bytes of a line. Multiple lines in one read can share a timestamp. Replay uses the recorded times. A line split across reads or across the switch from history to live output receives one prefix per stream. If the start of a line falls outside the requested or retained history, the first visible fragment receives a prefix. Bolt preserves line endings, binary bytes and unterminated final lines.

### HTTP API

```http
GET /v1.44/containers/report-job/logs?stdout=1&stderr=1&timestamps=1&since=1780272000.5&tail=20&follow=1
```

- Select at least one of `stdout` and `stderr`. With a TTY, select `stdout=1` to read both streams as raw terminal bytes.
- `timestamps`, `follow`, `stdout` and `stderr` accept `1` or `true` to enable and `0` or `false` to disable. All default to disabled. Without `timestamps`, the payload contains the original output.
- `since` and `until` accept nonnegative Unix seconds with up to nine fractional digits. Both are optional. A future `since` suppresses earlier output during follow. A past `until` limits the snapshot and ends the stream immediately.
- `tail` accepts `all` (the default) or a nonnegative integer. It counts lines after stream and time filtering, in daemon read order, before adding prefixes. It applies only to the initial snapshot.
- Invalid times, a `since` later than `until`, unknown options and repeated options produce HTTP 400. Bolt does not support `details`.

For a live response, decode HTTP chunks first. Without a TTY, decode [Docker’s multiplexed frames](api.md#inspect-jobs-and-retrieve-output) and reassemble each stream separately. A frame can contain several lines or just part of a line. The frame length includes the prefixes. Attach streams do not add timestamps.

### Retention and delivery

Bolt retains up to 256 KiB of raw output and 1,024 consecutive runs of a single stream per job in memory. Timestamps and time filters cover the most recent 1,024 daemon reads. The encoded history, including prefixes and frame headers, has a separate 264 KiB limit. A timestamped or time-filtered request can therefore return less history than a plain request. Bolt keeps the newest bytes that fit.

Check `X-Bolt-Logs-Truncated` on the response. It is true if raw history was lost or the timestamp limits omitted requested output. Inspect’s `BoltLogsTruncated` describes raw history only. Choosing a shorter tail by itself does not mark the response truncated.

The header describes the snapshot at subscription time. Each follower has a separate 264 KiB queue in addition to the batch in transit. If encoded output overflows that queue, Bolt closes the response without a final HTTP chunk. One read containing many short lines can overflow the queue once each line has a timestamp, even when the follower reads promptly. Treat an incomplete transfer as a gap in the live stream.

## MCP Code Mode

[MCP Code Mode](mcp.md#connect-the-linux-api-and-compose) can operate on this same socket. The companion talks to Bolt directly and does not invoke the Docker client.
