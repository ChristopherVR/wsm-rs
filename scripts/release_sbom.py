#!/usr/bin/env python3
"""Build the release-wide CycloneDX inventory offline with Python 3.11+."""

import hashlib
import json
from pathlib import Path
import sys
import tarfile
import tomllib
import uuid
import zipfile


ROOT = Path(__file__).resolve().parents[1]
WINDOWS = "orchard-windows-x64.zip"
LINUX = "orchard-linux-x64.tar.gz"
DOWNLOADS = (WINDOWS, LINUX, "install.ps1", "install.sh", "orchard-agent-macos-x86_64", "orchard-audio-macos-x86_64")


def hashes(digest):
    return [{"alg": "SHA-256", "content": digest}]


def file_component(name, stream):
    return {"type": "file", "name": name,
            "hashes": hashes(hashlib.file_digest(stream, "sha256").hexdigest())}


def download(path):
    with path.open("rb") as stream:
        item = file_component(path.name, stream)
    members = []
    if path.name == WINDOWS:
        with zipfile.ZipFile(path) as archive:
            for entry in archive.infolist():
                if not entry.is_dir():
                    with archive.open(entry) as stream:
                        members.append(file_component(entry.filename, stream))
    elif path.name == LINUX:
        with tarfile.open(path, "r:gz") as archive:
            for entry in archive:
                if entry.isfile():
                    with archive.extractfile(entry) as stream:
                        members.append(file_component(entry.name, stream))
    if members:
        item["components"] = sorted(members, key=lambda f: f["name"])
    return item


def crate(package):
    name, version = package["name"], package["version"]
    item = {"type": "library", "name": name, "version": version}
    if package.get("source") == "registry+https://github.com/rust-lang/crates.io-index":
        item["purl"] = f"pkg:cargo/{name}@{version}"
    if "checksum" in package:
        item["hashes"] = hashes(package["checksum"])
    return item


def inventory(folder, commit):
    workspace = tomllib.loads((ROOT / "Cargo.toml").read_text("utf-8"))["workspace"]["package"]
    packages = tomllib.loads((ROOT / "Cargo.lock").read_text("utf-8"))["package"]
    return {
        "bomFormat": "CycloneDX",
        "specVersion": "1.6",
        "serialNumber": uuid.uuid4().urn,
        "version": 1,
        "metadata": {"component": {
            "type": "application",
            "name": "Orchard",
            "version": workspace["version"],
            "licenses": [{"expression": workspace["license"]}],
            "externalReferences": [{"type": "vcs", "url": f"{workspace['repository']}/tree/{commit}"}],
            "description": "Release downloads and their contents, plus all Cargo.lock packages "
                           "across targets, including build and development dependencies.",
        }},
        "components": [download(folder / name) for name in DOWNLOADS] + [crate(p) for p in packages],
    }


if __name__ == "__main__":
    folder = Path(sys.argv[1])
    document = inventory(folder, sys.argv[2])
    (folder / "orchard.cdx.json").write_text(json.dumps(document, indent=2) + "\n", encoding="utf-8")
