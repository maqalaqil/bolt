# Bolt Mesh

Run a text model offline, let trusted devices handle different requests, or divide one inference between two hosts. A fourth option sends independent, predefined jobs to rootless Linux Bolt workers. Every device starts with an empty trust list. No cloud account, model download, Python, Node.js or external AI service is required to use the portable build.

**Preview.** Mesh is a standalone companion. It uses its own pairing, state and permissions. Installing or opening Bolt Desktop does not start a Mesh worker. Existing Docker contexts, Bolt SSH environments and container networks stay unchanged.

## Start locally

Extract the archive for your platform. Launch **Open Bolt Mesh.command** on Apple Silicon, **Open Bolt Mesh.cmd** on Windows x64, or **open-bolt-mesh** on Linux x86-64 or ARM64. The launcher opens a dashboard in your default browser. Keep the process running. Press Ctrl+C in its terminal to close it. Verify the package source and SHA-256 checksum. These preview archives lack publisher signatures and Apple notarization. Keep platform security checks enabled. Use a trusted local build if your OS blocks the preview.

From a terminal in the extracted folder, prefix the commands below with `./` on Linux and macOS, or `.\` on Windows. The examples assume the executable is on PATH.

```sh
bolt-mesh desktop
```

Choose **Generate** to run the included [TinyStories model](internal/builtin/README.md). To use the CLI instead, pass a prompt on standard input.

```sh
printf 'Once upon a time' | bolt-mesh generate --tokens 32
```

PowerShell users can run `'Once upon a time' | .\bolt-mesh.exe generate --tokens 32`. This sample demonstrates the inference path. It is too small for reliable answers or coding assistance.

## Connect two devices

Use a private network you trust. For these examples the controller is at 192.168.1.10 and the worker at 192.168.1.20. Substitute your own addresses. On **both devices**, run `bolt-mesh init`. Verify each full certificate fingerprint independently before substituting it for the placeholders. Never share the device key. See [pairing and permissions](docs/pairing.md).

On the worker, allow status, whole-model inference and split inference from the controller. Leave cache downloads and job execution disabled.

```sh
bolt-mesh grant laptop 192.168.1.10:9443 CONTROLLER_FINGERPRINT status,infer,shard
bolt-mesh serve --listen 192.168.1.20:9443 --share stories --cpus 1 --memory 512
```

On the controller, store the worker’s fingerprint without granting any incoming access. A controller does not need to listen on the network.

```sh
bolt-mesh grant studio 192.168.1.20:9443 WORKER_FINGERPRINT
bolt-mesh status --on studio
printf 'Once upon a time' | bolt-mesh generate --on studio
printf 'Once upon a time' | bolt-mesh generate --split studio
bolt-mesh desktop --on studio
```

You can also add a worker in **Pair a worker and manage permissions** on the controller dashboard. Verify its entire fingerprint, then choose **Check status**. Use **Run on** to select local, whole-worker or split inference. Pairing here grants no incoming access and cannot change existing permissions. Start workers and approve incoming requests with the CLI. A revoked device cannot inherit a previous routing selection when you reuse its name. Restart a controller to refresh a group selected at launch.

Use `bolt-mesh peers` to review trust. To withdraw access on the worker, run `bolt-mesh revoke laptop` there. Use `bolt-mesh revoke studio` on the controller to forget its outgoing trust. Recheck device fingerprints after a reinstall. Pairing never propagates to other devices.

## Select an execution mode

- **Local.** Without a target, inference stays on this device. [Import a compatible model](docs/inference.md). The engine supports CPU FP32 tied-embedding llama2.c v0 checkpoints up to 4 GiB and binary tokenizers up to 8 MiB.
- **Whole model.** With one `--on` target, prompts go only to that worker. With a list such as `--on studio,lab`, each candidate must permit status and inference. Mesh checks available slots, advertised model IDs and status latency, then accounts for work already assigned by this controller. A failed, non-streaming inference can restart on another selected host. Every selected device must be trusted with the prompt. No cloud fallback.
- **[Split model](docs/sharding.md).** Use `--split studio` and optionally `--at 2`. Both devices need the full model on disk. They hold different layers in memory and exchange intermediate data. A lost connection ends the sequence. Restart from the prompt. Measure actual latency before choosing this mode.
- **[Independent jobs](docs/jobs.md).** All three platforms can schedule jobs. Linux archives include the static Bolt engine. Only native Linux workers with delegated cgroups, a trusted local image and an explicit job policy can execute containers. Use `bolt-mesh serve --jobs` on a prepared worker and `bolt-mesh run --on lab,studio --replicas 4 check` on the controller. A failed dispatch can have an unknown outcome. Check the worker before retrying.
- **[Model cache](docs/cache.md).** Use a trusted digest and the independent cache grant to copy model files. An interrupted transfer reuses fully verified components. Removing trust cannot erase copies already delivered.

This release does not combine arbitrary processes’ address spaces, expose GPU memory, or support GPU acceleration, quantized GGUF models or training. CPU and MiB quotas are admission budgets for one Mesh process. They do not reserve physical hardware across other processes. The host OS and runtime require additional headroom. Each Linux container has separate kernel-enforced limits. Use one worker per allocated budget.

## Local API

Run `bolt-mesh api` or `bolt-mesh api --on studio,lab`. The process prints a random bearer token once on standard output and the loopback URL on standard error. Keep that terminal private and avoid capturing its output in logs. Stop the process to invalidate the token. Never forward this port. Set MESH_TOKEN privately in the calling environment.

```sh
curl -fsS http://127.0.0.1:9401/v1/completions \
  -H "Authorization: Bearer $MESH_TOKEN" -H 'Content-Type: application/json' \
  -d '{"model":"stories","prompt":"Once upon a time","max_tokens":32}'
