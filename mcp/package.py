"""Build an offline MCP executable for the selected Bolt distribution."""
import hashlib
import json
import os
import platform
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
import zipfile

HERE = Path(__file__).resolve().parent
VERSION = "26.15.0"
PINS = {
    "darwin-arm64": "6de622de10ad1bd66a25d6d5d9cef09aafc9b9985a79e83dfa0d52f0c93be406",
    "linux-arm64": "9e5b85bcf94d014fa1790a3215f9d72974ad5832fa9f9b9459fa01d415fd30af",
    "linux-x64": "8cca2e7a67e8e7d21ba7929638b18c5ad1c77a3229c1105b687dd1522b7c3fc6",
    "win-x64": "879421a4c4fc4c77a55c8e12ac1e1dadb3c4d4a52292d89d86a853468ba97f53",
}


def runtime(target, work):
    extension = {"darwin": ".tar.gz", "linux": ".tar.xz", "win": ".zip"}[target.split("-")[0]]
    base = f"node-v{VERSION}-{target}"
    archive = HERE.parent / "target/mcp-pack" / (base + extension)
    archive.parent.mkdir(parents=True, exist_ok=True)
    if not archive.exists():
        tmp = work / archive.name
        subprocess.run(["curl.exe" if os.name == "nt" else "curl", "-q", "-fsSL", "--proto", "=https",
                        "--retry", "3", "--max-time", "240", "-o", tmp,
                        f"https://nodejs.org/dist/v{VERSION}/{archive.name}"], check=True)
        shutil.copyfile(tmp, archive)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != PINS[target]:
        raise ValueError(f"Unverified Node archive: {archive}")
    executable = work / (base + (".exe" if extension == ".zip" else ""))
    if extension == ".zip":
        with zipfile.ZipFile(archive) as z:
            executable.write_bytes(z.read(base + "/node.exe"))
            license_text = z.read(base + "/LICENSE")
    else:
        with tarfile.open(archive) as tar:
            executable.write_bytes(tar.extractfile(base + "/bin/node").read())
            license_text = tar.extractfile(base + "/LICENSE").read()
    executable.chmod(0o755)
    return executable, license_text


def remove_runtime(node):
    # Windows can keep the executable mapped briefly after --build-sea
    # returns. Retry only sharing/lock violations, never an ACL failure.
    for attempt in range(21):
        try:
            node.unlink(missing_ok=True)
            return
        except PermissionError as error:
            if getattr(error, "winerror", None) not in (32, 33) or attempt == 20:
                raise
            time.sleep(0.25)


def package(dest, target):
    host = {"win32": "win"}.get(sys.platform, sys.platform) + "-" + (
        "arm64" if platform.machine().lower() in ("arm64", "aarch64") else "x64")
    if target == "native":
        target = host
    if target not in PINS or host not in PINS:
        raise ValueError(f"Unsupported MCP build {host} -> {target}")
    dest = dest.resolve()
    dest.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as temp:
        work = Path(temp)
        node, notices = runtime(host, work)
        binary = node
        if host != target:
            binary, notices = runtime(target, work)
        npm = shutil.which("npm.cmd" if os.name == "nt" else "npm")
        if not npm:
            raise SystemExit("Building Bolt requires npm. Use an installer to run it without npm.")
        subprocess.run([npm, "ci", "--ignore-scripts", "--no-fund", "--no-audit"], cwd=HERE, check=True)
        subprocess.run([node, "bundle.mjs", work], cwd=HERE, check=True)
        config = work / "sea.json"
        config.write_text(json.dumps({
            "main": "server.cjs", "output": str(dest), "executable": str(binary),
            "disableExperimentalSEAWarning": True, "execArgvExtension": "none",
            "useSnapshot": False, "useCodeCache": False,
        }))
        subprocess.run([node, "--build-sea", config], check=True, cwd=work)
        if os.name == "nt":
            remove_runtime(node)
        dest.chmod(0o755)
        (dest.parent / "MCP-NOTICES.txt").write_bytes(
            b"Node.js " + VERSION.encode() + b"\n" + notices + b"\n\n" + (work / "dependencies.txt").read_bytes())
        if target == "darwin-arm64":
            subprocess.run(["codesign", "--force", "--sign", "-", dest], check=True)


if __name__ == "__main__":
    package(Path(sys.argv[1]), sys.argv[2] if len(sys.argv) > 2 else "native")
