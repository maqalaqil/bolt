"""Build a portable, self-contained Mesh distribution. Requires only Go and Python at build time."""
from pathlib import Path
import hashlib
import os
import shutil
import subprocess
import sys
import tempfile
import zipfile

root=Path(__file__).resolve().parents[1]
dest=Path(sys.argv[1]).resolve()
dest.mkdir(exist_ok=True,parents=True)
target=sys.argv[2]
if target not in ('darwin-arm64','darwin-amd64','windows-amd64','windows-arm64','linux-arm64','linux-amd64'):
    raise SystemExit('unsupported target')
system,arch=target.split('-')
out=dest/('Bolt-Mesh-'+target+'.zip')
with tempfile.TemporaryDirectory() as tmp:
    stage=Path(tmp)/'Bolt-Mesh'
    stage.mkdir()
    exe=stage/('bolt-mesh.exe' if system=='windows' else 'bolt-mesh')
    env=dict(os.environ,GOOS=system,GOARCH=arch,CGO_ENABLED='0')
    subprocess.run(['go','build','-trimpath','-buildvcs=false','-ldflags=-s -w','-o',exe,'./cmd/bolt-mesh'],cwd=root,env=env,check=True)
    for name in ['README.md','internal/builtin/LICENSE','internal/builtin/README.md']:
        f=stage/name
        f.parent.mkdir(exist_ok=True,parents=True)
        shutil.copy2(root/name,f)
    shutil.copytree(root/'docs',stage/'docs')
    shutil.copy2(root.parent/'LICENSE',stage/'LICENSE')
    guide = stage/'README.md'
    guide.write_text(guide.read_text(encoding='utf-8').replace('(../LICENSE)', '(LICENSE)').replace(
        '(../.github/workflows/mesh.yml)', '(https://github.com/maqalaqil/bolt/actions/workflows/mesh.yml)'),encoding='utf-8')
    jobs = stage/'docs/jobs.md'
    jobs.write_text(jobs.read_text(encoding='utf-8').replace('(../../docs/limits.md)',
        '(https://github.com/maqalaqil/bolt/blob/master/docs/limits.md)'),encoding='utf-8')
    if system == 'linux':
        from engine import bundle
        bundle(root.parent, stage, arch)
        if '--test' in sys.argv[3:]:
            subprocess.run([stage/'bolt','--version'],check=True)

    shutil.copy2(Path(subprocess.check_output(['go','env','GOROOT'],cwd=root,text=True).strip())/'LICENSE',stage/'GO-LICENSE')
    if system=='windows':
        (stage/'Open Bolt Mesh.cmd').write_bytes(b'@echo off\r\n"%~dp0bolt-mesh.exe" desktop\r\n')
    else:
        start=stage/('Open Bolt Mesh.command' if system=='darwin' else 'open-bolt-mesh')
        start.write_text('#!/bin/sh\nset -eu\ncd "$(dirname "$0")"\nexec ./bolt-mesh desktop\n')
        start.chmod(0o755)
    with zipfile.ZipFile(out,'w',compression=zipfile.ZIP_DEFLATED,compresslevel=6) as z:
        for f in sorted(stage.rglob('*')):
            if f.is_file(): z.write(f,'Bolt-Mesh/'+f.relative_to(stage).as_posix())
    with zipfile.ZipFile(out) as z:
        assert not z.testzip() and z.read('Bolt-Mesh/'+exe.name)==exe.read_bytes()
    if '--test' in sys.argv[3:]:
        subprocess.run([sys.executable,root/'scripts/smoke.py',exe],cwd=root,check=True)
out.with_suffix('.zip.sha256').write_bytes((hashlib.sha256(out.read_bytes()).hexdigest()+'  '+out.name+'\n').encode('ascii'))
print(out.name)
