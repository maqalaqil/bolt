# Security policy

Report a security concern using [GitHub private vulnerability reporting](https://github.com/maqalaqil/bolt/security/advisories/new). Give the Bolt version or commit, operating system, CPU architecture, kernel, the affected command or endpoint and the impact. Remove credentials, customer content and private paths. Keep security reports out of public issues.

## Supported use

The development branch `master` contains the latest fixes. The published 0.2.0-rc.2 candidate predates the service and mount features. The project has no long-term support branch. Report regressions against the latest candidate. Security fixes and upgrade instructions will be recorded in the changelog and, where appropriate, a GitHub advisory.

Use Bolt with trusted images, job definitions and callers on a dedicated unprivileged Linux account. Review dependencies and validate the provenance of every archive before import. Pin registry content by digest. The runtime has not received an independent isolation audit. Do not offer it as an internet-facing execution service or a sandbox for hostile code.

- A client with the API socket can launch jobs, run commands in live containers, supply input to open stdin streams, resize terminals, access every local image and signal other jobs. Socket access also reveals job arguments, image and job environment values, and captured logs. Keep the socket and store in private directories owned by the runtime account. Never proxy the API to a network listener.
- Anyone who can reach a supervisor’s private control socket can run commands inside that project, including reading its environment and changing writable volumes. Keep `BOLT_HOME` private. Exec shares the running job’s namespaces, read-only settings, capability restrictions and cgroup budget. Use fresh jobs for tasks requiring independent filesystems or process isolation.
- Treat probe commands as executable code with access to the service’s environment and writable data. Review retry policies for repeated external effects. Interactive exec connects a private pseudoterminal to your terminal. Only use it with trusted software and output.
- Bolt does not set CPU, process or memory quotas by default. Configure [delegated limits](docs/limits.md) and limit the service account at the host level. Bound job lifetime with a supervisor. Do not run the daemon as root.
- Use read-only roots when possible. Network namespaces isolate job payloads. Registry operations and setup tools use the host network and host credentials.
- Inspect image defaults before use. An image entrypoint still runs when you replace only the arguments. Use `--entrypoint` to choose a replacement executable. Tags, clones and snapshots retain image environment values. An unsupported image user prevents execution.
- Review Dockerfiles, build contexts, Compose files and mounts as executable input. A trusted external BuildKit daemon controls the build environment. It may use network and registry credentials outside Bolt's runtime restrictions. Exclude private files and avoid secrets in build arguments.
- A writable bind grants the payload the caller's write access to real files. Even read-only directories can disclose sensitive files or expose live sockets. Use a dedicated workspace. Never share the Bolt store, home directory or daemon sockets. Named volumes retain data after removal of a job or project.
- Published TCP listeners are reachable by other users on the same Linux host. Require application-level authorization where needed. Loopback services share a port space. Members of one [project bridge](docs/networking.md) can reach each other directly on every listening port. Outbound mode allows access to networks reachable by the host, including private services. Use trusted iproute2 and slirp4netns installations and a controlled PATH. Use separate projects for separate trust boundaries. Keep per-project control directories private.
- Stop services before backing up the store. The CLI, Compose and Docker API allow one second for graceful shutdown by default. PID 1 needs a signal handler. A forced stop or an expired deadline can interrupt in-flight writes. Configure application-level durability and recovery.
- The desktop built-in guest has no host shares or network and is destroyed after each job. Its Linux kernel, userland and virtualization stack are still part of the trust boundary. Rebuild with reviewed, updated guest inputs when fixes are available.
- Never paste secrets into jobs. Scripts and output may appear in process arguments, terminal logs, memory or the clipboard. The desktop session keeps up to 20 runs in memory unless history is disabled.

The [operations guide](docs/operations.md) covers verification, upgrades, shutdown and recovery.
