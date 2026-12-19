"""The offline checker scores original observations, including ties and slow jobs."""
import copy
import io
import json
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
import tempfile
import unittest

if __package__:
    from . import check_sustained as check
else:
    import check_sustained as check


class SustainedTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name)
        self.setup = dict(levels=[1, 2, 4, 8], runs=1200, warmups_per_worker=5, repeats=1,
                          engines=["bolt", "kiri"], rest_ms=500, layer="layer",
                          kernel_sha256="a"*64, bolt_sha256="b"*64, throughput_sha256="c"*64)
        self.data = {k: self.setup[k] for k in ("levels", "runs", "warmups_per_worker", "repeats")}
        self.data.update(complete=True, selected=self.setup["engines"], workloads=check.WORKLOADS,
                         network="none", api="v1", host={}, image="demo", method="closed loop",
                         engines={e: dict(version="v1", api_version="v1", diff_ids=["layer"])
                                  for e in self.setup["engines"]},
                         blocks=[dict(engine=e, workload=w, level=n, repeat=0,
                                      raw_ms=[i]*1200, elapsed_ns=i*1200000000)
                                 for e, i in (("bolt", 1), ("kiri", 2)) for w, n in check.CELLS])

    def write(self, name, data=None, nonce=None, utc=None):
        path = self.root / name
        path.mkdir()
        payload = dict(data or self.data, nonce=nonce or name, utc=name if utc is None else utc)
        (path / "setup.json").write_text(json.dumps(self.setup))
        (path / "throughput.json").write_text(json.dumps(payload))
        return path

    def test_recompute_from_raw_and_keep_all_guests(self):
        first = self.write("first")
        self.data["blocks"][0]["raw_ms"][0] = 0.9
        second = self.write("second")
        self.data["blocks"][0]["raw_ms"][-1] = 50
        third = self.write("third")
        parts = list(check.samples([first, second, third], "kiri"))
        self.assertEqual([len(sample) for _, sample in parts], [3, 1, 1, 1, 2, 2, 2])
        rows = list(check.comparisons(parts[0][1], "kiri"))
        self.assertEqual(len(rows), 40)
        self.assertEqual([r for r in rows if not r[-1]], [("true", 1, "max_ms", 50, 2, False)])
        with redirect_stdout(io.StringIO()):
            self.assertEqual(check.main([str(first), "--peer", "kiri", "--strict"]), 0)
            self.assertEqual(check.main([str(third), "--peer", "kiri", "--strict"]), 1)

    def test_simultaneous_guests_need_distinct_ids_and_observations(self):
        stamp = "2026-12-19T04:03:58Z"
        first = self.write("first", utc=stamp)
        copied = self.write("copied", utc="2026-12-19T04:03:59Z")
        with self.assertRaisesRegex(ValueError, "repeated guest observations"):
            list(check.samples([first, copied], "kiri"))
        self.data["blocks"][0]["raw_ms"][0] = 0.9
        second = self.write("second", utc=stamp)
        self.assertEqual(len(next(check.samples([first, second], "kiri"))[1]), 2)
        with self.assertRaisesRegex(ValueError, "missing guest timestamp"):
            list(check.samples([self.write("empty", utc="")], "kiri"))
        with self.assertRaisesRegex(ValueError, "repeated guest ID"):
            list(check.samples([first, self.write("reused", nonce="first", utc=stamp)], "kiri"))

    def test_ties_do_not_count_as_wins(self):
        self.data["blocks"][0]["raw_ms"] = [2]*1200
        parts = list(check.samples([self.write("tie")], "kiri"))
        rows = list(check.comparisons(parts[0][1], "kiri"))
        self.assertEqual(sum(not r[-1] for r in rows), 4)

    def test_invalid_trials_are_errors(self):
        a = self.write("a")
        b = self.write("b", nonce="a")
        with self.assertRaisesRegex(ValueError, "repeated"):
            list(check.samples([a, b], "kiri"))
        self.setup["bolt_sha256"] = "e"*64
        c = self.write("c")
        with self.assertRaisesRegex(ValueError, "different builds"):
            list(check.samples([a, c], "kiri"))
        for name in ("partial", "nan", "duplicate", "missing", "layer"):
            payload = copy.deepcopy(self.data)
            if name == "partial":
                payload["complete"] = False
            elif name == "nan":
                payload["blocks"][0]["raw_ms"][42] = float("nan")
            elif name == "duplicate":
                payload["blocks"].append(payload["blocks"][0])
            elif name == "missing":
                payload["blocks"].pop()
            else:
                payload["engines"]["kiri"]["diff_ids"] = ["different"]
            path = self.write(name, payload)
            with self.subTest(name=name), redirect_stderr(io.StringIO()), redirect_stdout(io.StringIO()):
                with self.assertRaises(SystemExit) as error:
                    check.main([str(path), "--peer", "kiri"])
                self.assertEqual(error.exception.code, 2)


if __name__ == "__main__":
    unittest.main()
