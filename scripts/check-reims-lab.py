"""Offline, read-only checks for a staged Reims Windows bundle and proposed Orchard lab."""
import argparse
import hashlib
import ipaddress
import os
from pathlib import Path, PurePosixPath
import re
import stat
import struct
import tomllib
import zipfile


PORT_FIELDS = ("control_addr", "guest_agent_addr", "qmp_addr", "vnc_addr",
               "webdriver_port", "bridge_drops_port", "bridge_webdav_port")
MUTABLE_IMAGES = ("opencore_image", "ovmf_vars", "disk_image", "work_disk")
ACTIVE_PATHS = ("data_dir", *MUTABLE_IMAGES, "install_media", "qemu_binary", "reims_rom")
QEMU = "qemu/bin/qemu-system-x86_64.exe"
ROM = "firmware/prebuilt/ReimsGraphics.rom"
KEXTS = ("Graft", "ReimsGraphics", "RgfxGate")
MAX_ARCHIVE_BYTES = 1 << 30
MAX_EXPANDED_BYTES = 4 << 30
MAX_MEMBERS = 10_000
MAX_CONFIG_BYTES = 1 << 20
RESERVED = {"CON", "PRN", "AUX", "NUL",
            *(f"{kind}{number}" for kind in ("COM", "LPT") for number in "0123456789¹²³")}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def digest(stream):
    return hashlib.file_digest(stream, "sha256").hexdigest()


def windows_key(parts):
    require(all(
        part not in ("", ".", "..") and not part.endswith((".", " "))
        and not any(ord(char) < 32 or char in '<>:"\\|?*' for char in part)
        and part.split(".")[0].upper() not in RESERVED
        for part in parts
    ), "Unsafe or aliased ZIP pathname")
    return "/".join(parts).casefold()


def checked_path(value, folder=None):
    """Require a stable absolute path, with no symlink or junction at any component."""
    path = Path(value)
    require(path.is_absolute() and ".." not in path.parts, "Paths must be absolute and normalized")
    windows_key(path.parts[1:])
    for entry in (*reversed(path.parents), path):
        info = entry.lstat()
        require(not stat.S_ISLNK(info.st_mode)
                and not (getattr(info, "st_file_attributes", 0) & stat.FILE_ATTRIBUTE_REPARSE_POINT),
                f"Symbolic link or reparse point is not allowed: {entry}")
    require(folder is None or (path.is_dir() if folder else path.is_file()), f"Wrong path type: {path}")
    return path.resolve(strict=True)


def overlaps(a, b):
    return a == b or a in b.parents or b in a.parents


def raise_walk_error(error):
    raise error


def bundle_tree(stage):
    entries = {}
    count, total = 0, 0
    for parent, folders, files in os.walk(stage, onerror=raise_walk_error):
        count += len(folders) + len(files)
        require(count <= MAX_MEMBERS, "Staged bundle has too many entries")
        for name in [*folders, *files]:
            target = Path(parent, name)
            path = checked_path(target, folder=name in folders)
            if path.is_dir():
                continue
            info = path.stat()
            require(info.st_nlink == 1, f"Staged file has a hard link: {path}")
            total += info.st_size
            require(total <= MAX_EXPANDED_BYTES, "Staged bundle exceeds the maximum expanded size")
            relative = path.relative_to(stage)
            key = windows_key(relative.parts)
            require(key not in entries, "Case-equivalent staged paths")
            entries[key] = (relative.as_posix(), path)
    return entries


