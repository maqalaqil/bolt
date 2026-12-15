import json, os, subprocess, sys, threading, time
from pathlib import Path
import throughput as tp

# Keep the tested client, API paths, job bodies, serialization, worker pool,
# barriers, stats and ordering. Select the single diagnostic workload in memory.
tp.WORKLOADS = {'shell': tp.WORKLOADS['shell']}
clock = time.monotonic_ns
orig_sample, orig_call, orig_measure = tp.Engine.sample_ms, tp.Engine.call, tp.measure
samples = {}
block_no = 0
out = Path('/tmp/results')
def sample(client, body):
    client.trace = []
    ms = orig_sample(client, body)
    samples[id(body)] = (threading.get_ident(), client.trace)
    del client.trace
    return ms
def call(client, method, path, expected, body=None):
    if not hasattr(client, 'trace'):
        return orig_call(client, method, path, expected, body)
    t = clock()
    result = orig_call(client, method, path, expected, body)
    end = clock()
    action = 'remove' if method == 'DELETE' else path.rsplit('/',1)[-1].partition('?')[0]
    client.trace.append([action, t, end])
    return result
def measure(name, info, level, warmup, jobs):
    global block_no
    samples.clear()
    print('EIGHT_BEGIN', block_no, name, clock(), flush=True)
    before = clock()
    b = orig_measure(name, info, level, warmup, jobs)
    after = clock()
    print('EIGHT_END', block_no, name, after, flush=True)
    workers = {samples[id(body)][0]: i for i,body in enumerate(jobs[:level])}
    def records(bodies):
        result = []
        for body in bodies:
            worker, phases = samples[id(body)]
            result.append([workers[worker], phases])
        return result
    b.update(warmup_traces=records(warmup), traces=records(jobs), begin_ns=before, end_ns=after)
    print('EIGHT_RESULT', block_no, name, 'jobs/s', round(tp.summary([b])['jobs_per_sec'],1),
          'p99',round(tp.summary([b])['p99_ms'],3),'max', round(max(b['raw_ms']),3), flush=True)
    block_no += 1
    start = clock()
    time.sleep(.5)
    b['rest_ns'] = clock() - start
    return b

tp.Engine.sample_ms, tp.Engine.call, tp.measure = sample, call, measure
heartbeat = subprocess.Popen([sys.executable, '/bench/eight_heartbeat.py'])
try:
    for _ in range(500):
        if (out/'heartbeat-ready').exists():
            break
        if heartbeat.poll() is not None:
            raise RuntimeError('guest heartbeat did not start')
        time.sleep(.01)
    else:
        raise RuntimeError('guest heartbeat timeout')
    tp.main(sys.argv[1:])
finally:
    heartbeat.terminate()
    if heartbeat.wait(timeout=5) != 0:
        raise RuntimeError('guest heartbeat failed')
report = json.loads((out/'throughput.json').read_text())
report['guest_heartbeat'] = json.loads((out/'heartbeat.json').read_text())
report['diagnostic'] = 'Instrumented eight-client shell-only diagnostic with 500 ms rest. Separate from native scores.'
(out/'throughput.json').write_text(json.dumps(report, separators=(',',':')))
