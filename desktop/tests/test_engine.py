import hashlib
import io
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import engine

HASH = "sha256:" + "a" * 64


class Queue:
    cancelled = False

    def __init__(self, *results):
        self.results = list(results)
        self.argv = []

    def run(self, args, seconds=0):
        self.argv.append(args)
        return engine.Result(0, self.results.pop(0))


class BridgeTests(unittest.TestCase):
    def test_argv_including_unicode_and_untrusted_metacharacters(self):
        target = engine.Engine("/usr/local/bin/bolt", ("wsl.exe", "--exec"))
        script = 'echo "🛠 $(uname)"\n>&2 printf \'%s\' "$HOME"; exit 37'
        cmd = target.job("alpine:demo", script, True)
        self.assertEqual(cmd, [
            "wsl.exe", "--exec", "/usr/bin/timeout", "-k", "2s", "60s", "/usr/local/bin/bolt",
            "run", "--rm", "--network", "none", "--read-only", "--entrypoint", "/bin/sh",
            "alpine:demo", "-ec", script,
        ])
        cmd = target.job("alpine", script, False, "test.1")
        self.assertNotIn("--read-only", cmd)
        self.assertEqual(cmd[8:11], ["-d", "--name", "test.1"])
        self.assertEqual(target.service("logs", "test.1")[-2:], ["logs", "test.1"])

    def test_validation(self):
        for value in ("", "a b", "-n", "a\n", "x/y", "ü", "a" * 129):
            with self.assertRaises(ValueError):
                engine.valid_name(value, image=True)
        for script in ["", " ", "\0", "x" * 16385, "😀" * 4097]:
            with self.assertRaises(ValueError):
                engine.check_script(script)
        engine.check_script("x" * 16384)
        with self.assertRaises(ValueError):
            engine.wsl_prefix("--exec")
        with self.assertRaises(ValueError):
            engine.Engine("bolt").service("exec", "test")
        with self.assertRaises(ValueError):
            engine.Engine("bolt").job("alpine", "exit 37", True, "")

    def test_wsl_output_settings_are_scoped_to_client(self):
        with patch.object(engine, "WINDOWS", True), patch.dict(os.environ, {"WSL_UTF8": "0", "WSL_DISABLE_WARNINGS": "0"}):
            child = engine.child_environment(engine.wsl_prefix("Debian")[0])
            self.assertEqual((child["WSL_UTF8"], child["WSL_DISABLE_WARNINGS"]), ("1", "1"))
            self.assertEqual(engine.child_environment("other.exe")["WSL_DISABLE_WARNINGS"], "0")
            self.assertEqual(os.environ["WSL_UTF8"], "0")

    def test_parse_lists(self):
        self.assertEqual(engine.images(f"alpine:demo {HASH}\n"), {"alpine:demo": HASH})
        self.assertEqual(engine.images(""), {})
        with self.assertRaises(ValueError):
            engine.images("bin sha256:123")
        self.assertEqual(engine.services("NAME\tPID\tSTATUS\na\t21\trunning\n"), {"a": ("21", "running")})
        with self.assertRaises(ValueError):
            engine.services("NAME\tPID\tSTATUS\n-a\t12\trunning\n")

    def test_wsl_pin_and_no_host_install(self):
        q = Queue("Ubuntu\n6.6.0-microsoft-standard-WSL2\nx86_64\n/home/u/.local/bin/bolt\n",
                  "bolt 0.3.0-dev.12\n", f"app {HASH}\n")
        with patch.object(engine, "WINDOWS", True), patch.object(Path, "is_file", return_value=True):
            target, version, items = engine.connect(q)
        self.assertEqual(target.label, "WSL · Ubuntu")
        self.assertIn("Ubuntu", target.prefix)
        self.assertEqual(items, {"app": HASH})
        self.assertTrue(version.startswith("bolt "))
        self.assertEqual(q.argv[-1][-2:], ["/home/u/.local/bin/bolt", "images"])
        self.assertEqual(len(q.argv), 3)

    def test_bundled_wsl_is_explicit_and_architecture_checked(self):
        probe = "Debian\n6.6-microsoft-standard-WSL2\nx86_64\n"
        q = Queue(probe, "/mnt/c/Program Files/Bolt/engine/bolt\n", "bolt 0.3.0\n", "")
        with patch.object(engine, "WINDOWS", True), patch.object(Path, "is_file", return_value=True):
            with self.assertRaises(RuntimeError):
                engine.connect(Queue(probe))
            with self.assertRaises(RuntimeError):
                engine.connect(Queue(probe.replace("x86_64", "aarch64")), use_bundled=True)
            target, _, _ = engine.connect(q, use_bundled=True)
        self.assertEqual(target.cli, "/mnt/c/Program Files/Bolt/engine/bolt")
        self.assertIn("/usr/bin/wslpath", q.argv[1])

    def test_no_duplicate_import(self):
        q = Queue(f"app {HASH}\n")
        with self.assertRaises(ValueError):
            engine.Engine("/bin/bolt").import_image(q, Path(__file__).resolve(), "app")
        self.assertEqual(len(q.argv), 1)

    def test_starter_checks_bytes_before_import(self):
        class Response(io.BytesIO):
            def geturl(self):
                return "https://dl-cdn.alpinelinux.org/"

        example = engine.Engine("/bin/bolt")
        q = Queue("", "", f"alpine:demo {HASH}\n")
        with patch("urllib.request.urlopen", return_value=Response(b"bad checksum")):
            with self.assertRaisesRegex(RuntimeError, "checksum"):
                example.starter(q)
        self.assertEqual(q.argv, [])
        with patch("urllib.request.urlopen", return_value=Response(b"fixture")), \
                patch.dict(engine.ALPINE, {"x86_64": hashlib.sha256(b"fixture").hexdigest()}):
            self.assertIn("alpine:demo", example.starter(q))
        self.assertFalse(Path(q.argv[1][-1]).exists())

    def test_output_and_deadline(self):
        result = engine.Runner().run([sys.executable, "-c",
                                      "import sys; sys.stdout.write('A'*350000); sys.exit(37)"])
        self.assertEqual(result.code, 37)
        self.assertTrue(result.text.startswith("A" * engine.MAX_OUTPUT))
        self.assertTrue(result.text.endswith("256 KiB."))
        timeout = engine.Runner().run([sys.executable, "-c", "import time; time.sleep(4)"], 0.2)
        self.assertTrue(timeout.timed_out)
        runner = engine.Runner()
        runner.cancel()
        self.assertTrue(runner.run(["no-such-command"]).cancelled)

    @unittest.skipUnless(sys.platform.startswith("linux"), "Linux artifact test")
    def test_built_engine_if_staged(self):
        path = Path(__file__).resolve().parents[2] / "target/desktop-engine/bolt"
        if not path.is_file():
            self.skipTest("No staged engine binary")
        with tempfile.TemporaryDirectory() as store, patch.dict(os.environ, {"BOLT_HOME": store}):
            target, version, items = engine.connect(engine.Runner(), str(path))
            self.assertTrue(version.startswith("bolt "))
            self.assertEqual(items, {})
            self.assertEqual(engine.services(engine.Runner().run(target.arguments("ps")).checked()), {})


if __name__ == "__main__":
    unittest.main()
