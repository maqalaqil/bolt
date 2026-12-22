"""Synthetic offline checks. No app, VM, or real endurance log is used."""
from datetime import datetime, timedelta, timezone
import json
from pathlib import Path
import runpy
import unittest


check = runpy.run_path(str(Path(__file__).with_name("check-endurance.py")))["check"]


def records():
    start = datetime(2025, 1, 1, tzinfo=timezone.utc)
    week = 604800
    artifacts = ("guest.img", "initramfs", "vmlinuz", "bolt", "BoltGuest")
    yield dict(event="starting", utc=start.isoformat(), seconds=week, interval=60,
               sha256={name: "a" * 64 for name in artifacts})
    # Include command overhead, so the number of probes is not week / 60.
    time = 3.2
    n = 0
    while True:
        n += 1
        utc = start + timedelta(seconds=8 + time)
        yield dict(event="probe", utc=utc.isoformat(), elapsed=int(time),
                   gap=3.2 if n == 1 else 60.25, probes=n, count=int(time / 2) + 1)
        if time >= week:
            break
        time += 60.25
    yield dict(event="passed", utc=(utc + timedelta(seconds=1)).isoformat(),
               probes=n, seconds=week)


class EnduranceReport(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.log = list(map(json.dumps, records()))

    def test_complete_week(self):
        self.assertEqual(check(self.log), len(self.log) - 2)

    def test_interrupted_or_restarted(self):
        for log in ([], self.log[1:], self.log[:-1], self.log[:2] + self.log[-1:],
                    self.log[:3] + self.log, self.log + self.log[:1],
                    self.log[:2] + self.log[3:], self.log[:2] + ["{"]):
            with self.assertRaises(ValueError):
                check(log)

    def test_bad_fields(self):
        for index, change in (
            (0, dict(seconds=30)), (0, dict(interval=61)), (0, dict(sha256={})),
            (1, dict(event="failed")), (1, dict(count=True)), (1, dict(probes=True)),
            (2, dict(count=1)), (2, dict(elapsed=604800)), (2, dict(gap=121)),
            (2, dict(utc="2025-01-01T00:00:12+00:00")),
            (2, dict(utc="2025-01-01T00:05:00+00:00")), (2, dict(probes=1)),
            (-1, dict(event="rehearsal")), (-1, dict(seconds=1)), (-1, dict(probes=10080)),
        ):
            with self.subTest(index=index, change=change), self.assertRaises(ValueError):
                log = self.log.copy()
                log[index] = json.dumps(dict(json.loads(log[index]), **change))
                check(log)


if __name__ == "__main__":
    unittest.main()
