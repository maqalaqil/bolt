# Excluded experiment bda5598

[This build](https://github.com/maqalaqil/bolt/commit/bda55988a26c6cc9d2b39f28dbf77e69ddaa5402) waited for a forced mount drain before requesting extra directory syncs. It introduced new shell latency spikes. We preserved all 21 runner artifacts and excluded this build from headline scores.

In the [first repeat against Kiri Lite](repeat/source-kiri-1/throughput.json), Bolt held 13 open descriptors before the single-client shell block and 15 after the idle period. The allowed increase is one. No network descriptors remained. This was the only failure in 192 checks. It does not establish a permanent leak.

Run `python3 -B check-rejection.py` here to reproduce the exclusion. The [local VM results](long-stream.txt) and [individual timings](mac-times.json) are diagnostic only. The Mac import test also hit a separate broken upload path, corrected in [6834414](https://github.com/maqalaqil/bolt/commit/6834414).

[Fixed run](https://github.com/maqalaqil/bolt/actions/runs/50459476110) · [Independent repeat](https://github.com/maqalaqil/bolt/actions/runs/50459479798) · [Paired diagnostic](https://github.com/maqalaqil/bolt/actions/runs/50459483448)
