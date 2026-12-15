# Engineering roadmap

Bolt targets trusted jobs and local services. The [working web stack](../examples/stack/) exercises the current boundary. The next column lists tests for expanding it.

| Area | Current behavior | Next acceptance test |
| --- | --- | --- |
| Launch latency | Fresh containers, parallel pools and atomic process handles with clone3 where available | Measure queue latency, complete lifecycle, peak memory and refill throughput at multiple concurrency levels on native x86-64 and arm64 |
| Images | Pull and validate with crane, optionally defer the full pull until first use | Start from a remote indexed layer before every byte arrives, verify chunk integrity and report bytes read by application readiness |
| Branches | Prepare a flattened snapshot, then share its digest | Add incremental capture and garbage collection without changing live references |
| Dockerfiles | Build with BuildKit and retain startup defaults across pulls, clones and snapshots | Support non-root image users with verified UID and GID mappings and correct file ownership |
| Storage | Directory binds and persistent named volumes | Validate ownership mapping and backup and restore with a running migration workload |
| Compose | Gate startup on health checks, retry a failed service, inspect it with interactive exec and retain SQLite data | Run a separate database server with service DNS, private bridge networking, health checks and graceful shutdown |
| Networking | One project bridge, service DNS, localhost TCP publishing and opt-in outbound IPv4 | Test multiple named networks, network aliases and per-service membership without leaking routes or DNS records |
| Resource controls | Enforce delegated cgroup v2 memory, CPU and task limits | Validate nested delegation, cancellation, crash recovery and sustained pressure |
| Engine API | Docker CLI named detached runs, rename, filtered ps, exec with piped input, inspect, wait, bounded logs and removal | Add TTY sessions, attach, live logs and events with client conformance tests |
| macOS | Standalone Apple Silicon guest, session history and optional Lima connection | Test a signed and notarized download on clean Macs and qualify repeated VM launches |
| Isolation | Namespaces, read-only procfs and capability removal | Independent review of runtime and archive handling, syscall policy, cancellation and host-resource limits before considering untrusted execution |
