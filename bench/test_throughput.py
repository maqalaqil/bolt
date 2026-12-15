"""Simulate API calls without running a daemon or launching containers."""
import io
import itertools
import json
import tempfile
import threading
import unittest
from collections import Counter
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import throughput as matrix
else:
    import throughput as matrix


class Matrix(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.dest = Path(temp.name) / "trial.json"
        self.layer = "sha256:" + "a" * 64
        self.versions = {"bolt": {"BoltVersion": "<bolt>"},
                         "kiri": {"KiriVersion": "test"},
                         "docker": {"Platform": {"Name": "Docker Engine"}}}
        self.creates = []
        self.deleted = []
        self.fail = False
        self.changed = False
        self.barrier = None

    def exercise(self, *args):
        counter = itertools.count()

        def fake(client, method, route, expected, body=None):
            name = client.path
            if route == "/version":
                return dict(self.versions[name], Version="test", ApiVersion="1.44")
            if route.endswith("/images/bolt-local:bench/json"):
                layer = self.layer if name == "bolt" else "sha256:" + "a" * 64
                return {"Id": "changed" if self.changed and self.creates else name,
                        "RootFS": {"Layers": [layer]}}
            if route.endswith("/create"):
                if self.barrier:
                    self.barrier.wait(timeout=3)
                self.creates.append((name, json.loads(body)))
                return {"Id": f"{next(counter):016x}"}
            if "/wait?" in route:
                return {"StatusCode": 17 if self.fail else 0}
            if method == "DELETE":
                self.deleted.append(route)

        with patch.object(matrix.Engine, "call", fake), redirect_stdout(io.StringIO()):
            matrix.main(["--bolt", "bolt", "--docker", "docker", "--kiri", "kiri",
                         "--runs", "3", "--levels", "1,2", "--repeats", "3", "--warmups", "1",
                         "--output", str(self.dest), *args])
        return json.loads(self.dest.read_text())

    def test_measures_each_engine_and_rotates_with_matching_jobs(self):
        data = self.exercise()
        self.assertTrue(data["complete"])
        self.assertEqual(len(data["results"]), 12)
        self.assertEqual(len(data["blocks"]), 36)
        self.assertEqual([b["engine"] for b in data["blocks"][:9]],
                         "bolt docker kiri docker kiri bolt kiri bolt docker".split())
        self.assertEqual(len(self.creates), 3 * 3 * 2 * ((3 + 1) + (3 + 2)))
        self.assertEqual(len(self.deleted), len(self.creates))
        self.assertTrue(all(job["HostConfig"] == {"NetworkMode": "none"} for _, job in self.creates))
        shell_tokens = Counter(job["Cmd"][-1] for _, job in self.creates if job["Cmd"][0] == "/bin/sh")
        self.assertEqual(len(shell_tokens), 27)
        self.assertEqual(set(shell_tokens.values()), {3})
        for row in data["results"]:
            blocks = [b for b in data["blocks"] if all(
                b[k] == row[k] for k in ("engine", "workload", "level"))]
            self.assertEqual(row["count"], 9)
            self.assertEqual(row["p99_ms"], max(max(b["raw_ms"]) for b in blocks))
            self.assertAlmostEqual(row["jobs_per_sec"], 9e9 / sum(b["elapsed_ns"] for b in blocks))
        html = self.dest.with_suffix(".html").read_text()
        self.assertIn("&lt;bolt&gt;", html)
        self.assertNotIn("<bolt>", html)

    def test_simultaneous_requests_and_explicit_omission(self):
        self.barrier = threading.Barrier(2)
        data = self.exercise("--levels", "2", "--runs", "2", "--warmups", "0",
                             "--repeats", "1", "--docker", "none", "--kiri", "none")
        self.assertEqual(data["selected"], ["bolt"])
        self.assertEqual(len(self.creates), 4)
        self.assertIn("single engine", self.dest.with_suffix(".html").read_text())

    def test_failure_releases_workers_and_suppresses_ranking(self):
        self.fail = True
        for warmups in ("0", "1"):
            with self.assertRaisesRegex(RuntimeError, "17"):
                self.exercise("--levels", "2", "--warmups", warmups)
            self.assertTrue(all(route.endswith("?force=1") for route in self.deleted))
            self.assertTrue(self.deleted)
            report = json.loads(self.dest.read_text())
            self.assertFalse(report["complete"])
            self.assertEqual(report["results"], [])
            self.assertEqual(report["active"]["engine"], "bolt")
            self.assertIn("Incomplete trial", self.dest.with_suffix(".html").read_text())

    def test_checks_identity_before_start(self):
        with self.assertRaisesRegex(RuntimeError, "expected bolt"):
            self.exercise("--bolt", "kiri")
        self.layer = "sha256:" + "b" * 64
        with self.assertRaisesRegex(RuntimeError, "different root"):
            self.exercise()
        self.layer = "corrupt"
        with self.assertRaisesRegex(RuntimeError, "invalid image"):
            self.exercise()
        self.assertFalse(self.creates)

    def test_rechecks_image_between_blocks(self):
        self.changed = True
        with self.assertRaisesRegex(RuntimeError, "changed during"):
            self.exercise()
        self.assertFalse(json.loads(self.dest.read_text())["complete"])

    def test_percentiles_and_weighted_rate(self):
        data = matrix.summary([{"elapsed_ns": 1_000_000_000, "raw_ms": list(range(1, 51))},
                               {"elapsed_ns": 3_000_000_000, "raw_ms": list(range(51, 101))}])
        self.assertEqual(data["median_ms"], 50.5)
        self.assertEqual(data["p95_ms"], 95)
        self.assertEqual(data["p99_ms"], 99)
        self.assertEqual(data["jobs_per_sec"], 25)

    def test_invalid_options(self):
        for args in (["--levels", "0"], ["--levels", "2,2"], ["--levels", "65"],
                     ["--runs", "3", "--levels", "4"], ["--repeats", "0"],
                     ["--warmups", "-1"], ["--bolt", "none", "--kiri", "none", "--docker", "none"]):
            with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit):
                matrix.options(args)
        self.assertEqual(matrix.options(["--runs", "3"]).levels, [1, 2])


if __name__ == "__main__":
    unittest.main()
