"""Exercise first-run controls against the packaged engine on a rootless Linux host."""
import http.client
import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import app
import engine
from live_containers import check_api_actions, check_containers


def configured_image(store):
    """Seed a versioned local tag in this test's empty store without a registry."""
    tags = Path(store) / "tags"
    tag = "configured:demo"
    config = {
        "Entrypoint": ["/bin/sh", "-ec", 'printf "<%s>\\n" "$@"; exec sleep 45', "example"],
        "Cmd": ["two words", "$HOME", "", "a*b"],
        "Env": [], "WorkingDir": "/", "User": "",
    }
    record = {"version": 1, "rootfs": (tags / "alpine:demo").read_text(), "config": config}
    with (tags / tag).open("x") as file:
        json.dump(record, file)
    return tag, config["Entrypoint"] + config["Cmd"]


class LiveWorkspace(unittest.TestCase):
    def test_api_actions(self):
        binary = Path(os.environ["BOLT_BIN"]).resolve(strict=True)
        archive = Path(os.environ["BOLT_FIXTURE"]).resolve(strict=True)
        with tempfile.TemporaryDirectory() as store, patch.dict(os.environ, {"BOLT_HOME": store}):
            path = Path(store) / "run/bolt.sock"
            path.parent.mkdir(mode=0o700)
            subprocess.run([binary, "import", "alpine:demo", archive], check=True, timeout=30)
            server = subprocess.Popen([binary, "serve", "--socket", path], stdin=subprocess.DEVNULL)

            def request(method, route, expected, body=None):
                connection = http.client.HTTPConnection("localhost")
                connection.sock = socket.socket(socket.AF_UNIX)
                try:
                    connection.sock.settimeout(10)
                    connection.sock.connect(str(path))
                    connection.request(method, "/v1.44/containers/" + route, body)
                    reply = connection.getresponse()
                    self.assertEqual(reply.status, expected)
                    data = reply.read()
                    return json.loads(data) if data else None
                finally:
                    connection.close()

            try:
                deadline = time.monotonic() + 10
                while not path.exists() and time.monotonic() < deadline and server.poll() is None:
                    time.sleep(.01)
                body = {"Image": "alpine:demo", "Cmd": ["/bin/sh", "-ec",
                        "echo run >>/state/runs; wc -l </state/runs; exec sleep 300"],
                        "HostConfig": {"NetworkMode": "none", "Binds": ["desktop-state:/state"]},
                        "StopTimeout": 1}
                identity = request("POST", "create?name=desktop-check", 201, json.dumps(body))["Id"]
                request("POST", identity + "/start", 204)
                launch = 1

                def inspect():
                    nonlocal launch
                    data = request("GET", identity + "/json", 200)
                    if data["State"]["Status"] == "running":
                        # Wait for the application to write its volume before stopping it.
                        deadline = time.monotonic() + 5
                        while True:
                            reply = subprocess.check_output([binary, "container", "logs", "--json", identity], timeout=10)
                            lines = json.loads(reply)["text"].splitlines()
                            if lines and lines[-1].strip() == str(launch):
                                break
                            if time.monotonic() >= deadline:
                                self.fail("Volume marker did not survive the API action.")
                            time.sleep(.03)
                        launch += 1
                    return data

                check_api_actions(engine.Engine(str(binary)), identity, inspect)
                request("DELETE", identity + "?force=1", 204)
            finally:
                server.terminate()
                server.wait(timeout=20)

    def test_starters(self):
        binary = Path(os.environ["BOLT_BIN"]).resolve(strict=True)
        archive = Path(os.environ["BOLT_FIXTURE"]).resolve(strict=True)
        gui = app.application()
        with tempfile.TemporaryDirectory() as store, patch.dict(os.environ, {"BOLT_HOME": store}):
            window = app.Window(smoke=True)
            window.show()

            def settle():
                deadline = time.monotonic() + 30
                while (window.task or window.containers.worker) and time.monotonic() < deadline:
                    gui.processEvents()
                    time.sleep(0.01)
                self.assertIsNone(window.task, "Desktop operation did not finish")

            try:
                window.target.setText(str(binary))
                window.connect_engine()
                settle()
                self.assertIsNotNone(window.engine, window.connection_info.text())
                self.assertEqual(window.pages.currentIndex(), app.CONTAINERS)
                self.assertEqual(window.containers.action.text(), "Open Images")
                window.containers.action.click()
                self.assertEqual(window.pages.currentIndex(), app.IMAGES)
                with patch.object(app.QFileDialog, "getOpenFileName", return_value=(str(archive), "")), \
                     patch.object(app.QInputDialog, "getText", return_value=("alpine:demo", True)), \
                     patch.object(app, "dialog", return_value=True) as confirm:
                    window.import_image()
                    self.assertIn("pending lazy pull", confirm.call_args.args[2])
                settle()
                self.assertEqual(window.image.currentText(), "alpine:demo")
                for index, (output, code) in enumerate([
                    ("Hello from Bolt!", 0), ("Temporary data", 0),
                    ("Clean filesystem confirmed", 0), ("Example error", 37),
                ]):
                    window.example(index)
                    self.assertTrue(window.run_button.isEnabled())
                    window.run_button.click()
                    settle()
                    self.assertEqual(len(window.history), index + 1)
                    self.assertIn(output, window.output.toPlainText())
                    self.assertEqual(window.history[0][5], f"Exit {code}")
                configured = configured_image(store)
                window.go(app.IMAGES)
                window.refresh_store()
                settle()
                self.assertIn(configured[0], window.images)
                check_containers(gui, window, configured)
            finally:
                window.close()
                gui.processEvents()


if __name__ == "__main__":
    unittest.main(verbosity=2)
