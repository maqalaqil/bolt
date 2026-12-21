"""Exercise the installed Mac CLI with a private socket and no running VM."""

import json
import os
from pathlib import Path
import socket
import subprocess
import sys
import tempfile
import unittest


class Jib(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory(prefix="bolt jib ", dir="/tmp")
        self.addCleanup(work.cleanup)
        self.folder = Path(work.name)
        self.env = dict(HOME=work.name, PATH="/usr/bin:/bin", BOLT_ENGINE_DIR=work.name,
                        DOCKER_HOST="tcp://unused.invalid", DOCKER_CONTEXT="other",
                        DOCKER_TLS_VERIFY="1", DOCKER_CERT_PATH="/unused")
        self.path = self.folder / "docker.sock"
        self.sock = socket.socket(socket.AF_UNIX)
        self.addCleanup(self.sock.close)
        self.sock.bind(str(self.path))

    def invoke(self, *args, status=0, **env):
        result = subprocess.run([bolt, "jib", *args], env={**self.env, **env},
                                capture_output=True, text=True, timeout=10, cwd=self.folder)
        self.assertEqual(result.returncode, status, result.stderr)
        return result.stdout

    def test_child_environment_and_arguments(self):
        args = ["an argument", "", "$(touch bad)", "*"]
        output = self.invoke("--", sys.executable, "-c",
                             "import os,sys,json; print(json.dumps([dict(os.environ),sys.argv[1:]]))",
                             *args, MAVEN_OPTS="-Xmx1g")
        child, passed = json.loads(output)
        self.assertEqual(child["MAVEN_OPTS"], "-Xmx1g -Djib.from.platforms=linux/arm64")
        self.assertEqual(child["DOCKER_HOST"], "unix://" + str(self.path))
        self.assertFalse({"DOCKER_CONTEXT", "DOCKER_TLS_VERIFY", "DOCKER_CERT_PATH"} & child.keys())
        self.assertEqual(passed, args)
        self.assertEqual(list(self.folder.iterdir()), [self.path])

    def test_exit_status_and_default(self):
        self.invoke("--", "/bin/sh", "-c",
                    'test "$MAVEN_OPTS" = -Djib.from.platforms=linux/arm64 && exit 17', status=17)

    def test_conflicting_targets(self):
        prop = "-Djib.from.platforms=linux/amd64"
        for name in ("MAVEN_OPTS", "JAVA_TOOL_OPTIONS", "JDK_JAVA_OPTIONS", "MAVEN_ARGS", "_JAVA_OPTIONS"):
            self.invoke("--", "/usr/bin/true", status=2, **{name: prop})
        self.invoke("--", "/usr/bin/true", prop, status=2)
        self.invoke("--", "/usr/bin/true", DOCKER_DEFAULT_PLATFORM="linux/amd64", status=2)

    def test_invalid_or_missing_command_and_socket(self):
        for args in ((), ("--",), ("true",), ("--", "-c", "true")):
            self.invoke(*args, status=2)
        self.path.unlink()
        self.invoke("--", "/usr/bin/true", status=1)
        self.path.touch()
        self.invoke("--", "/usr/bin/true", status=1)


if __name__ == "__main__":
    bolt = Path(sys.argv.pop(1)).resolve() / "Contents/Resources/bin/bolt"
    unittest.main()
