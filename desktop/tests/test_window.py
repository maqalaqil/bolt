import os
import json
from pathlib import Path
import sys
import time
import unittest
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import app
import engine
from test_engine import listing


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

    def settle(self):
        deadline = time.monotonic() + 5
        while (self.win.task or self.win.containers.worker) and time.monotonic() < deadline:
            self.gui.processEvents()
            time.sleep(.01)
        self.assertIsNone(self.win.task)
        self.assertIsNone(self.win.containers.worker)
        self.gui.processEvents()

    def test_container_browser_follows_filters_and_stops_original_id(self):
        w, page = self.win, self.win.containers
        calls = []
        items = [listing("first", "a"), listing("second", "b")]

        def respond(runner, argv, seconds=15):
            calls.append(argv)
            if "ps" in argv:
                return engine.Result(0, json.dumps(items))
            if "logs" in argv:
                return engine.Result(0, "ready " + argv[-1] + "\n<B>warning</B>\n" + "line\n" * 60)
            if "stop" in argv:
                return engine.Result(125, "identity changed")
            raise AssertionError(argv)

        with patch.object(engine.Runner, "run", respond):
            w.connected((engine.Engine("/bin/bolt"), "bolt test", {"alpine:demo": "sha256:" + "a"*64}))
            w.resize(910, 635)
            w.go(3)
            self.settle()
            self.assertTrue(page.poll.isActive())
            self.assertEqual(page.table.rowCount(), 2)
            self.assertEqual(page.selected.name, "first")
            page.table.setCurrentCell(1, 0)
            self.settle()
            self.assertIn("ready second", page.logs.toPlainText())
            self.assertEqual(calls[-1][-4:], ["logs", "--id", "b"*32, "second"])
            scroll = page.logs.verticalScrollBar()
            self.assertGreater(scroll.maximum(), 0)
            self.assertEqual(scroll.value(), scroll.maximum())
            page.inspect.click()
            self.assertEqual(scroll.value(), 0)
            page.show_logs.click()
            self.settle()
            page.follow.setChecked(False)
            page.refresh(False)
            self.settle()
            self.assertEqual(calls[-1][-2:], ["ps", "--json"])
            page.search.setText("WARNING")
            self.assertEqual(page.logs.toPlainText(), "<B>warning</B>")
            page.copy.click()
            self.assertEqual(self.gui.clipboard().text(), "<B>warning</B>")
            page.inspect.click()
            self.assertIn("b"*32, page.logs.toPlainText())
            page.find.setText("second")
            self.assertEqual(page.table.rowCount(), 1)
            with patch.object(app, "dialog", return_value=False):
                page.stop_button.click()
            self.assertFalse(any("stop" in call for call in calls))

            def confirm(parent, title, body, action=""):
                if action == "Stop container":
                    # Same name, new generation while the confirmation is visible.
                    items[1] = listing("second", "c")
                    return True
                return False

            with patch.object(app, "dialog", confirm):
                page.stop_button.click()
                self.settle()
            stop_calls = [call for call in calls if "stop" in call]
            self.assertEqual([call[-4:] for call in stop_calls], [["stop", "--id", "b"*32, "second"]])
            w.go(0)
            self.assertFalse(page.poll.isActive())

    def test_start_selects_the_new_container_and_legacy_rows_cannot_stop(self):
        w, page = self.win, self.win.containers
        items = [listing("existing", "a")]
        calls = []

        def respond(runner, argv, seconds=15):
            calls.append(argv)
            if "run" in argv:
                items.append(listing("new", "b"))
                return engine.Result(0, "new\n")
            if "ps" in argv:
                return engine.Result(0, json.dumps(items))
            if "logs" in argv:
                return engine.Result(0, "output for " + argv[-1])
            raise AssertionError(argv)

        w.connected((engine.Engine("/bin/bolt"), "bolt test", {"alpine:demo": "sha256:" + "a"*64}))
        with patch.object(engine.Runner, "run", respond), patch.object(app, "dialog", return_value=True), \
                patch.object(app.QInputDialog, "getText", return_value=("new", True)):
            w.background.click()
            self.settle()
            self.assertEqual(w.pages.currentIndex(), 3)
            self.assertEqual(page.selected.name, "new")
            self.assertEqual(page.logs.toPlainText(), "output for new")
            self.assertIn("--name", calls[0])
            self.assertIn("--read-only", calls[0])
            w.go(0)
        with patch.object(engine.Runner, "run", side_effect=[
                engine.Result(125, "bolt: usage: bolt ps"), engine.Result(0, "NAME\tPID\tSTATUS\nold\t9\trunning\n")
        ]) as run:
            w.go(3)
            self.settle()
            self.assertEqual(page.selected.name, "old")
            self.assertFalse(page.stop_button.isEnabled())
            self.assertEqual(run.call_count, 2)
            self.assertEqual(page.logs.toPlainText(), "")
            w.go(0)

    def test_windows_setup_requires_separate_consent(self):
        w = self.win
        with patch.object(engine, "connect", side_effect=app.windows_runtime.SetupRequired(app.windows_runtime.SETUP)), \
                patch.object(app.windows_runtime, "install_wsl", return_value="Restart Windows") as installer, \
                patch.object(app, "dialog", return_value=False) as prompt:
            w.connect_engine()
            self.settle()
            installer.assert_not_called()
            self.assertIn("administrator", prompt.call_args.args[2])
            self.assertEqual(w.pages.currentIndex(), 4)
            prompt.return_value = True
            w.connect_engine()
            self.settle()
            installer.assert_called_once_with(engine.APP_DIR)
            self.assertEqual(w.connection_info.text(), "Restart Windows")
            self.assertIsNone(w.engine)

    def test_default_starter_keeps_a_user_selection_on_refresh(self):
        w = self.win
        items = {"a-custom": "sha256:" + "1"*64, "alpine:demo": "sha256:" + "2"*64}
        w.connected((engine.Engine("/bin/bolt"), "bolt test", items))
        self.assertEqual(w.image.currentText(), "alpine:demo")
        w.image.setCurrentIndex(0)
        w.set_images(items)
        self.assertEqual(w.image.currentText(), "a-custom")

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
        for editor in (self.win.script, self.win.output, self.win.containers.logs, self.win.details):
            metrics = editor.fontMetrics()
            self.assertEqual(metrics.horizontalAdvance("iiii"), metrics.horizontalAdvance("WWWW"))

    def test_service_requires_a_name(self):
        w = self.win
        w.connected((engine.Engine("/bin/bolt"), "bolt test", {"test": "sha256:" + "a"*64}))
        with patch.object(app.QInputDialog, "getText", return_value=("", True)), \
                patch.object(app, "dialog", return_value=True) as confirm:
            w.launch_service()
            self.assertEqual(confirm.call_args.args[1], "Check the container name")
            self.assertIsNone(w.task)

    def test_live_demo_requires_confirmation_and_preserves_edits(self):
        w = self.win
        w.connected((engine.Engine("/bin/bolt"), "bolt test", {"alpine:demo": "sha256:" + "a"*64}))
        w.script.setPlainText("echo original")
        w.script.insertPlainText("# edited\n")
        original = w.script.toPlainText()
        w.access.setCurrentIndex(1)
        with patch.object(w, "change_service") as start, patch.object(app, "dialog", return_value=False):
            w.demo_container()
            start.assert_not_called()
        with patch.object(w, "change_service") as start, patch.object(app, "dialog", return_value=True):
            w.demo_container()
            argv, name = start.call_args.args
            self.assertTrue(name.startswith("live-demo-"))
            self.assertIn("--read-only", argv)
            self.assertIn('test "$step" -le 15', argv[-1])
            self.assertNotIn(original, argv[-1])
        self.assertEqual(w.script.toPlainText(), original)
        self.assertEqual(w.access.currentIndex(), 1)
        self.assertTrue(w.dirty)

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
