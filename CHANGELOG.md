# Changelog

All notable changes to Orchard. The release workflow copies the section for each version
into its GitHub release notes.

## [0.1.2] - 2026-12-11

### Changed
- Release downloads are reorganized and clearly named. There is one archive per platform, each unpacking into a single folder:
  - `orchard-windows-x64.zip`: everything included.
  - `orchard-windows-x64-no-qemu.zip`: `wsm` and `wsmd` only.
  - `orchard-linux-x64.tar.gz`.
- The Windows installer installs the complete bundle (with QEMU and UEFI firmware) by default. Pass `-NoQemu` for `wsm` and `wsmd` only. `-Full` is still accepted.
- Release notes now include installation steps, a guide to which file to download, and checksum instructions.

### Fixed
- Linux: the bundled QEMU could not start on any normal system because its shared libraries were missing, yet `wsm` preferred it over the system QEMU. Linux releases no longer bundle QEMU or OVMF. `wsm` now uses the distribution's packages and finds the distribution's OVMF firmware (Debian/Ubuntu, Fedora, Arch and openSUSE layouts). It keeps a private copy of the UEFI variable store.
- Linux: the installer no longer unpacks README, Dockerfile and runtime files into `~/.local/bin`. If QEMU or OVMF is missing, it prints the exact package install command for your distribution.

## [0.1.1] - 2026-12-10

### Fixed
- The Linux binaries now run on glibc 2.35 and newer: Ubuntu 22.04+, Debian 12+, Fedora 36+ and similar. The v0.1.0 binaries needed glibc 2.43.

## [0.1.0] - 2026-12-10

First public release.

### Added
- A background macOS VM (QEMU with WHPX on Windows, KVM on Linux) that pauses when idle and resumes on demand.
- Seamless per-app macOS windows on the Windows desktop (Win32 + DirectComposition) and on Linux (Wayland and X11), plus `wsm view` for the full desktop.
- A WSL-style CLI:
  - plain `wsm` opens a macOS shell;
  - `-d`, `-u`, `--cd`, `--list`, `--export`/`--import`, `--shutdown`;
  - `wsm path` translates paths.
- Host drives mounted automatically at `/Volumes/Host`, with host edits visible in macOS right away.
- Windows interop: run host programs from macOS (on by default).
- Localhost forwarding: dev servers on either side are reachable from the other.
- `wsm install` for `.dmg`, `.pkg`, `.app`, `.zip` and `.xip` files. Start Menu and XDG launchers with app icons.
- `wsm safari` with WebDriver on port 4444, and `wsm mcp`, an MCP server that lets AI agents drive real Safari.
- `wsm ios` for the iOS Simulator (requires full Xcode).
- `wsm setup --download` fetches macOS 12 to 26 from Apple's recovery servers and verifies the download.
