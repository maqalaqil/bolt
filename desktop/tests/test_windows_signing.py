"""Check release policy without accessing keys or running the installer."""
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

    def test_embedded_publisher_and_timestamp_required(self):
        # Isolate the production check from the executable and certificate store.
        script = BUILD.read_text(encoding="utf-8")
        check = script[script.index("function Assert-Signed("):script.index("function Write-Checksum(")]
        tool = "& $signTool verify /pa /all /tw $Path"
        signature = r"Microsoft.PowerShell.Security\Get-AuthenticodeSignature -LiteralPath $Path"
        self.assertEqual(check.count(tool), 1)
        self.assertEqual(check.count(signature), 1)
        check = check.replace(tool, "$LASTEXITCODE = $toolExit").replace(signature, "$fixture")
        cases = """
$ErrorActionPreference = 'Stop'
$SigningThumbprint = 'a' * 40
foreach ($case in 'Valid', 'Catalog', 'Missing', 'WrongPublisher', 'NoTimestamp', 'ToolFailed') {
    $toolExit = [int]($case -eq 'ToolFailed')
    $fixture = [pscustomobject]@{
        Status = 'Valid'
        SignatureType = 'Authenticode'
        SignerCertificate = @{Thumbprint=$SigningThumbprint}
        TimeStamperCertificate = $true
    }
    switch ($case) {
        'Catalog' { $fixture.SignatureType = 'Catalog' }
        'Missing' { $fixture.Status = 'NotSigned' }
        'WrongPublisher' { $fixture.SignerCertificate.Thumbprint = 'b' * 40 }
        'NoTimestamp' { $fixture.TimeStamperCertificate = $null }
    }
    $accepted = $true
    try { Assert-Signed 'fixture.exe' } catch { $accepted = $false }
    if ($accepted -ne ($case -eq 'Valid')) { throw "Wrong decision for $case" }
}
"""
        result = subprocess.run(
            ["pwsh", "-NoProfile", "-NonInteractive", "-Command", check + cases],
            stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
