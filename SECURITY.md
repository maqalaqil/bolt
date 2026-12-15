# Security policy

Report a security concern using [GitHub private vulnerability reporting](https://github.com/maqalaqil/bolt/security/advisories/new). Give the Bolt version or commit, operating system, CPU architecture, kernel, the affected command or endpoint and the impact. Remove credentials, customer content and private paths. Keep security reports out of public issues.

## Supported use

The current release candidate on `master` is the maintained version. The project has no long-term support branch. Report regressions against the latest candidate. Security fixes and upgrade instructions will be recorded in the changelog and, where appropriate, a GitHub advisory.

Use Bolt with trusted images, job definitions and callers on a dedicated unprivileged Linux account. Review dependencies and validate the provenance of every archive before import. Pin registry content by digest. The runtime has not received an independent isolation audit. Do not offer it as an internet-facing execution service or a sandbox for hostile code.

- A client with the Unix socket can launch jobs, access every local image and stop other jobs. Keep the socket and store in private directories owned by the runtime account. Never proxy the API to a network listener.
- Bolt does not set CPU, process or memory quotas by default. Configure [delegated limits](docs/limits.md) and limit the service account at the host level. Bound job lifetime with a supervisor. Do not run the daemon as root.
- Use read-only roots when possible. Network namespaces isolate job payloads. Registry operations and setup tools use the host network and host credentials.
- The desktop built-in guest has no host shares or network and is destroyed after each job. Its Linux kernel, userland and virtualization stack are still part of the trust boundary. Rebuild with reviewed, updated guest inputs when fixes are available.
- Never paste secrets into jobs. Scripts and output may appear in process arguments, terminal logs, memory or the clipboard. The desktop session keeps up to 20 runs in memory unless history is disabled.

The [operations guide](docs/operations.md) covers verification, upgrades, shutdown and recovery.
