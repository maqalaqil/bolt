# Share a model between Mesh devices

The built-in `stories` sample works offline. For another [supported model](inference.md), import a single GGUF or a legacy binary pair. Check the publisher’s license before sharing weights.

```sh
bolt-mesh import ./model.gguf
bolt-mesh import ./checkpoint.bin ./tokenizer.bin
bolt-mesh models
```

Import prints a model ID. It is the SHA-256 digest of the two lowercase hexadecimal SHA-256 file digests concatenated in checkpoint, tokenizer order. A GGUF has its tokenizer inside, so both digests refer to the same file. Bolt stores and transfers the blob once. Confirm the full ID over a trusted channel. Matching hashes confirm the bytes, while the publisher determines their provenance.

## Download a pinned model

Choose a model in **Mesh → Models** or run one command below. Both are Qwen2.5 Instruct Q4_K_M. The 7B file is a community quantization. The helper contacts Hugging Face and its download servers only on request. It checks a pinned SHA-256 before publishing a model to the cache. No account or other runtime is needed. A disconnected download restarts from the beginning.

| Command | Publisher and file size | SHA-256 of GGUF |
| --- | --- | --- |
| `bolt-mesh download qwen-0.5b` | [Qwen](https://huggingface.co/Qwen/Qwen2.5-0.5B-Instruct-GGUF/tree/9217f5db79a29953eb74d5343926648285ec7e67) · 491 MB | `74a4da8c9fdbcd15bd1f6d01d621410d31c6fc00986f5eb687824e7b93d7a9db` |
| `bolt-mesh download qwen-7b` | [bartowski](https://huggingface.co/bartowski/Qwen2.5-7B-Instruct-GGUF/tree/8911e8a47f92bac19d6f5c64a2e2095bd2f7d031) · 4.68 GB | `65b8fcd92af6b4fefa935c625d1ac27ea29dcb6ee14589c55a8f115ceaaa1423` |

The output is the **model ID**. Use that ID for sharing, inference and client requests. The file digest above identifies the download only.

## Send a copy to another machine

[Pair the devices](pairing.md) first. On the source machine, give the receiving device the `cache` grant. A grant update replaces its previous set of permissions. Use the smallest set needed. A recipient with this grant can copy **every model in the worker’s share list**, even if it has no inference grant.

On the source, set `MODEL_ID` to the ID returned by import and use your own private IP address.

```sh
bolt-mesh serve --listen 192.168.1.20:9443 --share "$MODEL_ID"
```

On the receiving machine, set `MODEL_ID` to the same verified ID. Replace `studio` with the local name of the source peer.

```sh
bolt-mesh pull studio "$MODEL_ID"
bolt-mesh models
printf 'Once upon a time' | bolt-mesh generate --model "$MODEL_ID" --tokens 32
```

These commands use shell syntax. In PowerShell the import and pull commands accept the same positional arguments. The worker must stay running during a transfer. Inference and [split execution](sharding.md) never fetch missing files automatically. Both participating machines need a complete local copy for a split run.

## Integrity and recovery

- Transfers use the paired peer’s pinned TLS connection. The receiver requests the exact manifest and only its named components. It refuses redirects. A shared model ID cannot be used to read another model’s files.
- The receiver writes to private temporary files, checks each digest and installs the manifest last. If interrupted, run the same pull again. Complete verified files are reused. An interrupted file restarts from byte zero. A new writer cleans up abandoned staging files.
- The cache verifies all model files before returning their paths. Missing or corrupt pairs are unavailable for inference and omitted from the local model list. Reimport the original files or repeat the pull to repair a damaged pair. If the cache rejects permissions or links, stop the worker and inspect the private directory before using it again.
- A worker can serve only models explicitly listed with `--share`. Stop the worker to stop sharing or revoke the recipient's grant. Revocation cannot remove copies already received.

## Storage limits

Mesh keeps models under `cache-v1` in the device’s private Mesh state directory. Use a local filesystem with working file locks and atomic renames. Protect the directory and its parent from other accounts. Files persist after the worker stops.

Each GGUF can be up to 64 GiB. The legacy engine accepts up to 16 GiB per checkpoint and 8 MiB per tokenizer. The cache allows 128 GiB and 4,096 committed files in total, including verified components of interrupted pulls. Leave room for one extra file of the size being imported or transferred, up to 64 GiB. Identical components share storage. Writes are serialized. If another import or pull holds the lock for more than five seconds, wait for it to finish and retry.

There is no automatic eviction. If the cache fills, preserve the original files for any models you need, stop all Mesh processes using that directory and move `cache-v1` to a private backup location. The next launch creates a fresh cache and restores the bundled sample. Reimport or pull your desired models. Leave the separate pairing directory intact.
