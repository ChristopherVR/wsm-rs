# Changelog

All notable changes to Orchard. The release workflow copies the section for each version
into its GitHub release notes.

## [Unreleased]

### Security
- QEMU's QMP monitor no longer listens on TCP `127.0.0.1:47902`. QMP has no authentication and can run host commands, and a web page could reach a loopback TCP port. It is now an AF_UNIX socket in a folder only your account can open (`run/qmp-<port>.sock` in the data folder). With the WSL 2 KVM backend the socket is in your WSL home and `wsmd` reaches it through `wsl.exe` with `socat` or `python3`. On Windows this needs Windows 10 1803 or later and QEMU 7.2 or later. `qmp_addr = "tcp:..."` restores the old behavior.
- The `wsmd` control plane (`127.0.0.1:47900`) now requires every request to be signed with a per-user secret (`control-token` in the data folder, readable only by you). Other local accounts and web pages can no longer start, stop or run commands in macOS through it, and HTTP requests get no answer. `wsm` and `wsmd` must run as the same user; after updating, run `wsm --shutdown` once so an older `wsmd` is replaced.
- The Safari WebDriver relay inside macOS refuses requests from web pages (any `Origin` header, cross-site `Sec-Fetch-Site`, or a non-loopback `Host`), accepts connections only from the host forward or macOS loopback, and now lives in `~/Library/Application Support/Orchard/` instead of `/tmp`. An older relay is replaced the next time `wsm safari --webdriver` or `wsm mcp` starts WebDriver.
- orchard-agent's token-less bootstrap mode now answers only the host (`10.0.2.2`), and ends for good once a token has been installed (deleting the token file no longer reopens it). Run `wsm agent install` to update the agent.

## [0.1.4] - 2026-12-11

### Added
- `wsm self install` and `wsm self uninstall`: install the `wsm` you downloaded without a script. It copies `wsm` and `wsmd` to `%LOCALAPPDATA%\wsm-rs\bin` (or `~/.local/bin`), adds the folder to `PATH`, and on Windows installs QEMU with winget when it is missing.
- Double-clicking `wsm.exe` in Explorer runs the same install and waits for Enter before closing.
- The Windows zip now contains `install.ps1` and `INSTALL.txt`. Run from the extracted folder, `install.ps1` installs those files instead of downloading them again. The Linux archive contains `INSTALL.txt`.
- winget manifests (package `ChristopherVR.Orchard`) are generated and validated for every release.
- Screenshots and short recordings on most documentation pages: `wsm doctor`, host files and `wsm path`, interop, localhost forwarding, everyday commands, resources, GPU, devices, disk space, and a Safari WebDriver walkthrough (also in the README).
- The Apple SMC key page explains how to get the key without a Mac.

### Changed
- SMC key error messages link to the online guide.
- Recordings linked from the documentation site now open there instead of returning 404.

## [0.1.3] - 2026-12-11

### Added
- Documentation site at https://christophervr.github.io/wsm-rs/, organized like Microsoft's WSL documentation.
- Demo videos for Start Menu shortcuts with standalone macOS app windows, and for drag and drop in both directions.
- `wsm install-os` and `wsm setup` build the OpenCore boot image automatically. They download the official OpenCorePkg 1.0.8 RELEASE zip from acidanthera's GitHub (SHA-256 pinned, BSD-3-Clause), cache it in `runtime/opencore/` in the data folder, generate `config.plist` (checked with OpenCore's `ocvalidate`), and write a GPT + FAT32 boot image to `runtime/firmware/OpenCore.img`. An existing `vm.opencore_image` (for example the `reims-vgpu` one) is kept. Nothing from Apple is included.
- `wsm setup --rebuild-opencore` rebuilds the OpenCore boot image and keeps the machine's SMBIOS UUID and ROM. `wsm init --write-opencore` writes the generated `config.plist`.

### Changed
- Windows: Orchard no longer includes QEMU. The release has one Windows archive, `orchard-windows-x64.zip`, with only `wsm.exe` and `wsmd.exe`. The installer installs the official QEMU for Windows build with `winget` when it is missing, and `wsm` uses the UEFI firmware that comes with it. Release downloads now contain only Orchard's own code, so there is no separate QEMU source download any more. Earlier full archives keep working.
- `wsm --shutdown` also stops `wsmd`, like `wsl --shutdown`, so the next command reads `wsm.toml` again. Commands that change settings now say to run it.
- `wsm shortcut` puts a Desktop shortcut only with `--desktop`. Before, the flag could not be turned off.
- The installers' next steps and the docs use `wsm install-os` for the first install. `wsm setup --download` only downloads the recovery image.
- Windows: `wsm apps --sync-shortcuts` creates real Start Menu shortcuts (`.lnk`, with each app's macOS icon) in the "Orchard macOS Apps" folder, named "<App> (macOS)" so they never clash with Windows apps such as Calculator or Maps. It removes shortcuts for apps that are no longer installed. Earlier versions wrote icon-less `.cmd` files into a "WSM macOS Apps" folder, which is now removed.
- `wsm apps --sync-shortcuts` prints a one-line summary instead of the full app list.
- `wsm apps` and `wsm shortcut` resume a paused VM first, like `wsm exec`.

### Fixed
- Opening a second macOS app closed the first app's window. Bringing an app forward hid every other macOS app, including ones shown as windows on the host.
- The first click on a macOS app window could land in another macOS app. This happened when a click activated the window without Windows sending an activation message (common for windows started from a terminal), and because macOS 14 and later ignore background activation requests. The window now notices it has become the foreground window, and waits briefly for the app to come forward before passing the click on. That also fixes dragging a file out of an app window that was not focused.
- Windows: a macOS app opened from a shortcut no longer leaves a console window behind.
- Linux: openSUSE's OVMF firmware (`qemu-ovmf-x86_64`) is found automatically.
- `wsm --list --online` marked Sequoia as the default release; the default is Tahoe.
- `wsm install-os` failed with "Block node is read-only": QEMU refuses a read-only IDE disk. The raw recovery image now gets a throwaway write layer (`snapshot=on`); the file itself is never changed.
- A `wsm.toml` that left out whole sections (including `[[shared_folders]]`) failed to load. Missing sections now take their defaults.
- Windows: debug builds of `wsm` (for example `cargo run`) overflowed the stack.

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
