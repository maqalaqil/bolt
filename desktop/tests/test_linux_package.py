"""Rootless checks for the Debian package. Nothing is installed on this host."""
import io
import os
import sys
import tarfile
import tempfile
import unittest
from pathlib import Path
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from linux import package as deb


class LinuxPackage(unittest.TestCase):
    def test_metadata_tracks_architecture_and_orders_prereleases(self):
        for arch, cpu, abi in [("x86_64", "amd64", "2.35"), ("aarch64", "arm64", "2.39")]:
            control = deb.control(arch, "0.3.0-dev.15", 123)
            self.assertIn(f"Architecture: {cpu}\n", control)
            self.assertIn(f"libc6 (>= {abi})", control)
            self.assertIn("Version: 0.3.0~dev.15-1\n", control)
            self.assertIn("Version: 0.3.0-1\n", deb.control(arch, "0.3.0", 123))
            for lib in ["libxcb-cursor0", "libwayland-client0", "libxkbcommon-x11-0", "apparmor"]:
                self.assertIn(lib, control)

    @unittest.skipUnless(os.name == "posix", "POSIX executable modes and symlinks")
    def test_archive_rejects_bad_digest_and_links_and_drops_writable_modes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()
            tar = root / "app.tar.gz"
            manifest = root / "app.tar.gz.sha256"
            for unsafe in [True, False]:
                with tarfile.open(tar, "w:gz") as stream:
                    entry = tarfile.TarInfo("Bolt/Bolt")
                    entry.size, entry.mode = 1, 0o7777
                    stream.addfile(entry, io.BytesIO(b"Q"))
                    link = tarfile.TarInfo("Bolt/link")
                    link.type, link.linkname = tarfile.SYMTYPE, ("../../outside" if unsafe else "Bolt")
                    stream.addfile(link)
                manifest.write_text("bad\n")
                with self.assertRaisesRegex(ValueError, "checksum"):
                    deb.unpack(tar, root / "bad")
                manifest.write_text(f"{deb.checksum(tar)}  app.tar.gz\n")
                if unsafe:
                    with self.assertRaises(tarfile.FilterError):
                        deb.unpack(tar, root / "unsafe")
                else:
                    bundle = deb.unpack(tar, root / "safe")
                    self.assertEqual((bundle / "link").resolve(), bundle / "Bolt")
                    self.assertEqual((bundle / "Bolt").stat().st_mode & 0o7777, 0o755)

    @unittest.skipUnless(os.name == "posix", "POSIX executable modes and symlinks")
    def test_offline_engine_integrity_and_profile_scope(self):
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory).resolve()
            app, tree = folder / "Bolt", folder / "package"
            engine = app / "engine"
            engine.mkdir(parents=True)
            (app / "licenses/engine").mkdir(parents=True)
            (app / "mesh/internal/builtin").mkdir(parents=True)
            for item in ["mesh/GO-LICENSE", "mesh/internal/builtin/LICENSE", "mesh/README.md",
                         "licenses/engine/Cargo.txt", "LICENSE", "NOTICES.md", "engine/alpine.tar.gz", "engine/MCP-NOTICES.txt"]:
                (app / item).write_text("fixture")
            for target in [app / "Bolt", engine / "bolt", engine / "bolt-mcp", engine / "bolt-mesh"]:
                target.write_bytes(b"\x7fELF\x02\x01\x01" + bytes(11) + b"\x3e\0")
                target.chmod(0o755)
            (engine / "SHA256SUMS").write_text("".join(
                f"{deb.checksum(engine / file)}  {file}\n" for file in ("bolt", "alpine.tar.gz")
            ))
            with patch.object(deb.subprocess, "check_output", return_value=b"INTERP"):
                with self.assertRaisesRegex(ValueError, "static"):
                    deb.validate(app, "x86_64")
            with patch.object(deb.subprocess, "check_output", return_value=b"LOAD"):
                with self.assertRaisesRegex(ValueError, "aarch64"):
                    deb.validate(app, "aarch64")
                deb.validate(app, "x86_64")
                helper = engine / "bolt-mesh"
                helper.chmod(0o644)
                with self.assertRaisesRegex(ValueError, "bolt-mesh"):
                    deb.validate(app, "x86_64")
                helper.chmod(0o755)
                for file in [helper, app / "mesh/GO-LICENSE", app / "mesh/internal/builtin/LICENSE"]:
                    hidden = file.with_suffix(".old")
                    file.rename(hidden)
                    with self.assertRaisesRegex(ValueError, "Expected bundled file"):
                        deb.validate(app, "x86_64")
                    file.symlink_to(hidden.name)
                    with self.assertRaisesRegex(ValueError, "Expected bundled file"):
                        deb.validate(app, "x86_64")
                    file.unlink()
                    hidden.rename(file)
                (engine / "alpine.tar.gz").write_bytes(b"changed")
                with self.assertRaisesRegex(ValueError, "checksum"):
                    deb.validate(app, "x86_64")
                (engine / "alpine.tar.gz").write_text("fixture")
            deb.stage(app, tree, "x86_64")
            self.assertEqual((tree / "usr/bin/bolt-desktop").resolve(), tree / "usr/lib/bolt-desktop/Bolt")
            self.assertTrue((tree / "usr/lib/bolt-desktop/engine/bolt-mesh").is_file())
            self.assertFalse((tree / "usr/bin/bolt-mesh").exists())
            self.assertEqual(len(list((tree / "usr/share/applications").glob("*.desktop"))), 1)
            for script in ["postinst", "prerm"]:
                self.assertEqual((tree / "DEBIAN" / script).stat().st_mode & 0o7777, 0o755)
            profile = tree / "usr/lib/bolt-desktop/bolt-desktop-engine"
            self.assertEqual(profile.stat().st_mode & 0o7777, 0o644)
            self.assertFalse(profile.is_symlink())
            for script in ("postinst", "prerm"):
                hook = (tree / "DEBIAN" / script).read_text()
                self.assertIn(f"profile=/{profile.relative_to(tree)}\n", hook)
                self.assertNotIn("/usr/share", hook)
            policy = profile.read_text().splitlines()
            self.assertIn("profile bolt-desktop-engine /usr/lib/bolt-desktop/engine/bolt flags=(unconfined) {", policy)
            self.assertEqual(policy[-2:], ["    userns,", "}"])
            self.assertFalse((tree / "etc").exists())


if __name__ == "__main__":
    unittest.main()
