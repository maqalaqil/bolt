import unittest

from idle.quiet import idle


class IdleTests(unittest.TestCase):
    def test_only_idle_ticks_count(self):
        self.assertEqual(idle([1] * 8, [2, 1, 3, 96, 2, 1, 1, 2]), .95)

    def test_counter_reset_or_missing_sample(self):
        for after in ([1] * 8, [1] * 7, [0] + [2] * 7):
            with self.assertRaises(ValueError):
                idle([1] * 8, after)
