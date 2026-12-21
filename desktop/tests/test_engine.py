import hashlib
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import engine

HASH = "sha256:" + "a" * 64


def listing(name="clock", guard="a", **changes):
    item = dict(name=name, id=guard * 32, status="running", pid=27, health="healthy",
                started_at=1735488000, image="alpine:demo", network="loopback",
                ports=["80/tcp -> 127.0.0.1:31234"], read_only=True, restarts=1, exit_code=None)
    item.update(changes)
    return item


class Queue:
    cancelled = False

    def __init__(self, *results):
        self.results = list(results)
        self.argv = []

    def run(self, args, seconds=0):
        self.argv.append(args)
        return engine.Result(0, self.results.pop(0))


class BridgeTests(unittest.TestCase):
    def test_default_image_command_is_inspected_but_never_shell_parsed(self):
        client = engine.Engine("/bin/bolt")
        for entry, cmd in [([], []), ([], ["sleep", "1"]), (["entry"], []),
                           (["demo", "a b"], ["$HOME", "", "x; echo literal", "雪"])]:
            response = {"Id": HASH, "RepoTags": ["demo"], "Config": {"Entrypoint": entry, "Cmd": cmd}}
            queue = Queue(f"demo {HASH}\n", json.dumps(response))
            self.assertEqual(client.image_command(queue, "demo", HASH), tuple(entry + cmd))
            self.assertEqual(queue.argv, [client.arguments("images"), client.arguments("image", "inspect", "demo")])
        self.assertEqual(client.job("demo", None, True, "app"),
                         client.arguments("run", "-d", "--name", "app", "--network", "none", "--read-only", "demo"))
        self.assertEqual(client.job("demo", None, False, "app"),
                         client.arguments("run", "-d", "--name", "app", "--network", "none", "demo"))
        with self.assertRaises(ValueError):
            client.job("demo", None, True)
        for entry, cmd in [(None, []), ("sleep", []), ([1], []), ([], [""]), ([], ["\0"])]:
            response["Config"] = {"Entrypoint": entry, "Cmd": cmd}
            with self.assertRaises(ValueError):
                client.image_command(Queue(f"demo {HASH}\n", json.dumps(response)), "demo", HASH)
        with self.assertRaisesRegex(RuntimeError, "image changed"):
            client.image_command(Queue(f"demo {HASH}\n", json.dumps(dict(response, Id="other"))), "demo", HASH)
        with self.assertRaises(ValueError):
            client.image_command(Queue(f"demo {HASH}\n", "not json"), "demo", HASH)
        for listing in ("", "demo sha256:" + "b"*64):
            queue = Queue(listing)
            with self.assertRaisesRegex(RuntimeError, "image changed"):
                client.image_command(queue, "demo", HASH)
            self.assertEqual(queue.argv, [client.arguments("images")])

    def test_container_metadata_and_identity_guards(self):
        entry, = engine.containers(json.dumps([listing()]))
        client = engine.Engine("/bin/bolt")
        self.assertIn("80/tcp -> 127.0.0.1:31234", entry.inspect("Linux"))
        self.assertEqual(entry.state, "Running · healthy")
        for command in ("logs", "stop"):
            self.assertEqual(client.service(command, entry.name, entry.id)[-4:], [command, "--id", "a"*32, "clock"])
            with self.assertRaises(ValueError):
                client.service(command, entry.name, "--flag")
            with self.assertRaises(ValueError):
                client.service(command, entry.name)
        for invalid in ([{}], [listing(), listing("other")], [listing(), listing(guard="b")],
                        [listing("--name")], [listing(guard="x")], [listing(pid=False)],
                        [listing(status="unknown")], [listing(id="ABC")], [listing(read_only="false")]):
            with self.assertRaises(ValueError):
                engine.containers(json.dumps(invalid))
        self.assertEqual(engine.containers("[]"), [])

    def test_only_legacy_errors_allow_read_only_fallback(self):
        client = engine.Engine("/bin/bolt")
        for error in ("bolt: usage: bolt ps", "bolt: unknown or pending service"):
            with patch.object(engine.Runner, "run", side_effect=[
                    engine.Result(125, error + "\n"), engine.Result(0, "NAME\tPID\tSTATUS\nworker\t31\trunning\n")
            ]) as run:
                entry, = client.list_containers(engine.Runner())
                self.assertIsNone(entry.id)
                self.assertEqual(run.call_count, 2)
        for result in (engine.Result(125, "permission denied"), engine.Result(0, "broken JSON"),
                       engine.Result(-1, "bolt: usage: bolt ps", cancelled=True)):
            with patch.object(engine.Runner, "run", return_value=result) as run:
                with self.assertRaises((ValueError, RuntimeError)):
                    client.list_containers(engine.Runner())
                self.assertEqual(run.call_count, 1)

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
        self.assertEqual(target.service("logs", "test.1", "b"*32)[-4:], ["logs", "--id", "b"*32, "test.1"])

    def test_docker_references_do_not_block_the_starter_or_service_list(self):
        client = engine.Engine("bolt")
        for ref in ["postgres@" + HASH, "team/api:v1", "localhost:5000/team/worker:RC",
                    "registry.example:5000/ns/api@" + HASH, "[::1]:5050/team/image:main", "x"*255]:
            with self.subTest(ref=ref):
                output = f"alpine:demo {HASH}\n{ref} {HASH}\n"
                self.assertEqual(engine.images(output), {"alpine:demo": HASH, ref: HASH})
                item, = engine.containers(json.dumps([listing(image=ref)]))
                self.assertEqual(item.image, ref)
                argv = client.job(ref, "true", True)
                self.assertIn(ref, argv)
                self.assertEqual(argv[argv.index("--pull") + 1], "never")
                details = {"Id": HASH, "RepoTags": [ref], "Config": {"Entrypoint": [], "Cmd": ["true"]}}
                self.assertEqual(client.image_command(Queue(output, json.dumps(details)), ref, HASH), ("true",))

    def test_bad_stored_references_rejected_before_launch(self):
        for ref in ["../outside", "team/../app", "team//app", "team/", "-n/foo", "db@sha256:123",
                    "db@" + HASH + "@x", "host:65536/a", "host:/a", "bad host/x", "a/b:--",
                    "org/name;id", "org/app$()", "org/ü", "[:::]/a", "z"*256, "org/foo\n"]:
            with self.subTest(ref=ref), self.assertRaises(ValueError):
                engine.Engine("bolt").job(ref, "true", True)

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

    def test_managed_wsl_separate_bin_and_fixed_drive_fallback(self):
        prefix = ("wsl.exe", "--distribution", "Bolt-test", "--user", "bolt", "--cd", "/home/bolt", "--exec")
        path = Path(r"D:\Bolt files\test image.tgz")
        mapped = "/mnt/d/Bolt files/test image.tgz"
        successful = Queue(mapped)
        self.assertEqual(engine.mapped_path(successful, prefix, path), mapped)
        self.assertIn("/bin/wslpath", successful.argv[0])
        missing = Mock()
        missing.run.return_value = engine.Result(1, "wslpath missing")
        self.assertEqual(engine.mapped_path(missing, prefix, path), mapped)
        for unsafe in (r"\\files\share\file", r"D:relative.tgz", r"D:\dir\..\file"):
            with self.assertRaises(RuntimeError):
                engine.mapped_path(missing, prefix, Path(unsafe))
        with self.assertRaises(RuntimeError):
            engine.mapped_path(missing, ("wsl.exe", "--exec"), path)
        missing.run.return_value = engine.Result(1, "", cancelled=True)
        with self.assertRaisesRegex(RuntimeError, "cancelled"):
            engine.mapped_path(missing, prefix, path)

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
