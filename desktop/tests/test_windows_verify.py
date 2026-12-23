"""Run the Windows release verifier on disposable files with a simulated OS trust result."""
import hashlib
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
import zipfile

from wsl_payload import check_payload

VERIFY = Path(__file__).resolve().parents[1] / "windows/verify.ps1"
PUBLISHER = "abc1234567" * 4
BASE = "Bolt-windows-x86_64"
FILES = ("Bolt.exe", "bolt-engine.exe", "bolt-mcp.exe", "bolt-mesh.exe",
         "bolt-idmap", "engine/bolt", "engine/alpine.tar.gz", "engine/SHA256SUMS")
LIBRARIES = ("_internal/PySide6/Qt6Core.dll", "_internal/_ssl.pyd")


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


class HostedInstallerTests(unittest.TestCase):
    def test_assembly_repair_and_stale_files(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            portable = root / f"{BASE}.zip"
            with zipfile.ZipFile(portable, "w") as archive:
                for name in (*FILES, *LIBRARIES, "remote.md", "MCP-NOTICES.txt"):
                    archive.writestr(f"Bolt/{name}", name)
            checksum = portable.with_suffix(".zip.sha256")
            checksum.write_text(f"{digest(portable)}  {portable.name}\n", encoding="ascii")
            with zipfile.ZipFile(portable) as archive:
                archive.extractall(root)
            installed = root / "Bolt"
            (installed / "unins000.dat").write_bytes(b"Inno")
            check_payload(installed, portable)
            target = installed / LIBRARIES[0]
            target.write_bytes(b"stale")
            with self.assertRaisesRegex(RuntimeError, "changed the package"):
                check_payload(installed, portable)
            target.unlink()
            with self.assertRaisesRegex(RuntimeError, "Missing installed file"):
                check_payload(installed, portable)
            target.write_text(LIBRARIES[0], encoding="ascii")
            check_payload(installed, portable)
            (installed / "old.dll").write_bytes(b"leftover")
            with self.assertRaisesRegex(RuntimeError, "Unexpected installed file"):
                check_payload(installed, portable)
            checksum.write_text("wrong", encoding="ascii")
            with self.assertRaisesRegex(RuntimeError, "ZIP checksum"):
                check_payload(installed, portable)


@unittest.skipUnless(shutil.which("pwsh"), "PowerShell 7 is required")
class VerifyTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory(prefix="Bolt QA ")
        self.addCleanup(temporary.cleanup)
        # Windows may return a short (8.3) TEMP path. Use the canonical
        # spelling for both the install directory and the RunOnce fixture,
        # just as windows_runtime._resume_once resolves sys.executable.
        self.folder = Path(temporary.name).resolve(strict=True)
        self.install = self.folder / "Install [QA]"
        (self.install / "engine").mkdir(parents=True)
        self.setup = self.folder / f"{BASE}-Setup.exe"
        self.setup.write_bytes(b"Setup")
        self.zip = self.folder / f"{BASE}.zip"
        with zipfile.ZipFile(self.zip, "w", zipfile.ZIP_DEFLATED) as archive:
            for name in (*FILES, *LIBRARIES):
                payload = name.encode("ascii")
                (self.install / name).parent.mkdir(parents=True, exist_ok=True)
                (self.install / name).write_bytes(payload)
                archive.writestr(f"Bolt/{name}", payload)
        (self.install / "unins000.exe").write_bytes(b"Uninstall")
        self.hashes = (digest(self.setup), digest(self.zip))
        # Replace only the OS boundary in a private copy. The actual script
        # exposes no parameter or environment variable to skip trust checks.
        source = VERIFY.read_text(encoding="utf-8")
        call = r"Microsoft.PowerShell.Security\Get-AuthenticodeSignature -LiteralPath $Path"
        self.assertEqual(source.count(call), 1)
        source = source.replace("$command = Read-Resume", "$command = $env:BOLT_TEST_RESUME")
        self.fixture = self.folder / "fixture.ps1"
        self.fixture.write_text(source.replace("$IsWindows", "$true").replace(call, """
            [pscustomobject]@{
                Status = if ($Path -like '*bolt-mcp.exe' -and $env:BOLT_TEST_FAIL) { 'HashMismatch' } else { 'Valid' }
                SignatureType = if ($Path -like '*bolt-mesh.exe' -and $env:BOLT_TEST_FAIL) { 'Catalog' } else { 'Authenticode' }
                SignerCertificate = @{Thumbprint='abc1234567' * 4}
                TimeStamperCertificate = -not ($Path -like '*unins000.exe' -and $env:BOLT_TEST_FAIL)
            }
        """), encoding="utf-8")

    def invoke(self, *, real=False, setup_only=False, publisher=PUBLISHER, bad_signatures=False,
               resume=None, command_line=None):
        command = ["pwsh", "-NoProfile", "-NonInteractive", "-File", VERIFY if real else self.fixture,
                   "-ReleaseDirectory", self.folder, "-SigningThumbprint", publisher,
                   "-InstallerSha256", self.hashes[0]]
        if setup_only:
            command += ["-InstallerOnly"]
        else:
            command += ["-ZipSha256", self.hashes[1], "-InstallDirectory", self.install]
        if resume:
            command += ["-ResumeState", resume]
        env = dict(os.environ, BOLT_TEST_FAIL="1" if bad_signatures else "")
        env.pop("BOLT_TEST_RESUME", None)
        if command_line is not None:
            env["BOLT_TEST_RESUME"] = command_line
        return subprocess.run(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              text=True, timeout=30, env=env)

    def test_registration_matches_current_install_and_clears_after_sign_in(self):
        line = f'"{(self.install / "Bolt.exe").resolve(strict=True)}"'
        for state, expected in (("Cleared", None), ("Scheduled", line)):
            result = self.invoke(resume=state, command_line=expected)
            self.assertEqual(result.returncode, 0, result.stdout)
            self.assertIn(f"PASS Bolt RunOnce entry {state}", result.stdout)
        for state, wrong in (("Cleared", line), ("Scheduled", None), ("Scheduled", line + " --extra"),
                             ("Scheduled", line.replace("Bolt.exe", "old.exe"))):
            result = self.invoke(resume=state, command_line=wrong)
            self.assertNotEqual(result.returncode, 0, result.stdout)
            self.assertIn("one-time", result.stdout)

    def test_extra_installed_module_blocks_promotion(self):
        (self.install / "unins000.dat").write_bytes(b"uninstaller data")
        (self.install / "_internal/PySide6/leftover.dll").write_bytes(b"older release")
        result = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unexpected installed file", result.stdout)
        self.assertIn("leftover.dll", result.stdout)

    def test_real_verifier_refuses_unsigned_setup_or_non_windows_host(self):
        result = self.invoke(real=True, setup_only=True)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Windows verification failed" if sys.platform == "win32" else "on Windows.", result.stdout)

    def test_success_checks_archive_and_installed_files_without_writing(self):
        def snapshot():
            return {f: digest(f) for f in self.folder.rglob("*") if f.is_file()}
        before = snapshot()
        result = self.invoke(publisher=PUBLISHER.upper())
        self.assertEqual(result.returncode, 0, result.stdout)
        for name in (*FILES, "unins000.exe"):
            self.assertIn(f"PASS {name}", result.stdout)
        self.assertIn(f"PASS {len(FILES + LIBRARIES)} installed files", result.stdout)
        self.assertIn("MANUAL", result.stdout)
        self.assertEqual(before, snapshot())

    def test_setup_only_requires_matching_publisher(self):
        self.zip.unlink()
        result = self.invoke(setup_only=True)
        self.assertEqual(result.returncode, 0, result.stdout)
        self.assertIn("PENDING", result.stdout)
        result = self.invoke(setup_only=True, publisher="0" * 40)
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unexpected signing certificate", result.stdout)

    def test_report_all_signature_and_payload_failures(self):
        (self.install / "engine/bolt").write_bytes(b"x" * len("engine/bolt"))
        (self.install / "bolt-idmap").unlink()
        result = self.invoke(bad_signatures=True)
        self.assertNotEqual(result.returncode, 0)
        for name in ("bolt-mcp.exe", "bolt-mesh.exe", "unins000.exe", "engine/bolt", "bolt-idmap"):
            self.assertIn(name, result.stdout)
        self.assertIn("missing timestamp", result.stdout)

    def test_missing_or_damaged_desktop_dependencies(self):
        dll, extension = (self.install / name for name in LIBRARIES)
        dll.unlink()
        extension.write_bytes(b"x" * extension.stat().st_size)
        result = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        for name in LIBRARIES:
            self.assertIn(name, result.stdout)

    def test_unsafe_zip_path(self):
        with zipfile.ZipFile(self.zip, "a") as archive:
            archive.writestr("Bolt/../outside", b"unexpected")
        self.hashes = (self.hashes[0], digest(self.zip))
        result = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("unsafe ZIP path", result.stdout)

    def test_untrusted_checksums(self):
        self.zip.write_bytes(b"invalid ZIP")
        self.setup.write_bytes(b"changed installer")
        result = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Setup - SHA256", result.stdout)
        self.assertIn("ZIP - SHA256", result.stdout)

    def test_duplicate_entry_even_with_different_case(self):
        with zipfile.ZipFile(self.zip, "a") as archive:
            archive.writestr("Bolt/BOLT.EXE", b"duplicate")
        self.hashes = (self.hashes[0], digest(self.zip))
        result = self.invoke()
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("ambiguous ZIP entry", result.stdout)
