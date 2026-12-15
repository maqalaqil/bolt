"""Strict, read-only checks of recorded performance against one other engine."""
import copy
import io
import tempfile
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from unittest.mock import patch

if __package__:
    from . import check_lead as check
    from .test_native_report import fixture
else:
    import check_lead as check
    from test_native_report import fixture


class TestLead(unittest.TestCase):
    def setUp(self):
        def latency():
            return [dict(engine=e, median_ms=n, p95_ms=n, p99_ms=n)
                    for e, n in (("kiri", 2), ("bolt", 1), ("docker", 3))]

        levels = [1, 2, 4, 8]
        self.matrix = dict(host=dict(kernel="test"), engines=["kiri", "bolt", "docker"],
                           runs=100, repeats=3, levels=levels)
        self.serial = {m: {w: latency() for w in check.TITLES} for m in ("API", "CLI")}
        self.rates = {w: [dict(row, level=n, jobs_per_sec=10 / row["median_ms"])
                          for n in levels for row in latency()] for w in check.TITLES}

    def run_check(self, peer):
        output = io.StringIO()
        with patch.object(check, "load", return_value=(self.matrix, self.serial, self.rates, "", "")), \
                redirect_stdout(output):
            result = check.main(["trial", "--peer", peer])
        return result, output.getvalue()

    def test_each_client_count_and_tail_must_win_outright(self):
        status, output = self.run_check("kiri")
        self.assertEqual(status, 0)
        self.assertIn("44/44", output)
        self.rates["true"][0]["p99_ms"] = .999999
        self.rates["shell"][-3]["jobs_per_sec"] = 10
        self.serial["CLI"]["shell"][0]["median_ms"] = .5
        status, output = self.run_check("kiri")
        self.assertEqual(status, 1)
        self.assertIn("41/44", output)
        self.assertIn("Behind  No-op API clients=1 p99_ms", output)
        self.assertIn("Tie  Shell check API clients=8 jobs_per_sec", output)
        self.assertIn("Behind  Shell check CLI serial median_ms", output)
        self.assertEqual(self.run_check("docker")[0], 0)

    def test_missing_peer_and_short_trials_do_not_pass(self):
        with tempfile.TemporaryDirectory() as directory:
            for engines in (["bolt"], ["bolt", "kiri"]):
                fixture(Path(directory), engines)
                with redirect_stderr(io.StringIO()), self.assertRaises(SystemExit) as error:
                    check.main([directory])
                self.assertEqual(error.exception.code, 2)

    def test_repeatability_keeps_entire_trials_and_reports_each_loss(self):
        with tempfile.TemporaryDirectory() as d:
            fixture(Path(d), ["bolt", "kiri"])
            trial = check.load(Path(d))
        trials = [copy.deepcopy(trial) for _ in range(3)]
        for i, trial in enumerate(trials):
            trial[0]["nonce"] = str(i)
        # Produce a distinct API mean-of-middle-two median when leaving each
        # guest out. The underlying samples must be pooled again each time.
        for i, trial in enumerate(trials):
            trial[1]["API"]["true"][0]["raw_ms"] = [1 + i, 1 + i]
        cases = list(check.repeatability(trials, "kiri"))
        self.assertEqual([title for title, _ in cases],
                         ["Combined", "Trial 1", "Trial 2", "Trial 3",
                          "Omit trial 1", "Omit trial 2", "Omit trial 3"])
        self.assertEqual([rows[0][1] for _, rows in cases[-3:]], [2.5, 2, 1.5])
        out = io.StringIO()
        with redirect_stdout(out):
            self.assertEqual(check.show_repeatability(cases), 1)
        self.assertIn("Omit trial 2", out.getvalue())
        self.assertIn("Tie  No-op API serial median_ms", out.getvalue())
        with self.assertRaisesRegex(ValueError, "at least three"):
            list(check.repeatability(trials[:2], "kiri"))
        with self.assertRaisesRegex(ValueError, "nonce"):
            list(check.repeatability([trials[0]] * 3, "kiri"))

    def test_repeatability_never_hides_an_individual_miss_behind_a_pooled_win(self):
        rows = list(check.comparisons(self.serial, self.rates, "kiri"))
        out = io.StringIO()
        with redirect_stdout(out):
            self.assertEqual(check.show_repeatability([("Combined", rows)]), 0)
            one_miss = [("No-op API serial p99_ms", 4, 3, False)] + rows[1:]
            self.assertEqual(check.show_repeatability(
                [("Combined", rows), ("Trial 1", one_miss)]), 1)
        self.assertIn("API 38/38", out.getvalue())
        self.assertIn("CLI 6/6", out.getvalue())
        self.assertIn("43/44", out.getvalue())

    def test_archived_dev6_confirmation_matches_published_counts(self):
        # Recalculate from a fixed dataset. Live benchmarks may have other winners.
        base = Path(__file__).resolve().parents[1] / "results/0.3-dev.6-confirmation"
        trials = [check.load(base / f"trial-{i}") for i in range(1, 6)]
        for matrix, serial, rates, digest, _ in trials:
            self.assertEqual(matrix["engines"]["bolt"]["version"], "0.3.0-dev.6")
            self.assertEqual(digest, "a61d9e31de45c30e276c562bae9410b332fed2feaf2565e7403a1c1d991cfd71")
            self.assertEqual(matrix["host"]["kernel"], "6.12.76-linuxkit")
            self.assertEqual(matrix["host"]["fb_tunnels_only_for_init_net"], 1)
            single = sum(len(row["raw_ms"]) for work in serial.values()
                         for rows in work.values() for row in rows)
            matrix_jobs = sum(row["count"] for rows in rates.values() for row in rows)
            self.assertEqual((single, matrix_jobs), (1200, 7200))
        for peer in ("kiri", "docker"):
            cases = list(check.repeatability(trials, peer))
            self.assertEqual(len(cases), 11)
            for title, rows in cases:
                with self.subTest(peer=peer, case=title):
                    self.assertEqual(len(rows), 44)
                    self.assertEqual(sum(" API " in label for label, *_ in rows), 38)
                    self.assertEqual([label for label, _, _, win in rows if not win], [])
