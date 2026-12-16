# Offline inference

Bolt Mesh includes a [TinyStories 260K sample and tokenizer](../internal/builtin/README.md). The model continues a story one token at a time. Use it to check installation, routing and split execution. It has no instruction tuning or factual reliability.

With the sample loaded, the prompt `Once upon a time` and a 32-token limit produce this continuation in the reference test.

> , there was a little girl named Lily. She loved to play outside in the park. One day, she saw

## Model compatibility

The engine runs on the CPU by default and needs no Python, Node.js, GPU driver or external inference service. [Optional GPU projections](gpu.md) use the host graphics driver. It uses the [legacy llama2.c export format](https://github.com/karpathy/llama2.c/blob/master/export.py). Supply a matching pair from a publisher you trust.

- A little-endian FP32 checkpoint with seven signed 32-bit dimensions, positive vocabulary size, shared input and output embeddings, grouped-query attention and standard rotary positions. The two legacy rotary tables must be present. The engine computes the rotation directly.
- A corresponding binary BPE tokenizer with a maximum piece length followed by one score, length and UTF-8 piece per vocabulary entry. The beginning and end token IDs are 1 and 2. Byte fallback uses `<0xXX>` pieces. Vocabulary length alone cannot prove that a tokenizer belongs to a checkpoint.

The loader checks shapes, exact file lengths and finite values in the selected weights. It does not execute model-supplied code. It rejects unsupported versions, untied classifiers and quantized formats. GGUF, safetensors, Metal, CUDA and general-purpose chat templates require other backends.

## Limits and behavior

- Mesh accepts 4 GiB per checkpoint and 8 MiB per tokenizer. The lower-level decoder has a separate 16 GiB safety bound. Worker memory limits may be lower. The runtime estimates stage weights, activation buffers and the key/value cache before loading a stage. Each request needs its own allocation. Allow additional memory for tokenizer data, transport and the operating system.
- A prompt must be valid UTF-8 and at most 8,192 bytes. Prompt tokens, including the beginning token, plus the requested generation limit must fit within the smaller of the checkpoint context and 2,048 tokens. Request 1 to 512 completion tokens.
- Decoding is greedy. Generation stops at the requested token limit or a beginning or end marker. Responses contain the continuation only. Floating-point rounding can vary by processor.
- Each stage loads its assigned consecutive layers from a local checkpoint. The first and last stages also load the tied embedding table. Splitting saves working memory for some models, while duplicating embeddings and adding communication costs. A complete local checkpoint is still required on each participating host.
- A sequence uses fresh attention history. Cancelling a request stops computation at the next cancellation check. Discard the sequence after interruption. Treat prompts, output and intermediate activations as sensitive. Use only trusted peers for remote inference.

## Verification

From the Mesh directory, run `go test ./internal/model`. The test uses the bundled checkpoint and compares full inference with two stages split after layer two. It checks exact prompt IDs, a known continuation, malformed model and tokenizer files, bounded allocations, cancellation and invalid sequence positions.
