# Engineering roadmap

The first release targets trusted, short-lived Linux jobs. The acceptance tests below describe future work.

| Area | Current behavior | Next acceptance test |
| --- | --- | --- |
| Launch latency | Fresh containers and prewarmed fixed-command batches | Measure queue latency, complete lifecycle, peak memory and refill throughput at multiple concurrency levels on native x86-64 and arm64 |
| Images | Pull and validate with crane, optionally defer the full pull until first use | Start from a remote indexed layer before every byte arrives, verify chunk integrity and report bytes read by application readiness |
| Branches | Prepare a flattened snapshot, then share its digest | Add incremental capture, volume support and lifecycle management for unused layers |
| Compose | Run finite, dependency-ordered jobs with no external network | Start a web service, worker and database, verify one real HTTP response, then tear down ports and volumes |
| Resource controls | Enforce delegated cgroup v2 memory, CPU and task limits | Validate nested delegation, cancellation, crash recovery and sustained pressure |
| Engine API | Local subset for a single trusted client | Support simultaneous clients, streamed output, exec, events and conformance tests with the Docker client |
| macOS | SwiftUI client connects to a running Lima Linux VM | Test on physical Apple Silicon, profile file sharing, automate VM provisioning with explicit user consent, and package a signed application |
| Isolation | Namespaces, read-only procfs and capability removal | Independent review of runtime and archive handling, syscall policy, cancellation and host-resource limits before considering untrusted execution |
