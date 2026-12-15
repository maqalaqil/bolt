import os
from pathlib import Path
import sys
import time
import unittest
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import app
import engine


class WindowTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.gui = app.application()

    def setUp(self):
        self.win = app.Window(smoke=True)
        self.win.show()
        self.gui.processEvents()

    def tearDown(self):
        self.win.dirty = False
        self.win.close()
        self.gui.processEvents()

    def test_onboarding_and_script_controls(self):
        w = self.win
        self.assertFalse(w.run_button.isEnabled())
        w.next_button.click()
        self.assertEqual(w.pages.currentIndex(), 4)
        w.connected((engine.Engine("/usr/bin/bolt"), "bolt test", {}))
        self.assertTrue(w.first_image.isVisible())
        self.assertEqual(w.pages.currentIndex(), 2)
        w.imported({"alpine:demo": "sha256:" + "a"*64}, "alpine:demo")
        self.assertTrue(w.run_button.isEnabled())
        w.example(1)
        self.assertEqual(w.access.currentIndex(), 1)
        w.new_file()
        self.assertFalse(w.run_button.isEnabled())
        w.script.insertPlainText("echo hello")
        self.assertTrue(w.dirty)
        self.assertTrue(w.run_button.isEnabled())

    def test_history_never_auto_executes(self):
        w = self.win
        w.connected((engine.Engine("/bin/bolt"), "bolt test", {"test": "sha256:" + "a"*64}))
        w.started = time.monotonic()
        w.record(engine.Result(37, "diagnostic output"), "exit 37", "test", True)
        w.go(1)
        self.assertIn("Exit 37", w.details.toPlainText())
        w.search.setText("diagnostic")
        self.assertEqual(w.runs.count(), 1)
        w.use_record()
        self.assertIsNone(w.task)
        self.assertEqual(w.script.toPlainText(), "exit 37")
        self.assertEqual(w.pages.currentIndex(), 0)

    def test_worker_delivers_on_gui_thread(self):
        w = self.win
        values = []
        w.begin(lambda runner: runner.run([sys.executable, "-c", "print(42)"]), values.append, "Checking")
        deadline = time.monotonic() + 5
        while w.task and time.monotonic() < deadline:
            self.gui.processEvents()
            time.sleep(.01)
        self.assertIsNone(w.task)
        self.assertEqual(values[0].text.strip(), "42")

    def test_fixed_width_script_and_output(self):
        for editor in (self.win.script, self.win.output, self.win.logs, self.win.details):
            metrics = editor.fontMetrics()
            self.assertEqual(metrics.horizontalAdvance("iiii"), metrics.horizontalAdvance("WWWW"))

    def test_service_requires_a_name(self):
        w = self.win
        w.connected((engine.Engine("/bin/bolt"), "bolt test", {"test": "sha256:" + "a"*64}))
        with patch.object(app.QInputDialog, "getText", return_value=("", True)), \
                patch.object(app, "dialog", return_value=True) as confirm:
            w.launch_service()
            self.assertEqual(confirm.call_args.args[1], "Check the service name")
            self.assertIsNone(w.task)

    def test_import_needs_explicit_confirmation(self):
        w = self.win
        w.connected((engine.Engine("/bin/bolt"), "bolt test", {}))
        with patch.object(app.QFileDialog, "getOpenFileName", return_value=(__file__, "")), \
                patch.object(app.QInputDialog, "getText", return_value=("local:tag", True)), \
                patch.object(app, "dialog", return_value=False) as confirm:
            for import_image in (w.import_image, w.get_alpine):
                import_image()
                self.assertIn("pending lazy pull", confirm.call_args.args[2])
                self.assertIsNone(w.task)


if __name__ == "__main__":
    unittest.main()
