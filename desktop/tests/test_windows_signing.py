"""Release arguments must fail closed before accessing any key or installer."""
from pathlib import Path
import shutil
import subprocess
import unittest

BUILD = Path(__file__).resolve().parents[1] / "windows/build.ps1"


@unittest.skipUnless(shutil.which("pwsh"), "PowerShell 7 is required")
class SigningTests(unittest.TestCase):
    def rejected(self, message, *args):
        result = subprocess.run(
            ["pwsh", "-NoProfile", "-NonInteractive", "-File", BUILD, *args],
            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30,
        )
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(message, result.stderr + result.stdout)

    def test_no_signing_fallback(self):
        self.rejected("Release builds require", "-StableRelease")
        self.rejected("Use -StableRelease", "-SigningThumbprint", "a" * 40)

    def test_reject_invalid_timestamp_before_key_access(self):
        self.rejected("Release builds require", "-StableRelease", "-SigningThumbprint", "a" * 40,
                      "-TimestampUrl", "http://timestamp.invalid/")
