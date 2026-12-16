#!/usr/bin/env python3
"""isolation.py BIN ROOTFS [SECONDS]: who answers when a container connects to a port number that a host loopback listener uses?
Every host listener sends a random token and logs each accept, so the answer is certain."""
import os,sys,subprocess as sp,socket,threading,time,tempfile,secrets,json,collections,signal
B=os.path.abspath(sys.argv[1]); ROOT=sys.argv[2]; SECS=int(sys.argv[3]) if len(sys.argv)>3 else 45
W=tempfile.mkdtemp(prefix="iso-",dir=os.path.expanduser("~")); sock=W+"/k"; os.mkdir(W+"/s")
env=dict(os.environ,BOLT_HOME=W+"/s",DOCKER_HOST="unix://"+sock)
def D(*a,ok=True):
    r=sp.run(["docker",*a],env=env,capture_output=True,text=True)
    if ok and r.returncode: raise SystemExit(f"docker {a}: {r.stderr}")
    return r
log=[]; tokens={}; held=[]
def listen(port):
    """Bind this number on the host's loopback, every protocol and family."""
    out=[]
    for fam,ip in ((socket.AF_INET,"127.0.0.1"),(socket.AF_INET6,"::1")):
        for kind,name in ((socket.SOCK_STREAM,"tcp"),(socket.SOCK_DGRAM,"udp")):
            s=socket.socket(fam,kind)
            try: s.bind((ip,port))
            except OSError as e: print(f"  host cannot bind {name} {ip}:{port}: {e.strerror}"); continue
            t=secrets.token_hex(8); tokens[t]=f"{name} {ip}:{port}"; held.append(s); out.append(f"{name} {ip}")
            def serve(s=s,t=t,kind=kind,what=f"{name} {ip}:{port}"):
                while True:
                    try:
                        if kind==socket.SOCK_STREAM:
                            c,a=s.accept(); log.append((what,a)); c.sendall(t.encode()+b"\n"); c.close()
                        else: d,a=s.recvfrom(999); log.append((what,a)); s.sendto(t.encode()+b"\n",a)
                    except OSError: return
            if kind==socket.SOCK_STREAM: s.listen(64)
            threading.Thread(target=serve,daemon=True).start()
    return out
def addr(h):
    a,p=h.split(":"); raw=bytes.fromhex(a); raw=b"".join(raw[i:i+4][::-1] for i in range(0,len(raw),4))
    return socket.inet_ntop(socket.AF_INET if len(raw)==4 else socket.AF_INET6,raw),int(p,16)
def open_sockets(pid):
    """Listening TCP sockets and unconnected UDP sockets of that process's network."""
    found=set()
    for f in ("tcp","tcp6","udp","udp6"):
        r=sp.run(["nsenter","-t",str(pid),"-U","-n","--preserve-credentials","cat",f"/proc/thread-self/net/{f}"],capture_output=True,text=True)
        if r.returncode: raise SystemExit(f"cannot read sockets of {pid}: {r.stderr}")
        for l in r.stdout.splitlines()[1:]:
            x=l.split()
            if x[3]==("0A" if f[0]=="t" else "07"): found.add((f,*addr(x[1])))
    return found
def tree(pid):
    out=[]
    for t in os.listdir(f"/proc/{pid}/task"):
        for c in open(f"/proc/{pid}/task/{t}/children").read().split(): out+=[int(c)]+tree(int(c))
    return out
