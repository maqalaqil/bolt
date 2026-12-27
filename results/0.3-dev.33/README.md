# Bolt dev.33 on Apple Silicon

**13 of 14 first requests passed.** All 14 environments eventually served the expected product. Lab 9 missed the eight-second deadline. That leaves the [first-response requirement](../../docs/releasing.md#check-the-first-response-in-all-14-environments) open.

| Check | Result |
| --- | ---: |
| Local EKS nodes ready | 14/14 |
| Tracked pods ready at the per-lab checks | 210/210 |
| Control routes returning HTTP 200 | 56/56 |
| First requests returning HTTP 200 with valid product data | 13/14 |
| Independent JSON checks after follow-up | 14/14 |
| Teardowns with no remaining containers, volumes or custom networks and all 13 checked ports released | 14/14 |

## What happened in lab 9

| Request | Result | Elapsed |
| --- | --- | ---: |
| First | Client timeout, no HTTP response | 8.008 s |
| Second | HTTP 502, upstream unavailable | 6.761 s |
| Third | HTTP 200, valid product | 0.122 s |

All four control requests succeeded and all 14 tracked pods were ready when checked. Application metrics showed slow upstream requests. The samples cannot establish the cause of the timeout. The [sequence report](arm64.json) retains every client attempt. A status of 0 with curl exit code 28 means the client timed out before it received a status code.

### Isolated repeat

In a [separate run of lab 9](isolated.json) on a fresh VM, the first request returned a valid product in 40 ms and the next in 16 ms. We used the same five runtime components, VM settings, build command and eight-second client deadline. The node had a two-CPU quota. After the first response, its cumulative counters showed throttling in 267 of 5,050 periods and zero out-of-memory events. The four sampled application containers showed no restarts. These counters came from the successful repeat only. The repeat does not change the 13/14 score.

On December 27, 2026, a [second isolated run](isolated-dec27.json) used the same dev.33 components, unmodified workload and eight-second deadline. The first connection took 0.159 ms. The first byte arrived after 102.216 ms and the valid response completed in 102.239 ms. The follow-up took 8.815 ms. All 14 pods, four controls, independent JSON check and teardown passed.

The Mac recorded no swap use in 204 samples during this run. Immediately after the request the node reported 67 throttled periods out of 10,327 since startup and no out-of-memory events. Neither isolated run reproduced the timeout. The cause remains open, and a new complete sequence is still required.

## Test conditions

- We ran the [published dev.33 Mac build](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.33) on December 23, 2026. The release commit was `dbc438ca9d2178514c8270a400081b97d1082cd0`, bundle build 3038. The ZIP had SHA-256 `f34ffc4fd276864930d5b91af01f6379018ea5ba073b85afc74c39f3c0ff2fb6`.
- The private test VM used four virtual CPUs, 8 GiB RAM and a 16 GiB disk. We granted [socket access](../../docs/macos.md#let-a-trusted-container-control-bolt) to trusted workloads for each test boot. Floci emulated EKS locally with K3s. These results cover local emulation on one Mac.
- We ran [`bolt jib -- ./lab up`](../../docs/macos.md#build-native-java-images-with-jib) one environment at a time, starting with 3, 5 and 12 and then the others in numerical order. All 42 sampled JVM executables were ARM64. The runner checked 2,314 tracked files against the same 14 private Git revisions before and after testing. The report omits private names, source, logs and payloads.
- Immediately after each successful launch, the client requested a product through the published ingress alongside four controls. Success required HTTP 200, product ID 1 and a nonempty SKU. The client sent no warm-up traffic. The workloads could generate traffic during startup. The runner recorded subsequent attempts and a separate JSON check before teardown.
- A Terraform registry failure and low host disk space interrupted setup. The disk guard stopped setup twice each in labs 6 and 13 and once each in labs 10 and 14, before any product requests. It also paused the runner between environments. One interrupted teardown left resources in the disposable VM, which we discarded. Including the initial registry failure, the sequence used ten test boots. The runner resumed from the incomplete environment each time. No client result was replaced. The host also ran other services, so these timings describe a single sequence under variable load.

## Other release checks

Separate port tests on this Mac completed 10,000 create, start and remove cycles on each of the `bridge` and `bolt-loopback` networks, with immediate port reuse. A PostgreSQL upgrade from dev.32 to dev.33 preserved a committed record through a process crash and an engine restart. A write to a restored backup left the upgraded store intact. Each test used a dedicated VM.

## Verify the evidence

From the repository root, run the following command against the app extracted from the release ZIP. Expect exit code 1 for the failed responses and totals. Omit `--app` to check only the report.

```sh
python3 -B scripts/check-lab-results.py results/0.3-dev.33/arm64.json --app /path/to/Bolt.app
```

The [platform checks](https://github.com/maqalaqil/bolt/actions/runs/51339130799) and [Mesh checks](https://github.com/maqalaqil/bolt/actions/runs/51339128978) passed at `e0c1be9`, which added verification after the release. Hosted CI does not run this private suite. The [stable release checklist](../../docs/releasing.md#stable-release-checks) also requires a complete seven-day log, a clean Mac download, signed Windows packages, first-time WSL setup and reboot on physical hardware, and independent security review.
