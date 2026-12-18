# Mesh in Bolt Desktop

Open **Mesh** in the Bolt sidebar on macOS, Linux or Windows. Use Command+6 on a Mac or Ctrl+6 on Linux and Windows. The app includes the inference engine, its [small offline model](internal/builtin/README.md) and pairing controls. No second app, browser, cloud account, Python installation, Node.js installation or model download is needed. AI runs on the host, independently of the Linux container runtime.

The cluster controls described below are in the development build after dev.23. Install the same build on every participant. The built-in sample works offline. Larger models need an explicit import, a download or a copy from a trusted peer.

## Run a large model on three computers

1. Choose a controller and two workers on a trusted network. In **Mesh → Models**, get the same Qwen2.5 Instruct model on all three, or import the same [supported GGUF](docs/inference.md). Check that the model IDs match. For 7B, allow 4.68 GB of disk on each device plus working space.
2. [Pair each worker with the controller](docs/pairing.md#connect-three-computers-in-desktop). Use **Show LAN addresses** and **Find nearby** on both ends, or exchange pairing codes. Compare the full fingerprints independently. No SSH account is needed.
3. On each worker, grant the controller only `status` and `shard`. In **Share**, select the model, choose an available memory budget and the worker’s private address, then start sharing. Try 4 GiB per device for this 7B example if available. Leave room for other applications. GPU sharing is optional.
4. On the controller, open **Run**, select the split mode, add both workers, choose the model and set the local budget. Choose **Check capacity**. Bolt chooses layer boundaries using each participant’s share. Turn on **Require GPU** only if all three have enabled acceleration.
5. Enter a question with **Chat prompt** enabled and choose **Generate**. For a local AI client, choose **Start local API** and follow the [client setup](docs/api.md). Stop sharing on each worker when finished.

Three computers with 32, 16 and 16 GiB have 64 GiB installed. Bolt can use separate portions of that memory to run different layers of one model. The operating systems, model buffers and other applications still need space, and each layer range must fit one participant. A [split](docs/sharding.md) adds network round trips. Try local inference first for models that already fit.

## First run

1. In **Run**, leave the destination on this device and select **stories**. Try `Once upon a time` and choose **Generate**. The built-in model completes short stories. It is too small for reliable answers or code.
2. Open **Share this Mac** or **Share this device** and choose **Check GPU**. The check runs a known calculation and opens no listener. The CPU works without a supported GPU. See [GPU sharing and drivers](docs/gpu.md).
3. In **Models**, choose a pinned download, import a trusted [compatible checkpoint](docs/inference.md) or [copy a verified model](docs/cache.md) from a paired worker. Keep enough disk space for each complete model.

## Connect devices

- Open **Devices** on each computer. Compare both full certificate fingerprints through an independent trusted channel. Add each device by name, host and port, and fingerprint. Pairing alone grants no incoming access.
- On the worker, open **Permissions** for the controller. Allow only the operations needed. Use `status` for capacity checks, `infer` for whole-model requests and `shard` for splitting. Grant `cache` only to a device allowed to keep the shared model. Grant `jobs` only on a prepared Linux worker.
- On the worker’s sharing tab, choose the model, CPU slots, memory and optional GPU. The default listen address stays on this computer. To share on your trusted private network, enter that worker's private IP and port, for example `192.168.1.20:9443`. Confirm **Start sharing**. Keep the app running. **Stop sharing** closes the worker. Quitting Bolt also stops it. Closing a window on macOS can leave the app running.
- On the controller, choose **Check status**. In **Run**, select remote routing or splitting, add workers in order and choose **Generate**. Only the chosen workers receive work. A full-model request may move to another selected worker after a failure. A split stops on failure.
- To split one generation across three computers, add two distinct workers. Use up to seven workers plus this device, with at least one transformer layer per device. Stories has five layers. Each device needs the complete matching model on disk and loads its assigned layers into memory. See [how placement works](docs/sharding.md).
- With **Require GPU**, a remote route needs an accelerated worker. A split needs acceleration on every stage, including this device. Each worker must explicitly enable GPU sharing. An unavailable GPU causes a refusal. Without this requirement, a remote worker uses its own hardware setting.

Inspect or revoke each peer in **Devices**. Removing a peer blocks future requests and invalidates pinned selections. It cannot take back information already delivered. Pairing, model files and job replay records persist after quitting. Sharing never starts automatically.

## Bundled command line

The examples use `bolt-mesh` as shorthand. For automation, invoke the helper inside the installed app directly. Do not move it or install another copy.

| Platform | Typical helper location |
| --- | --- |
| macOS | `/Applications/Bolt.app/Contents/MacOS/bolt-mesh` |
| Windows | `$env:LOCALAPPDATA\Programs\Bolt\bolt-mesh.exe` |
| Linux Debian package | `/usr/lib/bolt-desktop/engine/bolt-mesh` |
| Linux portable archive | `engine/bolt-mesh` under the extracted Bolt folder |

The following terminal example uses a controller at 192.168.1.10 and a worker at 192.168.1.20. Substitute your own addresses. On **both devices**, run `bolt-mesh init`. Verify both fingerprints independently. Never share the private key. See [pairing and permissions](docs/pairing.md).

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
```

Use `bolt-mesh peers` to review trust. To withdraw access on the worker, run `bolt-mesh revoke laptop` there. Use `bolt-mesh revoke studio` on the controller to forget its outgoing trust. Recheck device fingerprints after a reinstall. Pairing never propagates to other devices.

## Select an execution mode

- **Local.** Without a target, inference stays on this device. [Import a compatible model](docs/inference.md). The engine accepts supported GGUF v3 files up to 64 GiB. Legacy tied-embedding llama2.c v0 checkpoints allow 16 GiB and binary tokenizers allow 8 MiB.
- **Whole model.** With one `--on` target, prompts go only to that worker. With a list such as `--on studio,lab`, each candidate must permit status and inference. Mesh checks available slots, advertised model IDs and status latency, then accounts for work already assigned by this controller. A failed, non-streaming inference can restart on another selected host. Every selected device must be trusted with the prompt. No cloud fallback.
- **[Split model](docs/sharding.md).** Use `--split studio,lab` or choose one worker and optionally set `--at 2`. All participants need the full model on disk. They hold different layers in memory and exchange intermediate data. A lost connection ends the sequence. Restart from the prompt. Measure actual latency before choosing this mode.
- **[Independent jobs](docs/jobs.md).** All three platforms can schedule jobs. Linux desktop builds include the static Bolt engine. Only native Linux workers with delegated cgroups, a trusted local image and an explicit job policy can execute containers. Use `bolt-mesh serve --jobs` on a prepared worker and `bolt-mesh run --on lab,studio --replicas 4 check` on the controller. A failed dispatch can have an unknown outcome. Check the worker before retrying.
- **[Model cache](docs/cache.md).** Use a trusted digest and the independent cache grant to copy model files. An interrupted transfer reuses fully verified components. Removing trust cannot erase copies already delivered.

Mesh supports inference. It does not combine arbitrary processes’ address spaces, expose GPU memory to peers or train models. CPU and MiB quotas are admission budgets for one Mesh process. They do not reserve physical hardware across other processes. The host OS and runtime require additional headroom. Each Linux container has separate kernel-enforced limits. Use one worker per allocated budget.

## Local API

In **Mesh → Run**, select your devices and choose **Start local API**. The [OpenAI-compatible API](docs/api.md) supports model lookup, text completion, multi-turn chat and streaming on `http://127.0.0.1:9401/v1`. Anyone with the temporary key and local access can use the route and its available models. Stop the API to invalidate the key. Never forward its port.

## Security and operations

- By default the worker binds only 127.0.0.1. An explicit private IP enables access over mutual TLS 1.3. Worker listeners bind one address. [Nearby discovery](docs/pairing.md) uses multicast on the chosen local network for 15 seconds only when requested. Treat discovery results as unverified. Use a private firewall rule for selected peers if necessary. Do not expose the port publicly.
- Every worker request needs a current device certificate and matching permission. Grants are independent of the Bolt SSH approval queue. Never give jobs access where separate per-job production approvals are required. A model share list is common to permitted callers. Use separate identities and workers for different trust boundaries.
- Status reports the configured slots and MiB left after Mesh reservations. Worker diagnostics on standard error include authorized principal, abbreviated certificate fingerprint, operation, response code and elapsed time. Protect and rotate any captured logs. They omit prompts, intermediate data, command output and credentials. They are not a durable audit service.
- The default identity and cache directory is BoltMesh under the OS user configuration directory. Override it with an absolute private BOLT_MESH_HOME. Unix requires mode 0700. Keep the entire directory on trusted local storage. A running job can end when the worker or controller stops. Deleting a local cache does not remove remote copies. To uninstall, revoke trust on other devices, quit the app and remove Bolt Desktop. Retain state for upgrades. Removing the state directory also loses pairing, job deduplication records and cached models.

## Build and verify

From the Mesh source directory, use Go 1.27.5. macOS and Linux native builds require a C compiler for the GPU backend. The Windows backend calls the system driver directly. Python is used by the packaging and executable tests. Desktop packaging builds, tests and embeds this private helper before signing or archiving the application.

```sh
go test ./...
go vet ./...
python3 scripts/package.py ../target/mesh-check/bolt-mesh ../target/mesh-check/resources
```

Use an empty resource destination. On Windows, use Python and a helper path ending in `.exe`. See the [Mesh workflow](https://github.com/maqalaqil/bolt/actions/workflows/mesh.yml) and [sample license](internal/builtin/LICENSE).
