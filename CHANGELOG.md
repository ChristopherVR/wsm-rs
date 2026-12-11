# Changelog

All notable changes to Orchard. The release workflow copies the section for each version
into its GitHub release notes.

## [Unreleased]

### Added
- iPhone and iPad passthrough for Xcode and Finder: while macOS runs, `wsmd` attaches Apple devices in normal mode (`05ac:1290` to `05ac:12af`) automatically. QEMU matches them by vendor and product ID, so it follows a phone through "Trust This Computer", unlock prompts and mode switches. Identical models are told apart by USB port. Attach attempts are bounded per device (reset by replugging) and start over when QEMU restarts. New `[devices]` keys: `auto_attach_ios` (default on), `auto_attach_ios_recovery` (default off) and `keep_on_host`; `wsm devices enable ios` / `disable ios`.
- `wsm devices attach` and `detach` change the running VM right away over QMP (`device_add` / `device_del`) and still save the setting for the next start. `attach --no-save` attaches for this session only; `detach` keeps the device on the host until it is unplugged, and `detach --keep-on-host` never attaches it automatically again. Both reject malformed IDs.
- `wsm devices list` shows the USB devices QEMU can see while macOS runs, which are attached, and what is missing on the host.
- WSL2 backend: `wsmd` forwards shared iPhones, iPads and configured USB devices into WSL with `usbipd attach --wsl --auto-attach`, explains the one-time `usbipd bind`, gives devices back to Windows when macOS stops, and keeps their `/dev/bus/usb` nodes open to QEMU inside WSL.
- Linux: udev rule `99-orchard-usb.rules` (in the Linux download and printed by `wsm devices udev-rule`) so QEMU can open Apple devices.
- `wsm doctor` checks USB passthrough prerequisites: UsbDk (Windows), usbipd-win (WSL2 backend), the Apple Mobile Device Service, the Linux udev rule, a host `usbmuxd` holding the phone, and access to plugged-in Apple devices. Attach errors say what to check on each host.
- Docker: documented `/dev/bus/usb` and `device_cgroup_rules: ["c 189:* rmw"]` for phones in the container.

### Changed
- The xHCI controller has 8 USB 2 and 8 USB 3 ports (was 4 and 4 without `reims-vgpu`, 7 and 7 with it), so a phone fits next to keyboard, tablet, Bluetooth and webcam.
- USB devices on the QEMU command line get a stable id (`usb-05ac-12a8`) so they can be detached while macOS runs; duplicate and invalid IDs in `wsm.toml` are left out instead of stopping QEMU.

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
