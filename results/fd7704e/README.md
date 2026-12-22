# First requests with native Java images on Apple Silicon

On December 21, 2026, all 14 local Floci environments returned HTTP 200 and valid product data on the first test request with [native ARM64 Jib builds](../../docs/macos.md#build-native-java-images-with-jib). The previous run using the default Jib build passed 11 of 14. These are observations from one Mac and one complete sequence per build mode. They describe a development build. The [dev.30 results](../0.3-dev.30/) cover the published package.

| Previously failing lab | Default build | ARM64 build |
| --- | ---: | ---: |
| 3 | 502 in 3.340 s | 200 in 0.753 s |
| 5 | 502 in 3.120 s | 200 in 0.164 s |
| 12 | 502 in 3.674 s | 200 in 0.015 s |

## What changed

The default build produced x86-64 Java images. A diagnostic run showed the JVM under Rosetta. Increasing the outer VM to 10 CPUs and 12 GiB still produced initial 502s in labs 3 and 5. The local Kubernetes node retained its two-CPU quota. The application reported an unavailable upstream. These responses alone do not establish a forwarding or networking fault in Bolt.

For the full comparison, both runs used 4 virtual CPUs, 8 GiB RAM and a 16 GiB disk. The second run started with a fresh engine and used `bolt jib -- ./lab up`. The new Mac CLI set `-Djib.from.platforms=linux/arm64` for Maven Jib 3.5.2. The base image supported both architectures. All 42 sampled Java executables inside the running workloads were ARM64. No lab source, health check, CPU quota, application timeout or request path changed. A source check compared 2,314 tracked files across the 14 lab revisions before and after the sequence.

## Method and scope

- The Mac test bundle was locally signed. The [CLI at fd7704e](https://github.com/maqalaqil/bolt/commit/fd7704e025aa700828872b98f85b0407df846b3e) had SHA-256 `4bb850018f6b7d7c84b1596aa657c53cb5e0c7fa89de967d7459cf938238d957`. The guest, helper and initramfs digests in the two reports match. The desktop layer came from 2534dae. This was a development test of the CLI and its guest.
- The private suites used a disposable Bolt VM with [engine socket access](../../docs/macos.md#let-a-trusted-container-control-bolt) for trusted sibling containers. Floci emulated EKS locally using K3s. No hosted AWS cluster was tested.
- The ARM64 sequence ran 3, 5 and 12 first, then the other labs in numerical order. Each lab ran once in that sequence. The earlier baseline resumed at lab 12 after a Terraform registry timeout before an application request could be made. The native sequence needed no restart.
- Immediately after the launcher exited successfully, the first client request went through the published ingress alongside four independent control requests. The eight-second client deadline was unchanged. Success required HTTP 200, a JSON product with the expected ID and a nonempty SKU. The suite can generate its own traffic during startup. “First” means the first external test request after launch. The test added no warm-up requests or readiness delay.
- A separate follow-up request and independent JSON check passed in all 14 environments. A successful follow-up never changes the first score. The median first response was 131 ms and the longest was 1.377 s in the native sequence.
- Both runs recorded 14 ready nodes, 209 of 209 tracked pods ready across snapshots, 56 successful control responses and 14 clean teardowns. Individual pod counts can differ across snapshots. After each teardown the runner checked for leftover containers, volumes and custom networks and rebound all 13 published ports.
- The reports omit private lab names, application logs and response bodies. Identifiers are stable across both files. The execution order, background traffic and caches can affect timing. These measurements do not promise a latency bound or automatic improvement for an existing x86-64 image.

## Check the data

Run from the repository root. The [native report](arm64.json) passes the [release check](../../scripts/check-lab-results.py). The [baseline](baseline.json) should fail for runs 3, 5 and 12.

```sh
python3 -B scripts/check-lab-results.py results/fd7704e/arm64.json
```
