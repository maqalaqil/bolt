"""Manage Bolt's own per-user WSL 2 guest. Never launch a default distribution."""
from __future__ import annotations

from contextlib import contextmanager
import ctypes
import hashlib
import io
import json
import os
from pathlib import Path
import re
import secrets
import sys
import tarfile
import tempfile
import time

import engine

HOME = "/home/bolt"
BIN = HOME + "/.bolt-desktop/bolt"
STARTER = HOME + "/.bolt-desktop/alpine.tar.gz"
RUN_ONCE = r"Software\Microsoft\Windows\CurrentVersion\RunOnce"
RESUME = "BoltDesktopCompleteSetup"
SETUP = ("Windows Subsystem for Linux 2 is required. Windows may download components, "
         "ask for administrator approval and need a restart. Bolt will reopen once at sign-in.")
MISSING = re.compile(r"WSL_E_WSL_OPTIONAL_COMPONENT_REQUIRED|WSL_E_WSL2_NEEDED|"
                     r"WSL_E_VIRTUAL_MACHINE_PLATFORM_REQUIRED|WSL_E_INSTALL_COMPONENT|"
                     r"0x8007019e|0x800701bc|wsl(?:\.exe)? --install|"
                     r"Windows Subsystem for Linux (?:is not installed|has not been enabled)", re.I)
VIRTUALIZATION = re.compile(r"HCS_E_HYPERV_NOT_INSTALLED|0x80370102", re.I)


class SetupRequired(RuntimeError):
    """Only a separate, confirmed action may request Windows elevation."""


def _system_wsl() -> Path:
    if sys.platform != "win32":
        raise RuntimeError("The managed Windows runtime requires Windows x64.")
    # Do not use PATH, a user-provided folder, or %SystemRoot% for an elevated process.
    directory = ctypes.create_unicode_buffer(32768)
    if not 0 < ctypes.windll.kernel32.GetSystemDirectoryW(directory, len(directory)) < len(directory):
        raise ctypes.WinError()
    path = Path(directory.value) / "wsl.exe"
    if not path.is_file():
        raise RuntimeError("Windows is missing its WSL installer. Install current Windows updates and reopen Bolt.")
    return path


def _bundle(app_dir: Path) -> dict[str, bytes]:
    folder = app_dir / "engine"
    expected = {}
    for line in (folder / "SHA256SUMS").read_text("ascii").splitlines():
        match = re.fullmatch(r"([0-9a-f]{64})  (bolt|alpine\.tar\.gz)", line)
        if not match or match[2] in expected:
            raise RuntimeError("Invalid Bolt runtime checksums. Reinstall the full Windows package.")
        expected[match[2]] = match[1]
    if set(expected) != {"bolt", "alpine.tar.gz"} or expected["alpine.tar.gz"] != engine.ALPINE["x86_64"]:
        raise RuntimeError("The Windows package needs the pinned Alpine x86_64 starter and Bolt engine.")
    data = {}
    for name, digest in expected.items():
        data[name] = (folder / name).read_bytes()
        if not data[name] or hashlib.sha256(data[name]).hexdigest() != digest:
            raise RuntimeError(f"Checksum mismatch for {name}. Reinstall the full Windows package.")
    return data


def _archive(path: Path, token: str, files: dict[str, bytes]):
    """Build a Linux tar stream without unpacking any guest paths on Windows."""
    accounts = {
        "etc/passwd": b"bolt:x:1000:1000:Bolt:/home/bolt:/bin/sh\n",
        "etc/group": b"bolt:x:1000:\n",
        "etc/shadow": b"bolt:!:::::::\n",
    }
    with tarfile.open(fileobj=io.BytesIO(files["alpine.tar.gz"]), mode="r:gz") as source, \
            tarfile.open(path, "w") as target:
        for item in source:
            name = item.name.removeprefix("./")
            contents = source.extractfile(item) if item.isfile() else None
            if name in accounts:
                body = contents.read().rstrip(b"\n") + b"\n" + accounts.pop(name)
                item.size = len(body)
                contents = io.BytesIO(body)
            target.addfile(item, contents)
        if accounts:
            raise RuntimeError("The Alpine starter lacks the expected account files.")

        def add(name, mode, data=None, owner=0):
            item = tarfile.TarInfo(name.lstrip("/"))
            item.mode, item.uid, item.gid = mode, owner, owner
            if data is None:
                item.type = tarfile.DIRTYPE
                target.addfile(item)
            else:
                item.size = len(data)
                target.addfile(item, io.BytesIO(data))

        add("etc/bolt-runtime-id", 0o444, token.encode("ascii"))
        add("etc/wsl.conf", 0o644, b"[user]\ndefault=bolt\n[interop]\nenabled=false\nappendWindowsPath=false\n")
        add(HOME, 0o700, owner=1000)
        add(HOME + "/.bolt-desktop", 0o700, owner=1000)
        add(BIN, 0o700, files["bolt"], 1000)
        add(STARTER, 0o600, files["alpine.tar.gz"], 1000)


