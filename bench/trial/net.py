#!/usr/bin/env python3
"""Default bridge on Bolt, Docker and Kiri, through the same Engine API calls. Alternating order, every sample kept.
usage: BOLT=/path/bolt net.py ROUNDS [run c2c out cpu far dns port]   K=rounds per network cell, SECS=length of a stream"""
import json,os,random,socket,statistics as st,subprocess,sys,tempfile,threading,time
N=int(sys.argv[1]); want=sys.argv[2:] or ["run","c2c","out","dns"]; BOLTS={"bolt":os.environ["BOLT"],"copy":os.environ["COPY"]}; HERE=os.path.dirname(os.path.abspath(__file__))
NB=os.environ.get("NETBENCH",HERE+"/netbench"); I="network-bench:1"; W=tempfile.mkdtemp(prefix="net-",dir=os.path.expanduser("~"))
S={"bolt":W+"/bolt.s","copy":W+"/copy.s","docker":"/var/run/docker.sock","kiri":os.environ.get("KIRI","/run/kiri/docker.sock")}
S={k:v for k,v in S.items() if k in BOLTS or os.path.exists(v)}
if os.environ.get("ENGINES"): S={k:v for k,v in S.items() if k in os.environ["ENGINES"].split(",")}
P=int(os.environ.get("PORTBASE","22100")); sh=lambda *c,**k:subprocess.run(c,check=True,capture_output=True,text=True,**k).stdout.strip()
def call(s,m,p,b=None,ok=(200,201,204,304)):
    body=b"" if b is None else json.dumps(b).encode()
    s.sendall(f"{m} /v1.44{p} HTTP/1.1\r\nHost: d\r\nContent-Type: application/json\r\nContent-Length: {len(body)}\r\n\r\n".encode()+body)
    d=b""
    while b"\r\n\r\n" not in d:
        x=s.recv(65536)
        if not x: raise SystemExit(("closed",m,p,d))
        d+=x
    h,d=d.split(b"\r\n\r\n",1); l=h.decode().lower().split("\r\n"); code=int(l[0].split()[1]); n=next((int(x[15:]) for x in l if x.startswith("content-length:")),None)
    if n is None and code not in(204,304):
        while not d.endswith(b"0\r\n\r\n"): d+=s.recv(65536)
        d=d.split(b"\r\n",1)[1].rsplit(b"\r\n0\r\n",1)[0]
    while n and len(d)<n: d+=s.recv(65536)
    if code not in ok: raise SystemExit((m,p,code,d))
    return json.loads(d) if d.strip() else None
def con(e):
    s=socket.socket(socket.AF_UNIX); s.connect(S[e]); return s
def q(v,p): v=sorted(v); return v[min(len(v)-1,int(len(v)*p))]
def order(i): return random.Random(i).sample(list(S),len(S))
def ranges(r):
    b=r.get("bolt")
    for e,v in r.items():
        if e=="bolt" or len(v)!=len(b): continue
        m=ROUND; n=len(b)//m; out=[]
        for p in (.5,.95):
            pick=lambda x,c:q(sum((x[i*m:i*m+m] for i in c),[]),p)
            # A resample whose quantile is 0 (an idle CPU row) has no ratio; it is counted, never divided.
            d=sorted(pick(b,c)/pick(v,c)-1 for c in (random.choices(range(n),k=n) for _ in range(2000)) if pick(v,c)>0)
            if len(d)<1900: out.append(f"p{p*100:.0f} no range ({2000-len(d)} of 2000 resamples at 0)"); continue
            lo,hi=d[int(len(d)*.025)],d[int(len(d)*.975)-1]
            out.append(f"p{p*100:.0f} {lo*100:+.0f}%..{hi*100:+.0f}%")
        print(f"      bolt against {e}, 95% range: "+", ".join(out),flush=True)
ROUND=1; ROUNDS={"default bridge run":N}
R={}; lost={}; SECS=os.environ.get("SECS","1")
def host():
    u=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); u.connect(("192.0.2.1",9)); return u.getsockname()[0]
def busy():
    v=[int(x) for x in open("/proc/stat").readline().split()[1:9]]; return sum(v)-v[3]-v[4]
def during(e,cmd,secs):
    s=con(e); i=job(s,["/netbench",*map(str,cmd)]); call(s,"POST",f"/containers/{i}/start"); time.sleep(.5)
    a,t=busy(),time.perf_counter(); time.sleep(secs); v=(busy()-a)/(time.perf_counter()-t)
    call(s,"DELETE",f"/containers/{i}?force=1"); return v
def table(name,r,unit):
    global ROUND
    ROUND=len(r["bolt"])//ROUNDS.get(name.split(",")[0],len(r["bolt"]))
    R[name]=r
    for e,v in r.items(): print(f"{name:34} {e:7} n={len(v):4} median {st.median(v):9.2f} p95 {q(v,.95):9.2f} p99 {q(v,.99):9.2f} min {min(v):9.2f} max {max(v):9.2f} {unit}",flush=True)
    ranges(r)
