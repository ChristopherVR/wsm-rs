"""Exercise the offline checker with inert paired archives and two Orchard configs."""
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
import warnings
import zipfile


SCRIPT = Path(__file__).with_name("check-reims-lab.py").resolve()
VERSION = "2026-12-17.1234567"
COMMIT = "1234567" + "8" * 33
ROOT = f"reims-vgpu-{VERSION}-windows-x86_64"
QEMU = "qemu/bin/qemu-system-x86_64.exe"
ROM = "firmware/prebuilt/ReimsGraphics.rom"


def qcow2_header():
    # An inert synthetic header/first cluster, not a bootable or fully valid disk.
    header = bytearray(512)
    header[:4] = b"QFI\xfb"
    struct.pack_into(">I", header, 4, 3)
    struct.pack_into(">I", header, 20, 9)
    struct.pack_into(">I", header, 100, 104)
    struct.pack_into(">II", header, 104, 0x6803F857, 48)
    return header


class ReadOnlyLabCheck(unittest.TestCase):
    def setUp(self):
        container = tempfile.TemporaryDirectory()
        self.addCleanup(container.cleanup)
        self.root = Path(container.name).resolve()
        self.shared = self.root / "shared"
        self.shared.mkdir()
        self.active = self.shared / "active.toml"
        self.lab = self.root / "lab"
        self.lab.mkdir()
        self.stage = self.lab / "stage"
        self.stage.mkdir()
        self.state = self.lab / "state"
        self.state.mkdir()
        self.config = self.lab / "lab.toml"
        self.zip_path = self.root / "upstream.zip"
        self.files = {
            "VERSION": f"reims-vgpu {VERSION}\ncommit {COMMIT}\nplatform windows-x86_64\n".encode(),
            QEMU: b"fixture-qemu",
            ROM: b"fixture-rom",
            "guest/prebuilt/set.toml": b"fixture-manifest",
            **{f"guest/prebuilt/{name}.kext/Contents/MacOS/{name}": b"fixture-kext"
               for name in ("Graft", "ReimsGraphics", "RgfxGate")},
        }
        for name, data in self.files.items():
            target = self.stage / name
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
        self.write_archive()
        self.write_config(self.active, self.shared, 47000)
        self.write_config(self.config, self.state, 47100)

    def write_archive(self, extra=()):
        with zipfile.ZipFile(self.zip_path, "w") as archive:
            for name, data in [*self.files.items(), *extra]:
                archive.writestr(f"{ROOT}/{name}" if isinstance(name, str) else name, data)
        self.pin = hashlib.sha256(self.zip_path.read_bytes()).hexdigest()

    def write_config(self, config, state, base, **override):
        images = dict(opencore_image=state / "OpenCore.img", ovmf_vars=state / "vars.fd",
                      disk_image=state / "disk.qcow2")
        for key, path in images.items():
            if not path.exists():
                path.write_bytes(qcow2_header() if key == "disk_image" else b"inert")
        values = dict(data_dir=state, qemu_binary=self.stage / QEMU, reims_rom=self.stage / ROM, **images)
        if config == self.active:
            values.update(qemu_binary=self.shared / "another-qemu", reims_rom=self.shared / "another-rom")
        values.update(override)
        bind = ("control_addr", "guest_agent_addr", "qmp_addr", "vnc_addr")
        ports = ("webdriver_port", "bridge_drops_port", "bridge_webdav_port")
        clauses = ["[vm]", *(f"{key} = {json.dumps(str(path))}" for key, path in values.items()),
                   "[daemon]", *(f'{key} = "127.0.0.1:{base + i}"' for i, key in enumerate(bind)),
                   *(f"{key} = {base + i + 4}" for i, key in enumerate(ports))]
        config.write_text("\n".join(clauses), encoding="utf-8")

    def check(self, status=0, message="No installation or boot was performed.", **override):
        options = {
            "archive": self.zip_path, "stage": self.stage, "release": f"nightly-{VERSION}",
            "commit": COMMIT, "archive-sha256": self.pin, "lab-config": self.config,
            "lab-root": self.lab, "active-config": self.active, "shared-root": self.shared,
        }
        options.update(override)
        result = subprocess.run([sys.executable, "-B", str(SCRIPT),
                                 *(str(item) for key, value in options.items() for item in (f"--{key}", value))],
                                capture_output=True, encoding="utf-8", timeout=10)
        self.assertEqual(result.returncode, status, result)
        self.assertIn(message, result.stdout + result.stderr)

    def test_two_instances_with_disjoint_media_and_ports(self):
        before = {path: path.read_bytes() for path in self.root.rglob("*") if path.is_file()}
        self.check()
        self.assertEqual(before, {path: path.read_bytes() for path in self.root.rglob("*") if path.is_file()})

    def test_wrong_digest_and_wrong_release_identity_fail(self):
        self.check(1, "Archive SHA256 mismatch", **{"archive-sha256": "0" * 64})
        self.check(1, "VERSION identity mismatch", commit=COMMIT[:7] + "0" * 33)

    def test_an_independent_pin_does_not_certify_mixed_staged_binaries(self):
        target = self.stage / QEMU
        target.write_bytes(b"fixture-FAIL")
        self.check(1, "Staged file does not match archive")
        target.write_bytes(self.files[QEMU])
        (self.stage / "extra.dll").write_bytes(b"inert extra")
        self.check(1, "missing or extra files")

    def test_incomplete_bundle_is_not_ready(self):
        del self.files[ROM]
        self.write_archive()
        self.check(1, "Missing paired bundle file")

    def test_zip_special_duplicate_and_alias_paths_fail_closed(self):
        for alias in ("QEMU/bin/qemu-system-x86_64.exe", "../x", "bad/CON.txt", "bad/trailing."):
            with self.subTest(alias=alias):
                self.write_archive(((alias, b"inert"),))
                self.check(1, "ZIP")
        with warnings.catch_warnings():
            warnings.simplefilter("ignore", UserWarning)
            self.write_archive(((QEMU, b"inert"),))
        self.check(1, "Duplicate or case-equivalent")
        item = zipfile.ZipInfo(f"{ROOT}/regular-looking")
        item.create_system = 3
        item.external_attr = 0o120777 << 16
        self.write_archive(((item, b"inert"),))
        self.check(1, "nonregular")

    def test_active_disk_runtime_alias_and_port_collisions_fail(self):
        self.write_config(self.active, self.shared, 47100)
        self.check(1, "share a daemon port")
        self.write_config(self.active, self.shared, 47000, disk_image=self.state / "disk.qcow2")
        self.check(1, "overlaps active instance path: disk_image")
        self.write_config(self.active, self.shared, 47000, reims_rom=self.stage / ROM)
        self.check(1, "overlaps active instance path: reims_rom")
        self.write_config(self.active, self.shared, 47000)
        self.write_config(self.config, self.state, 47100, opencore_image=self.shared / "OpenCore.img")
        self.check(1, "image aliases another file or escapes")

    def test_shared_root_hard_link_and_nonraw_boot_rejected(self):
        self.check(1, "overlaps shared Orchard state", **{"shared-root": self.root})
        alias = self.state / "shared-alias.raw"
        os.link(self.shared / "OpenCore.img", alias)
        self.write_config(self.config, self.state, 47100, opencore_image=alias)
        self.check(1, "image aliases another file or escapes")
        wrong = self.state / "OpenCore.qcow2"
        wrong.write_bytes(b"inert")
        self.write_config(self.config, self.state, 47100, opencore_image=wrong)
        self.check(1, "must not fall back to a shared boot image")

    def test_disk_and_work_disk_must_pass_the_standalone_header_subset(self):
        disk = self.state / "disk.qcow2"
        for offset, fmt, value, message in (
            (4, ">I", 2, "QCOW2 v3 header"),
            (8, ">Q", 400, "backing files"),
            (16, ">I", 1, "backing files"),
            (20, ">I", 31, "cluster size"),
            (72, ">Q", 4, "external data files"),
            (88, ">Q", 2, "external data files"),
            (104, ">I", 0x44415441, "external filenames"),
            (108, ">I", 480, "Truncated QCOW2 extension"),
        ):
            with self.subTest(offset=offset, value=value):
                data = qcow2_header()
                struct.pack_into(fmt, data, offset, value)
                disk.write_bytes(data)
                self.check(1, message)
        disk.write_bytes(qcow2_header()[:104])
        self.check(1, "truncated QCOW2 header")
        disk.write_bytes(qcow2_header())
        work = self.state / "work.raw"
        work.write_bytes(b"not a qcow2 header")
        self.write_config(self.config, self.state, 47100, work_disk=work)
        self.check(1, "QCOW2 v3 header")
        work.write_bytes(qcow2_header())
        self.check()

    def test_no_symlinked_staged_asset(self):
        asset = self.stage / QEMU
        asset.unlink()
        other = self.root / "outside"
        other.write_bytes(self.files[QEMU])
        try:
            asset.symlink_to(other)
        except OSError as error:
            self.skipTest(f"Host does not allow test symlinks: {error}")
        self.check(1, "reparse point is not allowed")


if __name__ == "__main__":
    unittest.main()