def verify_bundle(archive, stage, release, commit, expected_digest):
    require(re.fullmatch(r"(?:nightly-)?\d{4}-\d{2}-\d{2}\.[0-9a-f]{7}", release), "Invalid release version")
    require(re.fullmatch(r"[0-9a-f]{40}", commit), "Expected full upstream commit SHA")
    require(re.fullmatch(r"[0-9a-f]{64}", expected_digest), "Expected independently obtained archive SHA256")
    version = release.removeprefix("nightly-")
    require(version.endswith(commit[:7]), "Release identity does not match commit")
    prefix = f"reims-vgpu-{version}-windows-x86_64"
    with archive.open("rb") as stream:
        require(os.fstat(stream.fileno()).st_size <= MAX_ARCHIVE_BYTES, "ZIP exceeds the maximum archive size")
        require(digest(stream) == expected_digest, "Archive SHA256 mismatch")
        stream.seek(0)
        with zipfile.ZipFile(stream) as packaged:
            members, all_names, spelling_by_prefix = {}, set(), {}
            listed = packaged.infolist()
            require(len(listed) <= MAX_MEMBERS, "ZIP has too many entries")
            require(sum(item.file_size for item in listed) <= MAX_EXPANDED_BYTES,
                    "ZIP exceeds the maximum expanded size")
            for item in listed:
                require(item.orig_filename == item.filename, "ZIP member name was altered while parsing")
                # Check the raw spelling before PurePosixPath can normalize it.
                spelling = item.filename.removesuffix("/") if item.is_dir() else item.filename
                parts = spelling.split("/")
                name = windows_key(parts)
                for length in range(1, len(parts) + 1):
                    prefix_spelling = "/".join(parts[:length])
                    require(spelling_by_prefix.setdefault(prefix_spelling.casefold(), prefix_spelling) == prefix_spelling,
                            "Case-equivalent ZIP directory or file names")
                require(name not in all_names, "Duplicate or case-equivalent ZIP member")
                all_names.add(name)
                require(parts[0] == prefix, "Unexpected ZIP root")
                kind = stat.S_IFMT(item.external_attr >> 16)
                expected_kind = stat.S_IFDIR if item.is_dir() else stat.S_IFREG
                require(kind in (0, expected_kind) and not (item.external_attr & stat.FILE_ATTRIBUTE_REPARSE_POINT),
                        "ZIP contains nonregular members or a reparse point")
                if item.is_dir():
                    continue
                require(len(parts) > 1, "Unexpected ZIP top-level file")
                key = windows_key(parts[1:])
                members[key] = ("/".join(parts[1:]), item)

            essential = ("VERSION", QEMU, ROM, "guest/prebuilt/set.toml",
                         *(f"guest/prebuilt/{name}.kext/Contents/MacOS/{name}" for name in KEXTS))
            for member in essential:
                found = members.get(member.casefold())
                require(found and found[0] == member and found[1].file_size > 0,
                        f"Missing paired bundle file: {member}")

            version_file = members["version"][1]
            require(version_file.file_size < 4096, "Unexpected VERSION size")
            identity = packaged.read(version_file).decode("utf-8").splitlines()
            for line in (f"reims-vgpu {version}", f"commit {commit}", "platform windows-x86_64"):
                require(line in identity, f"VERSION identity mismatch: expected {line}")
            staged = bundle_tree(stage)
            require(staged.keys() == members.keys(), "Staged bundle has missing or extra files")
            for key, (relative, item) in members.items():
                staged_name, path = staged[key]
                require(staged_name == relative and path.stat().st_size == item.file_size,
                        f"Staged file does not match archive: {relative}")
                with packaged.open(item) as source, path.open("rb") as target:
                    require(digest(source) == digest(target), f"Staged file does not match archive: {relative}")


def read_config(path):
    with path.open("rb") as stream:
        require(os.fstat(stream.fileno()).st_size <= MAX_CONFIG_BYTES, "Orchard config is too large")
        config = tomllib.load(stream)
    require(isinstance(config.get("vm"), dict) and isinstance(config.get("daemon"), dict),
            "Expected Orchard [vm] and [daemon] sections")
    return config


def ports(config):
    result = set()
    for key in PORT_FIELDS:
        value = config["daemon"].get(key)
        if not key.endswith("_port"):
            require(isinstance(value, str) and ":" in value, f"Expected explicit TCP address: {key}")
            host, value = value.rsplit(":", 1)
            require(ipaddress.ip_address(host.removeprefix("[").removesuffix("]")).is_loopback,
                    f"Expected loopback TCP address: {key}")
            value = int(value)
        require(type(value) is int and 0 < value < 65536 and value not in result,
                f"Invalid, missing or duplicated port: {key}")
        result.add(value)
    return result


def check_standalone_qcow2(path):
    """Check a strict v3 header subset for external filenames, not image integrity."""
    # QEMU's main and work disks are explicitly opened as qcow2 regardless of suffix.
    # https://www.qemu.org/docs/master/interop/qcow2.html
    base_size = 104
    with path.open("rb") as stream:
        header = stream.read(base_size)
        require(len(header) == base_size and header[:4] == b"QFI\xfb"
                and struct.unpack_from(">I", header, 4)[0] == 3,
                f"Lab disk must have a complete QCOW2 v3 header: {path}")
        backing_offset, backing_size, cluster_bits = struct.unpack_from(">QII", header, 8)
        require(backing_offset == backing_size == 0, f"QCOW2 backing files are not allowed: {path}")
        require(9 <= cluster_bits <= 21, f"Unsupported QCOW2 cluster size: {path}")
        cluster_size = 1 << cluster_bits
        incompatible, compatible, autoclear = struct.unpack_from(">QQQ", header, 72)
        require(incompatible == compatible == autoclear == 0,
                f"Unsupported QCOW2 flags (including external data files): {path}")
        header_size = struct.unpack_from(">I", header, 100)[0]
        require(header_size in (104, 112) and header_size + 8 <= cluster_size
                and os.fstat(stream.fileno()).st_size >= cluster_size,
                f"Unsupported or truncated QCOW2 header: {path}")
        rest = stream.read(cluster_size - base_size)
        require(len(rest) == cluster_size - base_size and not any(rest[:header_size - base_size]),
                f"Unsupported QCOW2 extended header fields: {path}")

    at = header_size - base_size
    seen_feature_table = False
    while at + 8 <= len(rest):
        magic, length = struct.unpack_from(">II", rest, at)
        at += 8
        if magic == 0:
            require(length == 0, f"Invalid QCOW2 extension terminator: {path}")
            return
        # The feature name table is descriptive (48 bytes per entry). No other extensions
        # are needed for this subset, including the external data/backing filenames.
        require(magic == 0x6803F857 and not seen_feature_table and length > 0 and length % 48 == 0,
                f"Unsupported QCOW2 extension (including external filenames): {path}")
        seen_feature_table = True
        at += (length + 7) & ~7
        require(at <= len(rest), f"Truncated QCOW2 extension: {path}")
    raise ValueError(f"QCOW2 header extensions have no terminator: {path}")


