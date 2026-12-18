# Offline inference

Bolt Mesh runs on macOS, Windows and Linux. CPU inference works without Python, Node.js, a GPU driver or an external inference service. [GPU acceleration](gpu.md) uses the host graphics driver when enabled.

## Try the built-in model

The [TinyStories 260K sample](../internal/builtin/README.md) is small enough to check installation and [split execution](sharding.md). It continues a story and has no instruction tuning or factual reliability.

```sh
printf 'Once upon a time' | bolt-mesh generate --tokens 32
```

The reference test produces this continuation.

> , there was a little girl named Lily. She loved to play outside in the park. One day, she saw

## Import a larger model

For a ready-to-use model, open **Mesh → Models** and [download a pinned Qwen model](cache.md#download-a-pinned-model). Choose it in **Run** and enable chat for instruction prompts. In the CLI, pass `--chat` to `generate` for one user turn. For conversation history use the [chat API](api.md).

For manual imports, choose a complete, little-endian [GGUF v3](https://github.com/ggml-org/ggml/blob/master/docs/gguf.md) file from a trusted publisher. Check its license and digest. The file includes the tokenizer. Importing copies it into the [local cache](cache.md) and prints the model ID. For example, with a local copy of Qwen2.5-0.5B-Instruct Q4_K_M saved as `qwen.gguf`, run these commands in a POSIX shell.

```sh
MODEL=$(bolt-mesh import qwen.gguf)
printf 'The capital of France is' | bolt-mesh generate --model "$MODEL" --tokens 8 --memory 1024 --cpus 4
```

The CPU and Metal reference runs produced “ Paris. It is the largest city in”. Other files and hardware can produce different text. Set the memory budget in MiB and the CPU count to fit your machine.

To use three computers, [pair the two workers](pairing.md), provision the same model on each and grant the controller shard access. Each worker must explicitly share that model ID and have enough memory for its assigned layers. Replace the example worker names with your paired names.

```sh
printf 'The capital of France is' | bolt-mesh generate --model "$MODEL" --split studio,lab --tokens 8 --memory 1024
```

## Compatibility

- Mesh accepts dense text decoders with the `llama` or `qwen2` tensor layout. This includes compatible Qwen2.5 files. The directories and tokenizer tables of Mistral-7B-Instruct-v0.3 and DeepSeek-R1-Distill-Qwen-7B Q4_K_M have also passed inspection. Generation with those two files remains unverified.
- Supported matrix encodings are F32, F16, BF16, Q4_0, Q4_1, Q5_0, Q5_1, Q8_0, Q4_K, Q5_K and Q6_K. A file such as Q4_K_M can mix encodings. Normalization weights, biases and optional rotary frequency vectors must be F32. Both shared and separate output classifiers are supported.
- Embedded tokenizers can use Llama SentencePiece or supported GPT-2 byte BPE variants for Qwen2, DeepSeek-R1-Distill-Qwen and Llama 3. Mesh reads metadata as data and never executes downloaded templates or model code.
- Multipart GGUF, mixture-of-experts networks, multimodal components, safetensors, unsupported rotary scaling and attention windows shorter than the usable context are outside this engine's supported formats. A model family name alone cannot establish compatibility.
- The [legacy llama2.c export](https://github.com/karpathy/llama2.c/blob/master/export.py) remains available through `bolt-mesh import CHECKPOINT TOKENIZER`. Use a little-endian FP32 checkpoint with seven signed 32-bit dimensions, a positive vocabulary size, tied embeddings and both legacy rotary tables. Its binary BPE tokenizer needs matching IDs, beginning and end markers 1 and 2, and byte fallback pieces such as `<0xFF>`.

## Capacity and privacy

Each computer needs the full file on disk. During generation, each stage loads only its assigned consecutive layers into memory. Packed weights remain compressed. The first stage also reads input embeddings and the last reads the output classifier. When those are tied, both ends need the same table. Each stage keeps its own attention history and projection scratch space. CPU projections unpack bounded tiles, and the final stage skips the vocabulary projection for known prompt tokens.

The admission estimate includes actual layer sizes, working vectors and the key/value cache for one sequence. Leave extra space for tokenization, the GPU driver, transport and the operating system. Three machines with 64 GiB combined can only fit a model if **every stage** fits its local budget. Network transfers add latency. [Split inference](sharding.md) explains placement and capacity checks.

- GGUF files are limited to 64 GiB, with a 32 MiB header, 2,048 tensors and 262,144 vocabulary entries. Legacy files allow 16 GiB per checkpoint and 8 MiB per tokenizer.
- Prompts must be valid UTF-8 and at most 8,192 bytes. Prompt tokens, including control IDs, plus the requested completion must fit within the smaller of the checkpoint context and 2,048 tokens. Request 1 to 512 new tokens.
- Decoding is greedy and stops at a model stop marker or the requested limit. Each sequence starts with fresh attention history. Cancellation takes effect at the next check.
- Prompts, output and intermediate activations can all disclose sensitive information. Only use trusted workers. Grant model transfer access separately when needed.

## Verification

Run `go test ./internal/model ./internal/shard` from the Mesh directory. Tests repackage the bundled model as GGUF, compare three-stage execution against the original checkpoint and reject malformed files and insufficient budgets. They also exercise packed weight decoding. No model download is required.

To compare eight generated IDs against a llama.cpp reference, use the Qwen2.5-0.5B-Instruct Q4_K_M file with SHA-256 `74a4da8c9fdbcd15bd1f6d01d621410d31c6fc00986f5eb687824e7b93d7a9db`. Set `BOLT_MESH_TEST_GPU=1` as well to require GPU execution.

```sh
BOLT_MESH_TEST_QWEN_GGUF="$PWD/qwen.gguf" go test ./internal/model -run TestQwenReference -v
```
