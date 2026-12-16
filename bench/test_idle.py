import unittest
from unittest.mock import patch

from idle.phases import TimedEngine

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
