import json
import os
from pathlib import Path
import sys
import unittest
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from PySide6.QtWidgets import QApplication
import remote_view


class RemoteTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.gui = QApplication.instance() or QApplication([])

    def setUp(self):
        with patch.object(remote_view.RemoteDialog, "call"):
            self.dialog = remote_view.RemoteDialog(None)
        self.dialog.profiles.addItems(["east", "west"])
        self.item = {"title": "api", "detail": "API  ·  running", "actions": [
            {"title": "Stop", "op": "stop", "args": {"id": "a" * 64}, "fields": [], "confirm": True}]}
        self.reply = {"session": "test", "context": "east · alice", "production": True,
                      "sections": ["containers", "volumes"], "rows": [self.item], "actions": []}
        self.receive(self.reply)

    def receive(self, data):
        self.dialog.pending = {"op": "containers", "args": {}, "profile": "east", "confirmed": False}
        with patch.object(self.dialog.proc, "readAllStandardOutput", return_value=json.dumps(data).encode()):
            self.dialog.received()

    def tearDown(self):
        self.dialog.reject()
        self.dialog.deleteLater()
        self.gui.processEvents()

    def test_profile_switch_clears_live_data_and_authorization(self):
        d = self.dialog
        self.assertIn("PRODUCTION", d.context.text())
        self.assertEqual(d.actions.count(), 1)
        with patch.object(d, "call") as send:
            d.act({"op": "logs", "args": {"id": "a" * 64}, "confirm": False})
            self.assertTrue(d.timer.isActive())
            d.profiles.setCurrentIndex(1)
            self.assertFalse(d.timer.isActive())
            self.assertEqual(d.session, "")
            self.assertEqual(d.items.count(), 0)
            self.assertFalse(d.detail.toPlainText())
            self.assertEqual(send.call_count, 1)

    def test_cancel_sends_nothing_and_failure_clears_controls(self):
        d = self.dialog
        with patch.object(d, "call") as send, patch.object(d, "form", return_value=None) as review:
            d.act(self.item["actions"][0])
            self.assertIn("PRODUCTION", review.call_args.args[1])
            send.assert_not_called()
        self.receive({"error": "Denied"})
        self.assertFalse(d.session)
        self.assertTrue(d.body.isHidden())
        self.assertEqual(d.status.text(), "Denied")

    def test_logs_are_plain_text_and_refresh_keeps_profile(self):
        d = self.dialog
        self.receive({"message": "<img src='file:///tmp/example'>"})
        self.assertIn("<img", d.detail.toPlainText())
        with patch.object(d, "call") as send:
            d.sections.setCurrentIndex(1)
            d.refresh()
            send.assert_called_once_with("volumes")
            self.assertEqual(d.session, "test")
            self.assertEqual(d.profiles.currentText(), "east")
