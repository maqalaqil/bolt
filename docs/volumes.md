# Local volume labels

Use labels to find a project's caches and other persistent data across daemon restarts. The native CLI works without a daemon.

```sh
bolt volume create --label project=demo --label cache demo-cache
bolt volume ls --filter label=project=demo --filter label=cache
bolt volume inspect demo-cache
```

Repeat `--label` for each unique key. A bare key gets an empty value. The CLI also accepts `-l` for labels and `-f` for filters. Native `volume ls` supports label filters only. It prints matching names in alphabetical order.

With the [local API](../README.md#local-api) running on the same store, point the Docker CLI at Bolt in a second shell.

```sh
export BOLT_HOME="${BOLT_HOME:-$HOME/.local/share/bolt}"
socket="unix://$BOLT_HOME/run/bolt.sock"
docker --host "$socket" volume create --label project=demo --label cache demo-cache
docker --host "$socket" volume ls --filter label=project=demo --filter label=cache
docker --host "$socket" volume inspect demo-cache
```

Volume events report the local driver. Use list or inspect to read volume labels.

The API accepts a string map in `Labels` on `POST /volumes/create`. Omitting the field, passing `null` or sending an empty map creates an unlabeled volume. Reusing an existing name preserves its labels, even when a later command supplies different labels. Implicit creation during a mount creates an unlabeled volume.

Both clients require every label condition to match. A key alone checks presence, `key=` checks for an empty value and `key=value` checks for an exact value. Only the first equals sign separates the key from the value.

`GET /volumes` accepts label filters as arrays or as objects with values set to `true`. You can combine these with `driver`, `name` and `dangling` filters. For example, use the following JSON as the URL-encoded `filters` query parameter.

```json
{"label":["project=demo","cache"],"dangling":["true"]}
```

Bolt allows up to 64 unique label keys and 8 KiB of compact JSON per volume. Keys must be 1–256 bytes and may contain neither control characters nor `=`. Values may be empty and must be free of NUL bytes. Anyone with socket or store access can read labels. Keep secrets out of them.

## Storage and deletion

Back up both `$BOLT_HOME/volumes/` and `$BOLT_HOME/volume-labels/` together. The second directory appears when the first labeled volume is created. Only the data directory is mounted into a container. Existing volumes without a metadata file still work.

Only the local driver without driver options is supported. An unused **empty** volume can be removed with `docker --host "$socket" volume rm demo-cache` or `bolt volume rm demo-cache`. Both remove its labels. A failed removal of a busy or nonempty volume preserves its data and labels, even with `--force`. Stopped containers can still hold a volume until they are removed. Generated names do not trigger automatic cleanup.
