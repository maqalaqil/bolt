"""startall.py ROUNDS LABEL=BIN...: start to end of a container on an internal network that the engine created, through the Docker API,
for Bolt builds, Docker and Kiri. 1 and 4 clients, back to back, random order in each round. Every sample counts. ms."""
import http.client,json,os,random,socket,subprocess,sys,tempfile,threading,time
R=int(sys.argv[1]); IMG="bolt-local:bench"; NET="network-start"; srv={}; ends={"docker":"/var/run/docker.sock","kiri":"/run/kiri/docker.sock"}
class C(http.client.HTTPConnection):
    def __init__(s,p): super().__init__("x"); s.p=p
    def connect(s): s.sock=socket.socket(socket.AF_UNIX); s.sock.connect(s.p)
def call(c,m,u,b=None,ok=True):
    c.request(m,u,json.dumps(b) if b is not None else None,{"Content-Type":"application/json"}); r=c.getresponse(); d=r.read()
    assert not ok or r.status<300,(m,u,r.status,d); return json.loads(d) if d.startswith(b"{") else None
for a in sys.argv[2:]:
    n,b=a.split("="); w=tempfile.mkdtemp(dir=os.path.expanduser("~")); env=dict(os.environ,BOLT_HOME=w+"/h"); os.mkdir(w+"/h")
    subprocess.run([b,"import",IMG,os.environ["LAYER"]],env=env,check=True,stdout=subprocess.DEVNULL)
    srv[n]=(subprocess.Popen([b,"serve","--socket",w+"/k"],env=env),w); ends[n]=w+"/k"
    while not os.path.exists(w+"/k"): time.sleep(.02)
for n,p in ends.items(): c=C(p); call(c,"DELETE","/networks/"+NET,ok=False); call(c,"POST","/networks/create",{"Name":NET,"Internal":True})
def run(c):
    t=time.perf_counter(); i=call(c,"POST","/containers/create",{"Image":IMG,"Cmd":["true"],"HostConfig":{"NetworkMode":NET}})["Id"]
    call(c,"POST",f"/containers/{i}/start"); call(c,"POST",f"/containers/{i}/wait"); e=(time.perf_counter()-t)*1e3; call(c,"DELETE",f"/containers/{i}"); return e
def q(v,p): v=sorted(v); return v[min(len(v)-1,int(len(v)*p))]
try:
    for n,p in ends.items(): run(C(p))
    for k in [int(x) for x in os.environ.get('CLIENTS','1 4').split()]:
        out={n:[] for n in ends}; took={n:0 for n in ends}
        for _ in range(R):
            order=list(ends); random.shuffle(order)
            for n in order:
                bad=[]
                def go():
                    try:
                        c=C(ends[n])
                        for _ in range(10): out[n].append(run(c))
                    except Exception as e: bad.append(e)
                t=[threading.Thread(target=go) for _ in range(k)]; s=time.perf_counter(); [x.start() for x in t]; [x.join() for x in t]; took[n]+=time.perf_counter()-s
                if bad: print("ERROR",n,bad[:2],flush=True)
                time.sleep(.3)
        for n in ends: v=out[n]; print(f"{k} clients, {n:7}: n={len(v)} median {q(v,.5):.2f} p95 {q(v,.95):.2f} p99 {q(v,.99):.2f} max {max(v):.2f} ms, {len(v)/took[n]:.0f} starts/s",flush=True)
        # Resample whole rounds, so that a slow moment counts once.
        m=10*k; base=sys.argv[2].split("=")[0]
        for n in ends:
            if n==base or len(out[n])!=len(out[base]): continue
            for p in (.5,.95,.99):
                d=[]
                for _ in range(2000):
                    r=[random.randrange(R) for _ in range(R)]; d.append(q(sum((out[n][i*m:i*m+m] for i in r),[]),p)/q(sum((out[base][i*m:i*m+m] for i in r),[]),p)-1)
                d.sort(); print(f"   {n} against {base} at p{p*100:.0f}: 95% range {d[50]*100:+.0f}%..{d[1949]*100:+.0f}%",flush=True)
finally:
    for n in ("docker","kiri"): call(C(ends[n]),"DELETE","/networks/"+NET,ok=False)
    for p,w in srv.values(): p.terminate(); p.wait(); subprocess.run(["rm","-rf",w])
