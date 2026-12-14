"""Turn one local Alpine minirootfs tar.gz into a single-layer Docker save archive."""
import gzip, hashlib, io, json, sys, tarfile
from pathlib import Path

def digest(b):
    return hashlib.sha256(b).hexdigest()

def encode(data):
    return json.dumps(data, sort_keys=True, separators=(',',':')).encode()

def generate(source, output, arch='amd64'):
    layer = gzip.decompress(source.read_bytes())
    sha = digest(layer)
    cfg = encode(dict(architecture=arch, os='linux',
          config=dict(Cmd=['/bin/sh'], Env=['PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin']),
          rootfs=dict(type='layers', diff_ids=['sha256:'+sha]),
          history=[dict(created_by='bolt bench/mkimage.py')]))
    config = digest(cfg)+'.json'
    manifest = encode([dict(Config=config, RepoTags=['bolt-local:bench'], Layers=[sha+'/layer.tar'])])
    with tarfile.open(output,'w') as archive:
        for name,blob in [('manifest.json',manifest),(config,cfg),(sha+'/layer.tar',layer)]:
            info = tarfile.TarInfo(name)
            info.size = len(blob)
            archive.addfile(info,io.BytesIO(blob))
    print('image sha256:'+digest(cfg),'layer sha256:'+sha)

if __name__ == '__main__':
    generate(Path(sys.argv[1]),Path(sys.argv[2]),*sys.argv[3:])
