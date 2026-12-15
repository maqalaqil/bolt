# Changelog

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
