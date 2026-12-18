# Split one model across multiple devices

In Bolt Desktop, choose Mesh, select split inference and choose the workers in layer order. The controller runs the first layers. Each intermediate worker processes a consecutive range and returns its output to the controller. The last worker chooses the next token. The controller opens a separate pinned TLS connection to each worker. Workers never need one another’s addresses, certificates or credentials.

Use **one to seven distinct workers** alongside the controller. Every device needs at least one transformer layer. The included five-layer model can therefore use up to five devices in total. Every device must have the same verified model and tokenizer on local storage. Each loads only its assigned layers and keeps its own attention history in memory. The controller loads input embeddings and the last worker loads the output matrix. These weights are duplicated for tied models.

## Try three devices

[Pair each worker with the controller](pairing.md). On each worker grant the controller `shard` and explicitly share the model. A split request does not require `cache`, `jobs` or `infer`. Grant `status` on both workers for automatic capacity balancing and monitoring. Use trusted private addresses and verify each full certificate fingerprint independently.

The following examples use the bundled `bolt-mesh` helper in a POSIX shell. Substitute your own addresses. Start each worker on its own machine and keep it running.

On the first worker, named `studio` on the controller, run

```sh
bolt-mesh serve --listen 192.168.1.40:9443 --share stories --memory 128
```

On the second worker, named `lab` on the controller, run

```sh
bolt-mesh serve --listen 192.168.1.41:9443 --share stories --memory 128
```

On the controller, compare local, two-device and three-device execution with the same prompt.

```sh
printf 'Once upon a time' | bolt-mesh generate --model stories --tokens 32 --memory 128
printf 'Once upon a time' | bolt-mesh generate --model stories --tokens 32 --memory 128 --split studio --at 2
printf 'Once upon a time' | bolt-mesh generate --model stories --tokens 32 --memory 128 --split studio,lab
```

With only `shard` granted, the three-device example runs layer 0 on the controller, layers 1 and 2 on `studio`, and layers 3 and 4 on `lab`. With `status` granted as well, placement can change with available capacity. In PowerShell, pipe `'Once upon a time'` into the same commands. Use the same shell for all comparisons because it may append a newline. Different processors or GPU kernels can introduce floating-point differences.

For your own [compatible model](inference.md), import the same files on every device or authorize a [verified transfer](cache.md). Verify all model IDs match. Use that digest with `--model` on the controller and `--share` on each worker. A computation grant gives no permission to download the files.

## Choose a placement

- With `status` on every worker, Bolt checks each selected machine over its pinned connection before opening any stages. A missing model, busy CPU slots, unavailable required GPU, invalid reply or connection failure stops the request. Bolt compares possible contiguous layer ranges in the selected order, using the controller budget and each worker’s currently free memory share. It balances estimated memory pressure, accounting for the requested context and the extra weights on the first and last devices. Each worker still checks the current grants and reserves capacity when the stage opens. Another job may consume a share between the check and the reservation.
- When any worker explicitly denies the status check, Bolt keeps the original near-even split. The controller can take fewer layers if needed. Every worker still requires `shard` and a matching shared model. Allow `status` on all workers if a near-even split fails on a smaller device.
- The shares are limits you choose. For example, three computers with 32, 16 and 16 GiB installed could start with shares of 24, 10 and 10 GiB if those amounts are available after other applications. A model still needs to fit stage by stage, including duplicate weights, attention history and buffers. Bolt does not combine address spaces, detect every competing process, or measure free GPU memory. Lower the shares if the hosts start swapping.
- With a single worker, `--at N` chooses the first remote layer using a zero-based index. Use 1 through the layer count minus 1. Zero selects automatic placement. Multiple workers require automatic placement.
- For GPU projections throughout the split, enable `--gpu` on each worker and the controller. A GPU-required request fails if any stage lacks an enabled GPU. Without this requirement, each worker uses its locally enabled backend. The controller relays activation vectors, and each GPU keeps its own local allocations.
- Each stage budgets its weights, temporary vectors and attention cache for the requested context. The controller also allows 64 MiB for tokenization and transfers. Each worker reserves one CPU slot and an additional 8 MiB. Leave headroom for drivers, the host, Go runtime and filesystem cache. These estimates leave hard process limits to the operating system.

## Verify a real GGUF split

For a local integration check, start in the repository’s Mesh directory with a built helper and a trusted GGUF. The script uses three isolated identities on loopback. Allow disk space for three temporary model copies. The example requires a single 2,048 MiB share to reject the model before the three-stage split succeeds. Add `--gpu` to require GPU acceleration.

```sh
python3 scripts/gguf_smoke.py ./bolt-mesh ./Qwen2.5-7B-Instruct-Q4_K_M.gguf --memory 2048 --require-split
```

During development, Qwen2.5 7B Q4_K_M completed “The capital of France is” with “ Paris. It is located” on three loopback processes using 2,048 MiB budgets on one Apple M4 Max. CPU and Metal matched Bolt’s single-process output. A separate llama.cpp CPU reference replied “ Paris, and the capital”. In a second test, the packaged Mac controller and two Linux ARM64 virtual machines ran Qwen2.5 0.5B over pinned TLS through loopback tunnels with 450 MiB per participant. All eight generated tokens matched the reference. Both checks used one physical Mac. Neither measures LAN speed or verifies three physical computers.

## Performance and failure behavior

The controller processes up to 16 known prompt tokens per batch. Each additional generated token requires a round trip to **every** selected worker in order. More devices can increase latency. Measure your own workload before choosing a split.

Treat every device as trusted with the prompt and response. Intermediate vectors and token IDs can reveal sensitive data. A worker can influence the resulting text. Each worker binds its in-memory sequence to the authenticated controller, checks positions in order and limits active sequences to two per peer and 16 total, subject to resource limits.

The controller opens remote stages concurrently and waits for them all before sending any prompt activations. If admission fails, a worker sends an invalid response, or the run ends or is cancelled, the controller attempts to close every acquired sequence. Lost connections can leave a reservation until its two-minute idle timeout or 15-minute absolute deadline. Stopping a worker discards its sequence state. Restart an interrupted run from the prompt. Mesh will never silently switch to an unselected worker or replay an ambiguous step.
