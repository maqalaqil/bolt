"""Synthetic offline checks. No app, VM, or real endurance log is used."""
from datetime import datetime, timedelta, timezone
import hashlib
import json
from pathlib import Path
import runpy
import tempfile
import unittest


checker = runpy.run_path(str(Path(__file__).with_name("check-endurance.py")))
check = checker["check"]
watch = checker["watch"]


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

    def test_progress_requires_fresh_uninterrupted_probes(self):
        partial = self.log[:4]
        last = datetime.fromisoformat(json.loads(partial[-1])["utc"])
        self.assertEqual(check(partial, progress=True, now=last + timedelta(seconds=120)), 3)
        for age in (-1, 121):
            with self.subTest(age=age), self.assertRaises(ValueError):
                check(partial, progress=True, now=last + timedelta(seconds=age))
        for invalid in ([], partial[:1], partial[:2] + partial[3:], partial + ["{"],
                        partial + [json.dumps(dict(event="failed", utc=last.isoformat()))]):
            with self.assertRaises(ValueError):
                check(invalid, progress=True, now=last)
        with self.assertRaisesRegex(ValueError, "incomplete"):
            check(partial, now=last)

    def test_final_pass_requires_strict_mode_and_a_past_timestamp(self):
        end = datetime.fromisoformat(json.loads(self.log[-1])["utc"])
        with self.assertRaisesRegex(ValueError, "without --progress"):
            check(self.log, progress=True, now=end)
        with self.assertRaisesRegex(ValueError, "future"):
            check(self.log, now=end - timedelta(seconds=1))

    def test_elapsed_cannot_substitute_for_a_full_week_of_observations(self):
        log = []
        for record in records():
            # A series of individually plausible rounding differences can
            # add up to a shorter observation than the reported elapsed time.
            stamp = datetime.fromisoformat(record["utc"])
            drift = timedelta(seconds=record.get("probes", 0) * 0.1)
            log.append(json.dumps(dict(record, utc=(stamp - drift).isoformat())))
        with self.assertRaisesRegex(ValueError, "requested duration"):
            check(log)

    def test_match_all_five_app_files(self):
        with tempfile.TemporaryDirectory() as directory:
            app = Path(directory) / "Bolt.app"
            start = json.loads(self.log[0])
            paths = []
            for relative in ("Resources/guest.img", "Resources/initramfs", "Resources/vmlinuz",
                             "Resources/bin/bolt", "MacOS/BoltGuest"):
                path = app / "Contents" / relative
                path.parent.mkdir(parents=True, exist_ok=True)
                path.write_bytes(relative.encode())
                start["sha256"][path.name] = hashlib.sha256(path.read_bytes()).hexdigest()
                paths.append(path)
            log = [json.dumps(start)] + self.log[1:]
            self.assertEqual(check(log, app=app), len(log) - 2)
            now = datetime.fromisoformat(json.loads(log[1])["utc"])
            self.assertEqual(check(log[:2], app=app, progress=True, now=now), 1)
            for path in paths:
                original = path.read_bytes()
                path.write_bytes(b"changed")
                with self.subTest(path=path), self.assertRaisesRegex(ValueError, "digest mismatch"):
                    check(log, app=app)
                path.write_bytes(original)
            paths[0].unlink()
            with self.assertRaisesRegex(ValueError, "missing or empty"):
                check(log, app=app)
            paths[0].touch()
            with self.assertRaisesRegex(ValueError, "missing or empty"):
                check(log, app=app)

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
            (2, dict(utc="2025-01-01T00:02:11.700000+00:00", gap=120)),
            (-1, dict(event="rehearsal")), (-1, dict(seconds=1)), (-1, dict(probes=10080)),
        ):
            with self.subTest(index=index, change=change), self.assertRaises(ValueError):
                log = self.log.copy()
                log[index] = json.dumps(dict(json.loads(log[index]), **change))
                check(log)

    def test_watch_needs_final_record_and_reports_failures(self):
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory) / "observations"
            def write(rows):
                path.write_text("".join(line + "\n" for line in rows))
            recent = datetime.now(timezone.utc) - timedelta(seconds=2)
            start = dict(json.loads(self.log[0]), utc=(recent - timedelta(seconds=4)).isoformat())
            probe = dict(json.loads(self.log[1]), utc=recent.isoformat())
            partial = list(map(json.dumps, (start, probe)))
            write(partial)
            messages = []
            def interrupt(delay):
                self.assertEqual(delay, 60)
                write(partial + [json.dumps(dict(event="failed"))])
            with self.assertRaisesRegex(ValueError, "reported failure"):
                watch(path, None, pause=interrupt, emit=messages.append)
            self.assertEqual(len(messages), 1)
            write(partial)
            with self.assertRaisesRegex(ValueError, "truncated or replaced"):
                watch(path, None, pause=lambda _: write(self.log), emit=messages.append)
            write(self.log[:2])
            with self.assertRaisesRegex(ValueError, "stale"):
                watch(path, None)
            write(self.log)
            self.assertEqual(watch(path, None), len(self.log) - 2)
            write(self.log[:-2] + self.log[-1:])
            with self.assertRaises(ValueError):
                watch(path, None)
            path.write_text(self.log[0] + "\n{")
            def finish(delay):
                self.assertEqual(delay, 1)
                write(self.log)
            self.assertEqual(watch(path, None, pause=finish), len(self.log) - 2)


if __name__ == "__main__":
    unittest.main()
