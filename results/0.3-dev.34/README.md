# Bolt dev.34 on Apple Silicon

**9 of 14 first requests passed.** Four environments recovered on retry. Lab 11 never returned the expected product during this sequence. The [first-response requirement](../../docs/releasing.md#check-the-first-response-in-all-14-environments) remains open.

| Check | Result |
| --- | ---: |
| Local EKS nodes ready | 14/14 |
| Tracked pods ready at the per-lab checks | 210/210 |
| Control routes returning HTTP 200 | 56/56 |
| First requests returning HTTP 200 with valid product data | 9/14 |
| Environments with a valid product and successful independent check by teardown | 13/14 |
| Clean teardowns with all 13 tested ports available again | 14/14 |

## Where requests failed

| Lab | First request | Subsequent requests in order |
| --- | --- | --- |
| 4 | 502 in 3.670 s | 200 in 0.145 s |
| 6 | 502 in 3.440 s | 200 in 0.112 s |
| 11 | Timeout after 8.003 s | Timeout after 8.009 s, 503 in 0.089 s, 503 in 0.609 s |
| 13 | 502 in 3.444 s | 502 in 3.194 s, 200 in 0.031 s |
| 14 | 502 in 4.805 s | 200 in 2.331 s |

Each 502 included an application response reporting an unavailable upstream service. In lab 11, the client connected both times but received no response bytes before the eight-second deadline. The [sequence report](arm64.json) records these timeouts as status 0 and curl exit 28. Lab 9, which [timed out on dev.33](../0.3-dev.33/), passed in 62 ms. The runs used a busy host under varying load. These observations cannot establish the cause of the failures or isolate the effect of a version change.

## Test conditions

- We ran the signed Apple Silicon build 3039 from [the dev.34 release commit](https://github.com/maqalaqil/bolt/commit/5a8cad3b48cfaea27a3fd20cd49eccec0e88bbb9) before the final Xcode export. The sequence used disposable VMs with four virtual CPUs, 8 GiB RAM and a 16 GiB disk. We enabled [engine socket access](../../docs/macos.md#let-a-trusted-container-control-bolt) for these trusted workloads. Floci emulated EKS locally with K3s.
- We ran [`bolt jib -- ./lab up`](../../docs/macos.md#build-native-java-images-with-jib) one environment at a time. The order of completed launches was 3, 5, 12, 1, 2, 4, 6, 7, 8, 9, 10, 11, 14, 13. Host sleep, download failures and low disk space interrupted some setups before any product request. We resumed across VM boots and kept every first response. All 42 sampled JVM executables were ARM64. We checked 2,314 tracked files against 14 pinned private revisions. The reports omit private names, logs and payloads.
- As soon as each launcher succeeded, we requested a product through the published ingress alongside four control requests. The test client sent no warm-up requests. The application could generate traffic during startup. A pass required HTTP 200, product ID 1 and a nonempty SKU. We waited five seconds before the follow-up, then ten and fifteen seconds before further retries if needed. We also checked the JSON independently. After teardown we checked for leftover containers, volumes and custom networks and tested port reuse.
- The [published Mac ZIP](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.34) has SHA-256 `966d7d078a4380744ac4a7f5ecf8536491212580ea4371ae932302f36db7a5cb`. Its guest, initramfs, kernel and CLI match the sequence. Xcode signed `BoltGuest` again during export. The helper digest differs. Both signatures verified, both helpers had the same entitlements and their code matched after stripping signatures from temporary copies.

## Verify the sequence

From the repository root, run the following command. Expect exit code 1 for the failed responses, independent check and totals.

```sh
python3 -B scripts/check-lab-results.py results/0.3-dev.34/arm64.json
```

Adding `--app` checks all five component hashes. Only the pre-export build matches this sequence. The published app will also report the helper mismatch. A complete passing sequence against the published app is still required.
