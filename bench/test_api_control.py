"""API benchmark tests with a simulated client, no running daemons."""
import io
import json
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import api_control as api
else:
    import api_control as api


class APITest(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.dest = Path(temp.name) / "api.json"
        self.calls = []
        self.exit_code = 0
        self.different = False
        self.cid = "7eab12" * 4
        self.versions = {
            "bolt": {"BoltVersion": "0.1.0"},
            "docker": {"Platform": {"Name": "Docker Engine - Community"}},
            "kiri": {"KiriVersion": "0.3.3"},
        }

    def report(self):
        return json.loads(self.dest.read_text())

    def exercise(self, *args):
        def fake(client, method, route, expected, body=None):
            name = client.path
            if route == "/version":
                return dict(self.versions[name], Version="test", ApiVersion="1.44")
            if route.endswith("/images/bolt-local:bench/json"):
                layer = "other" if name == "bolt" and self.different else "same"
                return {"Id": name, "RootFS": {"Layers": [layer]}}
            self.calls.append((name, method, route, expected, body))
            if route.endswith("/create"):
                return {"Id": self.cid}
            if "/wait?" in route:
                return {"StatusCode": self.exit_code}

        with patch.object(api.Engine, "call", fake), redirect_stdout(io.StringIO()):
            api.main(["--runs", "3", "--warmups", "2", "--output", str(self.dest),
                      "--bolt", "bolt", "--docker", "docker", "--kiri", "kiri", *args])

    def test_rotates_and_checks_shell(self):
        self.exercise("--workload", "shell")
        report = self.report()
        self.assertTrue(report["complete"])
        iters = report["iterations"]
        self.assertEqual([i["engine"] for i in iters],
                         "bolt docker kiri docker kiri bolt kiri bolt docker".split())
        self.assertEqual(len(self.calls), 5 * 3 * 4)
        self.assertEqual([entry[3] for entry in self.calls], [201, 204, 200, 204] * 15)
        for (_, _, _, _, body), row in zip(self.calls[6 * 4::4], iters):
            self.assertEqual(json.loads(body)["Cmd"], api.WORKLOADS["shell"] + [row["token"]])
        self.assertEqual(len({i["token"] for i in iters}), 3)
        for name, stats in report["engines"].items():
            samples = [i["elapsed_ms"] for i in iters if i["engine"] == name]
            self.assertEqual(stats["raw_ms"], samples)
            self.assertEqual(stats["median_ms"], sorted(samples)[1])
            self.assertEqual(stats["p95_ms"], max(samples))

    def test_omission_and_platform_identification(self):
        self.versions["bolt"] = {"Platform": {"Name": "Bolt"}}
        self.exercise("--docker", "none")
        self.assertEqual(self.report()["engines"]["docker"]["status"], "omitted")
        self.assertEqual(json.loads(self.calls[0][-1])["Cmd"], ["/bin/true"])

    def test_failure_forces_cleanup_and_suppresses_summary(self):
        self.exit_code = 77
        with self.assertRaisesRegex(RuntimeError, "77"):
            self.exercise()
        self.assertFalse(self.report()["complete"])
        self.assertTrue(self.calls[-1][2].endswith("?force=1"))
        self.assertNotIn("median_ms", self.report()["engines"]["bolt"])

    def test_mismatched_layers(self):
        self.different = True
        with self.assertRaisesRegex(RuntimeError, "different root"):
            self.exercise()
        self.assertFalse(self.calls)

    def test_mislabeled_socket(self):
        with self.assertRaisesRegex(RuntimeError, "expected bolt"):
            self.exercise("--bolt", "kiri")
        self.assertFalse(self.calls)


if __name__ == "__main__":
    unittest.main()
