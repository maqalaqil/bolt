#!/usr/bin/env python3
"""LoadBalancer service on localhost: Bolt, a byte copy of Bolt (control) and Kiri. usage: BOLT=/path/bolt bench-lb.py ROUNDS
Each round, for each engine in rotating order (only one cluster exists at a time): new cluster, nginx deployment,
`kubectl expose --type LoadBalancer --port P`, then from the host:
  lb ready   seconds from expose until http://127.0.0.1:P/ serves nginx's page
  new conn   one GET per new TCP connection, NEW samples (ms per request)
  keepalive  GETs on one kept connection, KEEP samples (ms per request)
  bulk       MB/s of one 64 MiB download (file made in the pod), 3 samples
Every sample is kept. The control pair has to agree within 5 % at the median and 15 % at p99."""
import http.client,json,os,shutil,statistics as st,subprocess,sys,tempfile,time
N=int(sys.argv[1]); BOLT=os.environ["BOLT"]; TAG=os.environ.get("TAG","v1.37.3-k3s1"); IMG="docker.io/rancher/k3s:"+TAG
WEB=os.environ.get("WEB","public.ecr.aws/docker/library/nginx:alpine"); NEW=int(os.environ.get("NEW","400")); KEEP=int(os.environ.get("KEEP","2000"))
W=tempfile.mkdtemp(prefix="compose-lb-",dir=os.path.expanduser("~")); KS="unix:///run/kiri/docker.sock"
shutil.copy(BOLT,W+"/bolt-copy")
def bolt(name,binary,port,lb): return dict(cmd=[binary,"k8s"],start=["start","--port",str(port)],delete=["delete","--force"],context="bolt",lb=lb,env=dict(os.environ,BOLT_HOME=f"{W}/{name}",KUBECONFIG=f"{W}/{name}.yaml"))
E={"bolt":bolt("bolt",BOLT,26443,26080),"copy":bolt("copy",W+"/bolt-copy",26444,26081)}
if os.environ.get("KIRI","1")=="1": E["kiri"]=dict(cmd=["kiri","k8s"],start=["start"],delete=["delete"],context="kiri",lb=26082,env=dict(os.environ,KIRI_SOCKET="/run/kiri/docker.sock",KUBECONFIG=W+"/kiri.yaml",HOME=W))
def sh(*c,env=None):
    r=subprocess.run(c,env=env,capture_output=True,text=True,timeout=400)
    if r.returncode: raise SystemExit(f"{c}: {r.returncode} {r.stdout[-400:]} {r.stderr[-800:]}")
    return r.stdout
def kubectl(e,*a): return subprocess.run([W+"/kubectl","--context",E[e]["context"],"--request-timeout=5s",*a],env=E[e]["env"],capture_output=True,text=True)
def get(port,path="/",conn=None):
    c=conn or http.client.HTTPConnection("127.0.0.1",port,timeout=3); c.request("GET",path); r=c.getresponse(); body=r.read()
    if not conn: c.close()
    return r.status,body
def page(port):
    try: return get(port)[0]==200
    except OSError: return False
def until(f,what,limit=240):
    end=time.time()+limit
    while not f():
        if time.time()>end:
            e=what.split()[0]
            for a in (["get","pods,svc","-A","-o","wide"],["get","events","-A","--sort-by=.lastTimestamp"]):
                r=kubectl(e,*a); print("DIAG",*a,"\n",r.stdout[-3000:],r.stderr[-500:],flush=True)
            raise SystemExit("timeout: "+what)
        time.sleep(.02)
out={}
def add(e,k,v): out.setdefault(k,{}).setdefault(e,[]).append(round(v,4))
def one(e):
    x=E[e]; p=x["lb"]; sh(*x["cmd"],*x["start"],env=x["env"])
    until(lambda:kubectl(e,"get","--raw","/readyz").returncode==0,e+" api")
    for a in (["create","deployment","web","--image="+WEB],):
        r=kubectl(e,*a)
        if r.returncode: raise SystemExit(r.stderr)
    until(lambda:kubectl(e,"wait","--for=condition=Available","deployment/web","--timeout=4s").returncode==0,e+" deployment")
    pod=kubectl(e,"get","pod","-l","app=web","-o","jsonpath={.items[0].metadata.name}").stdout
    r=kubectl(e,"exec",pod,"--","sh","-c","head -c 67108864 /dev/zero > /usr/share/nginx/html/big")
    if r.returncode: raise SystemExit(r.stderr)
    a=time.perf_counter(); r=kubectl(e,"expose","deployment","web","--type","LoadBalancer","--port",str(p),"--target-port","80")
    if r.returncode: raise SystemExit(r.stderr)
    until(lambda:page(p),e+" lb page"); add(e,"lb ready s",time.perf_counter()-a)
    print(" ",e,"status",kubectl(e,"get","svc","web","-o","jsonpath={.status.loadBalancer}").stdout,flush=True)
    for i in range(NEW):
        a=time.perf_counter(); s,_=get(p); add(e,"new conn ms",1000*(time.perf_counter()-a)); assert s==200
    c=http.client.HTTPConnection("127.0.0.1",p,timeout=3)
    for i in range(KEEP):
        a=time.perf_counter(); s,_=get(p,conn=c); add(e,"keepalive ms",1000*(time.perf_counter()-a)); assert s==200
    c.close()
    for i in range(3):
        a=time.perf_counter(); s,b=get(p,"/big"); assert s==200 and len(b)==1<<26; add(e,"bulk MB/s",64/(time.perf_counter()-a))
    sh(*x["cmd"],*x["delete"],env=x["env"])
def pct(v,q): v=sorted(v); return v[min(len(v)-1,int(q*len(v)))]
try:
    for e in ("bolt","copy"): sh(E[e]["cmd"][0],"pull",IMG,env=E[e]["env"])
    if "kiri" in E:
        for i in (IMG,WEB): sh("docker","-H",KS,"pull","-q",i)
        sh("kiri","k8s","set","--version",TAG,env=E["kiri"]["env"])
    H=KS if "kiri" in E else "unix:///var/run/docker.sock"; sh("docker","-H",H,"pull","-q",IMG)
    c=sh("docker","-H",H,"create",IMG).strip(); sh("docker","-H",H,"cp",c+":/bin/k3s",W+"/k3s"); sh("docker","-H",H,"rm",c); os.symlink("k3s",W+"/kubectl")
    names=list(E)
    for i in range(N):
        for e in names[i%len(names):]+names[:i%len(names)]: print("round",i+1,e,flush=True); one(e)
finally:
    for e in E.values(): subprocess.run([*e["cmd"],*e["delete"]],env=e["env"],capture_output=True)
    if "kiri" in E: subprocess.run(["kiri","k8s","set","--version","default"],env=E["kiri"]["env"],capture_output=True)
    for e in ("bolt","copy"): subprocess.run([BOLT,"unshare","rm","-rf",W+"/"+e],env=E[e]["env"])
    shutil.rmtree(W,ignore_errors=True)
for k,row in out.items():
    print(f"{k:13}"+"".join(f" | {e} med {st.median(v):.3f} p95 {pct(v,.95):.3f} p99 {pct(v,.99):.3f} n={len(v)}" for e,v in row.items()),end="")
    m={e:st.median(v) for e,v in row.items()}; q={e:pct(v,.99) for e,v in row.items()}
    print(f" | control med {100*(m['copy']/m['bolt']-1):+.1f} % p99 {100*(q['copy']/q['bolt']-1):+.1f} %")
print("load",open("/proc/loadavg").read().strip()); print("RESULT "+json.dumps(out)); print("BENCH-DONE")
