"""Assemble pinned packages under the private work directory without installing them."""
from concurrent.futures import ThreadPoolExecutor
import hashlib
from pathlib import Path
import shutil
import subprocess as sp
import sys
import tempfile


def verify(path, expected):
    digest = hashlib.sha256()
    with path.open("rb") as f:
        for block in iter(lambda: f.read(1024 * 1024), b""):
            digest.update(block)
    if digest.hexdigest() != expected:
        raise ValueError(f"SHA-256 mismatch for {path}")


def fetch(row):
    destination, digest, url = row
    path = cache / digest
    if not path.exists():
        with tempfile.NamedTemporaryFile(dir=cache, delete=False) as tmp:
            name = Path(tmp.name)
        try:
            candidates = [url]
            if url.startswith("https://deb.debian.org/debian/"):
                candidates.append(url.replace("deb.debian.org/debian/",
                    "snapshot.debian.org/archive/debian/20261214T000000Z/"))
            print("Downloading", url.rsplit("/", 1)[-1], flush=True)
            for source in candidates:
                result = sp.run(["curl", "-q", "-fsSL", "--proto", "=https",
                                 "--retry", "2", "--max-time", "240", "-o", name, source])
                if result.returncode == 0:
                    break
            result.check_returncode()
            verify(name, digest)
            name.replace(path)
        finally:
            name.unlink(missing_ok=True)
    verify(path, digest)
    return destination, path


if __name__ == "__main__":
    cache = Path(sys.argv[1])
    cache.mkdir(exist_ok=True, parents=True)
    lock = Path(__file__).with_name("downloads.lock")
    rows = [line.split() for line in lock.read_text().splitlines() if line]
    with ThreadPoolExecutor(max_workers=5) as pool:
        for dst, archive in pool.map(fetch, rows):
            if dst == "alpine":
                shutil.copyfile(archive, "alpine.tgz")
                sp.run(["tar", "--no-same-owner", "-xzf", archive, "-C", "alpine"], check=True)
            elif dst == "docker":
                sp.run(["tar", "--no-same-owner", "-xzf", archive], check=True)
            else:
                sp.run(["dpkg-deb", "-x", archive, dst], check=True)
