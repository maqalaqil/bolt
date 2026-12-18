#!/usr/bin/env python3
"""First pause of a fresh container with 1, 20 and 200 processes, and the longest wait of another client meanwhile. Alternating order, every sample kept."""
import subprocess,time,statistics as st,sys,os,socket,json,tempfile,atexit
N=int(sys.argv[1]) if len(sys.argv)>1 else 200; W=tempfile.mkdtemp(prefix="limitsN-"); BOLT=os.environ["BOLT"]
I="public.ecr.aws/docker/library/alpine:3.22"; D="/var/run/docker.sock"; K="/run/kiri/docker.sock"; B=W+"/api.sock"
dk=lambda s,*a,**k: subprocess.run(["docker","-H","unix://"+s,*a],capture_output=True,text=True,check=True,**k).stdout
for s in(D,K):
    if subprocess.run(["docker","-H","unix://"+s,"image","inspect",I],capture_output=True).returncode: dk(s,"pull","-q",I)
c=dk(D,"create",I,"true").strip(); subprocess.run(["docker","export","-o",W+"/fs.tar",c],check=True); dk(D,"rm",c)
env=dict(os.environ,BOLT_HOME=W+"/store"); subprocess.run([BOLT,"import","alpine:limits",W+"/fs.tar"],env=env,check=True,stdout=subprocess.DEVNULL)
d=subprocess.Popen([BOLT,"serve","--socket",B],env=env,stdin=subprocess.DEVNULL)
atexit.register(lambda:(d.terminate(),d.wait(),subprocess.run([BOLT,"unshare","rm","-rf",W+"/store"],env=env),subprocess.run(["rm","-rf",W])))
while not os.path.exists(B): time.sleep(.01)
E={"bolt":(B,"alpine:limits"),"docker":(D,I),"kiri":(K,I)}
def series(cases,N,unit="ms"):
    for name,f in cases:
        r={e:[] for e in E}; L=list(E)
        for i in range(N):
            for e in L[i%3:]+L[:i%3]: r[e].append(f(e))
        for e,v in r.items():
            v.sort(); q=lambda p:v[min(N-1,int(N*p))]; print(f"{name:24} {e:7} n={N} median {st.median(v):7.2f} p95 {q(.95):7.2f} p99 {q(.99):7.2f} max {v[-1]:7.2f} {unit}",flush=True)

import http.client
class H(http.client.HTTPConnection):
    def __init__(self,s): super().__init__("x"); self.p=s
    def connect(self): self.sock=socket.socket(socket.AF_UNIX); self.sock.connect(self.p)
def req(s,m,p,b=None):
    h=H(s); h.request(m,"/v1.44"+p,json.dumps(b) if b is not None else None,{"Content-Type":"application/json"}); r=h.getresponse(); x=r.read(); h.close(); assert r.status<300,(s,m,p,r.status,x); return x

import threading
def once(e,count):
    s,i=E[e]; script=f"i=1; while [ $i -lt {count} ]; do sleep 300 & i=$((i+1)); done; exec sleep 300"
    c="/containers/"+json.loads(req(s,"POST","/containers/create",{"Image":i,"Cmd":["sh","-c",script],"HostConfig":{"NetworkMode":"none"}}))["Id"]
    req(s,"POST",c+"/start")
    while len(json.loads(req(s,"GET",c+"/top"))["Processes"])<count: time.sleep(.01)
    worst=[0.0]; stop=threading.Event(); ready=threading.Event()
    def other():
        while not stop.is_set():
            a=time.perf_counter(); req(s,"GET","/version"); worst[0]=max(worst[0],time.perf_counter()-a); ready.set()
    t=threading.Thread(target=other); t.start(); ready.wait(); worst[0]=0.0
    a=time.perf_counter(); req(s,"POST",c+"/pause"); took=time.perf_counter()-a; stop.set(); t.join()
    req(s,"POST",c+"/unpause"); req(s,"DELETE",c+"?force=true"); return took*1e3,worst[0]*1e3
for count in(1,20,200):
    r={e:[] for e in E}; L=list(E)
    for k in range(N):
        for e in L[k%3:]+L[:k%3]: r[e].append(once(e,count))
    for j,name in enumerate(("first pause","longest other wait")):
        for e in E:
            v=sorted(x[j] for x in r[e]); q=lambda p:v[min(N-1,int(N*p))]; print(f"{name+', '+str(count):26} {e:7} n={N} median {st.median(v):7.2f} p95 {q(.95):7.2f} max {v[-1]:7.2f} ms",flush=True)
