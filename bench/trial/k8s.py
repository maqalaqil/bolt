#!/usr/bin/env python3
"""Local cluster in Bolt, a byte copy of Bolt (control) and Kiri. usage: BOLT=/path/bolt bench.py ROUNDS
One k3s release, its image present before the first round. Engines take turns, the order rotates, nothing else of them
runs meanwhile. Every point in time is a real answer, never a stored status:
  kubelet  its healthz, through the API server (for "again": polled while the start command runs)
  dns      a page of the CoreDNS pod, through the API server's proxy to the service
  web      the page of an nginx deployment, the same way
first = a new cluster (Bolt's node downloads CoreDNS and nginx itself; Kiri's engine may have them, see PULLS below),
again = stop, then start with the data. The control pair has to agree within 5 % at the median."""
import json,os,shutil,statistics as st,subprocess,sys,tempfile,time
N=int(sys.argv[1]); BOLT=os.environ["BOLT"]; TAG=os.environ.get("TAG","v1.37.3-k3s1"); IMG="docker.io/rancher/k3s:"+TAG
WEB=os.environ.get("WEB","public.ecr.aws/docker/library/nginx:alpine")
W=tempfile.mkdtemp(prefix="compose-k8s-",dir=os.path.expanduser("~")); KS="unix:///run/kiri/docker.sock"
shutil.copy(BOLT,W+"/bolt-copy")
def bolt(name,binary,port): return dict(cmd=[binary,"k8s"],start=["start","--port",str(port)],delete=["delete","--force"],context="bolt",env=dict(os.environ,BOLT_HOME=f"{W}/{name}",KUBECONFIG=f"{W}/{name}.yaml"))
E={"bolt":bolt("bolt",BOLT,26443),"copy":bolt("copy",W+"/bolt-copy",26444)}
if os.environ.get("KIRI","1")=="1": E["kiri"]=dict(cmd=["kiri","k8s"],start=["start"],delete=["delete"],context="kiri",env=dict(os.environ,KIRI_SOCKET="/run/kiri/docker.sock",KUBECONFIG=W+"/kiri.yaml",HOME=W))
def sh(*c,env=None):
    r=subprocess.run(c,env=env,capture_output=True,text=True,timeout=400)
    if r.returncode: raise SystemExit(f"{c}: {r.returncode} {r.stdout[-400:]} {r.stderr[-800:]}")
    return r.stdout
def kubectl(e,*a): return subprocess.run([W+"/kubectl","--context",E[e]["context"],"--request-timeout=2s",*a],env=E[e]["env"],capture_output=True,text=True)
def page(e,path,text):
    r=kubectl(e,"get","--raw",path); return r.returncode==0 and text in r.stdout
POINTS={"kubelet":lambda e:page(e,"/api/v1/nodes/"+E[e]["node"]+"/proxy/healthz","ok"),
 "dns":lambda e:page(e,"/api/v1/namespaces/kube-system/services/kube-dns:metrics/proxy/metrics","coredns_build_info"),
 "web":lambda e:page(e,"/api/v1/namespaces/default/services/web/proxy/","nginx")}
def until(f,what,limit=240):
    end=time.time()+limit
    while not f():
        if time.time()>end:
            e=what.split()[0]
            for a in (["get","pods","-A","-o","wide"],["get","events","-A","--sort-by=.lastTimestamp"],["describe","pods","-l","app=web"],["get","endpoints","web","-o","yaml"]):
                r=kubectl(e,*a); print("DIAG",*a,"\n",r.stdout[-3000:],r.stderr[-500:],flush=True)
            if e!="kiri":
                r=subprocess.run([E[e]["cmd"][0],"logs","--tail","80","bolt-k8s"],env=E[e]["env"],capture_output=True,text=True); print("DIAG node log\n",(r.stdout+r.stderr)[-6000:],flush=True)
            raise SystemExit("timeout: "+what)
        time.sleep(.05)
out={}
def add(e,k,v): out.setdefault(k,{}).setdefault(e,[]).append(round(v,3)); print(f"  {e} {k} {v:.2f}",flush=True)
def run(e,k,what):
    a=time.perf_counter(); sh(*E[e]["cmd"],*what,env=E[e]["env"]); add(e,k,time.perf_counter()-a); return a
def points(e,k,a,names):
    for n in names: until(lambda:POINTS[n](e),f"{e} {k} {n}"); add(e,f"{k} {n}",time.perf_counter()-a)