def verify_layout(lab_root, stage, lab_config, active_paths, shared):
    require(lab_root in stage.parents and lab_root in lab_config.parents and not overlaps(stage, lab_config),
            "Staged bundle and lab config must be separate paths in the lab root")
    require(all(not overlaps(lab_root, item) for item in shared), "Lab root overlaps shared Orchard state")
    require(lab_config.stat().st_nlink == 1, "Lab config must not be a hard link")
    lab = read_config(lab_config)
    used = ports(lab)
    for path in active_paths:
        require(not overlaps(lab_root, path), "Active config is inside the lab")
        active = read_config(path)
        require(not (used & ports(active)), "Lab and active instance share a daemon port")
        for key in ACTIVE_PATHS:
            value = active["vm"].get(key)
            if value is not None:
                require(Path(value).is_absolute() and ".." not in Path(value).parts,
                        f"Relative or aliased active path: {key}")
                # Missing media is still a collision if its configured path lands in the lab.
                active_path = Path(value).resolve()
                require(not overlaps(lab_root, active_path), f"Lab overlaps active instance path: {key}")

    vm = lab["vm"]
    data = checked_path(vm["data_dir"], folder=True)
    require(lab_root in data.parents and not overlaps(data, stage), "Lab data must be separate from the staged bundle")
    for key, bundled in (("qemu_binary", QEMU), ("reims_rom", ROM)):
        require(checked_path(vm[key], folder=False) == stage.joinpath(*PurePosixPath(bundled).parts),
                f"Lab config does not reference the pinned staged {key}")
    seen = set()
    for key in (*MUTABLE_IMAGES, "install_media"):
        if key in ("work_disk", "install_media") and key not in vm:
            continue
        path = checked_path(vm[key], folder=False)
        require(data in path.parents and path not in seen and path.stat().st_nlink == 1,
                f"Lab image aliases another file or escapes the instance data folder: {key}")
        if key == "opencore_image":
            require(path.suffix.lower() in (".img", ".raw"), "OpenCore path must not fall back to a shared boot image")
        if key in ("disk_image", "work_disk"):
            check_standalone_qcow2(path)
        seen.add(path)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for name in ("archive", "stage", "lab-root", "lab-config"):
        parser.add_argument(f"--{name}", required=True, type=Path)
    for name in ("active-config", "shared-root"):
        parser.add_argument(f"--{name}", required=True, action="append", type=Path)
    for name in ("release", "commit", "archive-sha256"):
        parser.add_argument(f"--{name}", required=True)
    args = parser.parse_args()
    try:
        lab = checked_path(args.lab_root, folder=True)
        stage = checked_path(args.stage, folder=True)
        config = checked_path(args.lab_config, folder=False)
        active = [checked_path(path, folder=False) for path in args.active_config]
        shared = [checked_path(path, folder=True) for path in args.shared_root]
        verify_layout(lab, stage, config, active, shared)
        verify_bundle(checked_path(args.archive, folder=False), stage, args.release, args.commit, args.archive_sha256)
    except (ValueError, OSError, KeyError, TypeError, NotImplementedError, RuntimeError, zipfile.BadZipFile) as error:
        parser.exit(1, f"Reims lab preflight refused: {error}\n")
    print("Pinned archive and proposed lab paths verified. No installation or boot was performed.")
    print("Only supplied instance paths and supported QCOW2 headers were checked, not image integrity or every VM write path.")
    print("This does not verify driver compatibility, encoding, Skydive, or isolation of wsm gpu install.")


if __name__ == "__main__":
    main()
