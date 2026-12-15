"""Build a real Chocolatey package from local fixtures without installing or publishing it."""

import hashlib
from pathlib import Path
import subprocess
import tempfile
import unittest
import xml.etree.ElementTree as ET
import zipfile


SCRIPT = Path(__file__).resolve().with_name("new-chocolatey-package.ps1")
ASSET = "orchard-windows-x64.zip"


class ChocolateyTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.path = Path(tmp.name)
        with zipfile.ZipFile(self.path / ASSET, "w") as archive:
            archive.writestr("orchard-windows-x64/wsm.exe", b"sample")
        self.digest = hashlib.sha256((self.path / ASSET).read_bytes()).hexdigest()
        self.line = f"{self.digest}  {ASSET}\n"

    def build(self, sums, tag="v0.1.5"):
        (self.path / "SHA256SUMS.txt").write_text(sums, encoding="ascii")
        return subprocess.run(
            ["pwsh", "-NoProfile", "-File", str(SCRIPT), "-Version", tag,
             "-ZipPath", ASSET, "-SumsPath", "SHA256SUMS.txt", "-OutDir", "out", "-Pack"],
            cwd=self.path, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True,
            encoding="utf-8", errors="replace",
        )

    def test_repack_keeps_the_tag_and_ships_only_installer_hooks(self):
        # A previous build can leave obsolete files in the output directory.
        stale = self.path / "out/orchard/tools/VERIFICATION.txt"
        stale.parent.mkdir(parents=True)
        stale.write_text("obsolete")
        result = self.build(self.line)
        self.assertEqual(result.returncode, 0, result.stdout)
        with zipfile.ZipFile(self.path / "out/orchard.0.1.5.nupkg") as package:
            files = [name for name in package.namelist() if name.startswith("tools/")]
            self.assertCountEqual(files, ["tools/chocolateyinstall.ps1", "tools/chocolateybeforemodify.ps1"])
            spec = ET.fromstring(package.read("orchard.nuspec"))
            self.assertEqual(spec.findtext(".//{*}version"), "0.1.5")
            install = package.read("tools/chocolateyinstall.ps1").decode("utf-8-sig")
            self.assertIn(f"https://github.com/ChristopherVR/wsm-rs/releases/download/v0.1.5/{ASSET}", install)
            self.assertIn(self.digest, install)
        self.assertEqual(stale.read_text(), "obsolete")

    def test_prerelease_uses_the_original_download_tag(self):
        result = self.build(self.line, "v1.0.0-rc.1")
        self.assertEqual(result.returncode, 0, result.stdout)
        with zipfile.ZipFile(self.path / "out/orchard.1.0.0-rc1.nupkg") as package:
            install = package.read("tools/chocolateyinstall.ps1").decode("utf-8-sig")
            self.assertIn(f"/releases/download/v1.0.0-rc.1/{ASSET}", install)

    def test_rejects_invalid_or_ambiguous_checksums_before_packing(self):
        for sums in ("", f"bogus  {ASSET}", self.line * 2, f"{'0' * 64}  {ASSET}"):
            with self.subTest(sums=sums):
                result = self.build(sums)
                self.assertNotEqual(result.returncode, 0, result.stdout)
                self.assertIn("SHA256SUMS.txt", result.stdout)
                self.assertFalse((self.path / "out").exists())

    def test_rejects_invalid_tags(self):
        result = self.build(self.line, "v0.1.5/extra")
        self.assertNotEqual(result.returncode, 0, result.stdout)
        self.assertIn("Expected a release version", result.stdout)


if __name__ == "__main__":
    unittest.main()
