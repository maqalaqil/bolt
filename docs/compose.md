# Compose for disposable jobs

Use Bolt to run a sequence of finite commands from one YAML document. Each service gets a fresh container. A dependency controls ordering only. Services share neither files nor network interfaces.

## Try the example

From the project root with a native Alpine minirootfs archive, run the commands below. Replace the archive path with yours.

```bash
cargo build --release --locked
export PATH="$PWD/target/release:$PATH"
bolt import alpine:demo /absolute/path/to/alpine-minirootfs.tar.gz
bolt compose -f examples/compose.yaml config --services
bolt compose -f examples/compose.yaml up
```

The [example](../examples/compose.yaml) runs `prepare` first. It writes a marker and prints `prepared`. The `check` job gets a read-only container, checks that the marker is absent and prints `verified`.

## Commands

Use `-f FILE` or `--file FILE` before the command. Without a path, Bolt chooses the first existing file in the working directory from `compose.yaml`, `compose.yml`, `docker-compose.yaml` and `docker-compose.yml`.

| Command | Behavior |
| --- | --- |
| `config` | Validate the whole document offline and print YAML with defaults, including environment values. |
| `config --services` | Print one service name per line in execution order. |
| `pull` | Resolve each unique local tag, fetching full images for aliases previously registered with [bolt pull --lazy](registry.md). Existing local images stay unchanged. |
| `up` | Validate all services, resolve all tags, run sequentially and return the first nonzero status. Launcher and configuration errors return 125. |

## Supported fields

The only top-level key is `services`. A file may have 1–256 services and occupy at most 1 MiB. Use a trusted project and trusted images. Every service requires an `image` that names a local tag or registered deferred alias and a nonempty `command` array of strings. To use shell syntax, invoke `/bin/sh` explicitly in that array.

- `depends_on` accepts an array of service names or a mapping with `condition: service_completed_successfully`. Both forms wait for successful completion. When several jobs are ready, Bolt picks the first in lexical order. Missing dependencies and cycles fail validation.
- `environment` accepts a string map or an array of explicit `NAME=VALUE` strings. Quote numbers and booleans. Use `$$` for a literal dollar sign, for example `$$RESULT` to let an in-container shell read a variable. Host environment substitution is unsupported.
- `working_dir` must be an absolute path inside the image. The directory must already exist. `hostname` and `read_only` use the same behavior as `bolt run`.
- `cpus` accepts a numeric quota of at least 0.01, `pids_limit` a positive integer and `mem_limit` whole MiB or GiB like `64m` or `1g`. [Limits](limits.md) require delegated cgroup v2 controllers and `BOLT_CGROUP_PARENT`. The offline validator checks the values only.
- `network_mode` defaults to `none`, the only supported mode.

Bolt rejects other fields. The runner has no detached mode, shared volumes, ports, health-based ordering, background service supervision or image builds. A long-running job blocks the next service. Output from each command goes to standard output and standard error, with launch messages on standard error.
