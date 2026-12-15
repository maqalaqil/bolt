# Engineering roadmap

The first release targets trusted, short-lived Linux jobs. The acceptance tests below describe future work.

| Area | Current behavior | Next acceptance test |
| --- | --- | --- |
| Launch latency | Fresh containers, parallel single-use pools and API concurrency trials | Measure queue latency, complete lifecycle, peak memory and refill throughput at multiple concurrency levels on native x86-64 and arm64 |
| Images | Pull and validate with crane, optionally defer the full pull until first use | Start from a remote indexed layer before every byte arrives, verify chunk integrity and report bytes read by application readiness |
| Branches | Prepare a flattened snapshot, then share its digest | Add incremental capture, volume support and lifecycle management for unused layers |
| Compose | Run finite, dependency-ordered jobs with no external network | Start a web service, worker and database, verify one real HTTP response, then tear down ports and volumes |
| Resource controls | Enforce delegated cgroup v2 memory, CPU and task limits | Validate nested delegation, cancellation, crash recovery and sustained pressure |
| Engine API | Concurrent local clients, wait and stop, read-only roots and resource limits | Separate slow registry work from the event loop, then add streamed output, exec, events and Docker client conformance tests |
| macOS | Local Apple Silicon app for offline Alpine jobs or a running Lima Linux VM | Validate more kernel versions, profile repeated VM launches, then add Developer ID signing and notarization |
| Isolation | Namespaces, read-only procfs and capability removal | Independent review of runtime and archive handling, syscall policy, cancellation and host-resource limits before considering untrusted execution |
