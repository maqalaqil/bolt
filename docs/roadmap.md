# Engineering roadmap

The first release targets trusted, short-lived Linux jobs. The acceptance tests below describe future work.

| Area | Current behavior | Next acceptance test |
| --- | --- | --- |
| Launch latency | Fresh containers, parallel single-use pools and API concurrency trials | Measure queue latency, complete lifecycle, peak memory and refill throughput at multiple concurrency levels on native x86-64 and arm64 |
| Images | Pull and validate with crane, optionally defer the full pull until first use | Start from a remote indexed layer before every byte arrives, verify chunk integrity and report bytes read by application readiness |
| Branches | Prepare a flattened snapshot, then share its digest | Add incremental capture, volume support and lifecycle management for unused layers |
| Compose | Run finite, dependency-ordered jobs with no external network | Start a web service, worker and database, verify one real HTTP response, then tear down ports and volumes |
| Resource controls | Enforce delegated cgroup v2 memory, CPU and task limits | Validate nested delegation, cancellation, crash recovery and sustained pressure |
| Engine API | Concurrent job control and bounded background image pulls | Add streamed output, exec, events and Docker client conformance tests |
| macOS | Standalone Apple Silicon guest, session history and optional Lima connection | Test a signed and notarized download on clean Macs and qualify repeated VM launches |
| Isolation | Namespaces, read-only procfs and capability removal | Independent review of runtime and archive handling, syscall policy, cancellation and host-resource limits before considering untrusted execution |
