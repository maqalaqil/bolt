#!/usr/bin/env python3
"""Where the cost of a cgroup per container goes: the core benchmark's sustained load (bench/throughput.py, unchanged functions) on BASE, a byte copy of BASE and BOLT."""
import os,sys,subprocess,tempfile,time,shutil,atexit,tarfile
from contextlib import closing
G=os.path.expanduser("~/gates/limits"); sys.path.insert(0,G+"/src/bench")
import api_control,throughput as t
W=tempfile.mkdtemp(prefix="limitsN-"); BOLT=os.environ["BOLT"]; BASE=os.environ["BASE"]; env=dict(os.environ,BOLT_HOME=W+"/store")
shutil.copy2(BOLT,W+"/bolt-copy"); P={"base":BOLT,"control":W+"/bolt-copy","new":BOLT,"helper":BOLT,"no join":BOLT}; D=[]; SETS={"base":"BOLT_TRIAL_OFF","control":"BOLT_TRIAL_OFF","helper":"BOLT_TRIAL_HELPER","no join":"BOLT_TRIAL_NO_JOIN"}
atexit.register(lambda:([(d.terminate(),d.wait()) for d in D],subprocess.run([BOLT,"unshare","rm","-rf",W+"/store"],env=env),subprocess.run(["rm","-rf",W])))
I="public.ecr.aws/docker/library/alpine:3.22"
for _ in range(6):
    r=subprocess.run(["docker","create",I,"true"],capture_output=True,text=True)
    if r.returncode==0: break
    print("docker create:",r.stderr.strip(),flush=True); time.sleep(10)
c=r.stdout.strip()
subprocess.run(["docker","export","-o",W+"/fs.tar",c],check=True); subprocess.run(["docker","rm",c],check=True,stdout=subprocess.DEVNULL)
subprocess.run([BOLT,"import",t.IMAGE,W+"/fs.tar"],env=env,check=True,stdout=subprocess.DEVNULL)
S={}
for i,(e,p) in enumerate(P.items()):
    S[e]=f"{W}/{i}.sock"; D.append(subprocess.Popen([p,"serve","--socket",S[e]],env=dict(env,**{SETS[e]:"1"}) if e in SETS else env,stdin=subprocess.DEVNULL))
    while not os.path.exists(S[e]): time.sleep(.01)
O={"docker":"/var/run/docker.sock","kiri":"/run/kiri/docker.sock"}
for e,s in O.items():
    subprocess.run(["docker","-H","unix://"+s,"import",W+"/fs.tar",t.IMAGE],check=True,stdout=subprocess.DEVNULL); S[e]=s
time.sleep(1); check=t.Engine.check; t.Engine.check=lambda self,name: check(self,name if name in O else "bolt")
def busy(): v=[int(x) for x in open("/proc/stat").readline().split()[1:]]; return (v[0]+v[1]+v[2]+v[5]+v[6])*10000   # microseconds
runs,repeats=int(sys.argv[1]),int(sys.argv[2]); L=list(P); info={}
for e in L+list(O):
    with closing(t.Engine(S[e])) as x: info[e]=t.inspect(x,e)
for phase,level in enumerate((1,2,4,8)):
    for idx,w in enumerate(t.WORKLOADS):
        B={e:[] for e in S}; C={e:0 for e in S}
        for r in range(repeats):
            n=f"{os.urandom(4).hex()}-{level}-{r}"; warm=t.bodies(w,n+"-w",level); jobs=t.bodies(w,n,runs); f=(phase+idx+r)%len(L)
            for e in L[f:]+L[:f]+(list(O) if r<6 else []): b=busy(); B[e].append(t.measure(e,info[e],level,warm,jobs)); C[e]+=busy()-b
        for e in S:
            r=sorted(t.summary([n])["jobs_per_sec"]/t.summary([o])["jobs_per_sec"]-1 for n,o in zip(B[e],B["base"]))
            s=t.summary(B[e]); print(f"{w:5} clients={level} {e:14} n={s['count']} {s['jobs_per_sec']:8.1f} jobs/s median {s['median_ms']:.3f} p95 {s['p95_ms']:.3f} p99 {s['p99_ms']:.3f} ms, CPU {C[e]/(len(B[e])*(runs+level)):.0f} us per container, throughput against base per round: median {100*r[len(r)//2]:+.1f}% from {100*r[0]:+.1f}% to {100*r[-1]:+.1f}%",flush=True)