def job(s,cmd,host=None,name=None):
    b={"Image":I,"Cmd":cmd,"HostConfig":host or {}}
    if (host or {}).get("PortBindings"): b["ExposedPorts"]={k:{} for k in host["PortBindings"]}
    return call(s,"POST","/containers/create"+(f"?name={name}" if name else ""),b)["Id"]
def life(s):
    a=time.perf_counter(); i=job(s,["/bin/true"]); call(s,"POST",f"/containers/{i}/start"); r=call(s,"POST",f"/containers/{i}/wait")
    call(s,"DELETE",f"/containers/{i}"); assert r["StatusCode"]==0,r; return (time.perf_counter()-a)*1e3
def inside(e,*cmd):
    s=con(e); i=job(s,["/netbench",*map(str,cmd)]); call(s,"POST",f"/containers/{i}/start"); r=call(s,"POST",f"/containers/{i}/wait")
    out=sh("docker","-H","unix://"+S[e],"logs",i); call(s,"DELETE",f"/containers/{i}"); assert r["StatusCode"]==0,(e,cmd,r,out); return out
def rates(name,run,rounds,counts=(5000,500,5000)):
    for case in (("up 1",("up",1)),("down 1",("down",1)),("up 8",("up",8))):
        r={e:[] for e in S}
        for i in range(rounds):
            for e in order(i): r[e].append(float(run(e,case[1][0],SECS,case[1][1]).split()[1]))
        table(f"{name} {case[0]} stream",r,"Gbit/s")
    for kind,n in zip(("rr","conn","udp"),counts):
        r={e:[] for e in S}; p={e:[] for e in S}; z={e:[] for e in S}
        for i in range(rounds):
            for e in order(i):
                f=run(e,kind,n,None).split(); lost[(name,e)]=lost.get((name,e),0)+(int(f[-1]) if "lost" in f else 0); assert "lost" not in f or int(f[-1])<n/100,(e,f); r[e].append(float(f[1])); p[e].append(float(f[2])); z[e].append(float(f[3]))
        for lab,v in (("p50",r),("p95",p),("p99",z)): table(f"{name} {kind} {lab}",v,"us")
