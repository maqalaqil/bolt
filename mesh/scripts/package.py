"""Build the private Mesh helper and resources inside the native Bolt Desktop bundle."""
from pathlib import Path
import os
import shutil
import subprocess
import sys

root = Path(__file__).resolve().parents[1]


def package(executable, resources):
    executable.parent.mkdir(exist_ok=True, parents=True)
    resources.mkdir(exist_ok=True, parents=True)
    env = dict(os.environ, GOTOOLCHAIN='go1.27.5', CGO_ENABLED='0' if os.name == 'nt' else '1')
    # Native builds only. Metal and Linux OpenCL use the platform C compiler.
    for key in ('GOOS', 'GOARCH', 'GOFLAGS'):
        env.pop(key, None)
    subprocess.run(['go', 'build', '-trimpath', '-buildvcs=false', '-ldflags=-s -w',
                    '-o', executable, './cmd/bolt-mesh'], env=env, cwd=root, check=True)
    for name in ['README.md', 'internal/builtin/LICENSE', 'internal/builtin/README.md']:
        dest = resources / name
        dest.parent.mkdir(exist_ok=True, parents=True)
        shutil.copy2(root / name, dest)
    shutil.copytree(root / 'docs', resources / 'docs')
    jobs = resources / 'docs/jobs.md'
    jobs.write_text(jobs.read_text(encoding='utf-8').replace('(../../docs/limits.md)',
                    '(https://github.com/maqalaqil/bolt/blob/master/docs/limits.md)'), encoding='utf-8')
    go = subprocess.check_output(['go', 'env', 'GOROOT'], cwd=root, env=env, text=True).strip()
    shutil.copy2(Path(go) / 'LICENSE', resources / 'GO-LICENSE')
    subprocess.run([sys.executable, root / 'scripts/smoke.py', executable], cwd=root, check=True)


if __name__ == '__main__':
    package(Path(sys.argv[1]).resolve(), Path(sys.argv[2]).resolve())
