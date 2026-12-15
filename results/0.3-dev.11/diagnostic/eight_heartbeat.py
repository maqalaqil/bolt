import json, os, signal, time
from pathlib import Path
clock = time.monotonic_ns
root = Path('/tmp/results')
fd_dir = '/proc/' + os.environ['BOLT_SERVER_PID'] + '/fd/'
on = True
def stop(*args):
    global on
    on = False
signal.signal(signal.SIGTERM, stop)
ticks = []
while on:
    t = clock()
    total = net = None
    if len(ticks) % 4 == 0:
        fds = os.listdir(fd_dir)
        total = len(fds)
        net = 0
        for fd in fds:
            try:
                net += os.readlink(fd_dir + fd).startswith('net:[')
            except FileNotFoundError:
                pass
    if not ticks:
        (root/'heartbeat-ready').touch()
    cost = clock() - t
    ticks.append([t, cost, total, net])
    time.sleep(max(.0005, .004 - cost/1e9))
(root/'heartbeat.json').write_text(json.dumps(ticks, separators=(',',':')))
