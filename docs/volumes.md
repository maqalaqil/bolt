# Manage local volumes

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
docker --host "$socket" volume ls --format '{{.Labels}}'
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

If a label file is malformed or repeats a key, Bolt refuses to inspect, remove or prune that volume. Stop clients writing to the store and restore the matching label file from a trusted backup. Check the result with `bolt volume inspect NAME` before retrying cleanup. Deleting the label file would remove any protection provided by label filters.

Only the local driver without driver options is supported. An unused **empty** volume can be removed with `docker --host "$socket" volume rm demo-cache` or `bolt volume rm demo-cache`. Both remove its labels. A failed removal of a busy or nonempty volume preserves its data and labels, even with `--force`. Stopped containers can still hold a volume until they are removed. Generated names do not trigger automatic cleanup.

## Prune empty volumes

Use the Docker CLI against the Bolt socket above. List unused volumes for a project first, then review the names before confirming the prune. The second command removes matching **empty** volumes unless they carry the `keep` label.

```sh
docker --host "$socket" volume ls --filter dangling=true --filter label=project=demo
docker --host "$socket" volume prune --all --filter label=project=demo --filter 'label!=keep'
```

Without `--all`, Docker requests only anonymous volumes. Bolt gives every volume a persistent name, including generated names, so the default prune removes nothing. With `--all`, an unfiltered prune can remove every empty, unused volume in this store. `--force` skips the confirmation prompt. It cannot bypass the checks for data or active leases.

Created, running and exited containers hold leases until their records are removed. Leases held by other Bolt processes also prevent deletion. A volume listed as dangling can still contain files, so the list can include more names than the final report.

`POST /volumes/prune` accepts an empty body and URL-encoded `filters` such as `{"all":["true"],"label":["project=demo"],"label!":["keep"]}`. Every inclusion condition must match. A volume matching all exclusion conditions is protected. The response lists `VolumesDeleted` and reports `SpaceReclaimed` as zero because pruning deletes no data files. Each removal emits a volume `destroy` event.

Invalid filters return HTTP 400 before deletion. A scan exceeding 1,024 entries fails before deletion with HTTP 500. A later storage error can interrupt the operation after some removals. If this happens, list the remaining volumes before retrying.
