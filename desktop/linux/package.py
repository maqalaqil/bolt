"""Build a native .deb from the same checked one-directory bundle as the portable app."""
from __future__ import annotations

import hashlib
import platform
import shutil
import subprocess
import sys
import tarfile
import tempfile
import tomllib
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
OUT = ROOT / "target/desktop"
APP_ID = "io.github.maqalaqil.Bolt"
TARGETS = {"x86_64": ("amd64", "2.35", 62), "aarch64": ("arm64", "2.39", 183)}
# Qt's XCB and Wayland plugins are loaded at runtime, outside PyInstaller's
# direct ELF dependency graph. Keep these available on a minimal desktop.
LIBS = """
apparmor coreutils fonts-dejavu-core libdbus-1-3 libegl1 libfontconfig1 libfreetype6
libgcc-s1 libgl1 libglx0 libharfbuzz0b libice6 libopengl0 libsm6 libstdc++6
libwayland-client0 libwayland-cursor0 libwayland-egl1 libx11-6 libx11-xcb1
libxcb1 libxcb-cursor0 libxcb-icccm4 libxcb-image0 libxcb-keysyms1 libxcb-randr0
libxcb-render-util0 libxcb-render0 libxcb-shape0 libxcb-shm0 libxcb-sync1
libxcb-util1 libxcb-xfixes0 libxcb-xinerama0 libxcb-xkb1 libxext6 libxi6
libxkbcommon0 libxkbcommon-x11-0 libxrender1 zlib1g
""".split()


def checksum(path: Path) -> str:
    with path.open("rb") as source:
        return hashlib.file_digest(source, "sha256").hexdigest()


def unpack(archive: Path, directory: Path) -> Path:
    if archive.with_name(archive.name + ".sha256").read_text().strip() != f"{checksum(archive)}  {archive.name}":
        raise ValueError("Portable archive checksum mismatch.")
    with tarfile.open(archive, "r:gz") as bundle:
        bundle.extractall(directory, filter="data")
    app = directory / "Bolt"
    if app.is_symlink() or not app.is_dir() or list(directory.iterdir()) != [app]:
        raise ValueError("Expected a single Bolt application directory.")
    for path in [app, *app.rglob("*")]:
        if path.is_symlink():
            if not path.resolve(strict=True).is_relative_to(app.resolve()):
                raise ValueError(f"External application link: {path}")
            continue
        path.chmod(0o755 if path.is_dir() or path.stat().st_mode & 0o100 else 0o644)
    return app


def validate(app: Path, arch: str) -> None:
    engine = app / "engine"
    programs = (app / "Bolt", engine / "bolt", engine / "bolt-mcp", engine / "bolt-mesh")
    for file in [*programs, engine / "alpine.tar.gz", engine / "SHA256SUMS", engine / "MCP-NOTICES.txt",
                 app / "mesh/README.md", app / "mesh/GO-LICENSE", app / "mesh/internal/builtin/LICENSE",
                 app / "LICENSE", app / "NOTICES.md", app / "licenses/engine/Cargo.txt"]:
        if not file.is_file() or not file.stat().st_size or file.resolve() != app.resolve() / file.relative_to(app):
            raise ValueError(f"Expected bundled file: {file}")
    for executable in programs:
        with executable.open("rb") as src:
            header = src.read(20)
        if (not header.startswith(b"\x7fELF\x02\x01\x01") or int.from_bytes(header[18:20], "little") != TARGETS[arch][2]
                or not executable.stat().st_mode & 0o100):
            raise ValueError(f"Expected an executable {arch} ELF: {executable}")
    # Never give the profile to a dynamically linked build that could be
    # redirected through a user-controlled interpreter or preloaded library.
    elf = subprocess.check_output(["readelf", "-W", "-l", "-d", engine / "bolt"])
    if b"INTERP" in elf or b"(NEEDED)" in elf:
        raise ValueError("The system package requires the static musl engine.")
    entries = (engine / "SHA256SUMS").read_text(encoding="ascii").splitlines()
    if sorted(entries) != sorted(f"{checksum(engine / name)}  {name}" for name in ("alpine.tar.gz", "bolt")):
        raise ValueError("Engine or offline image checksum mismatch.")


