# Inspect a Bolt server

Start [the local API](api.md#run-a-job), then point the Docker CLI at its private Unix socket. This keeps your current Docker context unchanged.

```bash
socket="${BOLT_HOME:-$HOME/.local/share/bolt}/run/bolt.sock"
docker -H "unix://$socket" info
docker -H "unix://$socket" info --format '{{.ContainersRunning}} running, {{.ContainersStopped}} stopped, {{.Images}} images'
curl --fail --silent --show-error --unix-socket "$socket" http://localhost/v1.44/info
```

Both `GET /info` and `GET /v1.44/info` accept no query parameters or request body. The response describes this Bolt server.

- `Containers` counts records in this server’s job table. `ContainersStopped` includes created jobs awaiting their first start and exited jobs still retained. Bolt reports zero paused jobs. Standby workers and exec processes do not count as containers.
- `Images` counts distinct materialized image IDs using the same scan as `GET /images/json`. Multiple tags can share an ID. Discovery never starts a pull or walks a root filesystem. Invalid references, more than 256 tags or over 2 MiB of references return HTTP 500 to avoid presenting partial counts.
- `ServerVersion` is the Bolt version. `OSType`, `Architecture` and `KernelVersion` describe the Linux runtime. `NCPU` and `MemTotal` give the online CPU count and physical memory in bytes reported by Linux. In a VM these values describe the guest. Job limits can be lower. Unavailable measurements are omitted.

Bolt uses overlay filesystems for writable jobs and reports Swarm as inactive. The API omits the hostname, daemon ID, storage path, registry configuration and image settings. Docker clients may render empty or zero defaults for omitted fields. Use the raw response above to see exactly which fields Bolt supplied.
