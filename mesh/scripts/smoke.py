"""Run two real processes with fresh identities and the embedded offline model."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

binary = str(Path(sys.argv[1]).resolve(strict=True))

def run(home, *args, prompt='', expect=0):
    done = subprocess.run([binary, *args], env=dict(os.environ, BOLT_MESH_HOME=str(home)),
                          input=prompt, capture_output=True, text=True, timeout=40)
    if done.returncode != expect:
        raise RuntimeError((args, done.returncode, done.stderr[:512]))
    return done.stdout.strip()

with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp).resolve()
    a,b = root/'controller',root/'worker'
    client,server = run(a,'init'),run(b,'init')
    assert client != server and len(client) == len(server) == 64
    prompt = 'Once upon a time'
    expected = json.loads(run(a,'generate',prompt=prompt))['text']
    assert 'Lily' in expected
    run(b,'grant','client','127.0.0.1:9443',client,'status')
    log = root/'worker.log'
    with log.open('wb') as stream:
        proc = subprocess.Popen([binary,'serve','--listen','127.0.0.1:0','--share','stories'],
                                stderr=stream,env=dict(os.environ,BOLT_MESH_HOME=str(b)))
        try:
            for _ in range(300):
                lines=log.read_text().splitlines()
                if lines and 'pin' in lines[0]: break
                if proc.poll() is not None: raise RuntimeError(log.read_text())
                time.sleep(.05)
            else: raise TimeoutError('no worker address')
            address=lines[0].split()[2]
            run(a,'grant','worker',address,server)
            assert json.loads(run(a,'status'))[0]['online']
            run(a,'generate','--on','worker',prompt=prompt,expect=1)
            run(b,'grant','client','127.0.0.1:9443',client,'status,infer,shard,cache')
            for mode in ('--on','--split'):
                result=json.loads(run(a,'generate',mode,'worker',prompt=prompt))
                assert result['text']==expected and 'worker' in result['worker']
            model = run(a,'pull','worker','stories')
            assert model==json.loads(run(b,'models'))['stories']
            run(b,'revoke','client')
            run(a,'generate','--on','worker',prompt=prompt,expect=1)
            assert not json.loads(run(a,'status'))[0]['online']
        finally:
            proc.terminate()
            proc.wait(timeout=12)
    assert prompt not in log.read_text() and expected not in log.read_text()
print('Packaged CLI passed offline, mutual TLS, denial, routing, split, cache and revocation checks.')