@contextmanager
def _locked(folder: Path):
    folder.mkdir(parents=True, exist_ok=True)
    # The OS releases this byte-range lock even if a window dies during import.
    with (folder / "setup.lock").open("a+b") as lock:
        lock.seek(0)
        try:
            if os.name == "nt":
                import msvcrt
                msvcrt.locking(lock.fileno(), msvcrt.LK_NBLCK, 1)
            else:  # Cross-platform unit tests
                import fcntl
                fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except OSError:
            raise RuntimeError("Another Bolt window is setting up this runtime. Try again when it finishes.") from None
        yield


def _record(path: Path, state: dict):
    with tempfile.TemporaryDirectory(dir=path.parent) as work:
        pending = Path(work) / "runtime.json"
        with pending.open("x", encoding="ascii") as output:
            json.dump(state, output)
            output.flush()
            os.fsync(output.fileno())
        # Windows can briefly hold a sharing lock on a newly scanned file.
        # Publish atomically, preserving the previous identity on failure.
        for attempt in range(6):
            try:
                os.replace(pending, path)
                return
            except OSError as exc:
                if getattr(exc, "winerror", None) not in (32, 33) or attempt == 5:
                    raise
                time.sleep(0.05 * (attempt + 1))


def _state(path: Path) -> dict:
    if not path.exists():
        if (path.parent / "distro").exists():
            raise RuntimeError("Found Bolt data without its registration record. Restore runtime.json before reconnecting.")
        state = {"name": "Bolt-" + secrets.token_hex(12), "token": secrets.token_hex(32), "ready": False}
        _record(path, state)
        return state
    try:
        state = json.loads(path.read_text("ascii"))
        if (set(state) == {"name", "token", "ready"} and type(state["ready"]) is bool
                and re.fullmatch(r"Bolt-[0-9a-f]{24}", state["name"])
                and re.fullmatch(r"[0-9a-f]{64}", state["token"])):
            return state
    except (TypeError, ValueError, KeyError):
        pass
    raise RuntimeError("Invalid Bolt runtime.json. Restore the registration record. Your guest data was preserved.")


def _checked(result: engine.Result, *, status=False):
    if result.code and not result.cancelled:
        if status and "WSL_E_DEFAULT_DISTRO_NOT_FOUND" in result.text and not result.timed_out:
            return ""  # An empty WSL installation is ready for its first import.
        # An absent WSL installation can print its setup prompt and then wait
        # for console input for a minute. A silent timeout alone proves nothing.
        if MISSING.search(result.text) or result.code in (0x8007019E, 0x800701BC):
            raise SetupRequired(SETUP)
        if VIRTUALIZATION.search(result.text):
            raise RuntimeError("WSL 2 could not start. Enable hardware virtualization and Virtual Machine Platform, "
                               "then restart Windows. " + result.text.strip()[:400])
    return result.checked()


# No user-supplied text becomes shell syntax. Verify the identity of a recovered
# registration before any guest writes. All Linux commands run as the regular user.
PROBE = r'''set -eu
test "$(id -u)" = 1000 && test "$HOME" = /home/bolt && test "$(uname -m)" = x86_64 || exit 1
/usr/bin/timeout -k 2s 5s /bin/true
uname -r
cat /etc/bolt-runtime-id
'''
UPDATE = r'''set -eu
umask 077
tmp=$(mktemp "$HOME/.bolt-desktop/update.XXXXXX")
trap 'rm -f "$tmp"' EXIT
cp "$1" "$tmp"
actual=$(sha256sum "$tmp")
test "$2" = "${actual%% *}"
chmod "$3" "$tmp"
test ! -d "$4"
mv -f "$tmp" "$4"
'''


def _verify_payload(run, prefix, app_dir, files):
    for name, path, mode in (("bolt", BIN, "700"), ("alpine.tar.gz", STARTER, "600")):
        digest = hashlib.sha256(files[name]).hexdigest()
        result = run.run([*prefix, "/usr/bin/sha256sum", path])
        if result.cancelled or result.timed_out:
            result.checked()
        if result.code or result.text.split() != [digest, path]:
            # Upgrade only these two files, never the image store or the VHD.
            source = engine.mapped_path(run, prefix, app_dir / "engine" / name)
            run.run([*prefix, "/bin/sh", "-ec", UPDATE, "bolt-update", source, digest, mode, path], 60).checked()


