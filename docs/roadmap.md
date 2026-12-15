# Engineering roadmap

Bolt targets trusted jobs and local services. The [working web stack](../examples/stack/) exercises the current boundary. The next column lists tests for expanding it.

| Area | Current behavior | Next acceptance test |
| --- | --- | --- |
| Launch latency | Fresh containers, parallel pools and atomic process handles with clone3 where available | Measure queue latency, complete lifecycle, peak memory and refill throughput at multiple concurrency levels on native x86-64 and arm64 |
| Images | Pull and validate with crane, optionally defer the full pull until first use | Start from a remote indexed layer before every byte arrives, verify chunk integrity and report bytes read by application readiness |
| Branches | Prepare a flattened snapshot, then share its digest | Add incremental capture and garbage collection without changing live references |
| Dockerfiles | Build with BuildKit and retain startup defaults across pulls, clones and snapshots | Support non-root image users with verified UID and GID mappings and correct file ownership |
| Storage | Directory binds and persistent named volumes | Validate ownership mapping and backup and restore with a running migration workload |
| Compose | Gate startup on health checks, retry a failed service, inspect it with interactive exec and stop services with a shared deadline | Run a separate database server with service DNS, private bridge networking, health checks and graceful shutdown |
| Networking | One project bridge, DNS aliases, fixed or automatic localhost TCP ports and opt-in outbound IPv4 | Test multiple named networks and per-service membership without leaking routes or DNS records |
| Resource controls | Enforce delegated cgroup v2 memory, CPU and task limits | Validate nested delegation, cancellation, crash recovery and sustained pressure |
| Engine API | [Docker Compose discovery](compatibility.md), Docker run and exec, [container labels and discovery filters](api.md#find-containers-by-label), live logs and events, graceful stop, local volumes, granted directory mounts and private loopback TCP publishing | Run a multi-service Docker Compose project through the socket with network, image, health, volume label and dependency APIs |
| macOS | Managed Apple Silicon VM with image import and detached containers, optional disposable jobs and Lima connections | Test a Developer ID signed and notarized download on clean Macs and check additional Lima guest distributions |
| Linux and Windows desktop | [Desktop installers](desktop.md) for Ubuntu on x86-64 and ARM64 and for Windows x64 with automatic WSL 2 guest provisioning, an offline starter, image import and guarded container controls | Verify physical Windows machines through WSL elevation, restart and recovery and test more Linux desktops. Review dependency redistribution and sign the Windows build |
| Isolation | Namespaces, read-only procfs and capability removal | Independent review of runtime and archive handling, syscall policy, cancellation and host-resource limits before considering untrusted execution |
