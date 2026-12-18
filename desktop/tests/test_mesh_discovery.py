"""Discovery hints are never trusted, persisted or exposed automatically."""
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

os.environ.setdefault("QT_QPA_PLATFORM", "offscreen")
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from PySide6.QtWidgets import QApplication
from mesh_view import MeshPage


class DiscoveryPanel(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.app = QApplication.instance() or QApplication([sys.argv[0]])

    def test_explicit_find_and_review(self):
        page = MeshPage(smoke=True)
        self.addCleanup(page.close)
        self.addCleanup(page.shutdown)
        calls = self.enterContext(patch.object(page.client, "run"))
        start = self.enterContext(patch.object(page.client, "start_worker"))
        page.show_addresses()
        self.assertEqual(calls.call_args.args[0], ["pair-code", "--port", "9443"])
        here = "192.168.2.10:9443"
        calls.call_args.args[1]([dict(address=here, fingerprint="a"*64)])
        page.lan.setCurrentIndex(1)
        calls.reset_mock()
        with patch.object(page, "confirm", return_value=False):
            page.discover()
        calls.assert_not_called()
        with patch.object(page, "confirm", return_value=True):
            page.discover()
        self.assertEqual(calls.call_args.args[0], ["nearby", "--ip", "192.168.2.10", "--port", "9443"])
        remote = "192.168.2.12:9443"
        calls.call_args.args[1]([dict(address=remote, fingerprint="b"*64)])
        calls.reset_mock()
        page.use_nearby(1)
        self.assertEqual(page.address.text(), remote)
        self.assertEqual(page.remote_pin.text(), "b"*64)
        self.assertEqual(page.listen.text(), "127.0.0.1:9443")
        page.use_for_sharing()
        self.assertEqual(page.listen.text(), here)
        self.assertEqual(page.stack.currentIndex(), 2)
        calls.assert_not_called()
        start.assert_not_called()
