"""Kernel policy comes from the benchmark guest, never a benchmark flag."""
import tempfile
import unittest
from pathlib import Path

if __package__:
    from .host_info import TUNNEL_KEY, host_info, tunnel_policy
else:
    from host_info import TUNNEL_KEY, host_info, tunnel_policy


class HostInfo(unittest.TestCase):
    def test_tunnel_policy_read_only(self):
        with tempfile.TemporaryDirectory() as d:
            root = Path(d)
            setting = root / "net" / "core" / TUNNEL_KEY
            self.assertIsNone(host_info(root)[TUNNEL_KEY])
            setting.parent.mkdir(parents=True)
            for value, label in enumerate(("every network", "initial network", "disabled")):
                with self.subTest(value=value):
                    setting.write_text(f"{value}\n")
                    host = host_info(root)
                    self.assertEqual(host[TUNNEL_KEY], value)
                    self.assertIn(label, tunnel_policy(host))
                    self.assertEqual(setting.read_text(), f"{value}\n")
            for malformed in (b"", b"3", b"-1", b"\xff", b"anything"):
                setting.write_bytes(malformed)
                self.assertIsNone(host_info(root)[TUNNEL_KEY])
                self.assertIn("unavailable", tunnel_policy(host_info(root)))

    def test_policy_validation_and_legacy_reports(self):
        self.assertEqual(tunnel_policy({}), "")
        for value in (True, False, -1, 17, "0", 0.0):
            with self.subTest(value=value), self.assertRaises(ValueError):
                tunnel_policy({TUNNEL_KEY: value})
