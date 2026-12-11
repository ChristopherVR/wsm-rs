---
title: Release notes
nav_order: 22
---

# Release notes

This page summarizes each Orchard release. The full record is [CHANGELOG.md on GitHub](https://github.com/ChristopherVR/wsm-rs/blob/main/CHANGELOG.md), and the downloads, checksums (`SHA256SUMS.txt`) and, for v0.1.0 to v0.1.2, the source of the QEMU those releases bundled are on the [releases page](https://github.com/ChristopherVR/wsm-rs/releases). Each GitHub release repeats that version's changelog section, followed by installation steps.

To see which version you have, run `wsm --version`.

## 0.1.3 (2026-12-11)

**QEMU is no longer included.** Downloads contain only Orchard's own code:

| File | Contents |
|---|---|
| `orchard-windows-x64.zip` | `wsm.exe` and `wsmd.exe` |
| `orchard-linux-x64.tar.gz` | `wsm` and `wsmd` |

- The Windows installer installs the official QEMU for Windows build with `winget` when it is missing (`-NoQemu` skips this). `wsm` finds its UEFI firmware on its own. On Windows, macOS runs in QEMU inside WSL 2 with KVM, or in `reims-vgpu`; see [Install Orchard](install/install.md#windows).
- `wsm install-os` and `wsm setup` build the OpenCore boot image on your machine from the official OpenCorePkg 1.0.8 release. `wsm setup --rebuild-opencore` rebuilds it. See [The OpenCore boot image](install/install.md#the-opencore-boot-image).
- `wsm --shutdown` also stops `wsmd`, so the next command reads `wsm.toml` again. This is how configuration changes now take effect.
- `wsm shortcut` adds a Desktop shortcut only with `--desktop`.
- `wsm apps --sync-shortcuts` creates real Start Menu shortcuts with app icons in the "Orchard macOS Apps" folder.
- The documentation site is new.

**Fixed:**

- Opening a second macOS app no longer closes the first app's window, and the first click on an app window lands in that app.
- `wsm install-os` no longer fails with "Block node is read-only" when it attaches the recovery image.
- A `wsm.toml` that leaves out whole sections loads with defaults for them.
- openSUSE's OVMF firmware is found automatically.
- `wsm --list --online` marks Tahoe as the default release.
- Debug builds of `wsm` on Windows no longer overflow the stack.

## 0.1.2 (2026-12-11)

**Downloads reorganized.** Each platform now has one clearly named archive that unpacks into a single folder:

| File | Contents |
|---|---|
| `orchard-windows-x64.zip` | Everything: `wsm.exe`, `wsmd.exe`, QEMU and UEFI firmware |
| `orchard-windows-x64-no-qemu.zip` | `wsm.exe` and `wsmd.exe` only |
| `orchard-linux-x64.tar.gz` | `wsm` and `wsmd` |

- The Windows installer installs the complete bundle (with QEMU and UEFI firmware) by default. Pass `-NoQemu` for `wsm` and `wsmd` only. `-Full` is still accepted.
- Release notes include installation steps, a guide to which file to download, and checksum instructions.

**Fixed on Linux:**

- The bundled QEMU in earlier Linux archives could not start on normal systems because its shared libraries were missing, yet `wsm` preferred it over the system QEMU. Linux releases no longer bundle QEMU or OVMF. `wsm` uses your distribution's packages and finds its OVMF firmware on Debian/Ubuntu, Fedora, Arch and openSUSE, keeping a private copy of the UEFI variable store.
- The installer no longer unpacks README, Dockerfile and runtime files into `~/.local/bin`. If QEMU or OVMF is missing, it prints the package install command for your distribution. See [Linux hosts](install/linux-hosts.md).

## 0.1.1 (2026-12-10)

**Fixed:** the Linux binaries run on glibc 2.35 and newer (Ubuntu 22.04+, Debian 12+, Fedora 36+ and similar). The 0.1.0 binaries needed glibc 2.43.

## 0.1.0 (2026-12-10)

First public release. It introduced:

- a background macOS VM (QEMU with WHPX on Windows, KVM on Linux) that pauses when idle and resumes on demand;
- seamless per-app macOS windows on Windows (Win32 + DirectComposition) and Linux (Wayland and X11), plus `wsm view` for the full desktop;
- the WSL-style CLI: plain `wsm` for a macOS shell, `-d`, `-u`, `--cd`, `--list`, `--export` / `--import`, `--shutdown`, and `wsm path`;
- host drives mounted automatically at `/Volumes/Host`, with host edits visible in macOS right away;
- interop: running host programs from macOS, on by default;
- localhost forwarding in both directions;
- `wsm install` for `.dmg`, `.pkg`, `.app`, `.zip` and `.xip`, and Start Menu and XDG launchers with app icons;
- `wsm safari` with WebDriver on port 4444, and `wsm mcp`, an MCP server that lets AI agents drive real Safari;
- `wsm ios` for the iOS Simulator (requires full Xcode);
- `wsm setup --download`, which fetches macOS 12 to 26 from Apple's recovery servers and verifies the download.

## Updating

Re-run the installer for your host, or download the new archive from the [releases page](https://github.com/ChristopherVR/wsm-rs/releases/latest). Then run `wsm agent install` (or `wsm --update`) so the `orchard-agent` inside macOS matches the new `wsm`. See [Install Orchard](install/install.md).
