# Split one model across two devices

Bolt Mesh can run a single CPU inference on a controller and one paired worker. Both devices need the same verified model and tokenizer on disk. Each loads its assigned transformer layers and keeps its own attention history in memory. Both stages also load the tied embedding matrix, which the worker uses to choose the next token. This means a split can let a model fit within smaller memory budgets, but simply adding the two RAM figures overstates the available capacity.

## Try the bundled model

[Pair the devices](pairing.md) and give the controller the incoming `shard` grant on the worker. The example assumes the controller calls the worker `studio` and has verified its address and fingerprint. No `cache`, `jobs` or `infer` grant is required. Keep the listener on a trusted private network.

On the worker, replace the example private IP with its own address and use the port registered during pairing.

```sh
bolt-mesh serve --listen 192.168.1.40:9443 --share stories --memory 128
```

On the controller, send the same prompt to each command. These examples use a POSIX shell. In PowerShell, use `'Once upon a time' | bolt-mesh generate ...` with the same flags for both runs. The shell may add a final newline.

```sh
printf 'Once upon a time' | bolt-mesh generate --model stories --tokens 32 --memory 128
printf 'Once upon a time' | bolt-mesh generate --model stories --tokens 32 --memory 128 --split studio --at 2
```

The second run assigns layers 0 and 1 to the controller and the remaining three to the worker. Compare the returned text. The test suite checks greedy token selection against local execution on the same CPU. Different hardware can introduce small floating-point differences.

For your own compatible model, import the exact same files on both devices or explicitly authorize a transfer with `bolt-mesh pull NAME MODEL_ID`. Use its digest with `--model` on the controller and `--share` on the worker. Verify that both digests agree. Granting access to a model for computation does not grant permission to download it.

## Choose a split

- `--split studio` starts with half the layers on the controller, rounded down. If the controller budget is too small it tries progressively fewer local layers. The worker independently enforces its own budget and can refuse the request.
- `--at N` names the first remote layer using a zero-based index. Use 1 through the layer count minus 1. Zero selects automatic placement. Increase N if the worker runs out of capacity and the controller has room. Decrease N to reduce the controller’s allocation.
- Each stage budgets its weights, temporary vectors and attention cache for the requested context. The controller also allows 64 MiB for tokenization and transfers. The worker reserves one CPU slot and an additional 8 MiB. Leave further headroom for the host, Go runtime and filesystem cache. These admission estimates leave enforcement of hard process limits to the operating system.

## Performance and failure behavior

The controller processes prompt tokens in batches of up to 16 positions. It sends intermediate activations through the authenticated TLS connection and receives the next token ID. Each subsequent dependent token needs another round trip. The link latency and the slower device can dominate generation time. Compare local and split performance with your own workload before opting in.

Treat both devices as trusted with the full prompt and response. Intermediate vectors and token IDs can reveal sensitive data. A worker holding the upper layers can influence the generated text. Mesh keeps sequence state in memory, binds it to the authenticated peer and validates each position in order. There are at most two live sequences per peer and 16 per worker, subject to resource limits.

The controller closes a sequence on completion or cancellation. After a lost connection, idle state expires after 30 seconds. A sequence has an absolute lifetime of two minutes from the start of worker admission. Stopping the worker discards all in-flight state. A lost or expired sequence must restart from the prompt. Mesh does not silently reroute a split prompt to another machine or replay an ambiguous step.
