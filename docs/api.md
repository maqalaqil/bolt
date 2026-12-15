# Running concurrent jobs over the local API

Use a dedicated, unprivileged Linux account and trusted callers. Anyone who can connect can start jobs and stop or remove any container in the daemon. Keep the Unix socket in a private directory. The daemon has no TCP listener, user authentication or per-client ownership.

## Run a job

Import a trusted Alpine root filesystem as `local:demo` in the same store first. In one terminal, start the server in the foreground.

```bash
export BOLT_HOME="${BOLT_HOME:-$HOME/.local/share/bolt}"
mkdir -p -m 700 "$BOLT_HOME/run"
bolt serve --socket "$BOLT_HOME/run/bolt.sock" </dev/null
```

In a second terminal, use the same store and send a create, start, wait and remove sequence. The example needs Bash, curl and Python 3. It prints the exit status and cleans up the record on failure.

```bash
(
  set -eu
  socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
  request() { curl --unix-socket "$socket" --fail --silent --show-error "$@"; }
  url=http://localhost/v1.44/containers
  job='{"Image":"local:demo","Cmd":["/bin/sh","-ec","test -s /etc/alpine-release"],"HostConfig":{"NetworkMode":"none","ReadonlyRootfs":true}}'
  created=$(request -H 'Content-Type: application/json' -d "$job" "$url/create")
  id=$(python3 -c 'import json,sys; print(json.load(sys.stdin)["Id"])' <<<"$created")
  trap 'request -X DELETE "$url/$id?force=1" || true' EXIT
  request -X POST "$url/$id/start"
  request -X POST "$url/$id/wait"
  printf '\n'
  request -X DELETE "$url/$id"
  trap - EXIT
)
```

The daemon inherits its standard streams. Job output goes to those streams and can interleave across jobs. Use the CLI when a caller needs separate output for each job.

## Scheduling and cleanup

- Use a separate Unix connection per concurrent caller. Each connection supports HTTP/1.1 keep-alive and receives responses in request order. A pending wait delays subsequent requests on that connection. Other connections can start, wait on, stop or remove jobs while it waits.
- The single-threaded launcher accepts up to 128 active connections and stores up to 64 container records. Each request has a 16 KiB header limit, a 64 KiB body limit and a 15-second read deadline. Responses have a 15-second write deadline. Up to 96 connections can wait for running jobs or deferred images. Further pending waits receive HTTP 503 so other callers can still stop jobs. A job wait has no deadline. Disconnecting leaves a running job or shared pull active.
- The server reaps finished children even when no client calls wait. Linux process descriptors notify the event loop of exits. If the kernel denies a process descriptor, the server polls that child with nonblocking waitpid. Exit codes remain available until removal. A successful wait returns HTTP 200 even for a failed job, so check `StatusCode`.
- Stop and kill both request immediate SIGKILL. Delete returns 409 while a job runs unless the caller supplies `?force=1`. Existing waiters still receive the final status after forced removal. Future calls for a removed ID return 404.
- Only create accepts a request body. The supported query options are `?condition=not-running` on wait and `?force=1` on delete. Unsupported queries such as `?signal=HUP` on kill or `?t=30` on stop return HTTP 400 without changing the job.
- Create and image inspection wait for a deferred image in a separate process. The daemon runs up to four concurrent pulls and shares a single pull across requests for the same tag. A fifth distinct cold tag receives HTTP 503. Each pull has a five-minute deadline, including time spent waiting on a store lock. Failure or timeout returns HTTP 500. Callers can retry. Other connections can continue to inspect cached images and control jobs while a pull runs. Materialize images before a latency-sensitive batch. See [the concurrent benchmark](benchmarking.md) for a same-host comparison.
- SIGINT and SIGTERM shut down the server, terminate jobs and pull process groups, reap the direct children and remove the staging directories and socket it created. Records live only in memory. Abrupt termination can leave a socket path. Verify that no live daemon owns the socket before removing it.

## Create options

Bolt implements a subset of the [Docker Engine API v1.44](https://docs.docker.com/reference/api/engine/version/v1.44/). Send a JSON body with Content-Length. Supply a local `Image` tag, a nonempty `Cmd` array of strings and `HostConfig`. Optional top-level values are `Env` (an array of `NAME=VALUE` strings), `WorkingDir` (an absolute path) and `Hostname`.

| HostConfig field | Accepted value |
| --- | --- |
| NetworkMode | Required. Only `"none"` is supported. |
| ReadonlyRootfs | Boolean, false by default. |
| Memory | Positive integer bytes in whole MiB, for example 67108864 for 64 MiB. The byte count must fit in a signed 64-bit integer. |
| NanoCpus | Integer in increments of 10,000 from 10,000,000 to 100,000,000,000,000. For example 375,000,000 grants 0.375 CPU. |
| PidsLimit | Integer from 1 to 2,147,483,647 tasks. |

Omit unused limits. Before resolving an image, the server rejects unsupported fields and checks that each limit is a positive integer it can enforce without rounding. To enforce any CPU, memory or task limit, start the daemon with [a delegated cgroup v2 parent](limits.md) in `BOLT_CGROUP_PARENT`. A parent-side launch failure, including unavailable controllers, returns HTTP 500. Failures during child setup appear as exit status 125. The server never retries without the requested limits.
