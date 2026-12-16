"""Verify the Linux packages without executing untrusted archive contents."""
import argparse
import hashlib
from pathlib import Path
import re
import tarfile


def validate(root):
    lines = (root / "SHA256SUMS").read_text().splitlines()
    if len(lines) != 2:
        raise ValueError("Expected two Linux archives")
    seen = set()
    for line in lines:
        match = re.fullmatch(r"([0-9a-f]{64})  (?:\./)?(bolt-(\d+\.\d+\.\d+(?:-(?:dev|rc)\.\d+)?)-linux-(aarch64|x86_64))\.tar\.gz", line)
        if not match:
            raise ValueError("Unexpected checksum entry")
        digest, folder, version, arch = match.groups()
        path = root / (folder + ".tar.gz")
        if hashlib.sha256(path.read_bytes()).hexdigest() != digest:
            raise ValueError(f"Checksum failure for {path.name}")
        required = {"bolt", "LICENSE", "START.txt", "SECURITY.md", "demo.sh", "bench/alpine.sh",
                    "bench/compare.py", "licenses/Cargo.txt", "licenses/COPYRIGHT-library.html",
                    "licenses/musl-1.2.5.txt"}
        if "-dev." in version:
            required.update({"docs/build.md", "docs/services.md", "docs/mounts.md",
                             "examples/stack/Dockerfile", "examples/stack/compose.yaml",
                             "examples/stack/counter.py", "examples/stack/check.py"})
        if version.startswith("0.3.0-dev.") and int(version.split(".")[-1]) >= 4:
            required.update({"docs/networking.md", "examples/bridge.yaml", "docs/compose.md"})
        if version.startswith("0.3.0-dev.") and int(version.split(".")[-1]) >= 18:
            required.update({"bolt-mcp", "docs/mcp.md", "MCP-NOTICES.txt"})
        if version.startswith("0.3.0-dev.") and int(version.split(".")[-1]) >= 19:
            required.add("docs/remote.md")
        names = set()
        files = set()
        with tarfile.open(path, mode="r:gz") as archive:
            for item in archive:
                parts = Path(item.name).parts
                if (not parts or parts[0] != folder or ".." in parts or item.name in names or
                        item.uname or item.gname or item.uid or item.gid or item.mtime or
                        not (item.isfile() or item.isdir())):
                    raise ValueError(f"Unexpected archive entry {item.name!r}")
                names.add(item.name)
                if not item.isfile():
                    continue
                relative = "/".join(parts[1:])
                files.add(relative)
                data = archive.extractfile(item).read()
                if not data or any(s in data for s in [b"/Users/", b"/private/var/", b"/home/runner/"]):
                    raise ValueError(f"Empty file or local path in {item.name}")
                # Historical standalone demos did not import a metadata helper.
                if relative == "bench/compare.py" and b"from host_info import" in data:
                    required.add("bench/host_info.py")
                if relative in ("bolt", "bolt-mcp"):
                    machine = int.from_bytes(data[18:20], "little")
                    if (data[:6] != b"\x7fELF\x02\x01" or item.mode != 0o755 or
                            machine != {"aarch64": 183, "x86_64": 62}[arch]):
                        raise ValueError(f"Unexpected Linux executable in {path.name}")
        if missing := required - files:
            raise ValueError(f"Missing archive files {sorted(missing)}")
        seen.add((version, arch))
        print(f"Verified {path.name}")
    if len({v for v, _ in seen}) != 1 or len(seen) != 2:
        raise ValueError("Expected both architectures at the same version")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    validate(parser.parse_args().directory)
