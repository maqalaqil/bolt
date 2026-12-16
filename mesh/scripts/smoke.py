"""Run two real processes with fresh identities and the embedded offline model."""
import http.client
import json
from urllib.parse import urlsplit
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

def dashboard(root, home, address, pin, prompt, expected):
    log = root / 'dashboard.log'
    with log.open('wb') as stream:
        ui = subprocess.Popen([binary, 'desktop', '--no-open'], stderr=stream,
                              env=dict(os.environ, BOLT_MESH_HOME=str(home)))
        try:
            for _ in range(300):
                lines = log.read_text().splitlines()
                if lines and 'http://' in lines[0]:
                    break
                if ui.poll() is not None:
                    raise RuntimeError('dashboard failed to start')
                time.sleep(.05)
            else:
                raise TimeoutError('dashboard unavailable')
            url = urlsplit(lines[0].split()[-1])
            assert url.hostname == '127.0.0.1' and len(url.fragment) == 64
            headers = {'X-Bolt-Ticket': url.fragment, 'Origin': 'http://' + url.netloc}

            def call(path, body=None, code=200):
                conn = http.client.HTTPConnection(url.hostname, url.port, timeout=25)
                try:
                    conn.request('GET' if body is None else 'POST', path,
                                 None if body is None else json.dumps(body), headers)
                    response = conn.getresponse()
                    raw = response.read()
                    assert response.status == code, (path, response.status)
                    if code == 200:
                        return json.loads(raw)
                finally:
                    conn.close()

            key = call('/session', {})['key']
            call('/session', {}, 403)
            headers = {'Authorization': 'Bearer ' + key, 'Origin': 'http://' + url.netloc}
            peer = dict(name='worker', address=address, fingerprint=pin)
            call('/pair', dict(peer, grants=['jobs']), 400)
            assert call('/pair', peer)
            call('/pair', peer, 400)
            assert call('/state')['peers'] == [dict(peer, grants=[])]
            target = dict(mode='worker', name='worker', pin=pin)
            assert call('/probe', target)['online']
            job = dict(prompt=prompt, model='stories', max_tokens=32)
            call('/generate', dict(job, target=dict(target, pin='0'*64)), 409)
            for mode, label in [('local','local'), ('worker','worker'), ('split','local+worker')]:
                dest = dict(mode=mode) if mode == 'local' else dict(target, mode=mode)
                result = call('/generate', dict(job, target=dest))
                assert result['text'] == expected and result['worker'] == label
            assert call('/revoke', {'name': 'worker'})
            call('/generate', dict(job, target=target), 409)
        finally:
            ui.terminate()
            ui.wait(timeout=12)


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp).resolve()
    a,b = root/'controller',root/'worker'
    client,server = run(a,'init'),run(b,'init')
    assert client != server and len(client) == len(server) == 64
    prompt = 'Once upon a time'
    expected = json.loads(run(a,'generate',prompt=prompt))['text']
    assert 'Lily' in expected
    # Change an unused legacy rotary table byte in a temporary copy. This
    # forces a real network transfer even though the sample is preinstalled.
    fixtures = Path(__file__).resolve().parents[1] / 'internal/builtin'
    checkpoint = root / 'transfer.bin'
    weights = bytearray((fixtures / 'stories260K.bin').read_bytes())
    weights[-4] ^= 1
    checkpoint.write_bytes(weights)
    transfer = run(b, 'import', str(checkpoint), str(fixtures / 'tok512.bin'))
    assert transfer not in json.loads(run(a, 'models'))['ids']
    run(b,'grant','client','127.0.0.1:9443',client,'status')
    log = root/'worker.log'
    with log.open('wb') as stream:
        proc = subprocess.Popen([binary,'serve','--listen','127.0.0.1:0','--share','stories,'+transfer],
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
            run(a, 'pull', 'worker', transfer, expect=1)
            run(b,'grant','client','127.0.0.1:9443',client,'status,infer,shard,cache')
            assert run(a, 'pull', 'worker', transfer) == transfer
            assert json.loads(run(a, 'generate', '--model', transfer, prompt=prompt))['text'] == expected
            for mode in ('--on','--split'):
                result=json.loads(run(a,'generate',mode,'worker',prompt=prompt))
                assert result['text']==expected and 'worker' in result['worker']
            model = run(a,'pull','worker','stories')
            assert model==json.loads(run(b,'models'))['stories']
            run(a,'revoke','worker')
            dashboard(root, a, address, server, prompt, expected)
            run(a,'grant','worker',address,server)
            run(b,'revoke','client')
            run(a,'generate','--on','worker',prompt=prompt,expect=1)
            assert not json.loads(run(a,'status'))[0]['online']
            assert json.loads(run(a, 'generate', '--model', transfer, prompt=prompt))['text'] == expected
        finally:
            proc.terminate()
            proc.wait(timeout=12)
    assert prompt not in log.read_text() and expected not in log.read_text()
print('Packaged CLI passed offline, mutual TLS, denial, routing, split, cache, dashboard pairing and revocation checks.')
