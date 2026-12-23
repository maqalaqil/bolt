"""Offline regression tests for the Desktop dependency audit."""

from io import BytesIO
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

import check_desktop_pins as audit


DIGEST = "e" * 64


class DesktopPins(unittest.TestCase):
    def parse(self, requirement):
        with TemporaryDirectory() as tmp:
            path = Path(tmp) / "requirements-build.txt"
            path.write_text("-r requirements.txt\n" + requirement)
            return list(audit.pins(path))

    def test_platform_markers_are_audited_on_all_hosts(self):
        pin = 'Tool==2.1 ; sys_platform == "win32" ' + "\\\n"
        hashes = f" --hash=sha256:{DIGEST} --hash=sha256:{'0' * 64}"
        self.assertEqual(self.parse(pin + hashes), [("Tool", "2.1", {DIGEST, "0" * 64})])

    def test_never_silently_skip_a_requirement(self):
        for line in ["", "-r elsewhere.txt", "name==1", "name>=1 --hash=sha256:" + DIGEST,
                     "name==1.2 --hash=sha256:bad"]:
            with self.subTest(line=line), self.assertRaises(ValueError):
                self.parse(line)

    def setUp(self):
        self.wheel = {"packagetype": "bdist_wheel", "yanked": False, "digests": {"sha256": DIGEST}}
        self.release = {"info": {"name": "test_project", "version": "1.0", "yanked": False},
                        "urls": [self.wheel], "vulnerabilities": []}

    def check(self):
        audit.check("Test-Project", "1.0", {DIGEST}, self.release)

    def test_expected_release_and_every_allowed_wheel(self):
        self.check()
        for entry, key, value in [
            (self.release["info"], "name", "other"),
            (self.release["info"], "version", "2.0"),
            (self.release["info"], "yanked", True),
            (self.wheel, "yanked", True),
            (self.wheel, "packagetype", "sdist"),
        ]:
            with self.subTest(key=key, value=value), patch.dict(entry, {key: value}):
                with self.assertRaises(ValueError):
                    self.check()
        with self.assertRaises(ValueError):
            audit.check("test-project", "1.0", {DIGEST, "0" * 64}, self.release)

    def test_active_and_incomplete_advisories(self):
        notice = {"id": "PYSEC-TEST", "withdrawn": "2025-01-01T00:00:00Z"}
        self.release["vulnerabilities"] = [notice]
        self.check()
        notice["withdrawn"] = None
        with self.assertRaisesRegex(ValueError, "PYSEC-TEST"):
            self.check()
        for notices in [None, {}, [{}], [{"withdrawn": "unknown"}]]:
            self.release["vulnerabilities"] = notices
            with self.subTest(notices=notices), self.assertRaises((KeyError, ValueError)):
                self.check()
        del self.release["vulnerabilities"]
        with self.assertRaises(KeyError):
            self.check()

    @patch.object(audit.time, "sleep")
    @patch.object(audit, "urlopen")
    def test_transient_and_persistent_outage(self, request, sleep):
        request.side_effect = [TimeoutError(), BytesIO(b"{}")]
        self.assertEqual(audit.fetch("Foo_Bar", "2.1"), {})
        request.assert_called_with("https://pypi.org/pypi/foo-bar/2.1/json", timeout=12)
        request.reset_mock()
        request.side_effect = TimeoutError()
        with self.assertRaises(TimeoutError):
            audit.fetch("Foo_Bar", "2.1")
        self.assertEqual(request.call_count, 3)


if __name__ == "__main__":
    unittest.main()
