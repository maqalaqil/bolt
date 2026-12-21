"""Windows executable cleanup in the desktop MCP packaging step."""
import importlib.util
from pathlib import Path
import unittest
from unittest.mock import Mock, patch

spec = importlib.util.spec_from_file_location(
    "mcp_package", Path(__file__).resolve().parents[2] / "mcp/package.py")
package = importlib.util.module_from_spec(spec)
spec.loader.exec_module(package)


def locked(code):
    error = PermissionError()
    error.winerror = code
    return error


class RuntimeCleanupTests(unittest.TestCase):
    @patch.object(package.time, "sleep")
    def test_transient_lock(self, sleep):
        node = Mock()
        node.unlink.side_effect = [locked(32), locked(33), None]
        package.remove_runtime(node)
        self.assertEqual(sleep.call_count, 2)
        self.assertEqual(node.unlink.call_count, 3)

    @patch.object(package.time, "sleep")
    def test_access_denied_and_persistent_locks_fail(self, sleep):
        for code, retries in [(5, 0), (32, 20)]:
            node = Mock()
            node.unlink.side_effect = locked(code)
            sleep.reset_mock()
            with self.assertRaises(PermissionError):
                package.remove_runtime(node)
            self.assertEqual(sleep.call_count, retries)
