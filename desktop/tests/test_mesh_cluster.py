"""Model and API actions use explicit consent, private input and pinned routes."""
import os
from pathlib import Path
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from PySide6.QtWidgets import QApplication, QFileDialog

from mesh_view import MeshPage, QWEN


class ClusterPanel(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.app = QApplication.instance() or QApplication([sys.argv[0]])

    def setUp(self):
        self.page = MeshPage(smoke=True)
        self.addCleanup(self.page.close)
        self.addCleanup(self.page.shutdown)
        self.run_helper = self.enterContext(patch.object(self.page.client, "run"))
        self.confirm = self.enterContext(patch.object(self.page, "confirm", return_value=False))

    def test_download_import_and_chat(self):
        page = self.page
        digest = next(k for k, v in QWEN.items() if v[1] == "qwen-7b")
        page.download(digest)
        self.run_helper.assert_not_called()
        self.confirm.return_value = True
        page.download(digest)
        self.assertEqual(self.run_helper.call_args.args[0], ["download", "qwen-7b"])
        with patch.object(QFileDialog, "getOpenFileName", return_value=("trusted.GGUF", "")) as choose:
            page.import_model()
            choose.assert_called_once()
        self.assertEqual(self.run_helper.call_args.args[0], ["import", "trusted.GGUF"])
        with patch.object(QFileDialog, "getOpenFileName", side_effect=[("weights.bin", ""), ("vocab", "")]):
            page.import_model()
        self.assertEqual(self.run_helper.call_args.args[0], ["import", "weights.bin", "vocab"])
        catalog = dict(stories="f"*64, ids=[digest])
        page.set_models(catalog)
        page.model.setCurrentIndex(1)
        page.model.activated.emit(1)
        page.set_models(catalog)
        self.assertEqual(page.model.currentData(), digest)
        self.assertTrue(page.chat.isChecked())
        self.assertEqual(page.memory.value(), 6144)
        page.prompt.setPlainText("private text")
        page.execute()
        args, reply, body = self.run_helper.call_args.args
        self.assertIn("--chat", args)
        self.assertIn(digest, args)
        self.assertEqual(body, b"private text")
        self.assertNotIn("private text", args)
        reply(dict(text="hello", worker="local"))
        self.assertEqual(page.output.toPlainText(), "hello")
        page.chat.setChecked(False)
        page.execute()
        self.assertNotIn("--chat", self.run_helper.call_args.args[0])

    def test_capacity_summary_pins_workers_and_flags_missing_models(self):
        page = self.page
        page.mode.setCurrentIndex(2)
        page.set_models(dict(stories="f"*64, ids=[]))
        page.selected = [dict(name="one", fingerprint="a"*64), dict(name="two", fingerprint="b"*64)]
        page.gpu.setChecked(True)
        page.memory.setValue(2048)
        page.probe_chain()
        args, reply = self.run_helper.call_args.args
        self.assertEqual(args, ["status", "--on", "one,two", "--pins", "a"*64 + "," + "b"*64])
        reply([dict(name="one", online=True, free_memory_mib=2048, free_cpus=2, models=["f"*64], gpu="Metal"),
               dict(name="two", online=True, free_memory_mib=2048, free_cpus=0, models=None)])
        self.assertIn("6,144 MiB", page.capacity.text())
        self.assertIn("Model not shared", page.capacity.text())
        self.assertIn("GPU required", page.capacity.text())
        self.assertFalse(page.capacity.isHidden())
        page.memory.setValue(4096)
        self.assertTrue(page.capacity.isHidden())

    def test_api_consent_and_snapshot(self):
        page = self.page
        start = self.enterContext(patch.object(page.client, "start_api"))
        page.mode.setCurrentIndex(2)
        page.start_api()
        self.confirm.assert_not_called()
        page.selected = [dict(name="one", fingerprint="a"*64), dict(name="two", fingerprint="b"*64)]
        page.chain.setText("This device → one → two")
        page.start_api()
        start.assert_not_called()
        self.confirm.return_value = True
        page.gpu.setChecked(True)
        page.memory.setValue(2048)
        page.start_api()
        start.assert_called_once_with(["--split", "one,two", "--pins", "a"*64 + "," + "b"*64,
                                       "--memory", "2048", "--gpu"])
        page.client.api_changed.emit("Ready")
        page.mode.setCurrentIndex(0)
        self.assertIn("one → two", page.api_status.text())
        self.assertFalse(page.stop_api.isHidden())
        page.client.api_changed.emit("")
        self.assertTrue(page.copy_key.isHidden())
        self.assertTrue(page.stop_api.isHidden())

    def test_native_api_restarts_with_fresh_key_and_stops_on_quit(self):
        helper = os.getenv("BOLT_MESH_TEST_BINARY")
        if not helper:
            self.skipTest("Set BOLT_MESH_TEST_BINARY to a staged native helper")
        home = self.enterContext(tempfile.TemporaryDirectory())
        self.enterContext(patch.dict(os.environ, BOLT_MESH_HOME=home))
        self.enterContext(patch("mesh_client.helper", return_value=Path(helper).resolve(strict=True)))
        client = self.page.client
        errors, states = [], []
        client.failure.connect(errors.append)
        client.api_changed.connect(states.append)

        def wait_for(fn):
            end = time.monotonic() + 12
            while not errors and not fn() and time.monotonic() < end:
                self.app.processEvents()
                time.sleep(.01)
            self.assertFalse(errors)
            self.assertTrue(fn())

        client.start_api(["--port", "0"])
        wait_for(lambda: bool(client.api_key))
        self.assertEqual(len(client.api_key), 64)
        self.assertIn("--parent-stdin", client.api.arguments())
        first = client.api_key
        self.assertFalse(any(first in state for state in states))
        self.assertFalse(first in self.page.api_status.text())
        client.stop_api()
        self.assertFalse(client.api_key)
        wait_for(lambda: client.api is None)
        client.start_api(["--port", "0"])
        wait_for(lambda: bool(client.api_key))
        self.assertTrue(first != client.api_key)
        client.shutdown()
        self.assertFalse(client.api_key)
        self.assertIsNone(client.api)


if __name__ == "__main__":
    unittest.main(verbosity=2)
