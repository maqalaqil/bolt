"""Windows native Mesh checks. The installer job also passes the extracted ZIP."""
import os
from pathlib import Path
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from PySide6.QtWidgets import QApplication

import engine
import mesh_client


class WindowsMeshTests(unittest.TestCase):
    package = None

    @classmethod
    def setUpClass(cls):
        cls.gui = QApplication.instance() or QApplication([sys.argv[0]])

    def setUp(self):
        folder = self.enterContext(tempfile.TemporaryDirectory(prefix="Bolt Mesh "))
        self.home = Path(folder).resolve()
        self.enterContext(patch.dict(os.environ, BOLT_MESH_HOME=str(self.home / "isolated state")))
        self.enterContext(patch.object(mesh_client.sys, "platform", "win32"))
        self.enterContext(patch.object(engine, "APP_DIR", self.package or self.home))
        self.enterContext(patch.object(engine, "connect", side_effect=AssertionError("WSL required")))
        self.client = mesh_client.MeshClient()
        self.addCleanup(self.client.shutdown)
        self.errors = []
        self.client.failure.connect(self.errors.append)

    def wait_for(self, predicate):
        end = time.monotonic() + 20
        while not predicate() and not self.errors and time.monotonic() < end:
            self.gui.processEvents()
            time.sleep(.01)
        self.assertFalse(self.errors, self.errors)
        self.assertTrue(predicate(), "Timed out waiting for the native Mesh helper")

    def test_missing_helper_never_searches_path_or_the_linux_guest(self):
        empty = self.home / "empty"
        empty.mkdir()
        with patch.object(engine, "APP_DIR", empty):
            self.assertEqual(mesh_client.helper(), empty / "bolt-mesh.exe")
            self.client.run(["init"], self.fail, raw=True)
            self.assertIsNone(self.client.request)
            self.assertEqual(len(self.errors), 1)
            self.assertIn("missing", self.errors[0])
            self.assertFalse((self.home / "isolated state").exists())

    def test_staged_worker_and_local_prompt_without_wsl(self):
        if not self.package:
            self.skipTest("run with --package after extracting the Windows desktop archive")
        self.assertEqual(mesh_client.helper(), self.package / "bolt-mesh.exe")
        events = []
        self.client.sharing.connect(events.append)
        self.client.start_worker(["--listen", "127.0.0.1:0", "--share", "stories"])
        self.wait_for(lambda: any(s.startswith("Sharing on 127.0.0.1:") for s in events))
        self.assertTrue((self.home / "isolated state" / "trust-v1" / "device.json").is_file())
        worker = self.client.worker
        self.assertIn("--parent-stdin", worker.arguments())
        self.assertEqual(Path(worker.program()), mesh_client.helper())
        result = []
        self.client.run(["generate", "--tokens", "32"], result.append, b"Once upon a time")
        self.assertNotIn("Once upon a time", " ".join(self.client.request.arguments()))
        self.wait_for(lambda: bool(result))
        self.assertEqual(result[0]["worker"], "local")
        self.assertIn("Lily", result[0]["text"])
        self.client.stop_worker()
        self.wait_for(lambda: self.client.worker is None)
        self.assertEqual(events[-1], "")
        self.client.start_worker(["--listen", "127.0.0.1:0"])
        self.wait_for(lambda: events[-1].startswith("Sharing on "))
        self.client.shutdown()
        self.assertIsNone(self.client.worker)


if __name__ == "__main__":
    if len(sys.argv) == 3 and sys.argv[1] == "--package":
        WindowsMeshTests.package = Path(sys.argv[2]).resolve(strict=True)
        del sys.argv[1:]
    unittest.main(verbosity=2)
