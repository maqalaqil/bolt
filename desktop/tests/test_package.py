import sys
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import package


def elf(machine, kind=2):
    header = bytearray(64)
    header[:7] = b"\x7fELF\x02\x01\x01"
    header[16:18] = kind.to_bytes(2, "little")
    header[18:20] = machine.to_bytes(2, "little")
    return bytes(header)


class PackageTests(unittest.TestCase):
    def test_native_engine_and_architecture_mismatch(self):
        for windows, machine, arch, expected, mismatch in [
            (False, "aarch64", "aarch64", 183, 62),
            (False, "x86_64", "x86_64", 62, 183),
            (True, "AMD64", "x86_64", 62, 183),
        ]:
            with self.subTest(machine=machine), tempfile.TemporaryDirectory() as folder, \
                    patch.object(package, "WINDOWS", windows), \
                    patch.object(package.platform, "machine", return_value=machine):
                self.assertEqual(package.target_architecture(), arch)
                root = Path(folder).resolve()
                binary, output = root / "bolt", root / "package"
                output.mkdir()
                (root / "licenses").mkdir()
                for name in ("Cargo.txt", "COPYRIGHT-library.html", "Apache-2.0.txt", "MIT.txt", "musl-1.2.5.txt"):
                    (root / "licenses" / name).touch()
                for invalid in (elf(mismatch), elf(expected)[:20], elf(expected, 1), b"MZ" + bytes(62)):
                    binary.write_bytes(invalid)
                    with self.assertRaisesRegex(ValueError, arch):
                        package.stage_engine(binary, output)
                    self.assertFalse((output / "engine").exists())
                binary.write_bytes(elf(expected, 3 if windows else 2))
                package.stage_engine(binary, output)
                self.assertEqual((output / "engine/bolt").read_bytes(), binary.read_bytes())
                self.assertTrue((output / "licenses/engine/MIT.txt").is_file())

    def test_windows_arm_and_unknown_hosts_are_rejected(self):
        for windows, name in [(True, "ARM64"), (False, "i686")]:
            with patch.object(package, "WINDOWS", windows), patch.object(package.platform, "machine", return_value=name):
                with self.assertRaises(SystemExit):
                    package.target_architecture()


if __name__ == "__main__":
    unittest.main()
