import json
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

from idle.phases import measure, TimedEngine

from idle.quiet import idle


class IdleTests(unittest.TestCase):
    def test_only_idle_ticks_count(self):
        self.assertEqual(idle([1] * 8, [2, 1, 3, 96, 2, 1, 1, 2]), .95)

    def test_counter_reset_or_missing_sample(self):
        for after in ([1] * 8, [1] * 7, [0] + [2] * 7):
            with self.assertRaises(ValueError):
                idle([1] * 8, after)

    def test_phase_timer_keeps_all_four_requests(self):
        client = TimedEngine("/unused")
        responses = [{"Id": "a"*64}, None, {"StatusCode": 0}, None]
        with patch("api_control.Engine.call", side_effect=responses) as calls:
            row = client.measure(b"{}")
        self.assertEqual(len(row), 5)
        self.assertGreaterEqual(row[0], sum(row[1:]))
        self.assertEqual([c.args[0] for c in calls.call_args_list],
                         ["POST", "POST", "POST", "DELETE"])

    def test_phase_timer_propagates_failed_job(self):
        client = TimedEngine("/unused")
        responses = [{"Id": "b"*64}, None, {"StatusCode": 1}, None]
        with patch("api_control.Engine.call", side_effect=responses):
            with self.assertRaisesRegex(RuntimeError, "failed"):
                client.measure(b"{}")

    @patch("idle.phases.time.sleep")
    @patch("idle.phases.server")
    def test_long_pairs_reverse_order_and_preserve_samples(self, server, sleep):
        server.return_value.__enter__.return_value.measure.return_value = [10, 1, 2, 3, 4]
        with tempfile.TemporaryDirectory() as work, patch("builtins.print"):
            output = Path(work) / "long.json"
            measure(output, {"old": "a", "new": "b"}, pairs=2, runs=6400, rest=4)
            blocks = json.loads(output.read_text())["blocks"]
        self.assertEqual([b["build"] for b in blocks], ["old", "new", "new", "old"])
        self.assertEqual([b["pair"] for b in blocks], [0, 0, 1, 1])
        self.assertEqual(server.call_count, 4)
        self.assertEqual(sleep.call_count, 4)
        for block in blocks:
            self.assertEqual(len(block["warmups"]), 5)
            self.assertEqual(len(block["samples"]), 6400)
