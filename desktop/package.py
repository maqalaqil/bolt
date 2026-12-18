"""Build a local, one-directory Qt application. Run on each target operating system."""
from __future__ import annotations

import hashlib
import importlib.metadata
import os
import platform
import shutil
import subprocess
import sys
import sysconfig
import tarfile
import tempfile
import zipfile
from pathlib import Path

import engine

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
OUT = ROOT / "target/desktop"
WINDOWS = sys.platform == "win32"
ELF_MACHINE = {"x86_64": 62, "aarch64": 183}


def target_architecture() -> str:
    machine = platform.machine().lower()
    if machine in ("amd64", "x86_64"):
        return "x86_64"
    if not WINDOWS and machine in ("aarch64", "arm64"):
        return "aarch64"
    raise SystemExit("Build on Linux x86_64 or aarch64, or Windows x86_64.")


def stage_engine(binary: Path, package: Path) -> None:
    arch = target_architecture()
    if not binary.is_absolute() or not binary.is_file():
        raise ValueError(f"BOLT_BIN must be an absolute path to the Linux {arch} Bolt CLI.")
    with binary.open("rb") as f:
        header = f.read(64)
    # ELF64, little endian, version 1. Accept executable and PIE binaries.
    if (len(header) != 64 or header[:7] != b"\x7fELF\x02\x01\x01"
            or int.from_bytes(header[16:18], "little") not in (2, 3)
            or int.from_bytes(header[18:20], "little") != ELF_MACHINE[arch]):
        raise ValueError(f"Expected a Linux {arch} ELF executable.")
    licenses = binary.parent / "licenses"
    for name in ["Cargo.txt", "COPYRIGHT-library.html", "Apache-2.0.txt", "MIT.txt", "musl-1.2.5.txt"]:
        if not (licenses / name).is_file():
            raise FileNotFoundError(licenses / name)
    (package / "engine").mkdir()
    shutil.copy2(binary, package / "engine/bolt")
    (package / "engine/bolt").chmod(0o755)
    shutil.copytree(licenses, package / "licenses/engine")


def stage_starter(package: Path, arch: str):
    """Put the pinned starter beside the engine. Only the build needs the CDN."""
    folder = package / "engine"
    image = folder / "alpine.tar.gz"
    if fixture := os.environ.get("BOLT_FIXTURE"):
        shutil.copyfile(fixture, image)
    else:
        subprocess.run(["curl.exe" if WINDOWS else "curl", "-q", "-fsSL",
                        "--proto", "=https", "--proto-redir", "=https",
                        "--max-time", "120", "--retry", "2", "-o", str(image),
                        engine.alpine_url(arch)], check=True)
    with image.open("rb") as src:
        if hashlib.file_digest(src, "sha256").hexdigest() != engine.ALPINE[arch]:
            raise ValueError(f"Alpine {arch} archive checksum mismatch.")
    (folder / "SHA256SUMS").write_bytes(engine.bundle_checksums(folder, arch))


def stage_endpoint(package: Path):
    """Build the Docker endpoint for Windows programs, with its notices."""
    folder = ROOT / "windows"
    flags = f"--remap-path-prefix={Path.home()}=/build/home"
    target = ROOT / "target/windows"
    subprocess.run(["cargo", "build", "--locked", "--release", "--target-dir", target], cwd=folder, check=True,
                   env=dict(os.environ, CARGO_ENCODED_RUSTFLAGS=flags + "\x1f-Ctarget-feature=+crt-static"))
    shutil.copy2(target / "release/bolt-engine.exe", package / "bolt-engine.exe")
    # A Linux program that the engine command installs in its WSL guest.
    shutil.copy2(Path(os.environ["BOLT_BIN"]).with_name("bolt-idmap"), package / "bolt-idmap")
    text = subprocess.run([sys.executable, ROOT / "scripts/licenses.py", "x86_64-pc-windows-msvc"],
                          cwd=folder, check=True, stdout=subprocess.PIPE,
                          env=dict(os.environ, PYTHONUTF8="1")).stdout
    (package / "ENGINE-NOTICES.txt").write_bytes(text)


