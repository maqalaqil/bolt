"""GitHub-hosted Windows acceptance. Invoke via live_wsl.ps1 after packaging."""
from contextlib import contextmanager
import hashlib
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch
import urllib.request
import uuid
import zipfile

DESKTOP = Path(__file__).resolve().parents[1]
# https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/SHA256SUMS
UBUNTU = "https://cdimage.ubuntu.com/ubuntu-base/releases/24.04/release/ubuntu-base-24.04.5-base-amd64.tar.gz"
SHA256 = "e77b6f10c2590cef872b33ee9f635a0e3fd1f57fb074c0e52b5c7f56147a0c86"


class Unavailable(Exception):
    """A known host limitation before the desktop test begins."""


def wsl(*args, boot=False):
    exe = Path(os.environ["SystemRoot"]) / "System32/wsl.exe"
    if boot and not exe.is_file():
        raise Unavailable("wsl.exe is missing")
    result = subprocess.run([exe, *args], env=dict(os.environ, WSL_UTF8="1"),
                            stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                            stderr=subprocess.STDOUT, timeout=90)
    if result.returncode:
        message = result.stdout.decode("utf-8", "replace").replace("\0", "").strip()
        # Only classify import/first-boot errors. A failed job always fails CI.
        limitation = re.search(r"HCS_E_HYPERV_NOT_INSTALLED|0x80370102|0x8007019e|0x800701bc|"
                               r"WSL2 is not supported with your current machine configuration",
                               message, re.IGNORECASE)
        if boot and limitation:
            print(message)
            raise Unavailable(f"WSL 2 or nested virtualization unavailable ({limitation[0]})")
        raise RuntimeError(f"wsl.exe {args[0]} failed ({result.returncode}): {message}")


@contextmanager
def distribution(work):
    archive = work / "ubuntu.tar.gz"
    with urllib.request.urlopen(UBUNTU, timeout=45) as response, archive.open("xb") as output:
        shutil.copyfileobj(response, output)
    with archive.open("rb") as source:
        if hashlib.file_digest(source, "sha256").hexdigest() != SHA256:
            raise RuntimeError("Ubuntu Base checksum mismatch")

    name = "Bolt-CI-" + uuid.uuid4().hex
    folder = work / "distro"
    folder.mkdir()
    # Only a successful import gives us ownership. Never unregister a name
    # supplied by a caller or one rejected by WSL as already registered.
    wsl("--import", name, folder, archive, "--version", "2", boot=True)
    try:
        wsl("--distribution", name, "--user", "root", "--cd", "/", "--exec", "/bin/sh", "-ec",
            r"/usr/sbin/useradd -m -s /bin/sh bolttest && printf '[user]\ndefault=bolttest\n' >/etc/wsl.conf",
            boot=True)
        wsl("--terminate", name)
        wsl("--distribution", name, "--cd", "~", "--exec", "/bin/sh", "-ec",
            'test "$(id -un)" = bolttest && test "$(id -u)" != 0 && test -x /usr/bin/wslpath && test -x /usr/bin/timeout')
        yield name
    finally:
        wsl("--unregister", name)


def workspace(name, binary):
    sys.path.insert(0, str(DESKTOP))
    import app
    from live_containers import check_containers

    gui = app.application()
    app.engine.BUNDLED = binary
    window = app.Window(smoke=True)
    errors = []

    def dialog(parent, title, body, confirm=""):
        if confirm == "Download and import":
            return True
        errors.append(f"{title} {body}")
        return False

    def settle():
        deadline = time.monotonic() + 120
        while window.task and time.monotonic() < deadline:
            gui.processEvents()
            time.sleep(0.01)
        if window.task or errors:
            raise RuntimeError("\n".join(errors) or f"Desktop timed out during {window.progress}")

    with patch.object(app, "dialog", dialog):
        window.show()
        window.go(4)
        window.target.setText(name)
        window.bundled.setChecked(True)
        window.connect_button.click()
        settle()
        if not window.engine or name not in window.engine.prefix or window.images:
            raise RuntimeError(f"Expected a clean WSL 2 engine. {window.connection_info.text()}")
        window.first_image.click()
        settle()
        if window.images != {"alpine:demo": "sha256:" + app.engine.ALPINE["x86_64"]}:
            raise RuntimeError(f"Unexpected starter image: {window.images}")
        for index, (output, code) in enumerate([
            ("Hello from Bolt!", 0), ("Temporary data", 0),
            ("Clean filesystem confirmed", 0), ("Example error", 37),
        ]):
            window.example(index)
            window.run_button.click()
            settle()
            text = window.output.toPlainText()
            if len(window.history) != index + 1 or window.history[0][5] != f"Exit {code}" or output not in text:
                raise RuntimeError(f"Starter {index} failed. {window.outcome.text()} {text}")
        check_containers(gui, window)
        window.close()


def main():
    if (sys.platform != "win32" or os.getenv("GITHUB_ACTIONS") != "true"
            or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted" or os.getenv("RUNNER_ARCH") != "X64"):
        raise SystemExit("Requires a GitHub-hosted Windows x64 runner.")
    package = DESKTOP.parent / "target/desktop/Bolt-windows-x86_64.zip"
    # Exercise DrvFS paths with spaces and keep the VHD on the system drive.
    with tempfile.TemporaryDirectory(prefix="Bolt WSL ", dir=os.environ["LOCALAPPDATA"]) as folder:
        with zipfile.ZipFile(package) as archive:
            binary = Path(archive.extract("Bolt/engine/bolt", folder))
        with distribution(Path(folder)) as name, patch.object(tempfile, "tempdir", folder):
            workspace(name, binary)


if __name__ == "__main__":
    try:
        main()
    except Unavailable as error:
        print(f"::error::Windows WSL 2 acceptance could not start. {error}")
        with open(os.environ["GITHUB_STEP_SUMMARY"], "a", encoding="utf-8") as summary:
            print(f"**Windows WSL 2 acceptance could not start.** {error}. No Linux jobs ran.", file=summary)
        sys.exit(77)
