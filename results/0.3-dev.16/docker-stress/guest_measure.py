import os, sys, time
import throughput as tp
from pathlib import Path

original = tp.measure
fds = Path('/proc') / os.environ['BOLT_SERVER_PID'] / 'fd'
def observe():
    names = []
    for fd in fds.iterdir():
        try:
            names.append(os.readlink(fd))
        except FileNotFoundError:
            pass
    return {'fds': len(names), 'network_fds': sum(p.startswith('net:[') for p in names)}

def measured(name, info, level, warmup, jobs):
    before = observe()
    result = original(name, info, level, warmup, jobs)
    after = observe()
    start = time.monotonic_ns()
    time.sleep(.5)
    rest = time.monotonic_ns() - start
    idle = observe()
    result.update(bolt_before=before, bolt_after=after, bolt_idle=idle, idle_ns=rest)
    s = tp.summary([result])
    print(f"BLOCK {name} lanes={level} n={s['count']} jobs/s={s['jobs_per_sec']:.1f} "
          f"p99={s['p99_ms']:.3f} max={max(result['raw_ms']):.3f} "
          f"bolt_fds={before['fds']}/{after['fds']}/{idle['fds']}", flush=True)
    return result

tp.measure = measured
tp.main(sys.argv[1:])
