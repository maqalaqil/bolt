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
            run(a,'pair','worker',address,server)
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
            run(a,'revoke','--pin','0'*64,'worker',expect=1)
            run(a,'generate','--on','worker','--gpu',prompt=prompt,expect=1)
            run(a,'generate','--on','worker','--pins','0'*64,prompt=prompt,expect=1)
            run(a,'revoke','--pin',server,'worker')
            run(a,'pair','local',address,server,expect=1)
            run(a,'pair','worker',address,server)
            run(b,'revoke','client')
            run(a,'generate','--on','worker',prompt=prompt,expect=1)
            assert not json.loads(run(a,'status'))[0]['online']
            assert json.loads(run(a, 'generate', '--model', transfer, prompt=prompt))['text'] == expected
        finally:
            proc.terminate()
            proc.wait(timeout=12)
    assert prompt not in log.read_text() and expected not in log.read_text()

def pipeline(root, gpu=False):
    controller = root / 'controller'
    pin = run(controller, 'init')
    required = ['--gpu'] if gpu else []
    active = []
    pins = []
    names = []
    prompt = 'Once upon a time'
    try:
        for name in ['studio', 'lab']:
            home = root / name
            worker_pin = run(home, 'init')
            run(home, 'grant', 'client', '127.0.0.1:9443', pin, 'status,infer,shard')
            log = root / (name + '.log')
            with log.open('wb') as stream:
                proc = subprocess.Popen([binary, 'serve', '--parent-stdin', '--listen', '127.0.0.1:0',
                                         '--share', 'stories', *required], stdin=subprocess.PIPE,
                                        stderr=stream, env=dict(os.environ, BOLT_MESH_HOME=str(home)))
                active.append(proc)
                for _ in range(400):
                    lines = log.read_text(encoding='utf-8').splitlines()
                    if lines and 'pin' in lines[0]:
                        break
                    if proc.poll() is not None:
                        raise RuntimeError('worker did not start')
                    time.sleep(.05)
                else:
                    raise TimeoutError('worker failed to bind')
                run(controller, 'pair', name, lines[0].split()[2], worker_pin)
                names.append(name)
                pins.append(worker_pin)
        group = ','.join(names)
        selected = ','.join(pins)
        status = json.loads(run(controller, 'status', '--on', group, '--pins', selected))
        assert len(status) == 2 and all(x['online'] and bool(x['gpu']) == gpu for x in status)
        args = ['--tokens', '8', *required]
        local = json.loads(run(controller, 'generate', *args, prompt=prompt))
        for flag in ['--on','--split']:
            result = json.loads(run(controller,'generate', *args, flag, group, '--pins', selected, prompt=prompt))
            assert result['text'] == local['text'] and result['text']
            if flag == '--split':
                assert result['worker'] == 'local+studio+lab'
        run(controller, 'generate', '--split', group, '--pins', ','.join(reversed(pins)), prompt=prompt, expect=1)
        run(controller, 'generate', '--split', 'lab,lab', prompt=prompt, expect=1)
        run(root / 'lab', 'revoke', 'client')
        run(controller, 'generate', '--split', group, prompt=prompt, expect=1)
        assert json.loads(run(controller,'status','--on','studio'))[0]['free_cpus'] == 1
    finally:
        for proc in active:
            proc.stdin.close()
            try:
                assert proc.wait(timeout=12) == 0
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait()


with tempfile.TemporaryDirectory() as tmp:
    root = Path(tmp).resolve()
    pipeline(root / 'cpu')
    probe = json.loads(run(root / 'controller', 'gpu'))
    if probe['available']:
        pipeline(root / 'accelerated', True)
        print('Three-stage GPU pipeline passed on', probe['name'])
    else:
        run(root / 'controller', 'generate', '--gpu', prompt='Once upon a time', expect=1)
        print('No compatible GPU. Verified refusal of GPU-required local inference.')
print('Desktop Mesh helper passed offline inference, pinned routes, split, cache, revocation and worker shutdown.')
