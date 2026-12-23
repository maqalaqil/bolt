"""Offline checks for the release report gate using synthetic data."""

import hashlib
import json
from pathlib import Path
import runpy
import subprocess
import sys
import tempfile
import unittest


SCRIPT = Path(__file__).with_name("check-lab-results.py")
problems = runpy.run_path(str(SCRIPT))["problems"]


def passing_report():
    rows = [
        dict(run=n, lab_healthy=True, node_ready=True, ready_pods=3, total_pods=3,
             clean=True, controls_http_200=4, verification=True, first_ready=True,
             eventually_ready=True, client_responses=[
                 dict(status=200, kind="valid-product", curl=0, seconds=0.04)
                 for _ in range(2)
             ])
        for n in range(1, 15)
    ]
    return dict(guest_sha256="1" * 64, helper_sha256="2" * 64, initrd_sha256="3" * 64,
                runs=rows, clean_runs=14, first_successes=14, final_successes=14,
                provisioned=14, http_ok=14, strict=True)


class LabResults(unittest.TestCase):
    def test_incomplete_or_duplicate_runs(self):
        report = passing_report()
        report["runs"].pop()
        for key in ("clean_runs", "first_successes", "final_successes", "provisioned", "http_ok"):
            report[key] = 13
        self.assertTrue(list(problems(report)))
        for value in (1, 0, 15, None, True, 14.0):
            report = passing_report()
            report["runs"][-1]["run"] = value
            self.assertTrue(list(problems(report)), value)

    def test_report_cannot_override_failed_or_missing_checks(self):
        for key, value in (("clean", False), ("verification", 1), ("lab_healthy", False),
                           ("node_ready", False), ("controls_http_200", 3),
                           ("ready_pods", 2), ("first_ready", False),
                           ("eventually_ready", False), ("client_responses", [])):
            report = passing_report()
            row = report["runs"][0]
            row[key] = value
            self.assertTrue(list(problems(report)), key)
            del row[key]
            self.assertTrue(list(problems(report)), key)
        report = passing_report()
        report["runs"][0].update(ready_pods=0, total_pods=0)
        self.assertTrue(list(problems(report)))

    def test_recovery_and_summary_cannot_hide_failures(self):
        for index in (0, 1):
            for key, value in (("status", 502), ("curl", False), ("curl", 28),
                               ("kind", "other"), ("seconds", float("nan"))):
                report = passing_report()
                samples = report["runs"][0]["client_responses"]
                samples[index][key] = value
                self.assertTrue(list(problems(report)), (index, key))
        report = passing_report()
        report["runs"][0]["client_responses"].pop()
        self.assertTrue(list(problems(report)))

    def test_missing_digests_or_inconsistent_totals(self):
        for key, value in (("helper_sha256", "bad"), ("strict", 1),
                           ("cli_sha256", None), ("kernel_sha256", "bad"),
                           ("clean_runs", 13), ("first_successes", 14.0)):
            report = passing_report()
            report[key] = value
            self.assertTrue(list(problems(report)), key)

    def test_candidate_must_match_all_five_runtime_files(self):
        with tempfile.TemporaryDirectory() as directory:
            app = Path(directory) / "private-name.app"
            report = passing_report()
            files = {}
            for key, relative in (("guest_sha256", "Resources/guest.img"),
                                  ("helper_sha256", "MacOS/BoltGuest"),
                                  ("initrd_sha256", "Resources/initramfs"),
                                  ("kernel_sha256", "Resources/vmlinuz"),
                                  ("cli_sha256", "Resources/bin/bolt")):
                path = app / "Contents" / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(key.encode())
                report[key] = hashlib.sha256(path.read_bytes()).hexdigest().upper()
                files[key] = path
            self.assertFalse(list(problems(report, app)))
            for key, path in files.items():
                old = report.copy()
                del old[key]
                self.assertTrue(list(problems(old, app)), key)
                for contents in (b"changed", b"", None):
                    if contents is None:
                        path.unlink()
                    else:
                        path.write_bytes(contents)
                    errors = list(problems(report, app))
                    self.assertTrue(any(key in error for error in errors), errors)
                    self.assertNotIn("private-name", str(errors))
                path.write_bytes(key.encode())

            path = Path(directory) / "report.json"
            path.write_text(json.dumps(report), encoding="utf-8")
            cmd = [sys.executable, str(SCRIPT), str(path), "--app", str(app)]
            run = subprocess.run(cmd, text=True, capture_output=True, timeout=5)
            self.assertEqual(run.returncode, 0, run.stderr)
            self.assertIn("Matched 5 runtime digests", run.stdout)
            files["cli_sha256"].write_bytes(b"new CLI")
            run = subprocess.run(cmd, text=True, capture_output=True, timeout=5)
            self.assertEqual(run.returncode, 1)
            self.assertIn("candidate mismatch for cli_sha256", run.stderr)

    def test_command_exit_codes_and_privacy(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "report.json"
            report = passing_report()
            good = json.dumps(report)
            report["runs"][2]["client_responses"][0]["kind"] = "private response"
            for text, code in ((good, 0), (json.dumps(report), 1),
                               ('{"strict":false,' + good[1:], 2), ("{", 2)):
                path.write_text(text, encoding="utf-8")
                run = subprocess.run([sys.executable, str(SCRIPT), str(path)],
                                     text=True, capture_output=True, timeout=5)
                self.assertEqual(run.returncode, code, run.stderr)
                self.assertNotIn("private response", run.stdout + run.stderr)


if __name__ == "__main__":
    unittest.main()
