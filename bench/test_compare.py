"""Unit tests use temporary stand-ins, never an installed engine."""
import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().with_name("compare.py")
STUB = r'''
import subprocess, sys, tempfile, time
mode, *args = sys.argv[1:]
if args[0] != "run":
    print("fixture metadata")
    sys.exit(0)
assert args[:5] == ["run", "--rm", "--network", "none", "bolt-local:bench"], args
if mode == "hang":
    time.sleep(30)
if args[5:] == ["/bin/true"]:
    sys.exit(0)
assert args[5:7] == ["/bin/sh", "-ec"] and args[8] == "bench", args
if mode == "bad":
    print("stale response")
    sys.exit(0)
with tempfile.TemporaryDirectory() as d:
    script = args[7].replace("/tmp/bolt-bench-data", "bolt-bench-data")
    sys.exit(subprocess.call(["/bin/sh", "-ec", script, *args[8:]], cwd=d))
'''


class Harness(unittest.TestCase):
    def exercise(self, *argv, docker="ok", kiri="ok", status=0):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d)
            script = path / "test engine.py"
            script.write_text(STUB)
            prefix = shlex.join([sys.executable, str(script)])
            env = dict(os.environ, BOLT_CMD=prefix + " ok", DOCKER_CMD=prefix + " " + docker,
                       KIRI_CMD="missing-abcdef99" if kiri == "absent" else prefix + " " + kiri)
            cmd = [sys.executable, str(SCRIPT), "--warmups", "0", "--runs", "3", *argv]
            result = subprocess.run(cmd, cwd=path, env=env, capture_output=True, timeout=20)
            self.assertEqual(result.returncode, status, result.stderr)
            return json.loads((path / "result.json").read_text())

    def test_partial_final_batch(self):
        data = self.exercise("--parallel", "2")
        self.assertTrue(data["complete"])
        self.assertEqual(len(data["batches"]), 12)
        self.assertEqual(sum(len(b["latencies_ns"]) for b in data["batches"]), 18)
        for engine in data["results"].values():
            for cell in engine.values():
                self.assertEqual(cell["count"], 3)
                self.assertGreaterEqual(cell["p95_ms"], cell["median_ms"])

    def test_failed_checks_are_excluded_and_reported(self):
        data = self.exercise(docker="bad", kiri="absent", status=1)
        self.assertFalse(data["complete"])
        for engine, workload in (("docker", "shell"), ("kiri", "true"), ("kiri", "shell")):
            cell = data["results"][engine][workload]
            self.assertEqual(cell["phase"], "probe")
            self.assertNotIn("median_ms", cell)
        self.assertEqual(data["results"]["bolt"]["shell"]["count"], 3)

    def test_timeout(self):
        data = self.exercise("--engines", "docker", "--workloads", "true", "--timeout", "1",
                             docker="hang", status=1)
        self.assertIn("timed out", str(data["results"]["docker"]["true"]["errors"]))


if __name__ == "__main__":
    unittest.main()
