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

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
OUT = ROOT / "target/desktop"
WINDOWS = sys.platform == "win32"


def stage_engine(binary: Path, package: Path) -> None:
    if not binary.is_absolute() or not binary.is_file():
        raise ValueError("BOLT_BIN must be an absolute path to the Linux x86_64 Bolt CLI.")
    with binary.open("rb") as f:
        header = f.read(20)
    if header[:6] != b"\x7fELF\x02\x01" or header[18:20] != b"\x3e\x00":
        raise ValueError("Expected a Linux x86_64 ELF executable.")
    licenses = binary.parent / "licenses"
    for name in ["Cargo.txt", "COPYRIGHT-library.html", "Apache-2.0.txt", "MIT.txt", "musl-1.2.5.txt"]:
        if not (licenses / name).is_file():
            raise FileNotFoundError(licenses / name)
    (package / "engine").mkdir()
    shutil.copy2(binary, package / "engine/bolt")
    (package / "engine/bolt").chmod(0o755)
    shutil.copytree(licenses, package / "licenses/engine")


def notices(package: Path):
    for source in [ROOT / "LICENSE", ROOT / "THIRD_PARTY.md", HERE / "NOTICES.md", ROOT / "docs/desktop.md"]:
        shutil.copy2(source, package / source.name)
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
    if platform.machine().lower() not in {"amd64", "x86_64"}:
        raise SystemExit("These desktop archives target x86_64.")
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
        if path := os.environ.get("BOLT_BIN"):
            stage_engine(Path(path), package)
        binary = package / ("Bolt.exe" if WINDOWS else "Bolt")
        subprocess.run([str(binary), "--smoke-test"], cwd=work, timeout=45, check=True)
        name = "Bolt-windows-x86_64.zip" if WINDOWS else "Bolt-linux-x86_64.tar.gz"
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
        (OUT / (name + ".sha256")).write_text(f"{digest}  {name}\n", encoding="ascii")
        print(f"Smoke test passed. {name} {digest}", flush=True)


if __name__ == "__main__":
    main()
