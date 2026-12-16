#!/usr/bin/env python3
"""Decide whether main needs a release, and prepare one.

Used by .github/workflows/auto-release.yml after CI passes on main. Also runs locally:

    python3 scripts/prepare-release.py check            # would the current HEAD be released?
    python3 scripts/prepare-release.py bump [--dry-run] # bump the version and date the changelog

A release is made only when something users download or run changed since the last release
tag: the Rust crates, the scripts embedded in wsm, the installers, packaging, the Docker image
and the license files. Docs (GitHub Pages), README, CHANGELOG, examples, workflows and
maintainer tooling never trigger one.

The head commit message controls the bump: "[skip release]" skips it, "[release minor]" and
"[release major]" bump those parts; anything else bumps the patch version.
"""

import argparse
import datetime
import fnmatch
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# Paths whose changes ship to users. Everything else (docs/, README.md, CHANGELOG.md,
# examples/, .github/, maintainer scripts) is left out on purpose.
RELEASE_PATHS = [
    "crates/*",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain*",
    # Embedded in wsm with include_str!, or run inside macOS.
    "scripts/orchard-agent.swift",
    "scripts/configure-browser.sh",
    "scripts/orchard-browser.applescript",
    "scripts/install-agent.sh",
    "scripts/install-audio.sh",
    "scripts/orchard-audio/*",
    "scripts/wsmhost.py",
    "scripts/provision/*",
    "scripts/macos27/*",
    # Installers and the scripts that build the release archives.
    "scripts/install.ps1",
    "scripts/install.sh",
    "scripts/build-bundle.ps1",
    "scripts/build-bundle.sh",
    # Package manager files (the Chocolatey package is built from these), the Docker image,
    # and files copied into the downloads.
    "packaging/*",
    "Dockerfile",
    ".dockerignore",
    "LICENSE-*",
    "THIRD_PARTY_NOTICES.md",
]


def git(*args: str) -> str:
    return subprocess.run(
        ["git", *args], cwd=ROOT, check=True, capture_output=True, text=True
    ).stdout.strip()


def last_tag() -> str | None:
    try:
        return git("describe", "--tags", "--abbrev=0", "--match", "v[0-9]*", "HEAD")
    except subprocess.CalledProcessError:
        return None


def is_release_path(path: str) -> bool:
    return any(fnmatch.fnmatch(path, pattern) for pattern in RELEASE_PATHS)


def release_files(tag: str | None) -> list[str]:
    if tag is None:
        return ["(no earlier release tag)"]
    changed = git("diff", "--name-only", f"{tag}..HEAD").splitlines()
    return [p for p in changed if is_release_path(p)]


def head_message() -> str:
    return git("log", "-1", "--format=%B")


def check() -> tuple[bool, str]:
    if git("tag", "--points-at", "HEAD", "--list", "v[0-9]*"):
        return False, "HEAD is already a release"
    if "[skip release]" in head_message():
        return False, "the head commit says [skip release]"
    tag = last_tag()
    files = release_files(tag)
    if not files:
        return False, f"nothing that ships changed since {tag}"
    shown = ", ".join(files[:8]) + (f" and {len(files) - 8} more" if len(files) > 8 else "")
    return True, f"changed since {tag}: {shown}"


def read_version() -> str:
    text = (ROOT / "Cargo.toml").read_text(encoding="utf-8")
    section = text.split("[workspace.package]", 1)[1]
    match = re.search(r'^version = "(\d+)\.(\d+)\.(\d+)"', section, re.M)
    if not match:
        sys.exit("Could not find [workspace.package] version in Cargo.toml")
    return match.group(0).split('"')[1]


def next_version(current: str, message: str) -> str:
    major, minor, patch = (int(x) for x in current.split("."))
    if "[release major]" in message:
        return f"{major + 1}.0.0"
    if "[release minor]" in message:
        return f"{major}.{minor + 1}.0"
    return f"{major}.{minor}.{patch + 1}"


def set_cargo_versions(old: str, new: str) -> None:
    toml = ROOT / "Cargo.toml"
    text = toml.read_text(encoding="utf-8")
    head, section = text.split("[workspace.package]", 1)
    section = re.sub(rf'^version = "{re.escape(old)}"', f'version = "{new}"', section, count=1, flags=re.M)
    toml.write_text(head + "[workspace.package]" + section, encoding="utf-8", newline="\n")

    # Workspace crates are the [[package]] entries without a `source`.
    lock = ROOT / "Cargo.lock"
    blocks = lock.read_text(encoding="utf-8").split("\n[[package]]\n")
    for i, block in enumerate(blocks):
        if i and "\nsource = " not in block and f'\nversion = "{old}"' in block:
            blocks[i] = block.replace(f'\nversion = "{old}"', f'\nversion = "{new}"', 1)
    lock.write_text("\n[[package]]\n".join(blocks), encoding="utf-8", newline="\n")


def date_changelog(new: str, tag: str | None) -> None:
    path = ROOT / "CHANGELOG.md"
    text = path.read_text(encoding="utf-8")
    today = datetime.date.today().isoformat()
    heading = f"## [{new}] - {today}"
    match = re.search(r"^## \[Unreleased\][^\n]*\n(.*?)(?=^## \[|\Z)", text, re.M | re.S)
    if match and match.group(1).strip():
        text = text[: match.start()] + heading + "\n" + text[match.start(1):]
    else:
        if match:  # an empty Unreleased section
            text = text[: match.start()] + text[match.end():]
        # No hand-written notes: list the commit subjects since the last release.
        rng = f"{tag}..HEAD" if tag else "HEAD"
        subjects = [
            s for s in git("log", "--no-merges", "--format=%s", rng).splitlines()
            if s and not s.startswith("Release ")
        ]
        body = "### Changed\n" + "\n".join(f"- {s}" for s in subjects) + "\n"
        first = re.search(r"^## \[", text, re.M)
        insert_at = first.start() if first else len(text)
        text = text[:insert_at] + f"{heading}\n\n{body}\n" + text[insert_at:]
    path.write_text(text, encoding="utf-8", newline="\n")


def main() -> None:
    parser = argparse.ArgumentParser()
    parser.add_argument("command", choices=["check", "bump"])
    parser.add_argument("--dry-run", action="store_true", help="bump: print the version only")
    args = parser.parse_args()

    if args.command == "check":
        release, reason = check()
        print(f"release={'true' if release else 'false'}")
        print(f"reason={reason}")
        return

    old = read_version()
    new = next_version(old, head_message())
    if not args.dry_run:
        tag = last_tag()
        set_cargo_versions(old, new)
        date_changelog(new, tag)
    print(f"version={new}")
    print(f"tag=v{new}")


if __name__ == "__main__":
    main()
