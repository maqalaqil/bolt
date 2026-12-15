"""Packaged startup uses only verified local assets and never requires a user's tools."""
import hashlib
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import app
import engine
import package
import windows_runtime
from test_engine import Queue


class StartupTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        bundle = self.root / "engine"
        bundle.mkdir()
        self.cli = bundle / "bolt"
        self.cli.write_bytes(b"test cli")
        self.cli.chmod(0o755)
        self.fixture = self.root / "fixture.tgz"
        self.fixture.write_bytes(b"test image")
        self.digest = hashlib.sha256(self.fixture.read_bytes()).hexdigest()
        self.enterContext(patch.dict(os.environ, BOLT_FIXTURE=str(self.fixture)))
        self.enterContext(patch.dict(engine.ALPINE, x86_64=self.digest))
        self.enterContext(patch.object(engine, "BUNDLED", self.cli))
        self.enterContext(patch.object(sys, "frozen", True, create=True))
        package.stage_starter(self.root, "x86_64")

    def linux(self):
        self.enterContext(patch.object(engine, "WINDOWS", False))
        self.enterContext(patch.object(engine.sys, "platform", "linux"))
        self.enterContext(patch.object(engine.os, "geteuid", return_value=501, create=True))
        self.enterContext(patch.object(engine.platform, "machine", return_value="x86_64"))
        self.enterContext(patch.object(engine, "executable", return_value=True))

    def test_launch_and_repeat_keep_an_existing_tag(self):
        self.linux()
        items = f"alpine:demo sha256:{self.digest}\n"
        q = Queue("bolt 1.0", "", "imported", items)
        with patch.object(engine.urllib.request, "urlopen", side_effect=AssertionError):
            client, _, state = engine.connect(q)
            self.assertEqual(client.cli, str(self.cli))
            self.assertEqual(state, engine.images(items))
            self.assertEqual(q.argv[2][-4:], ["import", "--if-absent", "alpine:demo",
                                               str(self.cli.parent / "alpine.tar.gz")])
            existing = "alpine:demo sha256:" + "b" * 64
            again = Queue("bolt 1.0", existing)
            self.assertEqual(engine.connect(again)[2], engine.images(existing))
            self.assertEqual(len(again.argv), 2)

    def test_missing_or_corrupt_media_fails_before_execution(self):
        self.linux()
        for name in ("bolt", "alpine.tar.gz", "SHA256SUMS"):
            path = self.cli.parent / name
            original = path.read_bytes()
            for content in (None, b"corrupt"):
                if content is None:
                    path.unlink()
                else:
                    path.write_bytes(content)
                q = Queue()
                with self.assertRaises((RuntimeError, FileNotFoundError)):
                    engine.connect(q)
                self.assertFalse(q.argv)
            path.write_bytes(original)
        self.fixture.write_bytes(b"wrong arch")
        with self.assertRaisesRegex(ValueError, "checksum"):
            package.stage_starter(self.root, "x86_64")

    def test_frozen_windows_prefers_private_guest_without_elevation(self):
        with patch.object(engine, "WINDOWS", True), \
                patch.object(windows_runtime, "connect", side_effect=windows_runtime.SetupRequired("WSL")) as connect, \
                patch.object(windows_runtime, "install_wsl") as elevate:
            run = Queue()
            with self.assertRaises(windows_runtime.SetupRequired):
                engine.connect(run)
            connect.assert_called_once_with(run, engine.APP_DIR)
            elevate.assert_not_called()
            self.assertFalse(run.argv)

    def test_installer_report_is_exclusive_and_requires_a_real_job(self):
        self.linux()
        path = self.root / "result"
        q = Queue("bolt 1.0", f"alpine:demo sha256:{self.digest}", "bolt-ready")
        with patch.object(engine, "Runner", return_value=q):
            self.assertEqual(app.check_install(path), 0)
            self.assertIn("--read-only", q.argv[-1])
            self.assertEqual(path.read_bytes(), b"bolt 1.0\nalpine:demo OK\n")
            with self.assertRaises(FileExistsError):
                app.check_install(path)
        q = Queue("bolt 1.0", f"alpine:demo sha256:{self.digest}", "wrong answer")
        with patch.object(engine, "Runner", return_value=q):
            self.assertEqual(app.check_install(self.root / "failed"), 1)


if __name__ == "__main__":
    unittest.main()
