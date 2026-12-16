"""Run the Qt client and packaged helper through the system SSH client on loopback.

The test peer authenticates a disposable key and serves two fixed read responses.
It never executes commands or forwards connections. Linux CI exercises the gateway.
"""
import asyncio
import csv
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time
from unittest.mock import patch
import zipfile

import asyncssh
from PySide6.QtWidgets import QApplication

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import engine
import remote_view


async def exercise(home):
    keys = home / ".ssh"
    keys.mkdir(mode=0o700)
    client = asyncssh.generate_private_key("ssh-ed25519")
    host = asyncssh.generate_private_key("ssh-ed25519")
    private_key = keys / "test_key"
    if os.name == "nt":
        # Windows chmod only toggles read-only. Restrict this empty fixture
        # before writing any key material. Never change the runner's SSH files.
        private_key.touch(exist_ok=False)
        identity = subprocess.check_output(["whoami.exe", "/user", "/fo", "csv", "/nh"], text=True)
        sid = next(csv.reader(identity.splitlines()))[1]
        subprocess.run(["icacls.exe", private_key, "/inheritance:r", "/grant:r", f"*{sid}:F"],
                       check=True, stdout=subprocess.DEVNULL)
        # Hosted Windows also adds an explicit OWNER RIGHTS grant. It is
        # separate from the account SID and OpenSSH rejects it on a private key.
        subprocess.run(["icacls.exe", private_key, "/remove:g", "*S-1-3-4"],
                       check=True, stdout=subprocess.DEVNULL)
    else:
        private_key.touch(mode=0o600, exist_ok=False)
    private_key.write_bytes(client.export_private_key())
    calls = []

    class Peer(asyncssh.SSHServer):
        def public_key_auth_supported(self):
            return True

        def validate_public_key(self, username, key):
            return username == "bolt" and key == client.convert_to_public()

    async def respond(process):
        if process.command != "bolt-remote-v1":
            process.exit(1)
            return
        request = json.loads(await process.stdin.read(65536))
        calls.append(request)
        if request["op"] == "containers":
            data = [dict(source="API", status="running", image="alpine:demo", name="worker", id="a" * 64)]
        elif request["op"] == "logs":
            data = "Live output from the test peer"
        else:
            process.exit(1)
            return
        process.stdout.write(json.dumps(dict(actor="reader", role="viewer", production=True,
                                             environment="lab", session="b" * 64,
                                             rights=["containers", "logs"], data=data)) + "\n")
        process.exit(0)

    gui = QApplication.instance() or QApplication([])
    dialog = remote_view.RemoteDialog(None)

    async def settle():
        until = time.monotonic() + 35
        while dialog.pending and time.monotonic() < until:
            gui.processEvents()
            await asyncio.sleep(0.01)
        if dialog.pending:
            raise TimeoutError("The Qt remote helper did not exit")
        gui.processEvents()

    try:
        await settle()
        assert dialog.profiles.count() == 0 and not dialog.session
        async with asyncssh.listen("127.0.0.1", 0, server_factory=Peer, server_host_keys=[host],
                                   process_factory=respond, allow_pty=False) as server:
            port = server.get_port()
            dialog.call("save", dict(name="check", environment="lab", host="127.0.0.1", port=str(port),
                                     user="bolt", key="test_key"))
            await settle()
            assert dialog.profiles.currentText() == "check", dialog.status.text()
            assert (home / ".bolt/remote/check.json").is_file()
            dialog.connect_host()
            await settle()
            assert "SSH failed" in dialog.status.text() and not calls, dialog.status.text()
            (keys / "known_hosts").write_bytes(f"[127.0.0.1]:{port} ".encode() + host.export_public_key())
            dialog.connect_host()
            await settle()
            assert dialog.session and dialog.items.count() == 1, dialog.status.text()
            assert "PRODUCTION" in dialog.context.text() and "reader / viewer" in dialog.context.text()
            assert not dialog.panel["actions"] and dialog.actions.count() == 1
            assert dialog.actions.itemAt(0).widget().text() == "Logs"
            dialog.actions.itemAt(0).widget().click()
            await settle()
            assert dialog.detail.toPlainText() == "Live output from the test peer", dialog.status.text()
            assert dialog.timer.isActive()
            dialog.stop_logs()
            assert [r["op"] for r in calls] == ["containers", "logs"]
            assert calls[1]["args"] == {"id": "a" * 64} and calls[1]["session"] == "b" * 64
            assert all(r["environment"] == "lab" and r["client"] == "desktop" for r in calls)
            dialog.call("forget", confirmed=True)
            await settle()
            assert not dialog.session and not dialog.profiles.count() and not dialog.items.count()
            print("Verified packaged SSH client, unknown-host refusal, viewer permissions, live logs and disconnect.")
    finally:
        dialog.reject()


def main():
    package = Path(sys.argv[1]).resolve(strict=True)
    with tempfile.TemporaryDirectory(prefix="Bolt SSH check ") as folder:
        home = Path(folder)
        if package.suffix == ".zip":
            with zipfile.ZipFile(package) as archive:
                for item in ("Bolt/bolt-mcp.exe", "Bolt/remote.md"):
                    archive.extract(item, home)
            package = home / "Bolt"
        assert (package / "remote.md").is_file()
        with patch.dict(os.environ, HOME=folder, USERPROFILE=folder, QT_QPA_PLATFORM="offscreen",
                        SSH_AUTH_SOCK=""), patch.object(engine, "APP_DIR", package):
            asyncio.run(exercise(home))


if __name__ == "__main__":
    main()
