# Container log timestamps

Use Docker’s `logs --timestamps` (or `-t`) against a [running Bolt API server](api.md#run-a-job). Replace `report-job` with a container name or ID.

```bash
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker -H "unix://$socket" logs --timestamps --tail 20 report-job
docker -H "unix://$socket" logs -t --follow --tail 0 report-job
```

The first command prints up to 20 retained lines. The second skips history and follows new output until the container exits. A stopped container returns its snapshot immediately.

Each line starts with a UTC timestamp in RFC 3339 format with nine fractional digits and one space.

```text
2026-06-01T12:34:56.123456789Z job started
```

Bolt records the time when the daemon reads the first bytes of a line. Multiple lines in one read can share a timestamp. Replay uses the recorded times. A line split across reads or across the switch from history to live output receives one prefix per stream. If the start of a line falls outside the requested or retained history, the first visible fragment receives a prefix. Bolt preserves line endings, binary bytes and unterminated final lines.

## HTTP API

```http
GET /v1.44/containers/report-job/logs?stdout=1&stderr=1&timestamps=1&tail=20&follow=1
```

- Select at least one of `stdout` and `stderr`. With a TTY, select `stdout=1` to read both streams as raw terminal bytes.
- `timestamps`, `follow`, `stdout` and `stderr` accept `1` or `true` to enable and `0` or `false` to disable. All default to disabled. Without `timestamps`, the payload contains the original output.
- `tail` accepts `all` (the default) or a nonnegative integer. It counts lines in the selected output in daemon read order before adding prefixes. It applies only to the initial snapshot.
- Unknown or repeated options produce HTTP 400. Time filters (`since`, `until`) and `details` are unsupported.

For a live response, decode HTTP chunks first. Without a TTY, decode [Docker’s multiplexed frames](api.md#inspect-jobs-and-retrieve-output) and reassemble each stream separately. A frame can contain several lines or just part of a line. The frame length includes the prefixes. Attach streams do not add timestamps.

## Retention and delivery

Bolt retains up to 256 KiB of raw output and 1,024 consecutive runs of a single stream per job in memory. Timestamps cover the most recent 1,024 daemon reads. The encoded history, including prefixes and frame headers, has a separate 264 KiB limit. A timestamped request can therefore return less history than a plain request. Bolt keeps the newest bytes that fit.

Check `X-Bolt-Logs-Truncated` on the response. It is true if raw history was lost or the timestamp limits omitted requested output. Inspect’s `BoltLogsTruncated` describes raw history only. Choosing a shorter tail by itself does not mark the response truncated.

The header describes the snapshot at subscription time. Each follower has a separate 264 KiB queue in addition to the batch in transit. If encoded output overflows that queue, Bolt closes the response without a final HTTP chunk. One read containing many short lines can overflow the queue once each line has a timestamp, even when the follower reads promptly. Treat an incomplete transfer as a gap in the live stream.
