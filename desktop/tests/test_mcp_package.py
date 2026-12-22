"""Windows templates and executable cleanup in the desktop MCP packaging step."""
import importlib.util
import json
import struct
import tempfile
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


def pe_header(offset=0, size=0):
    # Minimal Windows x64 headers. No executable code or certificate.
    buf = bytearray(384)
    buf[:2] = b"MZ"
    struct.pack_into("<I", buf, 60, 128)
    struct.pack_into("<4sH14xH", buf, 128, b"PE\0\0", 0x8664, 240)
    struct.pack_into("<H", buf, 152, 0x20B)
    struct.pack_into("<I", buf, 260, 16)
    struct.pack_into("<II", buf, 296, offset, size)
    return bytes(buf)


class WindowsTemplateTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory(prefix="Bolt MCP ")
        self.addCleanup(folder.cleanup)
        self.work = Path(folder.name)
        self.source = self.work / "node.exe"
        self.source.write_bytes(pe_header(99928064, 15688))

    def test_reject_invalid_or_leftover_certificate_directory(self):
        for data in (b"", pe_header()[:280], pe_header(123), pe_header(size=42), self.source.read_bytes()):
            self.source.write_bytes(data)
            with self.assertRaises(ValueError):
                package.check_unsigned_windows(self.source)

    @patch.object(package.shutil, "which", return_value=None)
    def test_windows_sdk_discovery(self, which):
        sdk = self.work / "Windows Kits/10/bin"
        for version in ("10.0.9999.0", "10.0.26000.0"):
            tool = sdk / version / "x64/signtool.exe"
            tool.parent.mkdir(parents=True)
            tool.touch()
        with patch.dict(package.os.environ, {"ProgramFiles(x86)": str(self.work)}):
            self.assertEqual(package.windows_sign_tool(), tool)
        with patch.dict(package.os.environ, {"ProgramFiles(x86)": ""}):
            with self.assertRaisesRegex(RuntimeError, "Windows SDK"):
                package.windows_sign_tool()

    @patch.object(package.sys, "platform", "win32")
    @patch.object(package, "windows_sign_tool", return_value="signtool.exe")
    @patch.object(package.subprocess, "run")
    def test_sign_tool_works_only_on_private_template(self, run, tool):
        source = self.source.read_bytes()

        def remove(args, check):
            self.assertTrue(check)
            self.assertEqual(args[:-1], ["signtool.exe", "remove", "/s"])
            self.assertNotEqual(self.source, args[-1])
            self.assertEqual(args[-1].read_bytes(), source)
            args[-1].write_bytes(pe_header())

        run.side_effect = remove
        result = package.windows_template(self.source)
        self.assertEqual(result.read_bytes(), pe_header())
        self.assertEqual(self.source.read_bytes(), source)

    @patch.object(package.sys, "platform", "linux")
    @patch.object(package.shutil, "which", return_value="osslsigncode")
    @patch.object(package.subprocess, "run")
    def test_cross_build_refuses_an_incomplete_cleanup(self, run, which):
        def ineffective(args, check):
            self.assertEqual(args[:-1], ["osslsigncode", "remove-signature", "-in", self.source, "-out"])
            args[-1].write_bytes(self.source.read_bytes())

        run.side_effect = ineffective
        with self.assertRaisesRegex(ValueError, "nonempty PE"):
            package.windows_template(self.source)

    @patch.object(package.sys, "platform", "win32")
    @patch.object(package.platform, "machine", return_value="AMD64")
    @patch.object(package.shutil, "which", return_value="npm")
    @patch.object(package, "runtime")
    @patch.object(package.subprocess, "run")
    def test_sea_uses_staged_template_and_rechecks_output(self, run, runtime, which, machine):
        dest = self.work / "bolt-mcp.exe"
        dest.write_bytes(b"existing build")
        runtime.return_value = self.source, b"license"
        with patch.object(package, "windows_sign_tool", return_value="signtool.exe"):
            def build(args, **kwargs):
                if args[1] == "remove":
                    args[-1].write_bytes(pe_header())
                elif args[1] == "--build-sea":
                    config = json.loads(args[2].read_text())
                    self.assertEqual(args[0], self.source)
                    self.assertNotEqual(Path(config["executable"]), self.source)
                    self.assertEqual(Path(config["executable"]).read_bytes(), pe_header())
                    Path(config["output"]).write_bytes(self.source.read_bytes())

            run.side_effect = build
            with self.assertRaisesRegex(ValueError, "nonempty PE"):
                package.package(dest, "win-x64")
        self.assertEqual(dest.read_bytes(), b"existing build")