print("binary",sp.run(["sha256sum",B],capture_output=True,text=True).stdout.split()[0][:16],"kernel",os.uname().release)
sp.run([B,"import","demo",ROOT],env=env,check=True,stdout=sp.DEVNULL)
sv=sp.Popen([B,"serve","--socket",sock],env=env,stdout=open(W+"/log","w"),stderr=sp.STDOUT); bad=0
try:
    while not os.path.exists(sock): time.sleep(.05)
    u=socket.socket(socket.AF_INET,socket.SOCK_DGRAM); u.connect(("192.0.2.1",9)); lan=u.getsockname()[0]
    nets=["bridge","isolab"]; D("network","create","isolab")
    if D("network","create","--ipv6","isosix",ok=False).returncode==0: nets.append("isosix")
    ours=os.readlink("/proc/self/ns/net"); reached=0; print("networks",nets,"host address",lan)
    # Control: the listeners do answer on the host.
    s=socket.socket(); s.bind(("127.0.0.1",0)); p=s.getsockname()[1]; s.close(); listen(p)
    c=socket.create_connection(("127.0.0.1",p)); t=c.recv(99).decode().strip(); c.close(); assert tokens[t]==f"tcp 127.0.0.1:{p}" and len(log)==1; log.clear(); print("control: the host listener answers on the host itself")
    used=[l.split() for l in sp.run(["ss","-Hltn"],capture_output=True,text=True).stdout.splitlines()]
    used=sorted({int(x[3].rsplit(":",1)[1]) for x in used if x[3].startswith(("127.","[::1]"))})
    for net in nets:
        keep=f"isokeep{net}"; r=D("run","-d","--name",keep,"--network",net,"demo","sleep","600",ok=False)
        if r.returncode: print(f"network {net}: not offered by this binary: {r.stderr.strip()[:160]}"); continue
        route=D("exec",keep,"sh","-c","ip route; ip -6 route 2>/dev/null").stdout
        gws=[l.split()[2] for l in route.splitlines() if l.startswith("default via")]
        inner=int(D("inspect","-f","{{.State.Pid}}",keep).stdout); cont=os.readlink(f"/proc/{inner}/ns/net")
        spaces={}
        for q in tree(sv.pid):
            try: spaces.setdefault(os.readlink(f"/proc/{q}/ns/net"),q)
            except OSError: pass
        helper=set()
        for ns,q in spaces.items():
            if ns not in (ours,cont): helper|=open_sockets(q)
        print(f"== network {net}: gateways {gws}, helper sockets: "+", ".join(f"{a} {b}:{c}" for a,b,c in sorted(helper)))
        bound={int(x.rsplit(':',1)[1]) for x in tokens.values()}
        for port in sorted({h[2] for h in helper}-bound): print(f"  host listeners on helper port {port}:",listen(port))
        ports=sorted({h[2] for h in helper}|set(used)|{int(x.rsplit(':',1)[1]) for x in tokens.values()})
        targets=sorted(set(gws)|{h[1] for h in helper}|{"0.0.0.0","::","127.0.0.1","::1","::ffff:127.0.0.1","10.0.2.1","10.0.2.2","10.0.2.3","192.0.0.53",lan,"::ffff:"+lan})
        before=open_sockets(inner)
        script="cat /proc/self/net/tcp >/dev/null; for p in $PORTS; do for t in $TARGETS; do ( o=$(echo hello | nc -w 2 $t $p 2>&1); echo \"R|tcp|$t|$p|$?|$(echo $o)\" ) & ( o=$(echo hello | nc -u -w 2 $t $p 2>&1); echo \"R|udp|$t|$p|$?|$(echo $o)\" ) & done; wait; done"
        out=D("run","--rm","--network",net,"-e","PORTS="+" ".join(map(str,ports)),"-e","TARGETS="+" ".join(targets),"demo","sh","-c",script).stdout
        rows=[l[2:].split("|",4) for l in out.splitlines() if l.startswith("R|")]
        hp={(h[0][:3],h[2]) for h in helper}
        hits=[r for r in rows if any(t in r[4] for t in tokens)]
        ans=[r for r in rows if r[0]=="tcp" and r[3]=="0"]
        print(f"  {len(rows)} attempts ({len(ports)} ports, {len(targets)} targets); host token seen {len(hits)}; host accepts {len(log)}; TCP connections that succeeded {len(ans)}")
        for r in hits: print("  TOKEN REACHED",r,[tokens[t] for t in tokens if t in r[4]])
        for a in log[:20]: print("  HOST ACCEPTED",a)
        for r in ans: print("  answered:",r,"<- helper's own listener" if ("tcp",int(r[2])) in hp and r[1] in gws+["10.0.2.1"] else "")
        reached+=len(hits)+len(log); log.clear()
        # A closed port of the host's own address, many times: only a self-connection can answer, and it returns what was sent.
        lo,hi=map(int,open("/proc/sys/net/ipv4/ip_local_port_range").read().split())
        for even in (0,1):
            while True:
                p=lo+secrets.randbelow((hi-lo)//2)*2+even
                try:
                    for ip in ("0.0.0.0",): z=socket.socket(); z.bind((ip,p)); z.close()
                    break
                except OSError: pass
            for target in [lan]+([g for g in gws if ":" not in g] if net=="bridge" else []):
                word=secrets.token_hex(6)
                loop=f"n=0; e=$(( $(date +%s) + {SECS} )); while [ $(date +%s) -lt $e ]; do for i in 1 2 3 4 5 6 7 8 9 10; do n=$((n+1)); o=$(echo {word} | nc -w 1 {target} {p} 2>/dev/null) && echo \"S|$n|$o\"; done; done; echo \"N|$n\""
                ps=[sp.Popen(["docker","run","--rm","--network",net,"demo","sh","-c",loop],env=env,stdout=sp.PIPE,text=True) for _ in range(6)]
                o="".join(q.communicate()[0] for q in ps); n=sum(int(l[2:]) for l in o.splitlines() if l.startswith("N|")); s=[l for l in o.splitlines() if l.startswith("S|")]
                print(f"  closed port {target}:{p}: {n} tries, {len(s)} answered, {sum(word in l for l in s)} of them returned the container's own text",flush=True)
                bad+=len(s)
        D("rm","-f",keep)
    print(f"ISOLATION {'FAILED: host loopback reached' if reached else 'ok: no host loopback listener was reached'} ({reached}); closed ports answered {bad}")
    bad+=reached
finally:
    sv.send_signal(signal.SIGTERM)
    try: sv.wait(20)
    except sp.TimeoutExpired: sv.kill()
    sp.run(["rm","-rf",W])
sys.exit(bool(bad))