def connect(run: engine.Runner, app_dir: Path):
    """Connect or finish an interrupted import. No elevation, downloads or resets."""
    files = _bundle(app_dir)
    wsl = str(_system_wsl())
    _checked(run.run([wsl, "--status"], 30), status=True)
    folder = Path(os.environ["LOCALAPPDATA"]) / "Bolt" / "Runtime"
    with _locked(folder):
        path = folder / "runtime.json"
        state = _state(path)
        name = state["name"]
        distro = folder / "distro"
        if not state["ready"]:
            # On recovery, a cancelled WSL client may have completed import.
            # Never reuse a populated virtual disk for a second import.
            installed = False
            if distro.exists():
                names = _checked(run.run([wsl, "--list", "--quiet"], 30))
                installed = name in names.splitlines()
                if not installed and any(distro.iterdir()):
                    raise RuntimeError("Bolt found an unregistered guest disk. Your data was preserved. "
                                       "Check the WSL registration before retrying.")
            if not installed:
                distro.mkdir(exist_ok=True)
                with tempfile.TemporaryDirectory(dir=folder) as work:
                    archive = Path(work) / "runtime.tar"
                    _archive(archive, state["token"], files)
                    _checked(run.run([wsl, "--import", name, str(distro), str(archive), "--version", "2"], 240))

        prefix = (wsl, "--distribution", name, "--user", "bolt", "--cd", HOME, "--exec")
        probe = _checked(run.run([*prefix, "/bin/sh", "-ec", PROBE], 90)).splitlines()
        if len(probe) != 2 or "wsl2" not in probe[0].lower() or probe[1] != state["token"]:
            raise RuntimeError("Could not verify Bolt's dedicated WSL 2 guest. No guest files were changed.")
        _verify_payload(run, prefix, app_dir, files)
        client = engine.Engine(BIN, prefix, f"Bolt · WSL 2 · {name}", "x86_64", managed_wsl=True)
        version = run.run(client.arguments("--version")).checked().strip()
        if not re.fullmatch(r"bolt [0-9][0-9A-Za-z._+-]*", version):
            raise RuntimeError("The bundled engine did not report a Bolt version.")
        images = client.load_images(run)
        if "alpine:demo" not in images:
            # The engine holds its per-tag lock across check and import. A
            # pending lazy pull remains hidden until its owner materializes it.
            run.run(client.arguments("import", "--if-absent", "alpine:demo", STARTER, timeout=180), 185).checked()
            images = client.load_images(run)
        if not state["ready"]:
            # A partial setup must be retried before other Windows clients
            # can treat the registration as a usable engine.
            _record(path, dict(state, ready=True))
        return client, version, images


def _elevated_install(wsl: Path) -> int:
    """Ask the OS to run exactly the Microsoft WSL installer. Never elevate Bolt."""
    from ctypes import wintypes as w

    class ExecuteInfo(ctypes.Structure):
        _fields_ = [
            ("cbSize", w.DWORD), ("fMask", w.ULONG), ("hwnd", w.HWND), ("lpVerb", w.LPCWSTR),
            ("lpFile", w.LPCWSTR), ("lpParameters", w.LPCWSTR), ("lpDirectory", w.LPCWSTR),
            ("nShow", ctypes.c_int), ("hInstApp", w.HINSTANCE), ("lpIDList", w.LPVOID),
            ("lpClass", w.LPCWSTR), ("hkeyClass", w.HKEY), ("dwHotKey", w.DWORD),
            ("hIcon", w.HANDLE), ("hProcess", w.HANDLE),
        ]

    shell = ctypes.WinDLL("shell32", use_last_error=True)
    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    info = ExecuteInfo()
    info.cbSize = ctypes.sizeof(info)
    info.fMask = 0x40 | 0x100  # SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC
    info.lpVerb, info.lpFile, info.nShow = "runas", str(wsl), 1
    info.lpDirectory = str(wsl.parent)
    info.lpParameters = "--install --no-distribution"
    if not shell.ShellExecuteExW(ctypes.byref(info)):
        error = ctypes.get_last_error()
        if error == 1223:
            raise RuntimeError("Windows setup was cancelled. Reconnect when you are ready.") from None
        raise ctypes.WinError(error)
    if not info.hProcess:
        raise RuntimeError("Windows could not provide an installer status. Reopen Bolt after Windows setup.")
    process = w.HANDLE(info.hProcess)
    try:
        result = kernel.WaitForSingleObject(process, 900_000)
        if result == 258:
            raise RuntimeError("Windows setup is still running. Reopen Bolt after Windows setup finishes.")
        code = w.DWORD()
        if result or not kernel.GetExitCodeProcess(process, ctypes.byref(code)):
            raise ctypes.WinError(ctypes.get_last_error())
        return code.value
    finally:
        kernel.CloseHandle(process)


def _resume_once(app_dir: Path) -> bool:
    app = Path(sys.executable).resolve()
    command = f'"{app}"'
    if not getattr(sys, "frozen", False) or app.parent != app_dir.resolve() or len(command) > 260:
        return False
    import winreg
    with winreg.CreateKeyEx(winreg.HKEY_CURRENT_USER, RUN_ONCE, 0, winreg.KEY_SET_VALUE) as key:
        winreg.SetValueEx(key, RESUME, 0, winreg.REG_SZ, command)
    return True


def install_wsl(app_dir: Path) -> str:
    """Call only after explicit confirmation of elevation and one-time resume."""
    code = _elevated_install(_system_wsl())
    if code not in (0, 3010):
        raise RuntimeError(f"Windows WSL installation failed (0x{code:08X}). Check Windows Update and try again.")
    try:
        if _resume_once(app_dir):
            return "Restart Windows when convenient. Bolt will reopen once at sign-in to finish setup."
    except OSError:
        pass  # A managed device may restrict RunOnce.
    return "Restart Windows when convenient, then reopen Bolt to finish setup."
