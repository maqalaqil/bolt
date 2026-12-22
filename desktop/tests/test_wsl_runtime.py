"""Exercise the production setup flow with only the Windows OS boundary replaced."""
import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import MagicMock, Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import engine
import windows_runtime as runtime


def digest(data):
    return hashlib.sha256(data).hexdigest()


def alpine():
    data = io.BytesIO()
    with tarfile.open(fileobj=data, mode="w:gz") as tar:
        for name in ("passwd", "group", "shadow"):
            item = tarfile.TarInfo(f"./etc/{name}")
            text = b"root:x:0:0:\n"
            item.size = len(text)
            tar.addfile(item, io.BytesIO(text))
    return data.getvalue()


class RuntimeTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="Bolt offline ")
        self.addCleanup(folder.cleanup)
        self.base = Path(folder.name)
        self.app = self.base / "app with spaces"
        self.package = self.app / "engine"
        self.package.mkdir(parents=True)
        self.record = self.base / "Bolt/Runtime/runtime.json"
        self.files = {"bolt": b"test executable", "alpine.tar.gz": alpine()}
        self.write_package()
        self.starter = digest(self.files["alpine.tar.gz"])
        self.enterContext(patch.dict(engine.ALPINE, x86_64=self.starter))
        self.enterContext(patch.dict(os.environ, LOCALAPPDATA=str(self.base)))
        self.enterContext(patch.object(runtime, "_system_wsl", return_value=Path("wsl.exe")))
        self.calls = []
        self.name = None
        self.token = None
        self.images = {}
        self.guest = {}

    def write_package(self):
        sums = []
        for name, content in self.files.items():
            (self.package / name).write_bytes(content)
            sums.append(f"{digest(content)}  {name}\n")
        (self.package / "SHA256SUMS").write_text("".join(sums), encoding="ascii")

    def connect(self):
        return runtime.connect(Mock(run=self.command), self.app)

    def command(self, args, seconds=15):
        self.calls.append(args)
        self.assertEqual(args[0], "wsl.exe")
        ok = lambda text="": engine.Result(0, text)
        if args[1:] == ["--status"]:
            return ok()
        if args[1:] == ["--list", "--quiet"]:
            return ok(f"Personal\n{self.name}\n")
        if args[1] == "--import":
            self.assertIsNone(self.name, "unexpected re-import")
            self.name = args[2]
            self.assertRegex(self.name, r"^Bolt-[0-9a-f]{24}$")
            self.assertEqual(args[5:], ["--version", "2"])
            self.assertEqual(Path(args[3]), self.record.parent / "distro")
            with tarfile.open(args[4]) as archive:
                self.token = archive.extractfile("etc/bolt-runtime-id").read().decode("ascii")
                self.assertEqual(len(self.token), 64)
                self.assertIn(b"default=bolt\n", archive.extractfile("etc/wsl.conf").read())
                self.assertIn(b"bolt:x:1000:1000:", archive.extractfile("./etc/passwd").read())
                self.assertIn(b"bolt:x:1000:", archive.extractfile("./etc/group").read())
                self.assertIn(b"bolt:!:", archive.extractfile("./etc/shadow").read())
                self.assertEqual(archive.getmember("home/bolt").uid, 1000)
                for name, path in (("bolt", runtime.BIN), ("alpine.tar.gz", runtime.STARTER)):
                    item = archive.getmember(path.lstrip("/"))
                    self.assertEqual(item.uid, 1000)
                    self.guest[path] = archive.extractfile(item).read()
                    self.assertEqual(self.guest[path], self.files[name])
            return ok()
        self.assertEqual(args[1:8], ["--distribution", self.name, "--user", "bolt", "--cd", "/home/bolt", "--exec"])
        command = args[8:]
        if command == ["/bin/sh", "-ec", runtime.PROBE]:
            return ok("6.6.1-microsoft-standard-WSL2\n" + self.token)
        if command[0] == "/usr/bin/sha256sum":
            return ok(digest(self.guest[command[1]]) + "  " + command[1])
        if command[0] == "/bin/wslpath":
            return ok("/mnt/c/Bolt package/" + Path(command[-1]).name)
        if command[:3] == ["/bin/sh", "-ec", runtime.UPDATE]:
            self.assertEqual(command[4:], ["/mnt/c/Bolt package/bolt", digest(self.files["bolt"]), "700", runtime.BIN])
            self.guest[runtime.BIN] = self.files["bolt"]
            return ok()
        self.assertEqual(command[:3], ["/usr/bin/timeout", "-k", "2s"])
        self.assertEqual(command[4], runtime.BIN)
        if command[5:] == ["--version"]:
            return ok("bolt 0.3.0-test\n")
        if command[5:] == ["images"]:
            return ok("".join(f"{name} {value}\n" for name, value in self.images.items()))
        self.assertEqual(command[5:], ["import", "--if-absent", "alpine:demo", runtime.STARTER])
        self.assertNotIn("alpine:demo", self.images)
        self.images["alpine:demo"] = "sha256:" + self.starter
        return ok()

    def test_first_start_and_upgrade_preserve_users_images_and_guest(self):
        client, version, images = self.connect()
        self.assertIn(self.name, client.prefix)
        self.assertTrue(client.managed_wsl)
        self.assertEqual(version, "bolt 0.3.0-test")
        self.assertEqual(images, {"alpine:demo": "sha256:" + self.starter})
        self.assertTrue(json.loads(self.record.read_text())["ready"])
        self.assertFalse(any(call[1] == "--list" for call in self.calls))
        self.files["bolt"] = b"new binary"
        self.write_package()
        self.images["postgres@sha256:" + "c"*64] = "sha256:" + "d"*64
        self.images["example.org/team/service:dev"] = "sha256:" + "e"*64
        self.images.update({"my-job": "sha256:" + "a"*64, "alpine:demo": "sha256:" + "b"*64})
        next_client, _, images = self.connect()
        self.assertEqual(client.prefix, next_client.prefix)
        self.assertEqual(self.guest[runtime.BIN], self.files["bolt"])
        self.assertEqual(images, self.images)
        self.assertFalse(any("--set-default" in call or "--unregister" in call for call in self.calls))

    def test_recover_completed_import_after_cancelled_client(self):
        def cancelled(args, seconds=15):
            result = self.command(args, seconds)
            return engine.Result(-1, "", cancelled=True) if args[1] == "--import" else result

        with self.assertRaisesRegex(RuntimeError, "cancelled"):
            runtime.connect(Mock(run=cancelled), self.app)
        self.assertFalse(json.loads(self.record.read_text())["ready"])
        self.connect()
        self.assertTrue(json.loads(self.record.read_text())["ready"])
        self.assertEqual(sum(args[1] == "--import" for args in self.calls), 1)

    def test_incomplete_starter_does_not_publish_a_ready_guest(self):
        def interrupted(args, seconds=15):
            if "--if-absent" in args:
                return engine.Result(1, "starter import interrupted")
            return self.command(args, seconds)

        with self.assertRaisesRegex(RuntimeError, "starter import interrupted"):
            runtime.connect(Mock(run=interrupted), self.app)
        state = json.loads(self.record.read_text())
        self.assertFalse(state["ready"])
        self.connect()
        self.assertEqual(json.loads(self.record.read_text()), dict(state, ready=True))
        self.assertEqual(sum(call[1] == "--import" for call in self.calls), 1)

    def test_runtime_record_retries_only_transient_sharing_locks(self):
        self.record.parent.mkdir(parents=True)
        previous = runtime._state(self.record)
        locked = PermissionError("sharing violation")
        locked.winerror = 32
        replace = os.replace
        calls = []

        def release(pending, path):
            self.assertEqual(json.loads(self.record.read_text()), previous)
            calls.append(path)
            if len(calls) < 3:
                raise locked
            return replace(pending, path)

        with patch.object(runtime.os, "replace", release), patch.object(runtime.time, "sleep"):
            runtime._record(self.record, dict(previous, ready=True))
        self.assertEqual(len(calls), 3)
        self.assertEqual(runtime._state(self.record), dict(previous, ready=True))
        for error, attempts in [(locked, 6), (PermissionError("Access denied"), 1)]:
            with patch.object(runtime.os, "replace", side_effect=error) as move, patch.object(runtime.time, "sleep"):
                with self.assertRaises(PermissionError):
                    runtime._record(self.record, previous)
            self.assertEqual(move.call_count, attempts)
            self.assertEqual(runtime._state(self.record), dict(previous, ready=True))
            self.assertEqual(list(self.record.parent.iterdir()), [self.record])

    def test_competing_import_keeps_its_existing_tag(self):
        def race(args, seconds=15):
            if "--if-absent" in args:
                self.images["alpine:demo"] = "sha256:" + "b"*64
                return engine.Result(0, "already present")
            return self.command(args, seconds)

        _, _, images = runtime.connect(Mock(run=race), self.app)
        self.assertEqual(images["alpine:demo"], "sha256:" + "b"*64)

    def test_pending_pull_does_not_force_network_or_abort_connection(self):
        def pending(args, seconds=15):
            if "--if-absent" in args:
                return engine.Result(0, "alpine:demo already exists, skipping import")
            return self.command(args, seconds)

        client, _, images = runtime.connect(Mock(run=pending), self.app)
        self.assertIn(self.name, client.prefix)
        self.assertEqual(images, {})

    def test_wrong_guest_marker_stops_before_any_write(self):
        self.connect()
        self.token = "a" * 64
        self.calls.clear()
        with self.assertRaisesRegex(RuntimeError, "verify"):
            self.connect()
        self.assertEqual(len(self.calls), 2)
        self.assertEqual(self.calls[-1][-1], runtime.PROBE)

    def test_malformed_record_never_points_at_personal_distro(self):
        self.record.parent.mkdir(parents=True)
        self.record.write_text(json.dumps({"name": "Ubuntu", "token": "a"*64, "ready": True}))
        with self.assertRaisesRegex(RuntimeError, "registration"):
            self.connect()
        self.assertEqual(self.calls, [["wsl.exe", "--status"]])

    def test_orphaned_disk_retained(self):
        disk = self.record.parent / "distro/ext4.vhdx"
        disk.parent.mkdir(parents=True)
        disk.write_bytes(b"user data")
        with self.assertRaisesRegex(RuntimeError, "registration"):
            self.connect()
        self.assertEqual(disk.read_bytes(), b"user data")
        self.assertFalse(self.record.exists())

    def test_checksums_before_windows_or_any_import(self):
        for name in self.files:
            self.write_package()
            (self.package / name).write_bytes(b"changed")
            with self.assertRaisesRegex(RuntimeError, "Checksum mismatch"):
                self.connect()
        self.files["alpine.tar.gz"] = b"changed"
        self.write_package()
        with self.assertRaisesRegex(RuntimeError, "pinned Alpine"):
            self.connect()
        self.assertFalse(self.calls)
        self.assertFalse(self.record.exists())

    def test_missing_wsl_never_elevates_during_connect(self):
        run = Mock()
        run.run.return_value = engine.Result(1, "0x8007019e")
        with patch.object(runtime, "_elevated_install") as start, self.assertRaises(runtime.SetupRequired):
            runtime.connect(run, self.app)
        start.assert_not_called()
        self.assertFalse(self.record.exists())
        self.assertEqual(runtime._checked(engine.Result(1, "WSL_E_DEFAULT_DISTRO_NOT_FOUND"), status=True), "")
        with self.assertRaises(runtime.SetupRequired):
            runtime._checked(engine.Result(-1, "run wsl.exe --install", timed_out=True), status=True)
        for result in [engine.Result(1, "Access denied"), engine.Result(-1, "", timed_out=True),
                       engine.Result(-1, "", cancelled=True),
                       engine.Result(1, "HCS_E_HYPERV_NOT_INSTALLED")]:
            with self.assertRaises(RuntimeError) as caught:
                runtime._checked(result, status=True)
            self.assertNotIsInstance(caught.exception, runtime.SetupRequired)

    def test_elevation_requests_only_microsoft_no_distro_command(self):
        def execute(pointer):
            info = pointer._obj
            self.assertEqual(info.lpVerb, "runas")
            self.assertEqual(info.lpFile, "wsl.exe")
            self.assertEqual(info.lpParameters, "--install --no-distribution")
            info.hProcess = 11
            return 1

        shell, kernel = Mock(), Mock()
        shell.ShellExecuteExW.side_effect = execute
        kernel.WaitForSingleObject.return_value = 0
        kernel.GetExitCodeProcess.return_value = 1
        with patch.object(runtime.ctypes, "WinDLL", side_effect=[shell, kernel], create=True):
            self.assertEqual(runtime._elevated_install(Path("wsl.exe")), 0)
        kernel.CloseHandle.assert_called_once()

    def test_setup_resume_scheduled_only_after_success(self):
        with patch.object(runtime, "_elevated_install") as start, patch.object(runtime, "_resume_once") as resume:
            start.return_value = 9
            with self.assertRaisesRegex(RuntimeError, "0x00000009"):
                runtime.install_wsl(self.app)
            resume.assert_not_called()
            start.return_value = 3010
            self.assertIn("at sign-in", runtime.install_wsl(self.app))
            resume.assert_called_once_with(self.app)
            resume.side_effect = PermissionError()
            self.assertIn("reopen Bolt", runtime.install_wsl(self.app))

    def test_resume_is_one_user_one_sign_in_and_only_the_current_executable(self):
        registry = MagicMock()
        app = (self.app / "Bolt.exe").resolve()
        with patch.dict(sys.modules, winreg=registry), patch.object(sys, "executable", str(app)), \
                patch.object(sys, "frozen", True, create=True):
            self.assertFalse(runtime._resume_once(self.base))
            registry.SetValueEx.assert_not_called()
            self.assertTrue(runtime._resume_once(self.app))
            registry.CreateKeyEx.assert_called_once_with(
                registry.HKEY_CURRENT_USER, runtime.RUN_ONCE, 0, registry.KEY_SET_VALUE)
            registry.SetValueEx.assert_called_once_with(
                registry.CreateKeyEx.return_value.__enter__.return_value, runtime.RESUME, 0,
                registry.REG_SZ, f'"{app}"')

    def test_setup_lock_released_after_failure(self):
        with runtime._locked(self.base):
            with self.assertRaisesRegex(RuntimeError, "Another Bolt window"):
                with runtime._locked(self.base):
                    self.fail("Two setup operations acquired the same lock.")
        with runtime._locked(self.base):
            pass
