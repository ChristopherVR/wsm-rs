"""Exercise inventory generation with local fixtures, without creating a release."""

import hashlib
from io import BytesIO
from pathlib import Path
import tarfile
import tempfile
import tomllib
import unittest
import zipfile

import release_sbom as sbom


class InventoryTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.folder = Path(tmp.name)
        for name in sbom.DOWNLOADS:
            (self.folder / name).write_bytes(name.encode())
        with zipfile.ZipFile(self.folder / sbom.WINDOWS, "w") as archive:
            archive.writestr("windows/wsm.exe", b"Windows")
        with tarfile.open(self.folder / sbom.LINUX, "w:gz") as archive:
            entry = tarfile.TarInfo("linux/wsm")
            entry.size = len(b"Linux")
            archive.addfile(entry, BytesIO(b"Linux"))

    def test_downloads_members_and_lockfile(self):
        report = sbom.inventory(self.folder, "a" * 40)
        self.assertEqual(report["bomFormat"], "CycloneDX")
        files = {i["name"]: i for i in report["components"] if i["type"] == "file"}
        self.assertEqual(set(files), set(sbom.DOWNLOADS))
        for name, file in files.items():
            digest = hashlib.sha256((self.folder / name).read_bytes()).hexdigest()
            self.assertEqual(file["hashes"][0]["content"], digest)
        for name, binary, data in [(sbom.WINDOWS, "windows/wsm.exe", b"Windows"),
                                   (sbom.LINUX, "linux/wsm", b"Linux")]:
            member, = files[name]["components"]
            self.assertEqual(member["name"], binary)
            self.assertEqual(member["hashes"][0]["content"], hashlib.sha256(data).hexdigest())
        packages = tomllib.loads((sbom.ROOT / "Cargo.lock").read_text("utf-8"))["package"]
        crates = [i for i in report["components"] if i["type"] == "library"]
        self.assertEqual(len(crates), len(packages))
        for item, package in zip(crates, packages):
            self.assertEqual((item["name"], item["version"]), (package["name"], package["version"]))
            if "checksum" in package:
                self.assertEqual(item["hashes"][0]["content"], package["checksum"])

    def test_missing_asset_fails_the_release(self):
        (self.folder / "install.sh").unlink()
        with self.assertRaises(FileNotFoundError):
            sbom.inventory(self.folder, "a" * 40)


if __name__ == "__main__":
    unittest.main()
