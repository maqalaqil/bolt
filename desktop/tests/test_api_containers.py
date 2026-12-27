import json
import os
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
import api_containers as api
from test_engine import Queue


def sample(**changes):
    record = dict(name="demo-db", image="postgres:16", id="a" * 64, project="demo", service="database",
                  state="running", status="Up 12 seconds (health: starting)",
                  ports=[dict(address="::1", published=54320, target=5432, protocol="tcp"),
                         dict(address=None, published=None, target=53, protocol="udp")])
    return dict(record, **changes)


def status(**changes):
    return dict(dict(id="a" * 64, state="running", health="unhealthy", failures=2, exit_code=None,
                     restart="on-failure", max_retries=4, restarts=1, read_only=True, auto_remove=False,
                     privileged=False, oom_killed=False, memory_bytes=64 << 20, pids=8,
                     nano_cpus=500_000_000, cpu_quota=0, cpu_period=0), **changes)


class SnapshotTests(unittest.TestCase):
    def test_status_projection_and_older_cli_without_network_or_mount_count(self):
        runtime = engine.Engine("/bolt")
        target, = api.records(json.dumps([sample()]))
        for pane in ("Network", "Storage"):
            data = status(mounts=["/private"], environment="private")
            text = api.connection_snapshot(runtime, Queue(json.dumps(data)), target, pane)
            self.assertNotIn("private", text)
            self.assertIn("Not reported", text)
        for update in (dict(network_mode="private"), dict(network_mode=["none"]),
                       dict(mount_count=-1), dict(mount_count=True), dict(mount_count=2**64)):
            with self.assertRaisesRegex(ValueError, "Invalid status"):
                api.connection_snapshot(runtime, Queue(json.dumps(status(**update))), target, "Storage")

    def test_inspection_excludes_untrusted_values_and_raw_server_errors(self):
        identity = "a" * 64
        for managed in (True, False):
            runtime = engine.Engine("/bolt", managed_wsl=managed)
            mode = ["--wsl"] if managed else []
            queue = Queue(json.dumps(status(command="private", mounts=["/private"], env=["private"])))
            text = api.status_snapshot(runtime, queue, identity)
            self.assertEqual(queue.argv, [runtime.arguments("container", "status", *mode, identity, timeout=12)])
            self.assertNotIn("private", text)
            self.assertNotIn("Exit 0", text)
            self.assertIn("64 MiB", text)
            self.assertIn("0.5 CPUs", text)
            self.assertIn("on-failure:4", text)
        exited = status(state="exited", exit_code=137, oom_killed=True, nano_cpus=0, cpu_quota=2, cpu_period=10)
        text = api.status_snapshot(runtime, Queue(json.dumps(exited)), identity)
        self.assertIn("Exit 137", text)
        self.assertIn("OOM killed  yes", text)
        self.assertIn("2/10 µs", text)
        for item in (status(id="b" * 64), status(failures=True), status(health="private"),
                     status(memory_bytes="private"), status(exit_code=0), status(restart="private")):
            with self.assertRaisesRegex(ValueError, "Invalid status"):
                api.status_snapshot(runtime, Queue(json.dumps(item)), identity)
        with patch.object(engine.Runner, "run", return_value=engine.Result(1, "private")):
            with self.assertRaises(RuntimeError) as caught:
                api.status_snapshot(runtime, engine.Runner(), identity)
            self.assertNotIn("private", str(caught.exception))

    def test_cpu_quota_is_distinct_from_affinity_and_preserves_precision(self):
        runtime = engine.Engine("/bolt")
        for nano, wanted in ((0, "unset"), (10_000_010_000, "10.00001 CPUs"), (12_000_000_000, "12 CPUs")):
            queue = Queue(json.dumps(status(nano_cpus=nano)))
            self.assertIn(f"CPU quota  {wanted}    Memory", api.status_snapshot(runtime, queue, "a" * 64))

    def test_single_target_actions_use_the_verified_runtime_and_bounded_deadlines(self):
        target, = api.records(json.dumps([sample()]))
        for runtime in (engine.Engine("/bolt"),
                        engine.Engine("/bolt", ("wsl.exe", "--distribution", "Custom", "--exec")),
                        engine.Engine("/bolt", ("wsl.exe", "--distribution", "Bolt", "--exec"), managed_wsl=True)):
            mode = ["--wsl"] if runtime.managed_wsl else []
            queue = Queue(json.dumps(dict(id=target.id, action="stop", result="accepted")))
            self.assertEqual(api.perform_action(runtime, queue, target, "stop", True), "accepted")
            expected = runtime.arguments("container", "action", *mode, "--auto-remove", "--state",
                                         "running", "stop", target.id, timeout=650)
            self.assertEqual(queue.argv, [expected])
        for action, auto in (("kill", False), ("restart", True), ("start", False), ("stop", "yes")):
            with self.assertRaises(ValueError):
                api.perform_action(runtime, Queue(), target, action, auto)
        for args in (dict(id="b" * 64, action="stop"), dict(id=target.id, action="start")):
            reply = json.dumps(dict(args, result="accepted"))
            self.assertEqual(api.perform_action(runtime, Queue(reply), target, "stop", False), "unknown")

    def test_only_the_configured_runtime_and_fixed_read_only_command(self):
        for runtime in (engine.Engine("/opt/bolt"),
                        engine.Engine("/opt/bolt", ("wsl.exe", "--distribution", "Custom", "--exec")),
                        engine.Engine("/opt/bolt", ("wsl.exe", "--distribution", "Bolt", "--exec"), managed_wsl=True)):
            queue = Queue(json.dumps([sample()]))
            entry, = api.snapshot(runtime, queue)
            flags = ["--wsl"] if runtime.managed_wsl else []
            self.assertEqual(queue.argv, [runtime.arguments("container", "ls", "--all", "--json", *flags, timeout=12)])
            self.assertTrue(entry.matches("database", "running"))
            self.assertFalse(entry.matches("demo", "paused"))
            self.assertTrue(entry.matches("54320", None))
            self.assertIn("[::1]:54320 → 5432/tcp", entry.ports)
            self.assertIn("53/udp (exposed only)", entry.ports)
            with self.assertRaises(ValueError):
                engine.checked_id(entry.id)

    def test_log_reads_are_bounded_by_identity_and_use_only_the_runtime_socket(self):
        identity = "a" * 64
        for managed in (True, False):
            runtime = engine.Engine("/bolt", managed_wsl=managed)
            for text in ("", "<b>Hello</b>", "x" * 32768):
                queue = Queue(json.dumps(dict(id=identity, text=text, truncated=False)))
                self.assertEqual(api.log_snapshot(runtime, queue, identity), (text, False))
                mode = ["--wsl"] if managed else []
                self.assertEqual(queue.argv, [runtime.arguments("container", "logs", "--json", *mode, identity, timeout=12)])
        for identity in ("name", "a" * 32, "a" * 63 + "?"):
            with self.assertRaises(ValueError):
                api.log_snapshot(runtime, Queue(), identity)

    def test_only_lf_delimits_log_records_including_partial_last_lines(self):
        runtime, identity = engine.Engine("/bolt"), "a" * 64
        for end in ("", "\n"):
            text = "x\u2028y\u2029z\n" * 99 + "last" + end
            queue = Queue(json.dumps(dict(id=identity, text=text, truncated=False)))
            self.assertEqual(api.log_snapshot(runtime, queue, identity), (text, False))
            queue = Queue(json.dumps(dict(id=identity, text="extra\n" + text, truncated=False)))
            with self.assertRaisesRegex(ValueError, "invalid log snapshot"):
                api.log_snapshot(runtime, queue, identity)

    def test_log_errors_and_malformed_responses_hide_partial_data(self):
        runtime, identity = engine.Engine("/bolt"), "a" * 64
        for changes in ({"id": "b" * 64}, {"truncated": 1}, {"text": "x" * 32769}, {"text": "x\n" * 101}):
            data = dict(id=identity, text="private", truncated=False)
            data.update(changes)
            with self.assertRaisesRegex(ValueError, "invalid log snapshot"):
                api.log_snapshot(runtime, Queue(json.dumps(data)), identity)
        for result in (engine.Result(1, "private"), engine.Result(0, "private", timed_out=True)):
            with patch.object(engine.Runner, "run", return_value=result):
                with self.assertRaises(RuntimeError) as caught:
                    api.log_snapshot(runtime, engine.Runner(), identity)
                self.assertNotIn("private", str(caught.exception))

    def test_original_image_spelling_keeps_the_whole_snapshot_readable(self):
        # An OCI tag and the default Docker Hub prefix both disappear
        # when Bolt resolves this request to a 255-byte store entry.
        digest = "@sha256:" + "1" * 64
        original = "docker.io/library/" + "a" * 183 + ":latest" + digest
        other = sample(name="other", id="b" * 64, image=original)
        first, second = api.records(json.dumps([sample(), other]))
        self.assertEqual(first.name, "demo-db")
        self.assertEqual(second.image, original)
        with self.assertRaises(ValueError):
            engine.stored_image(original)
        with self.assertRaises(ValueError):
            api.records(json.dumps([sample(image=original.replace(":latest", "a:latest"))]))

    def test_bad_or_partial_results_never_become_rows(self):
        invalid = [sample(id="a" * 32), sample(name="--option"), sample(project="<b>bad"),
                   sample(ports=[{}]), sample(state="unknown"), sample(status="bad\noutput"),
                   sample(ports=[dict(address="::1", published=True, target=80, protocol="udp")])]
        for rows in [[sample(), sample()], {}, *[[sample(), item] for item in invalid]]:
            with self.assertRaises(ValueError):
                api.records(json.dumps(rows))
        for managed in (True, False):
            with self.assertRaisesRegex(ValueError, "256 KiB") as caught:
                api.snapshot(engine.Engine("/bolt", managed_wsl=managed), Queue("[]\n… Output capped at 256 KiB."))
            self.assertEqual("--wsl" in str(caught.exception), managed)


