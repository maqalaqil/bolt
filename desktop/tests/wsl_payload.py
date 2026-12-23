"""Check what Inno installed against the portable artifact on a hosted runner."""
import hashlib
import sys
import zipfile
from pathlib import Path


def digest(stream):
    return hashlib.file_digest(stream, "sha256").hexdigest()


def check_payload(package, archive):
    with archive.open("rb") as source:
        expected = f"{digest(source)}  {archive.name}"
    if archive.with_suffix(".zip.sha256").read_text(encoding="ascii").strip() != expected:
        raise RuntimeError("Unexpected Windows ZIP checksum")
    with zipfile.ZipFile(archive) as bundle:
        files = [entry for entry in bundle.infolist() if not entry.is_dir()]
        entries = {entry.filename: entry for entry in files}
        if len({name.casefold() for name in entries}) != len(files):
            raise RuntimeError("Ambiguous Windows ZIP")
        required = {"Bolt.exe", "bolt-mcp.exe", "bolt-mesh.exe", "MCP-NOTICES.txt", "remote.md",
                    "bolt-engine.exe", "bolt-idmap", "engine/bolt", "engine/alpine.tar.gz", "engine/SHA256SUMS"}
        if not all(f"Bolt/{name}" in entries for name in required):
            raise RuntimeError("Incomplete Windows ZIP")
        # Walk the installation, never resolve paths supplied by ZIP entries.
        checked = 0
        for path in package.rglob("*"):
            if path.is_dir():
                continue
            name = path.relative_to(package).as_posix()
            if name in ("unins000.exe", "unins000.dat", "unins000.msg"):
                continue
            entry = entries.pop(f"Bolt/{name}", None)
            if not entry:
                raise RuntimeError(f"Unexpected installed file: {name}")
            with path.open("rb") as installed, bundle.open(entry) as source:
                if digest(installed) != digest(source):
                    raise RuntimeError(f"Installer changed the package contents at {name}")
            checked += 1
        if entries:
            raise RuntimeError(f"Missing installed file: {next(iter(entries))}")
        print(f"PASS {checked} installed files matched the Windows ZIP", flush=True)


if __name__ == "__main__":
    check_payload(Path(sys.argv[1]), Path(sys.argv[2]))
