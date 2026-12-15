# Changelog

## 0.3.0-dev.2 · Unreleased

- Built and pulled images now retain `ENTRYPOINT`, `CMD`, `ENV`, `WORKDIR` and `USER`. Run them without repeating the command in the CLI, worker pools, Compose or the detached Docker API. Unsupported users fail before execution.
- Inspect defaults with `bolt image inspect TAG`. Two images with identical files can now have different IDs and startup settings while sharing disk space.
- Clones and snapshots preserve image defaults. API containers keep the selected settings when a tag changes. Compose checks the resolved commands and users before starting the project.
- Existing tags still work. Rebuild or pull again for saved defaults. Back up the store before upgrading because older versions cannot read the new references. See [upgrade and rollback](docs/operations.md#upgrade-and-rollback).

## 0.3.0-dev.1 · Unreleased

- Build a native Linux Dockerfile with an existing BuildKit daemon and crane. Compose can build local contexts.
- Share selected host directories and persist application data in named volumes. Mounts require Linux 5.12 or newer.
- Start detached CLI jobs and Compose projects. Inspect status and bounded logs, publish localhost TCP ports and stop the project. The [example](examples/stack/) runs a SQLite initializer, worker and HTTP service.
- Use Docker CLI detached runs, ps, inspect, wait, logs and rm on a private Bolt socket with local images and isolated networking. API jobs now retain bounded output individually. Redirect daemon input from /dev/null.
- Request process descriptors atomically with clone3 for monitored launches. Serial CLI jobs retain their direct launch path.

This is a development build for trusted workloads. The [compatibility notes](README.md#docker-compatibility) describe what still requires Docker.

## 0.2.0-rc.2 · 2026-12-14

- The Apple Silicon app now builds a standalone guest from pinned Alpine media. It runs offline without Docker Desktop or a preconfigured VM.
- The desktop editor adds line numbers, examples, settings, session history, output copying and reruns. The helper accepts scripts over standard input.
- The API handles up to four concurrent first-use image pulls without blocking unrelated jobs. Requests for the same tag share work. Cold pulls time out after five minutes and are cancelled during shutdown.
- Invalid limits, empty executables and unsupported lifecycle options are rejected earlier. Corrupt image layer metadata now produces an error.
- Compose uses the YAML Organization's parser. The unmaintained unsafe-libyaml dependency has been removed.
- The project now includes MIT licensing, a security policy, operational guidance, architecture-specific integration checks and a weekly dependency audit.

The release candidate is intended for trusted, short-lived jobs. See the [support boundaries](SECURITY.md) and [operations guide](docs/operations.md).

## 0.2.0-rc.1

Introduced parallel single-use workers, a concurrent Unix socket API, a read-only fast path, a local Apple Silicon guest and [same-host benchmarks](results/0.2-rc.1/).