def notices(package: Path):
    for source in [ROOT / "LICENSE", ROOT / "THIRD_PARTY.md", HERE / "NOTICES.md", ROOT / "docs/desktop.md"]:
        shutil.copy2(source, package / source.name)
    guide = "windows.md" if WINDOWS else "linux.md"
    shutil.copy2(ROOT / "docs" / guide, package / guide)
    dest = package / "licenses"
    shutil.copytree(HERE / "licenses", dest)
    python = next(path for path in [
        Path(sys.base_prefix) / "LICENSE.txt",
        Path(sysconfig.get_path("stdlib")) / "LICENSE.txt",
    ] if path.is_file())
    shutil.copy2(python, dest / "Python.txt")
    pi = importlib.metadata.distribution("pyinstaller")
    license_path = next(f for f in pi.files if str(f).endswith("licenses/COPYING.txt"))
    shutil.copy2(pi.locate_file(license_path), dest / "PyInstaller.txt")


def main():
    if not (WINDOWS or sys.platform.startswith("linux")):
        raise SystemExit("Build on Linux or Windows. Use macos/package.sh for the native Mac app.")
    arch = target_architecture()
    os.environ["QT_QPA_PLATFORM"] = "offscreen"
    OUT.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=OUT) as folder:
        work = Path(folder)
        command = [sys.executable, "-m", "PyInstaller", "--clean", "--noconfirm", "--onedir",
                   "--name", "Bolt", "--windowed", "--noupx", "--log-level", "WARN",
                   "--specpath", str(work), "--workpath", str(work / "build"),
                   "--distpath", str(work), "--add-data", f"{ROOT / 'assets/bolt.svg'}:.",
                   "--hidden-import", "PySide6.QtSvg"]
        if WINDOWS:
            from PySide6.QtGui import QGuiApplication, QIcon
            app = QGuiApplication([])
            icon = work / "bolt.ico"
            if not QIcon(str(ROOT / "assets/bolt.svg")).pixmap(256, 256).save(str(icon), "ICO"):
                raise RuntimeError("Could not create the Windows application icon.")
            command += ["--icon", str(icon)]
        subprocess.run([*command, str(HERE / "app.py")], check=True, cwd=work)
        package = work / "Bolt"
        notices(package)
        if WINDOWS:
            shutil.copyfile(icon, package / "bolt.ico")
        if not (path := os.environ.get("BOLT_BIN")):
            raise SystemExit("Set BOLT_BIN to a packaged Linux engine with its license notices.")
        stage_engine(Path(path), package)
        stage_starter(package, arch)
        server = package / ("bolt-mcp.exe" if WINDOWS else "engine/bolt-mcp")
        if WINDOWS:
            stage_endpoint(package)
        subprocess.run([sys.executable, ROOT / "mcp/package.py", server], check=True)
        subprocess.run([sys.executable, ROOT / "mcp/smoke.py", server], check=True)
        shutil.copy2(ROOT / "docs/mcp.md", package / "mcp.md")
        shutil.copy2(ROOT / "docs/remote.md", package / "remote.md")
        mesh = package / ("bolt-mesh.exe" if WINDOWS else "engine/bolt-mesh")
        subprocess.run([sys.executable, ROOT / "mesh/scripts/package.py", mesh, package / "mesh"], check=True)
        # Exercise Qt's private pipe, key rotation and parent shutdown against
        # the exact helper about to ship. Each run uses an isolated Mesh home.
        subprocess.run([sys.executable, "-B", HERE / "tests/test_mesh_cluster.py"],
                       env=dict(os.environ, BOLT_MESH_TEST_BINARY=str(mesh)), timeout=60, check=True)
        for guide in [package / "desktop.md", package / ("windows.md" if WINDOWS else "linux.md")]:
            guide.write_text(guide.read_text(encoding="utf-8").replace("(../mesh/", "(mesh/"), encoding="utf-8")
        binary = package / ("Bolt.exe" if WINDOWS else "Bolt")
        subprocess.run([str(binary), "--smoke-test"], cwd=work, timeout=45, check=True)
        name = "Bolt-windows-x86_64.zip" if WINDOWS else f"Bolt-linux-{arch}.tar.gz"
        archive = work / name
        if WINDOWS:
            with zipfile.ZipFile(archive, "w", zipfile.ZIP_DEFLATED) as output:
                for file in sorted(package.rglob("*")):
                    if file.is_file():
                        output.write(file, file.relative_to(work))
        else:
            with tarfile.open(archive, "w:gz") as output:
                output.add(package, arcname="Bolt")
        with archive.open("rb") as src:
            digest = hashlib.file_digest(src, "sha256").hexdigest()
        archive.replace(OUT / name)
        (OUT / (name + ".sha256")).write_bytes(f"{digest}  {name}\n".encode("ascii"))
        print(f"Smoke test passed. {name} {digest}", flush=True)


if __name__ == "__main__":
    main()