class SnapshotDialogTests(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.gui = app.application()

    def wait(self, window):
        limit = time.monotonic() + 5
        while window.worker and time.monotonic() < limit:
            self.gui.processEvents()
            time.sleep(.005)
        self.assertIsNone(window.worker)

    def test_explicit_load_filter_and_safe_failure(self):
        other = sample(name="other", id="b" * 64, state="exited", status="Exited (1) 3 seconds ago")
        reply = engine.Result(0, json.dumps([sample(), other]))
        with patch.object(engine.Runner, "run", side_effect=[reply, engine.Result(125, "raw diagnostic")]) as run:
            window = api.ApiContainers(None, engine.Engine("/bolt"))
            self.addCleanup(window.reject)
            window.show()
            self.gui.processEvents()
            run.assert_not_called()
            window.load.click()
            self.wait(window)
            self.assertEqual(window.table.rowCount(), 2)
            window.state.setCurrentText("Exited")
            self.assertEqual(window.table.rowCount(), 1)
            window.table.setCurrentCell(0, 0)
            self.assertIn("Exited (1)", window.details.toPlainText())
            self.assertTrue(window.copy.isEnabled())
            window.search.setText("no match")
            self.assertFalse(window.copy.isEnabled())
            self.assertFalse(window.details.toPlainText())
            window.search.clear()
            window.table.setCurrentCell(0, 0)
            self.assertEqual(window.selected.id, other["id"])
            window.load.click()
            self.wait(window)
            self.assertEqual(run.call_count, 2)
            self.assertIn("bolt serve", window.notice.text())
            self.assertNotIn("raw diagnostic", window.notice.text())
            self.assertIsNone(window.selected)
            self.assertFalse(window.copy.isEnabled())
            self.assertFalse(window.details.toPlainText())
            self.assertEqual(window.table.rowCount(), 0)

    def test_only_confirmed_id_acts_and_reselects_even_after_a_rename(self):
        listed = engine.Result(0, json.dumps([sample()]))
        results = [listed, engine.Result(0, json.dumps(status(auto_remove=True))),
                   engine.Result(0, json.dumps(dict(id="a" * 64, action="stop", result="accepted"))),
                   engine.Result(0, json.dumps([sample(id="b" * 64), sample(name="renamed", state="exited")]))]
        with patch.object(engine.Runner, "run", side_effect=results) as run, \
                patch.object(api, "confirm", return_value=True) as confirm:
            window = api.ApiContainers(None, engine.Engine("/bolt", managed_wsl=True))
            self.addCleanup(window.reject)
            window.show()
            window.load.click()
            self.wait(window)
            window.table.setCurrentCell(0, 0)
            confirm.assert_not_called()
            self.assertFalse(window.controls["start"].isEnabled())
            window.controls["stop"].click()
            window.controls["stop"].click()
            self.wait(window)
            confirm.assert_called_once()
            self.assertIn("Auto-remove", confirm.call_args.args[2])
            self.assertIn("a" * 64, confirm.call_args.args[2])
            self.assertIn("/mnt/wsl/bolt/docker.sock", confirm.call_args.args[2])
            self.assertEqual([c.args[0][c.args[0].index("container") + 1] for c in run.call_args_list],
                             ["ls", "status", "action", "ls"])
            self.assertIn("--auto-remove", run.call_args_list[2].args[0])
            self.assertEqual(window.selected.name, "renamed")
            self.assertTrue(window.controls["start"].isEnabled())
            self.assertFalse(window.controls["restart"].isEnabled())
            self.assertIn("accepted", window.notice.text())

    def test_cancel_stale_selection_ineligible_restart_and_changed_state_never_write(self):
        listed = [sample(), sample(name="other", id="b" * 64)]
        results = [engine.Result(0, json.dumps(item)) for item in (
            listed, status(), status(auto_remove=True), status(state="paused"), status())]
        with patch.object(engine.Runner, "run", side_effect=results) as run, \
                patch.object(api, "confirm", return_value=False) as confirm:
            window = api.ApiContainers(None, engine.Engine("/bolt"))
            self.addCleanup(window.reject)
            window.show()
            window.load.click()
            self.wait(window)
            window.table.setCurrentCell(0, 0)
            for _ in range(3):
                window.controls["restart"].click()
                self.wait(window)
            confirm.assert_called_once()

            def switch(*args):
                window.table.setCurrentCell(1, 0)
                window.table.setCurrentCell(0, 0)
                return True

            confirm.side_effect = switch
            window.controls["restart"].click()
            self.wait(window)
            self.assertEqual(window.selected.name, "demo-db")
            self.assertEqual(run.call_count, 5)
            self.assertFalse(any("action" in c.args[0] for c in run.call_args_list))

    def test_uncertain_write_is_not_retried_or_redirected_to_a_same_name_replacement(self):
        results = [engine.Result(0, json.dumps([sample()])), engine.Result(0, json.dumps(status())),
                   engine.Result(1, "private engine warning", timed_out=True),
                   engine.Result(0, json.dumps([sample(id="b" * 64)]))]
        with patch.object(engine.Runner, "run", side_effect=results) as run, \
                patch.object(api, "confirm", return_value=True):
            window = api.ApiContainers(None, engine.Engine("/bolt"))
            self.addCleanup(window.reject)
            window.show()
            window.load.click()
            self.wait(window)
            window.table.setCurrentCell(0, 0)
            window.controls["restart"].click()
            self.wait(window)
            self.assertEqual(run.call_count, 4)
            self.assertIn("Outcome unknown", window.notice.text())
            self.assertNotIn("private", window.notice.text())
            self.assertIsNone(window.selected)
            self.assertTrue(all(not button.isEnabled() for button in window.controls.values()))

    def test_api_owner_network_storage_lifetime_and_explicit_reads(self):
        sample_data = sample(name="web-" + "x" * 124)
        data = status(mount_count=2, network_mode="bridge", auto_remove=True, mounts=["/private"])
        results = [engine.Result(0, json.dumps([sample_data])), engine.Result(0, json.dumps(data)),
                   engine.Result(0, json.dumps(data)), engine.Result(0, json.dumps(status(id="b" * 64)))]
        with patch.object(engine.Runner, "run", side_effect=results) as run:
            window = api.ApiContainers(None, engine.Engine("/bolt", managed_wsl=True))
            self.addCleanup(window.reject)
            window.resize(740, 560)
            window.show()
            window.load.click()
            self.wait(window)
            window.table.setCurrentCell(0, 0)
            self.gui.processEvents()
            self.assertEqual(window.table.item(0, 1).text(), "Bolt API")
            self.assertEqual(window.table.item(0, 3).text(), "54320:5432")
            self.assertLess(window.name.geometry().right(), window.identity.geometry().left())
            self.assertEqual(window.width(), 740)
            self.assertGreaterEqual(window.table.viewport().height(), window.table.rowHeight(0))
            self.assertEqual(run.call_count, 1)
            window.network.click()
            self.wait(window)
            self.assertIn("[::1]:54320", window.details.toPlainText())
            self.assertIn("53/udp (exposed only)", window.details.toPlainText())
            self.assertIn("Bridge", window.details.toPlainText())
            window.storage.click()
            self.wait(window)
            self.assertRegex(window.details.toPlainText(), r"Mounts\s+2")
            self.assertIn("Removed on exit", window.details.toPlainText())
            self.assertNotIn("private", window.details.toPlainText())
            window.storage.click()
            self.wait(window)
            self.assertFalse(window.details.toPlainText())
            self.assertIn("unavailable", window.notice.text())
            for call in run.call_args_list[1:]:
                self.assertEqual(call.args[0][-3:], ["status", "--wsl", "a" * 64])

    def test_inspect_only_reads_after_a_click_and_returns_to_summary(self):
        results = [engine.Result(0, json.dumps([sample()])), engine.Result(0, json.dumps(status()))]
        with patch.object(engine.Runner, "run", side_effect=results) as run:
            window = api.ApiContainers(None, engine.Engine("/bolt"))
            self.addCleanup(window.reject)
            window.show()
            self.assertFalse(window.inspect.isEnabled())
            window.load.click()
            self.wait(window)
            window.table.setCurrentCell(0, 0)
            self.assertTrue(window.inspect.isEnabled())
            self.assertEqual(run.call_count, 1)
            window.inspect.click()
            self.wait(window)
            self.assertEqual(run.call_args.args[0][-2:], ["status", "a" * 64])
            self.assertIn("unhealthy", window.details.toPlainText())
            self.assertIn("Status", window.notice.text())
            window.back.click()
            self.assertNotIn("unhealthy", window.details.toPlainText())
            self.assertIn("demo-db", window.details.toPlainText())
            window.state.setCurrentText("Exited")
            self.assertFalse(window.inspect.isEnabled())
            self.assertEqual(run.call_count, 2)

    def test_logs_require_a_click_and_display_only_literal_text(self):
        text = "<b>private</b> & <img src='secret'>"
        log = dict(id="a" * 64, text=text, truncated=True)
        listed = engine.Result(0, json.dumps([sample()]))
        results = [listed, engine.Result(0, json.dumps(log)), engine.Result(1, "raw secret"), listed]
        with patch.object(engine.Runner, "run", side_effect=results) as run:
            window = api.ApiContainers(None, engine.Engine("/bolt"))
            self.addCleanup(window.reject)
            window.show()
            window.load.click()
            self.wait(window)
            self.assertFalse(window.logs.isEnabled())
            window.table.setCurrentCell(0, 0)
            self.assertEqual(run.call_count, 1)
            window.logs.click()
            self.wait(window)
            self.assertEqual(window.details.toPlainText(), text)
            self.assertTrue(window.details.isReadOnly())
            self.assertIn("omitted", window.notice.text())
            window.back.click()
            self.assertNotIn("private", window.details.toPlainText())
            window.logs.click()
            self.wait(window)
            self.assertFalse(window.details.toPlainText())
            self.assertNotIn("secret", window.details.placeholderText())
            window.load.click()
            self.wait(window)
            self.assertEqual(run.call_count, 4)
            self.assertFalse(window.logs.isEnabled())
            self.assertFalse(window.details.toPlainText())

    def test_switching_even_back_to_the_original_id_discards_pending_logs(self):
        other = sample(name="other", id="b" * 64)
        pending, finish = threading.Event(), threading.Event()

        def run(runner, args, seconds):
            if "ls" in args:
                return engine.Result(0, json.dumps([sample(), other]))
            pending.set()
            finish.wait(2)
            return engine.Result(0, json.dumps(dict(id="a" * 64, text="late secret", truncated=False)))

        with patch.object(engine.Runner, "run", run):
            window = api.ApiContainers(None, engine.Engine("/bolt"))
            self.addCleanup(window.reject)
            self.addCleanup(finish.set)
            window.show()
            window.load.click()
            self.wait(window)
            window.table.setCurrentCell(0, 0)
            window.logs.click()
            self.assertTrue(pending.wait(1))
            window.table.setCurrentCell(1, 0)
            window.table.setCurrentCell(0, 0)
            self.assertTrue(window.worker.runner.cancelled)
            finish.set()
            self.wait(window)
            self.assertNotIn("secret", window.details.toPlainText())
            self.assertIn("demo-db", window.details.toPlainText())
            self.assertTrue(window.logs.isEnabled())
