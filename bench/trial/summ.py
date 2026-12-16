import json,sys
for d in sys.argv[1:]:
    t=json.load(open(d+'/throughput.json')); print('##',d)
    print('| job | clients | engine | jobs/s | median ms | p95 | p99 | max |\n|---|---|---|---|---|---|---|---|')
    raw={}
    for b in t['blocks']: raw.setdefault((b['workload'],b['level'],b['engine']),[]).extend(b['raw_ms'])
    for r in sorted(t['results'],key=lambda r:(r['workload'],r['level'],r['engine'])):
        k=(r['workload'],r['level'],r['engine'])
        print('| %s | %d | %s | %.0f | %.2f | %.2f | %.2f | %.2f |'%(*k,r['jobs_per_sec'],r['median_ms'],r['p95_ms'],r['p99_ms'],max(raw[k])))
