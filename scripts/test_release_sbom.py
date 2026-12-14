"""Exercise inventory generation with local fixtures, without creating a release."""

import hashlib
from io import BytesIO
from pathlib import Path
import tarfile
import tempfile
import tomllib
import unittest
import uuid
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

    def test_cyclonedx_attestation_requires_a_serial_number(self):
        # actions/attest recognizes CycloneDX by these three fields. A build
        # can generate multiple inventories for the same commit.
        reports = [sbom.inventory(self.folder, "a" * 40) for _ in range(2)]
        for report in reports:
            self.assertEqual(report["bomFormat"], "CycloneDX")
            self.assertEqual(report["specVersion"], "1.6")
            serial = report["serialNumber"]
            self.assertEqual(serial, uuid.UUID(serial).urn)
        self.assertNotEqual(reports[0]["serialNumber"], reports[1]["serialNumber"])

    def test_downloads_members_and_lockfile(self):
        report = sbom.inventory(self.folder, "a" * 40)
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