def control(arch: str, version: str, size: int) -> str:
    cpu, libc, _ = TARGETS[arch]
    deps = [f"libc6 (>= {libc})", "libglib2.0-0t64 | libglib2.0-0", *LIBS]
    return f"""Package: bolt-desktop
Version: {version.replace('-', '~', 1)}-1
Architecture: {cpu}
Maintainer: maqalaqil <18458259+maqalaqil@users.noreply.github.com>
Section: devel
Priority: optional
Homepage: https://github.com/maqalaqil/bolt
Installed-Size: {size}
Depends: {', '.join(deps)}
Description: Rootless Linux containers for services and one-off jobs
 Run scripts, inspect logs and manage containers locally with Bolt.
 Includes Mesh, MCP Code Mode, the native engine and a verified offline Alpine image.
"""


def stage(app: Path, root: Path, arch: str) -> None:
    def install(source: Path, dest: str, mode: int = 0o644):
        target = root / dest
        target.parent.mkdir(parents=True, exist_ok=True)
        if target.is_symlink() or target.exists():
            raise ValueError(f"Bundle already contains installer path: {dest}")
        shutil.copyfile(source, target)
        target.chmod(mode)

    (root / "usr/lib").mkdir(parents=True)
    app.rename(root / "usr/lib/bolt-desktop")
    (root / "usr/bin").mkdir()
    (root / "usr/bin/bolt-desktop").symlink_to("../lib/bolt-desktop/Bolt")
    (root / "usr/bin/bolt-mcp").symlink_to("../lib/bolt-desktop/engine/bolt-mcp")
    install(HERE / "bolt.desktop", f"usr/share/applications/{APP_ID}.desktop")
    install(ROOT / "assets/bolt.svg", f"usr/share/icons/hicolor/scalable/apps/{APP_ID}.svg")
    install(HERE / "bolt-desktop-engine", "usr/lib/bolt-desktop/bolt-desktop-engine")
    install(ROOT / "LICENSE", "usr/share/doc/bolt-desktop/copyright")
    install(ROOT / "docs/linux.md", "usr/share/doc/bolt-desktop/linux.md")
    size = sum((p.stat().st_size + 1023) // 1024 for p in root.rglob("*") if not p.is_symlink() and p.is_file())
    for script in ("postinst", "prerm"):
        install(HERE / script, f"DEBIAN/{script}", 0o755)
    version = tomllib.loads((ROOT / "Cargo.toml").read_text())["package"]["version"]
    metadata = root / "DEBIAN/control"
    metadata.write_text(control(arch, version, size))
    metadata.chmod(0o644)
    # A private umask on the build host must not hide installed directories.
    for directory in [root, *root.rglob("*")]:
        if not directory.is_symlink() and directory.is_dir():
            directory.chmod(0o755)


def main():
    arch = platform.machine()
    if sys.platform != "linux" or arch not in TARGETS:
        raise SystemExit("Build natively on Linux x86_64 or aarch64.")
    name = f"Bolt-linux-{arch}"
    with tempfile.TemporaryDirectory(dir=OUT) as directory:
        work = Path(directory)
        app = unpack(OUT / (name + ".tar.gz"), work / "archive")
        validate(app, arch)
        root = work / "package"
        stage(app, root, arch)
        deb = work / (name + ".deb")
        subprocess.run(["dpkg-deb", "--root-owner-group", "-Zxz", "-z2", "--build", root, deb], check=True)
        digest = checksum(deb)
        deb.replace(OUT / deb.name)
        (OUT / (deb.name + ".sha256")).write_text(f"{digest}  {deb.name}\n", encoding="ascii")
        print(f"{deb.name} {digest}")


if __name__ == "__main__":
    main()
