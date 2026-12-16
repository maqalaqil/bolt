"""Hosted Windows acceptance. The real packaged app provisions its own WSL guest."""
import faulthandler
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import tomllib
from unittest.mock import patch
import zipfile

DESKTOP = Path(__file__).resolve().parents[1]


def workspace(package: Path, name: str):
    sys.path.insert(0, str(DESKTOP))
    import app
    import engine
    from live_containers import check_containers

    gui = app.application()
    errors = []

    def dialog(parent, title, body, confirm=""):
        errors.append(f"{title} {body}")
        return False

    def settle():
        deadline = time.monotonic() + 120
        gui.processEvents()
        while window.task and time.monotonic() < deadline:
            gui.processEvents()
            time.sleep(0.01)
        if window.task or errors:
            raise RuntimeError("\n".join(errors) or f"Desktop timed out during {window.progress}")

    # Exercise the same default selection as a bundled app. Do not inject a
    # distro, create an account, install packages or replace the runtime bridge.
    with patch.object(engine, "APP_DIR", package), patch.object(engine, "BUNDLED", package / "engine/bolt"), \
            patch.object(sys, "frozen", True, create=True), patch.object(app, "dialog", dialog):
        print("Connecting the desktop to the installed guest", flush=True)
        window = app.Window()
        window.show()
        settle()
        if window.pages.currentIndex() != app.CONTAINERS:
            raise RuntimeError(f"Unexpected first page. {window.connection_info.text()}")
        client = window.engine
        if not client or name not in client.prefix:
            raise RuntimeError(f"Did not reconnect to the first launch guest. {window.connection_info.text()}")
        if window.images != {"alpine:demo": "sha256:" + engine.ALPINE["x86_64"]}:
            raise RuntimeError(f"Unexpected starter image: {window.images}")
        runner = engine.Runner()
        uid = runner.run([*client.prefix, "/usr/bin/id", "-u"]).checked().strip()
        if uid != "1000":
            raise RuntimeError(f"Expected a regular Linux account, got UID {uid}.")
        # Verify real DrvFS access for future upgrades and user image imports.
        archive = engine.mapped_path(runner, client.prefix, package / "engine/alpine.tar.gz")
        digest = runner.run([*client.prefix, "/usr/bin/sha256sum", archive]).checked().split()[0]
        if digest != engine.ALPINE["x86_64"]:
            raise RuntimeError("The mapped package path did not match the running image.")
        for index, (output, code) in enumerate([
            ("Hello from Bolt!", 0), ("Temporary data", 0),
            ("Clean filesystem confirmed", 0), ("Example error", 37),
        ]):
            print(f"Running desktop example {index}", flush=True)
            window.example(index)
            window.run_button.click()
            settle()
            text = window.output.toPlainText()
            if len(window.history) != index + 1 or window.history[0][5] != f"Exit {code}" or output not in text:
                raise RuntimeError(f"Starter {index} failed. {window.outcome.text()} {text}")
        check_containers(gui, window)
        window.dirty = False
        window.close()


def main():
    if (sys.platform != "win32" or os.getenv("GITHUB_ACTIONS") != "true"
            or os.getenv("RUNNER_ENVIRONMENT") != "github-hosted" or os.getenv("RUNNER_ARCH") != "X64"):
        raise SystemExit("Requires a GitHub-hosted Windows x64 runner.")
    package = Path(sys.argv[1]).resolve(strict=True)
    with zipfile.ZipFile(DESKTOP.parent / "target/desktop/Bolt-windows-x86_64.zip") as archive:
        for item in ("Bolt.exe", "bolt-mcp.exe", "MCP-NOTICES.txt", "remote.md", "engine/bolt", "engine/alpine.tar.gz", "engine/SHA256SUMS"):
            if (package / item).read_bytes() != archive.read("Bolt/" + item):
                raise RuntimeError(f"Installer changed the package contents at {item}.")
    runtime = Path(os.environ["LOCALAPPDATA"]) / "Bolt/Runtime"
    record = runtime / "runtime.json"
    if record.exists() or (runtime / "distro").exists():
        raise SystemExit("The live test requires a clean, disposable runner.")
    with tempfile.TemporaryDirectory(prefix="Bolt check ") as work:
        report = Path(work) / "result.txt"
        print("Checking the installed executable and first WSL launch", flush=True)
        first = subprocess.run([package / "Bolt.exe", "--check-install", report],
                               stdin=subprocess.DEVNULL, timeout=150)
        status = report.read_text(encoding="utf-8").strip() if report.is_file() else ""
        print(f"First launch exited with {first.returncode}. {status}", flush=True)
        with (DESKTOP.parent / "Cargo.toml").open("rb") as cargo:
            version = tomllib.load(cargo)["package"]["version"]
        if first.returncode or status != f"bolt {version}\nalpine:demo OK":
            raise RuntimeError("The actual installed application could not initialize WSL 2 and run a job.")
    subprocess.run([sys.executable, DESKTOP.parent / "mcp/smoke.py", package / "bolt-mcp.exe", "--run"],
                   check=True, timeout=90)
    before = json.loads(record.read_text(encoding="ascii"))
    if before["ready"] is not True:
        raise RuntimeError("The first launch did not finish setup.")
    faulthandler.dump_traceback_later(90, repeat=True)
    try:
        workspace(package, before["name"])
    finally:
        faulthandler.cancel_dump_traceback_later()
    if json.loads(record.read_text(encoding="ascii")) != before:
        raise RuntimeError("Reconnecting replaced the managed guest.")
    print("Verified first use, offline starter, reconnect and all four Windows examples.", flush=True)


if __name__ == "__main__":
    main()