MARKS=("Started kubelet","Successfully registered node","Starting to listen on","Serving securely","containerd successfully booted","Starting k3s")
def timeline(e,t0):
    if e=="kiri":
        names=sh("docker","-H",KS,"ps","--format","{{.Names}}").split(); n=[x for x in names if "k8s" in x or "k3s" in x]
        if not n: print("  timeline kiri: no container",names); return
        r=subprocess.run(["docker","-H",KS,"logs","--since","60s",n[0]],capture_output=True,text=True)
    else: r=subprocess.run([E[e]["cmd"][0],"logs","--tail","3000","bolt-k8s"],env=E[e]["env"],capture_output=True,text=True)
    import re,datetime
    day=datetime.datetime.utcfromtimestamp(t0)
    for line in (r.stdout+r.stderr).split("\n"):
        m=re.match(r"[IWE](\d\d)(\d\d) (\d\d):(\d\d):(\d\d\.\d+)",line)
        if not m or not any(k in line for k in MARKS): continue
        t=day.replace(hour=int(m[3]),minute=int(m[4]),second=0,microsecond=0).timestamp()+float(m[5])
        if t>=t0-1: print(f"  timeline {e} {t-t0:+.3f} {line[line.find(']')+1:][:70]}",flush=True)
def one(e):
    a=run(e,"first returns",E[e]["start"]); E[e]["node"]=kubectl(e,"get","node","-o","jsonpath={.items[0].metadata.name}").stdout
    points(e,"first",a,["kubelet","dns"])
    b=time.perf_counter(); r=kubectl(e,"create","deployment","web","--image="+WEB); r2=kubectl(e,"expose","deployment","web","--port","80")
    if r.returncode or r2.returncode: raise SystemExit(r.stderr+r2.stderr)
    points(e,"deploy to",b,["web"]); run(e,"stop",["stop"])
    # The kubelet is polled from the moment the command starts, so an engine that returns early gains nothing.
    import threading
    t0=time.time(); a=time.perf_counter(); seen={}
    def watch():
        until(lambda:POINTS["kubelet"](e),f"{e} again kubelet (live)"); seen["k"]=time.perf_counter()-a
    w=threading.Thread(target=watch); w.start()
    sh(*E[e]["cmd"],*E[e]["start"],env=E[e]["env"]); add(e,"again returns",time.perf_counter()-a); w.join()
    add(e,"again kubelet",seen["k"]); points(e,"again",a,["dns","web"]); timeline(e,t0); run(e,"delete",E[e]["delete"])
try:
    for e in ("bolt","copy"): sh(E[e]["cmd"][0],"pull",IMG,env=E[e]["env"])
    if "kiri" in E:
        for i in (IMG,WEB): sh("docker","-H",KS,"pull","-q",i)
        sh("kiri","k8s","set","--version",TAG,env=E["kiri"]["env"])
    H=KS if "kiri" in E else "unix:///var/run/docker.sock"; sh("docker","-H",H,"pull","-q",IMG)
    c=sh("docker","-H",H,"create",IMG).strip(); sh("docker","-H",H,"cp",c+":/bin/k3s",W+"/k3s"); sh("docker","-H",H,"rm",c); os.symlink("k3s",W+"/kubectl")
    for host in ("public.ecr.aws","registry-1.docker.io","75.2.101.78","99.83.145.10"):
        r=subprocess.run([BOLT,"run","--rm","--network","slirp","--entrypoint","/bin/sh",IMG,"-c",f"nc -z -w 5 {host} 443; echo nc=$?; nslookup {host} 2>&1 | tail -3"],env=E["bolt"]["env"],capture_output=True,text=True)
        print("NETCHECK",host,r.returncode,r.stdout.strip().replace("\n"," | "),r.stderr.strip()[-300:],flush=True)
    names=list(E)
    for i in range(N):
        for e in names[i%len(names):]+names[:i%len(names)]: print("round",i+1,e,flush=True); one(e)
finally:
    for e in E.values(): subprocess.run([*e["cmd"],*e["delete"]],env=e["env"],capture_output=True)
    if "kiri" in E: subprocess.run(["kiri","k8s","set","--version","default"],env=E["kiri"]["env"],capture_output=True)
    for e in ("bolt","copy"): subprocess.run([BOLT,"unshare","rm","-rf",W+"/"+e],env=E[e]["env"])
    shutil.rmtree(W,ignore_errors=True)
print("PULLS: k3s image present everywhere; nginx present in Kiri's engine, pulled by Bolt's node in each first round")
for k,row in out.items():
    print(f"{k:16}"+"".join(f" | {e} {st.median(v):6.2f} ({min(v):.2f}-{max(v):.2f}) n={len(v)}" for e,v in row.items()),end="")
    m={e:st.median(v) for e,v in row.items()}; print(f" | control {100*(m['copy']/m['bolt']-1):+.1f} %")
print("load",open("/proc/loadavg").read().strip()); print("RESULT "+json.dumps(out)); print("BENCH-DONE")
