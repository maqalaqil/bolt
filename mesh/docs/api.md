# Connect a local AI client to Bolt Mesh

Use the Mesh API on the computer running your client. Set the client's OpenAI-compatible base URL to `http://127.0.0.1:9401/v1`, paste the current bearer token as its API key and choose `stories` for a first test. For question answering, import a [supported instruct model](inference.md) and use its model ID. The small bundled model completes stories.

## Start and stop

The API is off by default. In Bolt Desktop on macOS, Windows or Linux, open **Mesh → Run**, select the route and choose **Start local API**. Check the participating devices before confirming. Use **Copy API key** and paste it into a trusted client. Clear the clipboard after use, especially if clipboard syncing or history is enabled. The chosen route stays fixed while the API runs. Choose **Stop API** or quit Bolt to revoke the key. To switch devices, stop the API and start it again with the new route.

For a terminal session, use the [helper included in Bolt Desktop](../README.md#bundled-command-line). Run **one** of these commands on the controller.

| Where to run | Command |
| --- | --- |
| This computer | `bolt-mesh api` |
| One paired worker | `bolt-mesh api --on studio` |
| This computer and two paired workers | `bolt-mesh api --split studio,lab --memory 4096` |

For the third option, [prepare the two workers](sharding.md#try-three-devices) and make sure all three computers have the same model. Adjust the controller's memory budget in MiB to match available resources. Add `--gpu` to require [GPU projections](gpu.md) on every stage of a split. Each worker must enable its GPU locally. For a whole-model worker, grant `infer`. A split uses `shard` and benefits from `status` for automatic placement.

The command prints the URL on standard error and a random key once on standard output. Keep the terminal private. Use `--port` to change the port and enter the printed address exactly. Leave the process running. Press Ctrl+C to close the listener, interrupt active requests and invalidate the key. Restarting creates a new key. Paired identities, grants and model files persist. The API keeps no conversation database.

**Keep this endpoint private.** Never forward its port, publish it on a LAN or put the key in a URL, log or shared file. Anyone with local access and the key can use the configured route and available models. The API checks the host, origin when supplied and bearer token. It cannot select new workers, change grants, run jobs, read arbitrary paths or import models. A client may keep its own logs, history and keys. Trust all selected workers with the conversation and generated text.

## Test from a terminal

In another Bash terminal, enter the key at the hidden prompt. These examples send the credential to curl through standard input to keep it out of shell history and command-line arguments.

```bash
read -rsp 'Mesh API key: ' MESH_TOKEN
printf '\n'
mesh_request() {
  printf 'Authorization: Bearer %s\n' "$MESH_TOKEN" |
    curl --noproxy '*' -fsSN -H @- -H 'Content-Type: application/json' "$@"
}
mesh_request http://127.0.0.1:9401/v1/models
mesh_request http://127.0.0.1:9401/v1/completions \
  -d '{"model":"stories","prompt":"Once upon a time","max_tokens":32}'
```

For multi-turn chat, supply the conversation in each request. Replace `stories` with your instruct model's exact ID when ready.

```bash
mesh_request http://127.0.0.1:9401/v1/chat/completions -d '{
  "model":"stories",
  "messages":[
    {"role":"user","content":"Who found the key?"},
    {"role":"assistant","content":"Lily."},
    {"role":"user","content":"What happened next?"}
  ],
  "max_tokens":16,
  "stream":true,
  "stream_options":{"include_usage":true}
}'
unset MESH_TOKEN
unset -f mesh_request
```

## Supported requests

| Endpoint | Behavior |
| --- | --- |
| `GET /v1/models` | Lists the controller's local catalog. This does not probe remote workers or guarantee capacity. |
| `GET /v1/models/{id}` | Returns one local model by its 64-character lowercase digest or the `stories` alias. |
| `POST /v1/completions` | Requires a model and one string `prompt`. |
| `POST /v1/chat/completions` | Requires a model and 1–64 messages with nonempty string content. An optional first `system` message can precede alternating `user` and `assistant` messages. End with `user`. |

Mesh recognizes ChatML and Llama 3 control tokens in compatible GGUF vocabularies. Model-supplied template code never runs. For other vocabularies a single user message becomes the raw prompt. Multiple messages become role-labeled text. Model quality and context limits still apply.

- Generation is greedy, with `temperature: 0` and `n: 1`. The default is 32 new tokens. Use `max_tokens` from 1 through 512. Chat also accepts `max_completion_tokens` in its place. The JSON body limit is 64 KiB. Prompts and combined chat roles and content are limited to 8,192 UTF-8 bytes. Formatting and the requested completion must fit the model context.
- Responses are JSON by default. With `stream: true`, local and split routes send incremental server-sent events. Read `choices[0].delta.content` for chat or `choices[0].text` for completion. Successful streams end with `data: [DONE]`. Set `stream_options.include_usage` to receive a final usage frame with empty choices. Token counts include chat formatting.
- A whole-model `--on` route buffers the worker reply before sending its text as a single event. This permits retries within the chosen group before any text is visible. Whole-worker replies do not report token counts or distinguish a length cutoff from a normal stop.
- This API implements a subset of the OpenAI format. Tool calls, sampling, images, embeddings and persistent sessions are unsupported. Unknown fields are rejected. Use a text-only client that permits a custom base URL.
- Requests time out after 15 minutes. Check the key on HTTP 401, the exact loopback address and origin on 403, and the model, available memory, grants and prompt length on 422. A 429 means the local request limit is full. If a stream reports an error or closes without `[DONE]`, discard the partial answer and retry after checking the route.
