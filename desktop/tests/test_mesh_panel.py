"""Native routing keeps the user's selected fingerprints and sends prompts on stdin."""
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from PySide6.QtWidgets import QApplication
from mesh_client import targets
from mesh_view import MeshPage


class MeshPanelTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.app = QApplication.instance() or QApplication([sys.argv[0]])

    def setUp(self):
        self.page = MeshPage(smoke=True)
        self.addCleanup(self.page.shutdown)
        self.addCleanup(self.page.close)
        self.devices = [dict(name=name, address="127.0.0.1:9443", fingerprint=letter * 64, grants=[])
                        for name, letter in [("lab", "a"), ("studio", "b")]]
        self.calls = self.enterContext(patch.object(self.page.client, "run"))
        self.page.set_peers(self.devices)
        self.calls.reset_mock()

    def test_local_and_ordered_split(self):
        page = self.page
        self.assertIsNone(page.client.worker)
        self.assertFalse(page.offer_gpu.isChecked())
        page.prompt.setPlainText("private text")
        page.execute()
        self.assertNotIn("--on", self.calls.call_args.args[0])
        page.mode.setCurrentIndex(2)
        for i in [2, 1]:
            page.destination.setCurrentIndex(i)
            page.add_target()
        page.gpu.setChecked(True)
        page.execute()
        args, _, prompt = self.calls.call_args.args
        self.assertIn("--gpu", args)
        self.assertNotIn("private text", args)
        self.assertEqual(prompt, b"private text")
        self.assertEqual(args[1:5], ["--split", "studio,lab", "--pins", "b"*64 + "," + "a"*64])
        page.set_peers([self.devices[0], dict(self.devices[1], fingerprint="c"*64)])
        self.assertEqual(page.selected, [])
        self.calls.reset_mock()
        page.execute()
        self.calls.assert_not_called()

    def test_no_silent_grants_or_sharing(self):
        page = self.page
        page.alias.setText("desk")
        page.remote_pin.setText("c"*64)
        page.address.setText("192.168.1.20:9443")
        with patch.object(page, "confirm", return_value=False), patch.object(page.client, "start_worker") as start:
            page.pair()
            page.toggle_worker()
            self.calls.assert_not_called()
            start.assert_not_called()
        with patch.object(page, "confirm", return_value=True):
            page.pair()
        self.assertEqual(self.calls.call_args.args[0], ["pair", "desk", "192.168.1.20:9443", "c"*64])
        with self.assertRaises(ValueError):
            targets(self.devices * 2, True)