procs=[]
try:
    c=sh("docker","create","bolt-local:bench","x"); sh("docker","export","-o",W+"/a.tar",c); sh("docker","rm",c)
    os.makedirs(W+"/r"); sh("cp",NB,W+"/r/netbench"); sh("tar","-rf",W+"/a.tar","-C",W+"/r","netbench")
    if "docker" in S: sh("docker","import",W+"/a.tar",I)
    if "kiri" in S: sh("docker","-H","unix://"+S["kiri"],"import",W+"/a.tar",I)
    for n,b in BOLTS.items():
        os.makedirs(W+"/store-"+n); env=dict(os.environ,BOLT_HOME=W+"/store-"+n)
        sh(b,"import",I,W+"/a.tar",env=env); procs.append(subprocess.Popen([b,"serve","--socket",S[n]]+os.environ.get("SERVE_OPTS","").split(),env=env))
        while not os.path.exists(S[n]): time.sleep(.01)
    if "run" in want:
        for e in S: life(con(e))
        for clients in (1,4,8):
            r={e:[] for e in S}; rate={e:[] for e in S}
            for i in range(N):
                for e in order(i):
                    def work(k):
                        s=con(e)
                        for _ in range(k): r[e].append(life(s))
                    k=max(1,16//clients); T=[threading.Thread(target=work,args=(k,)) for _ in range(clients)]; a=time.perf_counter()
                    [t.start() for t in T]; [t.join() for t in T]; rate[e].append(k*clients/(time.perf_counter()-a))
            table(f"default bridge run, {clients} clients",r,"ms"); table(f"default bridge jobs, {clients} clients",rate,"jobs/s")
    srv={}; K=int(os.environ.get("K",max(5,N//5)))
    if set(want)&{"c2c","port"}:
        for e in S:
            s=con(e); h={}
            if "port" in want: h={"PortBindings":{"9/tcp":[{"HostIp":"","HostPort":""}],"9/udp":[{"HostIp":"","HostPort":""}]}}
            i=job(s,["/netbench","serve","9"],h); call(s,"POST",f"/containers/{i}/start"); info=call(s,"GET",f"/containers/{i}/json")["NetworkSettings"]
            ip=info.get("IPAddress") or next(iter(info["Networks"].values()))["IPAddress"]; srv[e]=(i,ip,info["Ports"]); time.sleep(.3)
        if "c2c" in want: rates("container to container",lambda e,k,a,b:inside(e,k,srv[e][1],9,*([a,b] if b else [a])),K)
    if "port" in want:
        # Docker answers loopback clients in user space and the host's own address with kernel rules. Measure both.
        u=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); u.connect(("192.0.2.1",9)); me=u.getsockname()[0]
        def hp(e,k): return srv[e][2]["9/udp" if k=="udp" else "9/tcp"][0]["HostPort"]
        for lab,ip in (("loopback","127.0.0.1"),("host address",me)): rates("published port, "+lab,lambda e,k,a,b:sh(NB,k,ip,hp(e,k),*map(str,[a,b] if b else [a])),K)
    if "out" in want:
        u=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); u.connect(("192.0.2.1",9)); me=u.getsockname()[0]
        # Bound to one address: a wildcard UDP server would answer Docker's containers from another address, which they refuse.
        h=subprocess.Popen([NB,"serve",str(P),me],stdout=subprocess.DEVNULL); time.sleep(.2)
        try: rates("container to host address",lambda e,k,a,b:inside(e,k,me,P,*([a,b] if b else [a])),K)
        finally: h.kill()
    if "cpu" in want:
        me=host(); h=subprocess.Popen([NB,"serve",str(P),me],stdout=subprocess.DEVNULL); time.sleep(.2)
        try:
            for lab,cmd in (("idle connection",("idle",me,P,60)),("loaded rr",("rr",me,P,1000000))):
                r={e:[] for e in S}
                for i in range(int(os.environ.get("CPU","5"))):
                    for e in order(i): r[e].append(during(e,cmd,2))
                table("machine CPU, "+lab,r,"% of one CPU")
        finally: h.kill()
    if "far" in want:
        # A peer in its own network namespace behind a veth pair: traffic leaves the host's stack as it does towards a real network.
        ns="network-peer"; sudo=lambda *c:sh("sudo",*c); sudo("ip","netns","add",ns); h=None
        try:
            sudo("ip","link","add","network-far","type","veth","peer","name","far0","netns",ns)
            sudo("ip","addr","add","198.18.77.1/30","dev","network-far"); sudo("ip","link","set","network-far","up")
            for c in ("ip addr add 198.18.77.2/30 dev far0","ip link set far0 up","ip link set lo up","ip route add default via 198.18.77.1"): sudo("ip","netns","exec",ns,*c.split())
            h=subprocess.Popen(["sudo","ip","netns","exec",ns,NB,"serve",str(P),"198.18.77.2"],stdout=subprocess.DEVNULL); time.sleep(.3)
            far=lambda e,k,a,b:inside(e,k,"198.18.77.2",P,*([a,b] if b else [a]))
            rates("container to outside peer",far,K)
            sudo("ip","netns","exec",ns,"tc","qdisc","add","dev","far0","root","netem","delay","1ms","limit","100000")
            rates("container to peer 1 ms away",far,K,(500,200,500))
        finally:
            sudo("sh","-c",f"ip netns pids {ns} | xargs -r kill"); h and h.wait(); sudo("ip","netns","del",ns); subprocess.run(["sudo","ip","link","del","network-far"],capture_output=True)
    if "dns" in want:
        net="network-bench"; peer={}
        for e in S:
            s=con(e); call(s,"DELETE","/networks/"+net,ok=(204,404)); call(s,"POST","/networks/create",{"Name":net,"Driver":"bridge"})
            peer[e]=job(s,["/bin/sleep","600"],{"NetworkMode":net},"network-bench-db"); call(s,"POST",f"/containers/{peer[e]}/start")
        def look(e,name,n,host):
            s=con(e); i=job(s,["/netbench","dns",name,str(n)],host); call(s,"POST",f"/containers/{i}/start"); r=call(s,"POST",f"/containers/{i}/wait")
            out=sh("docker","-H","unix://"+S[e],"logs",i); call(s,"DELETE",f"/containers/{i}"); assert r["StatusCode"]==0 and "bad" not in out,(e,name,out); return [float(x) for x in out.split()[1:4]]
        for lab,name,n,host in (("service name","network-bench-db",2000,{"NetworkMode":net}),("outside name, user network","example.com",300,{"NetworkMode":net}),("outside name, default bridge","example.com",300,{})):
            v={e:[] for e in S}
            for i in range(K if "service" not in lab else max(K,10)):
                for e in order(i): v[e].append(look(e,name,n,host))
            for k,q_ in enumerate(("p50","p95","p99")): table(f"DNS {lab} {q_}",{e:[x[k] for x in v[e]] for e in S},"us")
        for e in S: call(con(e),"DELETE",f"/containers/{peer[e]}?force=1"); call(con(e),"DELETE","/networks/"+net)
    for e,(i,_,_) in srv.items(): call(con(e),"DELETE",f"/containers/{i}?force=1")
finally:
    print("lost UDP replies:",{f"{a}, {b}":n for (a,b),n in lost.items() if n} or "none",flush=True)
    for x in procs: x.terminate(); x.wait()
    subprocess.run(["sudo","rm","-rf",W])
json.dump(R,open(os.path.expanduser(os.environ.get("OUT","~/network.json")),"w"))