```

The API supports a small subset of the OpenAI wire format. GET /v1/models lists the controller’s local catalog. POST /v1/completions accepts a text prompt. POST /v1/chat/completions accepts one user message as a prompt. Only greedy, non-streaming output is supported. Model IDs and optional max_tokens use the same limits as the CLI. No tools, history, embeddings or sampling. A dashboard uses its own loopback port and single-use sign-in link. It cannot access the API token. Reopen the dashboard to sign in again.

## Security and operations

- By default the worker binds only 127.0.0.1. An explicit private IP enables access over mutual TLS 1.3. Mesh never listens on all interfaces, broadcasts discovery packets or forwards credentials. Use a private firewall rule for selected peers if necessary. Do not expose the port publicly.
- Every worker request needs a current device certificate and matching permission. Grants are independent of the Bolt SSH approval queue. Never give jobs access where separate per-job production approvals are required. A model share list is common to permitted callers. Use separate identities and workers for different trust boundaries.
- Status reports the configured slots and MiB left after Mesh reservations. Worker diagnostics on standard error include authorized principal, abbreviated certificate fingerprint, operation, response code and elapsed time. Protect and rotate any captured logs. They omit prompts, intermediate data, command output and credentials. They are not a durable audit service.
- The default identity and cache directory is BoltMesh under the OS user configuration directory. Override it with an absolute private BOLT_MESH_HOME. Unix requires mode 0700. Keep the entire directory on trusted local storage. A running job can end when the worker or controller stops. Deleting a local cache does not remove remote copies. To uninstall, revoke trust on other devices, stop processes and remove the portable folder. Retain state for upgrades. Removing the state directory also loses pairing, job deduplication records and cached models.

## Build and verify

From this directory, use Go 1.27.5 or a compatible security-patched toolchain. The module uses the Go standard library only. Python 3 is used only by the packaging and executable tests.

```sh
go test ./...
go vet ./...
go build -trimpath -o bolt-mesh ./cmd/bolt-mesh
python3 scripts/smoke.py ./bolt-mesh
python3 scripts/package.py ../target/mesh-packages darwin-arm64 --test
```

Use the native target for --test. Linux packaging also builds the locked Rust engine from the parent checkout. Install Rust 1.97.1 with rust-docs and the matching x86_64-unknown-linux-musl or aarch64-unknown-linux-musl target, plus the strings utility. No compiler or language runtime is needed on the destination machine.

Supported package names include darwin-arm64, linux-amd64, linux-arm64 and windows-amd64. The [Mesh workflow](../.github/workflows/mesh.yml) builds and tests each in its own runner. See [Bolt's MIT license](../LICENSE) and [the sample model's license](internal/builtin/LICENSE).
