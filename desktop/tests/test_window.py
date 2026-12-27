import os
import json
from pathlib import Path
import sys
import time
import threading
import unittest
from unittest.mock import patch

os.environ["QT_QPA_PLATFORM"] = "offscreen"
sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import app
import engine
from test_engine import listing
from run_dialog import KEEP_RUNNING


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

    def connect(self, items):
        with patch.object(engine.Engine, "list_containers", return_value=[]):
            self.win.connected((engine.Engine("/bin/bolt"), "bolt test", items))
            self.settle()

    def wait_review(self, review):
        deadline = time.monotonic() + 4
        while review.worker and time.monotonic() < deadline:
            self.gui.processEvents()
            time.sleep(.005)
        self.assertIsNone(review.worker)
        self.gui.processEvents()

    def test_preferences_roundtrip_and_reconnect(self):
        from tempfile import TemporaryDirectory
        from PySide6.QtCore import QSettings
        import preferences
        with TemporaryDirectory() as directory:
            store = QSettings(str(Path(directory) / "settings.ini"), QSettings.IniFormat)
            with patch.object(preferences, "QSettings", wraps=QSettings, return_value=store) as factory:
                factory.NoError = QSettings.NoError
                sheet = preferences.Preferences(self.win, preferences.preferences())
                sheet.home.setCurrentIndex(app.IMAGES)
                sheet.refresh.setValue(12)
                sheet.font_size.setValue(19)
                sheet.lines.setValue(2)
                sheet.follow.setChecked(False)
                sheet.restart.setCurrentText("always")
                sheet.accept()
                self.win.prefs = preferences.preferences()
                self.win.apply_preferences()
                self.connect({})
                self.assertEqual(self.win.pages.currentIndex(), app.IMAGES)
                self.assertEqual(self.win.containers.poll.interval(), 12000)
                self.assertFalse(self.win.containers.follow.isChecked())
                self.assertEqual(self.win.containers.line_limit, 2)
                self.assertEqual(self.win.script.font().pixelSize(), 19)
                self.assertEqual(self.win.prefs["restart"], "always")
                sheet.home.setCurrentIndex(app.MESH)
                self.assertEqual(sheet.home.currentText(), "Mesh")
                sheet.accept()
                self.assertEqual(preferences.preferences()["home"], app.MESH)
                sheet.load(preferences.DEFAULTS)
                sheet.accept()
                self.assertEqual(preferences.preferences(), preferences.DEFAULTS)

    def test_launch_settings_review_and_guarded_policy(self):
        self.connect({"alpine:demo": "sha256:" + "a"*64})
        w = self.win
        with patch.object(engine.Engine, "image_command", return_value=()):
            sheet = app.RunDialog(w, w.engine, w.images, "alpine:demo")
            sheet.show()
            self.wait_review(sheet)
            sheet.fields["ports"].setPlainText("8080:80")
            self.assertFalse(sheet.run.isEnabled())
            sheet.network.setCurrentIndex(1)
            sheet.fields["env"].setPlainText("DATA=value with spaces=$HOME")
            sheet.fields["mounts"].setPlainText("data:/mnt")
            sheet.restart.setCurrentText("on-failure:2")
            self.assertIn("1 port", sheet.summary.text())
            self.assertIn("1 mount", sheet.summary.text())
            self.assertIn("Loopback", sheet.summary.text())
            self.assertNotIn("DATA", sheet.summary.text())
            self.assertNotIn("/mnt", sheet.summary.text())
            self.assertTrue(sheet.run.isEnabled(), sheet.feedback.text())
            command = w.engine.job("alpine:demo", None, True, "web", sheet.options())
            self.assertIn("DATA=value with spaces=$HOME", command)
            self.assertIn("on-failure:2", command)
            self.assertIn("8080:80", command)
            self.assertIn("data:/mnt", command)
            sheet.fields["env"].setPlainText("A=1\nA=2")
            self.assertFalse(sheet.run.isEnabled())
            sheet.reject()
        target = engine.Container("web", 42, "running", "a"*32, "alpine:demo", restart_policy="no")
        self.assertEqual(w.engine.update_restart(target, "always")[-6:],
                         ["update", "--id", target.id, "--restart", "always", target.name])
        with self.assertRaises(ValueError):
            w.engine.update_restart(target, "on-failure:0")
        with self.assertRaises(ValueError):
            w.engine.update_restart(engine.Container("web", 42, "running"), "always")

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
            w.go(app.CONTAINERS)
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
            w.go(app.SCRIPTS)
            self.assertFalse(page.poll.isActive())

    def test_container_state_ports_and_identity_filters(self):
        w, page = self.win, self.win.containers
        items = [listing("gateway", "a", ports=["443/tcp -> [::1]:31234", "53/udp -> 127.0.0.1:30553"]),
                 listing("worker", "b", ports=[], health="unhealthy"),
                 listing("jobs", "c", status="restarting", health=None, pid=None, ports=[])]

        def respond(runner, argv, seconds=15):
            if "ps" in argv:
                return engine.Result(0, json.dumps(items))
            if "logs" in argv:
                return engine.Result(0, "logs for " + argv[-1])
            raise AssertionError(argv)

        with patch.object(engine.Runner, "run", respond):
            w.connected((engine.Engine("/bin/bolt"), "bolt test", {"alpine:demo": "sha256:" + "a"*64}))
            w.resize(910, 635)
            w.go(app.CONTAINERS)
            self.settle()
            self.assertEqual(page.table.horizontalScrollBar().maximum(), 0)
            self.assertEqual(page.table.item(0, 3).text(), "31234:443 +1")
            self.assertIn("[::1]", page.table.item(0, 3).toolTip())
            self.assertEqual(page.table.item(1, 3).text(), "—")
            name_width = page.table.columnWidth(0)
            self.assertGreaterEqual(name_width, 96)
            page.find.setText("30553:53/UDP")
            self.assertEqual([entry.name for entry in page.visible], ["gateway"])
            self.assertEqual(page.table.item(0, 3).text(), "30553:53/udp +1")
            self.gui.processEvents()
            self.assertEqual(page.table.horizontalScrollBar().maximum(), 0)
            self.assertGreaterEqual(page.table.columnWidth(0), name_width)
            page.inspect.click()
            self.assertIn("53/udp", page.logs.toPlainText())
            self.assertNotIn("TCP ports", page.logs.toPlainText())
            page.show_logs.click()
            items[0]["ports"][1] = "53/udp -> 127.0.0.2:30553"
            page.refresh()
            self.settle()
            self.assertIn("127.0.0.2", page.table.item(0, 3).toolTip())
            page.find.setText("HEALTHY")
            self.assertEqual([entry.name for entry in page.visible], ["gateway"])
            page.find.clear()
            page.state.setCurrentText("Starting")
            self.assertFalse(page.visible)  # Restarting isn't Starting.
            page.state.setCurrentText("Unhealthy")
            self.settle()
            self.assertEqual(page.selected.id, "b"*32)
            self.assertEqual(page.logs.toPlainText(), "logs for worker")
            page.find.setText("AAAAAAA")
            self.assertEqual(page.table.rowCount(), 0)
            self.assertIsNone(page.selected)
            self.assertFalse(page.stop_button.isEnabled())
            self.assertFalse(page.configure_button.isEnabled())
            self.assertFalse(page.copy.isEnabled())
            self.assertEqual(page.logs.toPlainText(), "")
            page.action.click()
            self.settle()
            self.assertEqual(page.state.currentIndex(), 0)
            self.assertEqual(page.table.rowCount(), 3)
            page.find.setText("CCCCCCCC")
            self.settle()
            self.assertEqual(page.selected.name, "jobs")
            page.state.setCurrentText("No health data")
            page.prefer("worker")
            self.settle()
            self.assertEqual(page.selected.name, "worker")
            self.assertFalse(page.find.text())
            self.assertEqual(page.state.currentIndex(), 0)

    def test_native_workspace_owner_network_storage_and_long_names(self):
        page = self.win.containers
        items = [listing("web", mount_count=1, read_only=False, scratch_mb=64),
                 listing("x" * 128, "b", ports=[], network="none", mount_count=0)]
        calls = []

        def respond(runner, argv, seconds=15):
            calls.append(argv)
            if "ps" in argv:
                return engine.Result(0, json.dumps(items))
            if "logs" in argv:
                return engine.Result(0, "log text")
            raise AssertionError(argv)

        with patch.object(engine.Runner, "run", respond):
            self.win.connected((engine.Engine("/bolt"), "test", {"alpine:demo": "sha256:" + "a"*64}))
            self.win.resize(910, 635)
            self.win.go(app.CONTAINERS)
            self.settle()
            page.poll.stop()
            self.assertEqual(page.table.item(0, 1).text(), "Native CLI")
            self.assertIn("alpine:demo", page.table.item(0, 0).toolTip())
            self.assertLess(page.name.geometry().right(), page.identity.geometry().left())
            total = len(calls)
            page.network.click()
            self.assertIn("127.0.0.1:31234", page.logs.toPlainText())
            self.assertTrue(page.tools.isHidden())
            page.storage.click()
            self.assertIn("64 MiB", page.logs.toPlainText())
            self.assertIn("Temporary writes", page.logs.toPlainText())
            page.table.setCurrentCell(1, 0)
            self.settle()
            self.assertTrue(page.storage.isChecked())
            self.assertIn("Read only", page.logs.toPlainText())
            self.assertNotIn("64 MiB", page.logs.toPlainText())
            self.assertEqual(page.identity.text(), "b" * 12)
            self.assertEqual(page.name.toolTip(), "x" * 128)
            self.assertLess(page.name.geometry().right(), page.identity.geometry().left())
            self.assertEqual(self.win.width(), 910)
            page.network.click()
            self.assertIn("Offline", page.logs.toPlainText())
            self.assertIn("No published ports", page.logs.toPlainText())
            self.assertEqual(len(calls), total)
            page.show_logs.click()
            self.settle()
            self.assertEqual(page.logs.toPlainText(), "log text")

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

        def review(sheet):
            self.wait_review(sheet)
            sheet.name.setText("new")
            sheet.accept()
            return sheet.result()

        with patch.object(engine.Runner, "run", respond), patch.object(app.RunDialog, "exec", review), \
                patch.object(engine.Engine, "image_command", return_value=()):
            w.connected((engine.Engine("/bin/bolt"), "bolt test", {"alpine:demo": "sha256:" + "a"*64}))
            self.settle()
            page.start.click()
            self.settle()
            self.assertEqual(w.pages.currentIndex(), app.CONTAINERS)
            self.assertEqual(page.selected.name, "new")
            self.assertEqual(page.logs.toPlainText(), "output for new")
            launch, = [call for call in calls if "run" in call]
            self.assertIn("--name", launch)
            self.assertIn("--read-only", launch)
            self.assertEqual(launch[-1], KEEP_RUNNING)
            w.go(app.SCRIPTS)
        with patch.object(engine.Runner, "run", side_effect=[
                engine.Result(125, "bolt: usage: bolt ps"), engine.Result(0, "NAME\tPID\tSTATUS\nold\t9\trunning\n")
        ]) as run:
            w.go(app.CONTAINERS)
            self.settle()
            self.assertEqual(page.selected.name, "old")
            self.assertFalse(page.stop_button.isEnabled())
            self.assertEqual(run.call_count, 2)
            self.assertEqual(page.logs.toPlainText(), "")
            w.go(app.SCRIPTS)

    def test_windows_setup_requires_separate_consent(self):
        w = self.win
        with patch.object(engine, "connect", side_effect=app.windows_runtime.SetupRequired(app.windows_runtime.SETUP)), \
                patch.object(app.windows_runtime, "install_wsl", return_value="Restart Windows") as installer, \
                patch.object(app, "dialog", return_value=False) as prompt:
            w.connect_engine()
            self.settle()
            installer.assert_not_called()
            self.assertIn("administrator", prompt.call_args.args[2])
            self.assertIn("Mesh without WSL", prompt.call_args.args[2])
            self.assertEqual(w.pages.currentIndex(), app.RUNTIME)
            prompt.return_value = True
            w.connect_engine()
            self.settle()
            installer.assert_called_once_with(engine.APP_DIR)
            self.assertEqual(w.connection_info.text(), "Restart Windows")
            self.assertIsNone(w.engine)

    def test_default_starter_keeps_a_user_selection_on_refresh(self):
        w = self.win
        items = {"a-custom": "sha256:" + "1"*64, "alpine:demo": "sha256:" + "2"*64}
        self.connect(items)
        self.assertEqual(w.image.currentText(), "alpine:demo")
        w.image.setCurrentIndex(0)
        w.set_images(items)
        self.assertEqual(w.image.currentText(), "a-custom")

    def test_mesh_startup_does_not_start_a_container_engine(self):
        with patch.object(app, "preferences", return_value=dict(app.DEFAULTS, home=app.MESH)), \
                patch.object(app.Window, "connect_engine") as connect, \
                patch.object(app.MeshPage, "activate") as activate:
            window = app.Window()
            try:
                self.gui.processEvents()
                self.assertIs(window.pages.currentWidget(), window.mesh)
                activate.assert_called_once_with()
                connect.assert_not_called()
            finally:
                window.close()

    def test_mesh_is_native_without_a_running_engine_and_shuts_down_on_quit(self):
        w = self.win
        self.assertIsNone(w.engine)
        self.assertEqual((app.RUNTIME, app.MESH), (4, 5))
        shortcuts = {s.key().toString(): s for s in w.findChildren(app.QShortcut)}
        with patch.object(w.mesh, "activate", wraps=w.mesh.activate) as activate:
            shortcuts["Ctrl+6"].activated.emit()
            self.gui.processEvents()
            activate.assert_called_once_with()
            self.assertIs(w.pages.currentWidget(), w.mesh)
            self.assertTrue(w.navigation[app.MESH].isChecked())
            self.assertFalse(w.run_button.isVisible())
            self.assertIsNone(w.mesh.client.worker)
            self.assertIsNone(w.mesh.client.request)
            shortcuts["Ctrl+5"].activated.emit()
            self.assertEqual(w.pages.currentIndex(), app.RUNTIME)
            w.navigation[app.MESH].click()
            self.assertIs(w.pages.currentWidget(), w.mesh)
        with patch.object(w.mesh, "shutdown", wraps=w.mesh.shutdown) as shutdown:
            with patch.object(w, "discard", return_value=False):
                self.assertFalse(w.close())
                shutdown.assert_not_called()
            self.assertTrue(w.close())
            shutdown.assert_called_once_with()

    def test_onboarding_and_script_controls(self):
        w = self.win
        self.assertFalse(w.run_button.isEnabled())
        self.assertEqual(w.pages.currentIndex(), app.CONTAINERS)
        self.assertEqual([item.text().strip() for item in w.navigation],
                         ["Containers", "Images", "Scripts", "History", "Runtime", "Mesh"])
        w.containers.action.click()
        self.assertEqual(w.pages.currentIndex(), app.RUNTIME)
        self.connect({})
        self.assertEqual(w.pages.currentIndex(), app.CONTAINERS)
        w.containers.action.click()
        self.assertTrue(w.first_image.isVisible())
        self.assertEqual(w.pages.currentIndex(), app.IMAGES)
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
        self.connect({"test": "sha256:" + "a"*64})
        w.started = time.monotonic()
        w.record(engine.Result(37, "diagnostic output"), "exit 37", "test", True)
        w.go(app.HISTORY)
        self.assertIn("Exit 37", w.details.toPlainText())
        w.search.setText("diagnostic")
        self.assertEqual(w.runs.count(), 1)
        w.use_record()
        self.assertIsNone(w.task)
        self.assertEqual(w.script.toPlainText(), "exit 37")
        self.assertEqual(w.pages.currentIndex(), app.SCRIPTS)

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

    def test_run_dialog_validates_and_cancel_never_executes(self):
        w = self.win
        self.connect({"alpine:demo": "sha256:" + "a"*64})
        with patch.object(engine.Engine, "image_command", return_value=()), patch.object(w, "change_service") as start:
            sheet = app.RunDialog(w, w.engine, w.images, "alpine:demo")
            sheet.show()
            self.wait_review(sheet)
            self.assertRegex(sheet.name.text(), r"^alpine-[0-9a-f]{6}$")
            self.assertTrue(sheet.read_only.isChecked())
            self.assertEqual(sheet.mode.currentText(), "Keep running")
            self.assertEqual(sheet.script(), KEEP_RUNNING)
            self.assertTrue(sheet.run.isEnabled())
            sheet.name.clear()
            self.assertFalse(sheet.run.isEnabled())
            sheet.name.setText("--unsafe")
            self.assertFalse(sheet.run.isEnabled())
            sheet.name.setText("example")
            sheet.mode.setCurrentText("Custom command")
            self.assertFalse(sheet.run.isEnabled())
            sheet.command.setPlainText("echo ready")
            self.assertTrue(sheet.run.isEnabled())
            sheet.cancel.click()
            self.assertEqual(sheet.result(), 0)
            start.assert_not_called()

    def test_image_row_reviews_literal_defaults_and_keeps_invalid_draft_untouched(self):
        w = self.win
        items = {"alpine:demo": "sha256:" + "a"*64, "worker": "sha256:" + "b"*64}
        self.connect(items)
        w.new_file()
        w.script.insertPlainText("   ")
        w.access.setCurrentIndex(1)
        self.assertTrue(w.dirty)
        self.assertFalse(w.run_button.isEnabled())
        w.go(app.IMAGES)
        w.image_search.setText("missing")
        self.assertTrue(w.empty_images.isVisible())
        w.first_image.click()
        w.image_search.setText("worker")
        self.assertEqual(w.selected_tag(), "worker")
        w.copy_digest.click()
        self.assertEqual(self.gui.clipboard().text(), items["worker"])
        argv = ("echo", "a  b", "$HOME", "x; sleep 1")
        observed = []

        def review(sheet):
            self.wait_review(sheet)
            observed.append((sheet.mode.currentText(), sheet.preview.toPlainText(), sheet.image.currentText()))
            sheet.name.setText("from-image")
            sheet.accept()
            return sheet.result()

        with patch.object(engine.Engine, "image_command", return_value=argv) as inspect, \
                patch.object(app.RunDialog, "exec", review), patch.object(w, "change_service") as start:
            inspect.assert_not_called()
            w.image_list.cellWidget(1, 2).click()
            self.assertEqual(observed, [("Image command", json.dumps(argv), "worker")])
            launch, name = start.call_args.args
            self.assertEqual(name, "from-image")
            self.assertEqual(launch[-7:], ["-d", "--name", name, "--network", "none", "--read-only", "worker"])
            self.assertNotIn("--entrypoint", launch)
            self.assertEqual(w.script.toPlainText(), "   ")
            self.assertTrue(w.dirty)
            self.assertEqual(w.image.currentText(), "alpine:demo")
            self.assertEqual(w.access.currentIndex(), 1)
            w.use_image.click()
            self.assertEqual(w.pages.currentIndex(), app.SCRIPTS)
            self.assertEqual(w.image.currentText(), "worker")

    def test_inspection_changes_cannot_reuse_stale_command_or_execute_by_accident(self):
        w = self.win
        self.connect({"server": "sha256:" + "a"*64, "empty": "sha256:" + "b"*64})
        release = threading.Event()
        started = threading.Event()

        def inspect(runner, tag, digest):
            if tag == "server":
                started.set()
                release.wait(2)
                return ("server", "--old")
            return ()

        with patch.object(engine.Engine, "image_command", side_effect=inspect), patch.object(w, "change_service") as start:
            sheet = app.RunDialog(w, w.engine, w.images, "server")
            sheet.show()
            self.assertTrue(started.wait(2))
            sheet.image.setCurrentText("empty")
            self.assertFalse(sheet.run.isEnabled())
            release.set()
            self.wait_review(sheet)
            self.assertEqual(sheet.mode.currentText(), "Keep running")
            self.assertEqual(sheet.preview.toPlainText(), "")
            self.assertTrue(sheet.name.text().startswith("empty-"))
            sheet.reject()
            w.run_container("pending")
            start.assert_not_called()

    def test_inspection_failure_disables_launch_and_script_mode_is_explicit(self):
        w = self.win
        self.connect({"demo": "sha256:" + "e"*64})
        with patch.object(engine.Engine, "image_command", side_effect=RuntimeError("Image changed")):
            sheet = app.RunDialog(w, w.engine, w.images, "demo")
            sheet.show()
            self.wait_review(sheet)
            self.assertFalse(sheet.run.isEnabled())
            self.assertIn("Image changed", sheet.feedback.text())
            sheet.reject()

        with patch.object(engine.Engine, "image_command", return_value=("server",)):
            sheet = app.RunDialog(w, w.engine, w.images, "demo", "echo own", False)
            sheet.show()
            self.wait_review(sheet)
            self.assertEqual(sheet.mode.currentText(), "Custom command")
            self.assertEqual(sheet.script(), "echo own")
            self.assertFalse(sheet.read_only.isChecked())
            sheet.reject()

    def test_custom_command_survives_a_different_images_default(self):
        w = self.win
        self.connect({"first": "sha256:" + "a"*64, "server": "sha256:" + "b"*64})
        with patch.object(engine.Engine, "image_command", side_effect=[(), ("server",)]):
            sheet = app.RunDialog(w, w.engine, w.images, "first")
            self.wait_review(sheet)
            sheet.mode.setCurrentText("Custom command")
            sheet.command.setPlainText("echo chosen")
            sheet.name.setText("my-own-name")
            sheet.image.setCurrentText("server")
            self.wait_review(sheet)
            self.assertEqual(sheet.mode.currentText(), "Custom command")
            self.assertEqual(sheet.script(), "echo chosen")
            self.assertEqual(sheet.name.text(), "my-own-name")
            self.assertEqual(sheet.image_args, ("server",))
            sheet.reject()

    def test_fast_exit_reports_absence_without_claiming_success(self):
        w = self.win
        self.connect({"alpine:demo": "sha256:" + "a"*64})
        with patch.object(engine.Engine, "list_containers", return_value=[]), \
                patch.object(engine.Runner, "run", return_value=engine.Result(0, "quick")):
            w.change_service(w.engine.job("alpine:demo", "exit 0", True, "quick"), "quick")
            self.settle()
        self.assertIsNone(w.containers.selected)
        self.assertIn("quick", w.containers.hint.text())
        self.assertIn("Scripts", w.containers.hint.text())

    def test_fast_exit_never_falls_back_to_an_unrelated_live_container(self):
        w, page = self.win, self.win.containers

        def respond(runner, args, seconds=15):
            if "ps" in args:
                return engine.Result(0, json.dumps([listing("long-lived", "a")]))
            if "logs" in args:
                return engine.Result(0, "logs of an unrelated service")
            if "run" in args:
                return engine.Result(0, "quick\n")
            raise AssertionError(args)

        with patch.object(engine.Runner, "run", respond):
            w.connected((engine.Engine("/bin/bolt"), "bolt test", {"alpine:demo": "sha256:" + "a"*64}))
            self.settle()
            self.assertTrue(page.stop_button.isEnabled())
            w.change_service(w.engine.job("alpine:demo", "exit 0", True, "quick"), "quick")
            self.settle()
            page.refresh()
            self.settle()
            self.assertIsNone(page.selected)
            self.assertEqual(page.logs.toPlainText(), "")
            self.assertFalse(page.stop_button.isEnabled())
            self.assertTrue(page.banner.isVisible())
            self.assertIn("quick", page.banner.text())
            page.table.setCurrentCell(0, 0)
            self.settle()
            self.assertEqual(page.selected.name, "long-lived")
            self.assertFalse(page.banner.isVisible())

    def test_retag_or_new_command_during_review_aborts_before_launch(self):
        w = self.win
        digest = "sha256:" + "a"*64
        self.connect({"local": digest})
        w.go(app.IMAGES)
        for retag in (True, False):
            changed = False
            calls = []

            def respond(runner, argv, seconds=15):
                calls.append(argv)
                if argv[-1] == "images":
                    live = "sha256:" + "b"*64 if changed and retag else digest
                    return engine.Result(0, f"local {live}\n")
                if argv[-3:] == ["image", "inspect", "local"]:
                    cfg = {"Entrypoint": ["server"], "Cmd": ["changed" if changed else "reviewed"]}
                    return engine.Result(0, json.dumps({"Id": digest, "RepoTags": ["local"], "Config": cfg}))
                raise AssertionError(argv)

            def review(sheet):
                nonlocal changed
                self.wait_review(sheet)
                self.assertEqual(sheet.image_args, ("server", "reviewed"))
                changed = True
                sheet.accept()
                return sheet.result()

            with patch.object(engine.Runner, "run", respond), patch.object(app.RunDialog, "exec", review), \
                    patch.object(app, "dialog", return_value=False) as error:
                w.run_container("local")
                self.settle()
                self.assertIn("changed", error.call_args.args[2])
                self.assertEqual(sum("images" in call for call in calls), 2)
                self.assertFalse(any("run" in call for call in calls))

    def test_import_needs_explicit_confirmation(self):
        w = self.win
        self.connect({})
        with patch.object(app.QFileDialog, "getOpenFileName", return_value=(__file__, "")), \
                patch.object(app.QInputDialog, "getText", return_value=("local:tag", True)), \
                patch.object(app, "dialog", return_value=False) as confirm:
            for import_image in (w.import_image, w.get_alpine):
                import_image()
                self.assertIn("pending lazy pull", confirm.call_args.args[2])
                self.assertIsNone(w.task)


if __name__ == "__main__":
    unittest.main()
