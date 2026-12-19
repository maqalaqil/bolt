# Excluded experiment f0c14f8

[This candidate](https://github.com/maqalaqil/bolt/commit/f0c14f858bacbd1509e2b5d5c003869b9a97a4fa) enlarged the loopback worker reserve to 32 and used up to 256 closing threads on the first forced drain. It regressed shell latency and failed the existing post-block descriptor check. We excluded this entire candidate from the scored results and restored the smaller worker pool and initial drain.

The [first fixed Kiri trial](fixed/source-kiri-1/throughput.json) recorded 13 Bolt descriptors before the single-client shell block and 15 after the idle interval. The allowed increase is one. The network descriptor count returned to zero. This snapshot cannot tell whether the two extra descriptors would remain open indefinitely.

These are the unmodified measurement files for all 21 machines, including the failed block. Reproduce the exclusion from this directory with `python3 -B check-rejection.py`. Check the [file hashes](SHA256SUMS) with `shasum -a 256 -c SHA256SUMS`.

[Fixed run](https://github.com/maqalaqil/bolt/actions/runs/50450520417) · [Independent repeat](https://github.com/maqalaqil/bolt/actions/runs/50450524328) · [Paired diagnostics](https://github.com/maqalaqil/bolt/actions/runs/50450528808)
