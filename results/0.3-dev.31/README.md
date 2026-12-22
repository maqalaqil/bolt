# Mac integration results for Bolt dev.31

The [published Apple Silicon build](https://github.com/maqalaqil/bolt/releases/tag/v0.3.0-dev.31) returned valid product data on **14 of 14 first requests in the confirmation run** on December 22, 2026. An earlier sequence on the same Mac passed **12 of 14**. The two environments that initially returned HTTP 502 recovered on the next request. No engine or lab code changed between sequences.

| Sequence | First requests | Follow-ups | Pods ready | Clean teardowns |
| --- | ---: | ---: | ---: | ---: |
| [Initial](mac-labs.json) | 12/14 | 14/14 | 210/210 | 14/14 |
| [Confirmation](confirmation.json) | 14/14 | 14/14 | 210/210 | 14/14 |

In the confirmation run the median first response took 38 ms. The longest took 1.70 seconds. These are application requests on a single Mac with varying background activity. The earlier failures remain open for the [stable release review](../../docs/releasing.md#check-the-first-response-in-all-14-environments).

## What ran

- Release commit `7d754faaa2a61d2664f185fe41a1793e2a6f2f9d`, Mac build 3036. The app archive has SHA-256 `3c412a83b028fb8cd0b270ddf28e4fa054f7e68ab4e6a10fab0611bf10fe7d8f`.
- A dedicated Bolt VM with four virtual CPUs, 8 GiB RAM and a 16 GiB disk. The test engine granted [socket access](../../docs/macos.md#let-a-trusted-container-control-bolt) for each test boot. The main database engine was separate. Floci provided local EKS emulation. No hosted EKS cluster was tested.
- One environment at a time, using [`bolt jib -- ./lab up`](../../docs/macos.md#build-native-java-images-with-jib). All 42 Java executable samples in each sequence were ARM64. Both sequences used the same 14 private Git revisions. The runner verified all 2,314 tracked files before and after each sequence. The published report omits their names, source and response bodies.
- The tester requested a product immediately after the launcher exited successfully. It checked for HTTP 200, product ID 1 and a SKU. Four control requests ran in parallel. A follow-up and an independent JSON check ran separately. The applications generated their own traffic during startup.

## Interruptions and scope

During the initial sequence, lab 10 needed a new start after Helm timed out fetching a chart from GitHub. No application request was possible on that attempt. The runner paused before lab 14 for disk space. The sequence used three engine boots. The confirmation sequence ran each lab once. Low disk space interrupted the runner between labs after 9, 10, 12 and 13 completed environments. The runner discarded the empty test VM after each pause and continued with the next lab, for five test boots in total. All earlier responses stayed in the report. This does not establish continuous operation on a single boot.

## Readiness and recovery

In each sequence all 14 local nodes were Ready at the checks. The database and cache were available, and 210 of 210 tracked pods were ready across the snapshots. All 56 control requests in each sequence returned HTTP 200. After each completed run, the test engine had no remaining lab containers, volumes or custom networks. The runner could bind all 13 checked ports again.

| Lab | First request | Follow-up | Two-lab repeat | Confirmation first request |
| --- | --- | --- | --- | --- |
| 3 | 502 in 3.765 s | 200 in 1.368 s | 200 in 0.636 s | 200 in 0.288 s |
| 11 | 502 in 3.297 s | 200 in 0.013 s | 502 in 3.195 s | 200 in 0.024 s |

The storefront reported that its upstream service was unavailable. It has a three-second read timeout. On the repeat of lab 11, the upstream service recorded a maximum successful request time of 5.12 seconds while the database pool recorded zero timeouts. These are aggregate measurements. They do not identify the cause of a particular failed request. The [earlier 14/14 result](../fd7704e/) was a separate source-build trial.

Between the two complete sequences, a [two-lab repeat](repeat.json) passed lab 3 and reproduced the 502 in lab 11. An [isolated run of lab 11](isolated.json) passed in 113 ms. Neither diagnostic run contributes to the confirmation score.

## Verify the records

Run both commands from the repository root. The first succeeds. The second reports the first-response failures in labs 3 and 11.

```sh
python3 scripts/check-lab-results.py results/0.3-dev.31/confirmation.json
python3 scripts/check-lab-results.py results/0.3-dev.31/mac-labs.json
```
