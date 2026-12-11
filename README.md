<div align="center">

# Orchard (`wsm-rs`)

### macOS Subsystem for Windows and Linux

**Run macOS applications directly on your Windows or Linux desktop with hardware-accelerated Metal 3 (`reims-vgpu`) and seamless native app windows.**

[![CI](https://github.com/ChristopherVR/wsm-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/ChristopherVR/wsm-rs/actions/workflows/ci.yml)
[![Release](https://github.com/ChristopherVR/wsm-rs/actions/workflows/release.yml/badge.svg)](https://github.com/ChristopherVR/wsm-rs/actions/workflows/release.yml)
[![Rust](https://img.shields.io/badge/rust-1.88%2B%20(2024)-orange.svg)](https://www.rust-lang.org)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux-blue.svg)](#requirements)
[![Hypervisor](https://img.shields.io/badge/hypervisor-WHPX%20%7C%20KVM-green.svg)](#architecture)
[![GPU](https://img.shields.io/badge/vGPU-Metal%203%20%2F%20Vulkan-red.svg)](#benchmarks)
[![License](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-lightgrey.svg)](#license)

<p>
<a href="https://christophervr.github.io/wsm-rs/"><b>Documentation</b></a> ·
<a href="#quick-start"><b>Install</b></a> ·
<a href="#see-it-in-action"><b>Demos</b></a> ·
<a href="#project-status"><b>Status</b></a> ·
<a href="#requirements"><b>Requirements</b></a> ·
<a href="#cli-reference"><b>CLI Reference</b></a> ·
<a href="https://github.com/ChristopherVR/wsm-rs/releases/latest"><b>Download</b></a> ·
<a href="CHANGELOG.md"><b>Changelog</b></a>
</p>

</div>

> [!WARNING]
> **Active Early Development:** Orchard (`wsm-rs`) is still in active development and should be considered experimental. You may encounter bugs, missing features, or compatibility issues across different Windows, Linux, and macOS versions.

> [!IMPORTANT]
> **Not affiliated with Apple.** Orchard does not include macOS. `wsm install-os` fetches macOS directly from Apple's public recovery servers on your behalf. Apple's macOS license agreement only permits running macOS on Apple-branded hardware; you are responsible for complying with the license terms that apply to you. Apple, macOS, Safari, Xcode, Metal, and Finder are trademarks of Apple Inc.

---

Inspired by WSL/WSLg and [mxhm11cr/WSM](https://github.com/mxhm11cr/WSM), **Orchard (`wsm-rs`)** is a **macOS Subsystem** built in Rust for **Windows** and **Linux**. Rather than trapping macOS inside a full-screen VM viewer, Orchard runs macOS silently in the background and streams individual macOS applications (Safari, Xcode, Zed, VS Code, Terminal, App Store, and third-party `.app` bundles) directly onto your Windows (Win32/DWM DirectComposition) or Linux (Wayland/X11) desktop as native windows.

## Contents

- [See It in Action](#see-it-in-action): Demo videos
- [Features](#features): What Orchard does
- [Project Status](#project-status): What works on each host today
- [Requirements](#requirements): What your machine needs
- [Quick Start](#quick-start): Install, set up macOS, launch apps
- [Using wsm Like wsl](#using-wsm-like-wsl): Command mapping for WSL users
- [iOS Simulator (wsm ios)](#ios-simulator-wsm-ios): Run iPhone and iPad simulators
- [AI Agents Driving Safari (wsm mcp)](#ai-agents-driving-safari-wsm-mcp): MCP server for real Safari
- [CLI Reference](#cli-reference): Every command
- [Docker and CI Support](#docker-and-ci-support): Containers and headless CI
- [Architecture](#architecture): How it fits together
- [Benchmarks](#benchmarks): Performance numbers
- [Releases and CI](#releases-and-ci): How releases are built
- [License](#license): Licensing

---

## See It in Action

Recorded on Windows 11 with the macOS 15 VM running under WHPX. The previews play at 1.5x speed; click one for the full-length video.

### Several macOS apps side by side, VS Code included

VS Code for macOS on a folder from drive D:, a SwiftUI app built with the macOS compiler, Safari reloading a page from a dev server on Windows, and Calculator, each in its own Windows window.

[![VS Code, a SwiftUI app, Safari and Calculator as Windows windows](docs/media/showcase-apps.gif)](docs/media/showcase-apps.mp4)

### macOS apps in the Start Menu, as their own Windows windows

`wsm apps --sync-shortcuts` adds every macOS app to the Start Menu with its real icon. Opening one shows just that app as a normal Windows window (no macOS desktop around it) that moves, stacks and Alt+Tabs like any other; `wsm run` does the same from the command line.

[![Start Menu shortcuts and app windows](docs/media/start-menu-shortcuts.gif)](docs/media/start-menu-shortcuts.mp4)

### Drag and drop between Windows and macOS

Drop a file from Explorer onto a macOS app and it opens there; drag a file out of Finder and it lands in Explorer.

[![Drag and drop](docs/media/drag-and-drop.gif)](docs/media/drag-and-drop.mp4)

### WSL-style CLI

Status, host drives mounted in macOS, path translation, running Windows programs from macOS, and localhost forwarding.

[![WSL-style CLI](docs/media/wsl-style-cli.gif)](docs/media/wsl-style-cli.mp4)

### A macOS shell in your terminal

Plain `wsm` opens zsh inside macOS: run Windows programs from it, Ctrl+C works, and the terminal size follows the window.

[![macOS shell](docs/media/macos-shell.gif)](docs/media/macos-shell.mp4)

### Build a SwiftUI app from a Windows folder

The source stays on Windows; macOS compiles it and the app opens as a native window on the Windows desktop ([example](examples/hello-swiftui)).

[![Build a SwiftUI app](docs/media/build-swiftui-app.gif)](docs/media/build-swiftui-app.mp4)

### Install a `.dmg` from Windows

`wsm install` copies the disk image into macOS, installs the app, and `wsm run` opens it seamlessly.

[![Install a dmg](docs/media/install-dmg.gif)](docs/media/install-dmg.mp4)

### Test a Windows dev server in real Safari with WebDriver

`wsm safari http://localhost:3000 --webdriver` opens your local site in Safari and exposes `safaridriver` at `http://127.0.0.1:4444`, so Selenium or WebdriverIO tests run from Windows.

[![Safari WebDriver](docs/media/safari-webdriver.gif)](docs/media/safari-webdriver.mp4)

### Let an AI agent drive real Safari

`wsm mcp` is an MCP server with the playwright-mcp tool set, backed by Safari in macOS ([example](examples/mcp-safari)).

[![MCP Safari](docs/media/mcp-safari.gif)](docs/media/mcp-safari.mp4)

---

## Features

- **True Subsystem Experience (Windows)**: Individual macOS app windows stream directly to Windows (Win32 / D3D11 / DirectComposition) with rounded corners, native move/resize, and a hover macOS menu bar strip. On Linux, the same seamless windows run on Wayland and X11 (see [Project Status](#project-status) for the remaining differences).
- **Native WHPX + `reims-vgpu` Metal 3 (60 Hz)**: When the third-party `reims-vgpu` QEMU device is installed, macOS gets hardware-accelerated Metal 3 over host Vulkan GPUs (e.g. NVIDIA RTX / AMD Radeon) with 60 Hz display refresh, native audio (`virtio-sound-pci`), and GPU-accelerated Safari, Zed (GPUI Metal 3), and VS Code.
- **Native Launcher & Explorer Integration**: Extracts `.icns` artwork into Windows `.ico` Start Menu launchers and Linux `.desktop` entries, plus HKCU Explorer context menus (`wsm register-shell`).
- **First-Class Apple Package Support**: Inspects and installs `.dmg` (UDIF `koly` verified), `.pkg` (XAR verified), `.app`, `.zip`, and `.xip` packages with quarantine stripping, `lipo` architecture checks, and automated Xcode first-launch setup (`wsm install`).
- **Seamless Safari & WebKit Testing + Built-in MCP Server**: Dedicated `wsm safari <url> [--webdriver]` command AND a native `wsm mcp` stdio server with 50 `@playwright/mcp`-compatible tools driving real Apple Safari 18.6+ via `safaridriver`.
- **Host Drives & `wslpath`-Style Paths**: `wsmd` serves every host drive (Windows `C:`, `D:`, ... or Linux `/`) plus configured shared folders over a loopback-only, token-protected WebDAV bridge that macOS mounts at `/Volumes/Host` (`/Volumes/Host/C/Users/...`). `wsm path` translates paths both ways, and two-way drag and drop plus loop-free clipboard sync are built in.
- **Idle Auto-Pause**: Pauses the background macOS VM only when nothing is using it: no open app windows, viewer, shell, running command, or WebDriver session. It never pauses while macOS is still booting or installing, so it stops consuming host CPU without freezing your work.
- **Docker & CI Support**: Linux container image ([Dockerfile](Dockerfile) + [docker-compose.yml](docker-compose.yml)) that packages `wsm`, `wsmd`, QEMU, and OVMF. The default compose service runs the simulator backend as a smoke test; see [Docker and CI Support](#docker-and-ci-support).

---

## Project Status

What works today, and what does not yet, so you know what to expect:

| Area | Windows host | Linux host |
|---|---|---|
| Background macOS VM, start / stop / pause / resume | Working: QEMU in WSL 2 with KVM, or the `reims-vgpu` runtime on WHPX. Stock QEMU on WHPX does not boot macOS | Working (QEMU + KVM) |
| Fresh install (`wsm install-os`): recovery download, disk, OpenCore boot image built from the official OpenCorePkg release | Working (macOS 15 verified booting from the generated image) | Working |
| Seamless per-app macOS windows (`wsm run`, `wsm safari`) | Working (Win32 + DirectComposition, rounded corners) | Working (Wayland and X11 via winit). Rounded corners on Wayland, and on X11 when a compositing manager runs; menus and context menus are their own surfaces and can extend past the window at any output scale (Wayland: integer scales via buffer scale, fractional scales via `wp_viewporter`; compositors without those protocols clip them to the window); dropping files in and dragging files out of macOS work on Wayland and X11 (X11 drag-out offers `text/uri-list` over XDND; no drag preview image on either) |
| Full desktop viewer (`wsm view`) | Working | Working |
| Inline macOS shell (`wsm shell`, plain `wsm`) | Working (raw mode, resize, Ctrl+C) | Working (raw mode, resize, Ctrl+C) |
| Start Menu / XDG launchers with app icons (`wsm apps --sync-shortcuts`, `wsm shortcut`) | Working | Working |
| Safari WebDriver + MCP server (`wsm safari --webdriver`, `wsm mcp`) | Working | Working |
| Host drives at `/Volumes/Host` (mounted automatically), `wsm install` file transfer, drag and drop | Working (host bridge built into `wsmd`); edits made on the host are visible in macOS right away | Working |
| Building macOS apps (Swift, SwiftUI, Command Line Tools) | Working (`examples/hello-swiftui`: about 3 s per build from a host folder) | Same |
| Full Xcode | `wsm install Xcode_<version>.xip` installs it and runs its first-launch setup; Xcode itself needs an Apple ID to download and has not been verified end to end yet | Same |
| iOS Simulator (`wsm ios`) | Built in: boot a device as a native window, open URLs in Mobile Safari, install and launch simulator builds, screenshots. Needs full Xcode plus an iOS runtime (`wsm ios setup`); not yet verified end to end because Xcode needs an Apple ID download | Same |
| macOS versions | 12 Monterey through 26 Tahoe. **macOS 27 and later cannot be installed directly**: they require Apple silicon, and Orchard runs an Intel (x86_64) Mac (an [experimental conversion](https://christophervr.github.io/wsm-rs/install/macos-27/) exists on Windows with reims-vgpu) | Same |
| WSL-style CLI (`wsm <cmd>`, `-d`, `-u`, `--cd`, `--list`, `--export/--import`, `--shutdown`) | Working | Working |
| Localhost forwarding (macOS servers on host `localhost`) | Working | Working |
| Interop (run host programs from macOS) | Working, on by default like WSL (`[interop] enabled = false` turns it off) | Same |
| Idle auto-pause | Pauses vCPUs only when macOS is idle (no windows, shells, commands, or WebDriver sessions); memory is **not** reclaimed (macOS has no VirtIO balloon driver) | Same |
| Metal acceleration | Provided by the third-party `reims-vgpu` QEMU device when installed | Same |

---

## Requirements

### Both Hosts
- **Apple SMC key**, saved locally (read from any Intel Mac, or see the guide for other sources) (see [docs/apple-smc-key.md](docs/apple-smc-key.md))

### Windows Requirements
- **OS**: 64-bit Windows 10 (21H2 or newer) or Windows 11
- **Virtualization**: Intel VT-x / AMD-V enabled in BIOS
- **Memory**: 8 GB RAM minimum (16 GB+ recommended for Xcode / multi-app workflows)
- **Graphics**: Vulkan-capable GPU with current drivers (`vulkan-1.dll`)
- **macOS runtime**, one of:
  - **WSL 2 with QEMU and KVM** (free): `wsl --install`, then `sudo apt install qemu-system-x86` inside WSL. Orchard runs QEMU in the default WSL distribution.
  - the third-party **`reims-vgpu`** runtime (its own QEMU on Windows Hypervisor Platform, with Metal 3 GPU acceleration), installed separately.
  - Stock QEMU on Windows Hypervisor Platform does not boot macOS, so it is not an option on its own.
- **QEMU for Windows** (installed by the installer with `winget`): still needed for `qemu-img` and the UEFI firmware. Orchard does not include QEMU.

### Linux Requirements
- **OS**: 64-bit Linux kernel with **KVM** (`/dev/kvm`) and optional `vhost-vsock` (`/dev/vhost-vsock`)
- **Distribution**: glibc 2.35 or newer (Ubuntu 22.04+, Debian 12+, Fedora 36+ and similar)
- **Display & Audio**: Wayland (`xdg-shell`) or X11, plus PipeWire or PulseAudio
- **Memory**: 8 GB RAM minimum (16 GB+ recommended)
- **Graphics**: Vulkan-capable GPU (`libvulkan.so.1` / Mesa or vendor ICD)
- **Runtime**: QEMU x86_64 (`qemu-system-x86_64`) and OVMF firmware from your distribution (see [Install](#1-install-wsm-onto-your-path))

---

## Quick Start

### 1. Install `wsm` onto your `PATH`

#### Windows (PowerShell)

```powershell
irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1 | iex
```

Installs `wsm` and `wsmd` into `%LOCALAPPDATA%\wsm-rs\bin` and adds that folder to your user `PATH`. If QEMU is not installed yet, it installs the official [QEMU for Windows](https://qemu.weilnetz.de/w64/) build with `winget` (Windows asks for permission once); its UEFI firmware comes with it. Orchard itself does not include QEMU. To skip the QEMU step, add `-NoQemu`:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1))) -NoQemu
```

macOS itself runs through QEMU inside WSL 2 with KVM, or through the optional `reims-vgpu` runtime. Stock QEMU on Windows Hypervisor Platform does not boot macOS. Without `reims-vgpu`, set up WSL 2 once:

```powershell
wsl --install
wsl -e sudo apt install qemu-system-x86
```

Orchard enables `kvm.ignore_msrs` and `/dev/kvm` access in WSL itself. The installer prints this guidance when neither runtime is present.

No script needed: download `orchard-windows-x64.zip` from the [latest release](https://github.com/ChristopherVR/wsm-rs/releases/latest), extract it and **double-click `wsm.exe`** (or run `.\wsm.exe self install`). It does the same steps with the files you downloaded. `install.ps1` is in the zip too.

#### Linux (Bash)

```bash
curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash
```

Installs `wsm` and `wsmd` into `~/.local/bin` and adds it to your shell `PATH`. QEMU and the OVMF UEFI firmware come from your distribution; the installer prints the exact command if they are missing:

| Distribution | Command |
|---|---|
| Ubuntu, Debian | `sudo apt install qemu-system-x86 qemu-utils ovmf` |
| Fedora | `sudo dnf install qemu-system-x86 qemu-img edk2-ovmf` |
| Arch | `sudo pacman -S qemu-desktop edk2-ovmf` |
| openSUSE | `sudo zypper install qemu-x86 qemu-tools qemu-ovmf-x86_64` |

#### Package managers

| Package manager | Host | Command |
|---|---|---|
| winget | Windows | `winget install ChristopherVR.Orchard` (pending approval in [microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs)) |
| Scoop | Windows | `scoop bucket add orchard https://github.com/ChristopherVR/scoop-orchard`, then `scoop install orchard/orchard` (add QEMU with `scoop install main/qemu`) |
| Chocolatey | Windows | `choco install orchard` (pending the first moderated publish on community.chocolatey.org) |
| Homebrew | Linux | `brew install ChristopherVR/orchard/orchard` (OVMF still comes from your distribution, see the table above) |

winget and Chocolatey install QEMU for Windows as a dependency, Homebrew installs its own `qemu`. Details: [Install with a package manager](https://christophervr.github.io/wsm-rs/install/install/#install-with-a-package-manager).

#### Manual download

Every [release](https://github.com/ChristopherVR/wsm-rs/releases/latest) has one archive per platform; its notes explain which file is which:

| File | Contents |
|---|---|
| `orchard-windows-x64.zip` | Windows x64: `wsm.exe`, `wsmd.exe` and `install.ps1`. Double-click `wsm.exe` to install. Needs [QEMU for Windows](https://qemu.weilnetz.de/w64/) installed to its default folder (`winget install SoftwareFreedomConservancy.QEMU`). |
| `orchard-linux-x64.tar.gz` | Linux x86_64, `wsm` and `wsmd`. Install with `./wsm self install`. |

#### Install from Source with Cargo (Windows or Linux)

If you have the [Rust toolchain](https://rustup.rs/) installed, `cargo install` puts `wsm` and `wsmd` straight into `~/.cargo/bin` (already on your `PATH`):

```bash
git clone https://github.com/ChristopherVR/wsm-rs.git
cd wsm-rs
cargo install --path crates/wsm-cli
cargo install --path crates/wsm-daemon
```

Verify `wsm` is on your `PATH`:

```bash
wsm --version
```

---

### 2. Check Host Readiness

```bash
wsm doctor
```

Verifies Windows Hypervisor Platform (`WHPX`) or Linux `KVM`, Vulkan GPU loader and API version, `reims-vgpu` Metal 3 readiness, QEMU discovery, display server, audio backend, and recommended vCPU/RAM allocation.

---

### 3. Set Up macOS (One-Step Managed Setup)

macOS only boots when the virtual SMC returns Apple's 64-character SMC key. Orchard does not ship it: get it once (from any Intel Mac, or from the public sources the guide lists if you have no Mac) and save it in `apple-smc-key.txt` next to `wsm.toml` (or set `WSM_APPLE_SMC_KEY`). [docs/apple-smc-key.md](docs/apple-smc-key.md) shows where to find it and where to put it; `wsm doctor` confirms it is right.

Orchard includes a built-in Apple Recovery downloader (`osrecovery.apple.com`). The OpenCore boot loader is downloaded from the official [OpenCorePkg](https://github.com/acidanthera/OpenCorePkg) release and its boot image is built on your machine:

```bash
# Download macOS Tahoe from Apple and install it unattended: erases the virtual disk, runs
# Apple's installer, creates the `orchard` account (automatic login) and orchard-agent.
# It asks you to accept Apple's macOS licence first; takes about 1 to 2 hours.
wsm install-os

# Or pick a release and disk size; --accept-macos-license for scripts, --manual to click through it yourself
wsm install-os --macos sequoia --disk-gb 120

# Watch it from another terminal, or redo only the account and agent setup later
wsm status
wsm repair

# Optional: disable background macOS bloat daemons and Spotlight indexing for lower idle CPU
wsm trim
```

Power users can also bring their own recovery DMG, disk image, QEMU binary, or firmware:

```bash
wsm setup --recovery-dmg ./MyRecovery.dmg --disk-image ./macos.qcow2 --qemu /usr/bin/qemu-system-x86_64
```

---

### 4. Start macOS & Launch Apps Seamlessly

```bash
# Boot macOS in the background (auto-starts wsmd if needed)
wsm start

# Open Safari seamlessly on your Windows/Linux desktop pointed at your local dev server
wsm run safari http://localhost:3000
# Or use the dedicated Safari command (supports --webdriver for Selenium/WebDriver on :4444)
wsm safari http://localhost:3000 --webdriver

# Open an inline macOS zsh shell right inside your current terminal (WSL-style)
wsm shell

# List installed macOS apps and sync native Windows Start Menu / Linux .desktop shortcuts
wsm apps --sync-shortcuts

# Install any .dmg, .pkg, .app, .zip, or .xip directly into macOS from your host
wsm install ./MyApp.dmg

# Register right-click Explorer context menus on Windows for .dmg, .pkg, and .app
wsm register-shell

# Manage VM resources, compact disk space, or upgrade macOS in-place (e.g. macOS 26 Tahoe)
wsm resources --cpus 8 --memory 16384 --resolution 1920x1080
wsm compact
wsm upgrade-macos --version 26.7.3 --fetch
```

When nothing is using macOS (no app windows, shells, commands, or WebDriver sessions), `wsmd` automatically pauses the VM so it stops using host CPU. Any `wsm` command that needs macOS wakes it back up. (Paused guest memory stays allocated: macOS ships no VirtIO balloon driver, so RAM cannot be returned to the host while macOS is running.)

### 5. Install the In-Guest Agent (`orchard-agent`)

`orchard-agent` is the small helper inside macOS that runs commands, reports windows, and mounts your host drives. It needs the Xcode Command Line Tools (`xcode-select --install` in macOS Terminal).

```bash
# First install: stage the agent on the host bridge, then paste the printed one-liner into macOS Terminal
wsm agent bootstrap

# Later updates (after upgrading wsm), done entirely from the host:
wsm agent install          # same as `wsm --update`
wsm agent status
```

Right after installing, macOS asks whether the agent may use your host drives and your Desktop, Documents and Downloads folders. `wsm agent install` opens the macOS desktop for you; click **Allow** on each prompt. The agent is signed with a certificate created on (and never leaving) your Mac, so macOS remembers the answers across agent updates and asks only once.

---

## Using `wsm` Like `wsl`

`wsm` accepts the same command shapes as `wsl.exe`, so scripts and muscle memory carry over:

| WSL | Orchard | What it does |
|---|---|---|
| `wsl` | `wsm` | Interactive macOS shell in this terminal |
| `wsl ls -la` / `wsl -- ls` / `wsl -e ls` | `wsm ls -la` / `wsm -- ls` / `wsm -e ls` | Run a macOS program (exit code and output pass through) |
| `wsl --cd C:\src` | `wsm --cd C:\src` | Start in a host folder (translated to `/Volumes/Host/C/src`); by default `wsm <cmd>` starts in your current host folder |
| `wsl -u root` | `wsm -u root` | Run as another macOS user (via `sudo -n`) |
| `wsl -l -v` / `--running` / `-o` | `wsm -l -v` / `--running` / `-o` | List instances / running instances / installable macOS releases |
| `wsl -d <distro>` | `wsm -d <instance>` | Use another macOS instance |
| `wsl --install` | `wsm --install` | Download macOS from Apple and set up the VM |
| `wsl --shutdown` / `-t <distro>` | `wsm --shutdown` / `-t <instance>` | Stop every instance / stop one |
| `wsl --export <d> <file>` / `--import <d> <dir> <file>` | `wsm --export <i> <file>` / `--import <i> <dir> <file> [--in-place]` | Back up or clone an instance (`.tar`, or a bare `.qcow2`) |
| `wsl --unregister <d>` / `-s <d>` | `wsm --unregister <i>` / `-s <i>` | Delete an instance and its disk / set the default |
| `wsl --mount` / `--status` / `--update` | `wsm --mount` / `--status` / `--update` | Mount host drives / VM status / update the in-guest agent |
| `.wslconfig` / `wsl.conf` | `wsm.toml` | VM resources, networking, interop, automount (`wsm init` writes it) |
| `[automount]` | `[automount] enabled = true` (default) | Host drives are mounted at `/Volumes/Host/<drive>` whenever macOS starts |
| `localhostForwarding` | `[vm] localhost_forwarding = true` (default) | A server listening in macOS is reachable at the same port on host `localhost`; ports already used on the host are skipped |
| Interop (`notepad.exe` from Linux) | `notepad.exe` / `wsmhost <program>` in macOS | Runs host programs from macOS, in the matching host folder, with stdin/stdout/exit code. On by default, as in WSL. Any macOS software can then run host programs as you; turn it off with `[interop] enabled = false` |

Each imported instance gets its own disk, `wsm.toml`, and block of loopback ports, so several macOS instances can run side by side.

---

## iOS Simulator (`wsm ios`)

Test iPhone and iPad apps and Mobile Safari from Windows or Linux. The Simulator ships with full Xcode, so install Xcode first (`wsm install Xcode_<version>.xip`, downloaded from [developer.apple.com](https://developer.apple.com/download/all/) with your Apple ID).

```bash
wsm ios setup                     # check Xcode, download the iOS runtime if missing (~8 GB)
wsm ios list                      # available devices
wsm ios boot                      # boot an iPhone on the newest iOS, shown as a native window
wsm ios boot "iPad Pro"           # or pick a device by (partial) name or UDID
wsm ios open http://localhost:3000   # Mobile Safari; host dev servers are forwarded automatically
wsm ios install build/MyApp.app   # install a simulator build from a host folder
wsm ios launch com.example.MyApp
wsm ios screenshot shot.png       # saved on the host
wsm ios shutdown
```

`wsm ios boot` also applies `wsm sim-tune` (no bezel, reduced motion and transparency), which keeps the Simulator responsive on a virtual GPU.

---

## AI Agents Driving Safari (`wsm mcp`)

Orchard includes a built-in, zero-dependency stdio MCP server (`wsm mcp`) with **50 `@playwright/mcp`-compatible tools** driving **real Apple `Safari.app`** via `safaridriver` (automatically waking macOS, bootstrapping `safaridriver` + port forwarding, and exposing `localhost:<port>` dev servers).

Add Orchard to any MCP client (Claude Code, Cursor, VS Code, Antigravity). For Claude Code:

```bash
claude mcp add orchard-safari -- wsm mcp
```

Or add it to the client's JSON configuration:

```json
{
  "mcpServers": {
    "orchard-safari": {
      "command": "wsm",
      "args": ["mcp"]
    }
  }
}
```

One-time macOS setup inside Safari: open **Safari -> Settings -> Developer** and enable **Allow remote automation**.

Server options:
- `--webdriver-url <URL>`: WebDriver endpoint (default `http://127.0.0.1:4444`, forwarded from macOS `safaridriver`).
- `--output-dir <DIR>`: where screenshots, PDFs, and saved snapshots go (default `<temp>/wsm-mcp-output`). File names requested by the MCP client are confined to this directory, so a page under test cannot steer the agent into writing elsewhere on the host.
- `browser_file_upload` accepts host paths: each file is copied into macOS (via the host bridge) before it is handed to Safari.

The first tool call boots or resumes macOS if needed, which can take a few minutes from a cold start. Start the VM ahead of time with `wsm start` if your MCP client has a short tool timeout.

Supported tool groups:
- **Navigation & Tabs**: `browser_navigate`, `browser_navigate_back`, `browser_tabs`, `browser_resize`, `browser_wait_for`, `browser_close`
- **Accessibility Snapshots & Media**: `browser_snapshot` (YAML ARIA tree with `[ref=eN]` handles and optional `[box=x,y,w,h]`), `browser_take_screenshot` (inline PNG), `browser_pdf_save`, `browser_console_messages`, `browser_network_requests`, `browser_evaluate`
- **Interaction**: `browser_click`, `browser_type`, `browser_fill_form`, `browser_select_option`, `browser_hover`, `browser_drag`, `browser_press_key`, `browser_handle_dialog`, `browser_file_upload`
- **Vision / Coordinate Mouse**: `browser_mouse_move_xy`, `browser_mouse_click_xy`, `browser_mouse_down`, `browser_mouse_up`, `browser_mouse_drag_xy`, `browser_mouse_wheel`
- **Storage & Verification**: `browser_cookie_*`, `browser_localstorage_*`, `browser_sessionstorage_*`, `browser_verify_element_visible`, `browser_verify_text_visible`, `browser_verify_value`, `browser_verify_list_visible`, `browser_highlight`, `browser_hide_highlight`, `browser_generate_locator`, `browser_emulate_media`

---

## CLI Reference

```text
wsm doctor                                       Diagnose WHPX/KVM, Vulkan, reims-vgpu Metal 3, and QEMU readiness
wsm install-os [--macos tahoe|sequoia|...]       First install: download macOS from Apple, create the disk, build OpenCore, boot the installer
wsm setup [--download] [--rebuild-opencore]      Write wsm.toml, download the recovery image only, or rebuild the OpenCore image
wsm start | stop | pause | resume                Manage the background macOS runtime via wsmd
wsm status [--json]                              VM state, resources, agent and integration settings (`wsm --status`)
wsm list | shutdown | export | import            WSL-style instance management (`-l -v`, `--shutdown`, `--export`, `--import`)
wsm unregister <i> [--yes] | set-default <i>     Delete an instance / make it the default (`--unregister`, `-s`)
wsm agent install | status | bootstrap           Install, inspect or first-time bootstrap orchard-agent (`wsm --update`)
wsm mount-host                                   Mount host drives at /Volumes/Host now (normally automatic)
wsm view                                         Open the full macOS desktop viewer
wsm run <app|dmg|pkg|bundle-id> [args...]        Launch a macOS app seamlessly (auto-resumes & waits past boot)
wsm safari [url] [--webdriver]                   Launch Safari for WebKit testing (+ optional safaridriver :4444)
wsm mcp [--webdriver-url URL] [--output-dir DIR] Start Playwright-MCP-compatible stdio MCP server for real Safari
wsm shell [--gui]                                Open an inline macOS zsh shell (or seamless Terminal.app with --gui)
wsm apps [--sync-shortcuts]                      List installed macOS apps & sync Start Menu / .desktop launchers
wsm install <file.dmg|pkg|app|zip|xip>           Install Apple packages into macOS (incl. Xcode first-launch)
wsm exec [-u USER] [--cd DIR] -- <cmd> [args]    Execute a command inside macOS (also plain `wsm <cmd>`)
wsm path <path> [--to-host]                      Translate Windows/Linux <-> macOS paths (wslpath-style)
wsm resources [--cpus N] [--memory MiB] [--resolution WxH] [--ui-scale S]
                                                 Inspect or update VM vCPUs, RAM, display resolution, and UI scale
wsm trim [--force]                               Disable background macOS bloat daemons & Spotlight
wsm ios setup | list | boot [device] | open <url> | install <app> | launch <id> | screenshot [file] | shutdown
                                                 Run the iOS Simulator (needs full Xcode) as a native window
wsm sim-tune                                     Optimize iOS Simulator / CoreSimulator for vGPU
wsm autologin --user <u> --password <p>          Configure hands-free macOS automatic login (kcpassword)
wsm register-shell                               Register Windows Explorer context menus for .dmg/.pkg/.app
wsm compact                                      Reclaim unused blocks from macos.qcow2
wsm upgrade-macos [--version X] [--fetch]        Upgrade macOS in-place (e.g. macOS 26 Tahoe)
wsm vm-cmd                                       Print the exact configured QEMU WHPX/KVM command line
wsm diagnostics                                  Generate a redacted diagnostics bundle for troubleshooting
wsm gpu info | bench                             Inspect Vulkan vGPU & run multi-threaded benchmarks
wsm bench-apps [dir] [--frames N]                Benchmark real .dmg/.pkg/.app packages + Safari
```

---

## Docker and CI Support

Docker packages the **Orchard subsystem runtime** (`wsmd`, `wsm`, QEMU x86_64, OVMF, Vulkan ICDs) for reproducible Linux desktops and CI/CD runners. The default compose service runs the in-process **simulator** backend as a smoke test of the control plane; running a real macOS guest in the container requires `/dev/kvm`, a provisioned disk image, and removing `--simulator` from the compose `command`:

```bash
docker compose up --build
```

- **Linux hosts & CI runners**: Passes `/dev/kvm`, `/dev/dri` (Vulkan GPU), and `/tmp/.X11-unix` / Wayland sockets into the container via [docker-compose.yml](docker-compose.yml).
- **Windows hosts**: Use native `wsm.exe` / `wsmd.exe` for the lowest-latency Win32/DWM seamless desktop experience (macOS runs in WSL 2 QEMU with KVM, or on `reims-vgpu`).

---

## Architecture

```mermaid
flowchart LR
    subgraph Host["Windows (WHPX / Win32 / DirectComposition / WASAPI) or Linux (KVM / Wayland / PipeWire)"]
        CLI["wsm CLI & Native Viewer"] -->|JSON-line RPC| Daemon["wsmd (Async Tokio Daemon)"]
        Daemon --> Hypervisor["wsm-hypervisor (QEMU + reims-vgpu + QMP)"]
        Daemon --> Compositor["wsm-compositor (Win32 / Wayland / X11)"]
        Daemon --> VGPU["wsm-gpu (Rayon MSL->SPIR-V + 64x64 Tile Engine)"]
        Daemon --> Integration["wsm-integration (Shortcuts, Clipboard, Audio, FS, .dmg/.pkg)"]
    end

    subgraph Guest["macOS Guest Runtime (OpenCore + OVMF + reims-vgpu Metal 3)"]
        Agent["orchard-agent / wsm-agent"]
        Apps["Safari / Xcode / Zed / VS Code / Terminal"]
        SafariDriver["safaridriver (:4444)"]
        Agent <--> Apps
    end

    Daemon <==>|"WSM1 Binary Protocol (CRC32 + LZ4) + VNC/RFB + SHM"| Agent
    CLI -.->|"WebDriver http://127.0.0.1:4444"| SafariDriver
```

---

## Benchmarks

Measured with `cargo build --release` on Windows 11 Pro N (AMD Ryzen 7 9800X3D, 16 logical CPUs, WHPX Ready, NVIDIA GeForce RTX 5080, Vulkan 1.4.341).

> [!NOTE]
> These are **host-side micro-benchmarks** of Orchard's own code paths using synthetic frames and the simulator backend. They are not end-to-end macOS app performance numbers. The MSL -> SPIR-V row measures the shader reflection and SPIR-V module scaffolding stage only; Metal shader execution in the guest is handled by `reims-vgpu`.

### 1. Package Inspection & Frame Pipeline Benchmark (`wsm bench-apps`)

Real `.dmg` files are inspected on the host; app launches and frames run on the in-process simulator, so the launch and FPS rows measure Orchard's own pipeline, not real macOS apps.

| Metric | Result |
|---|---|
| **Real macOS Packages Verified** | `Alacritty-v0.17.0.dmg` (5.85 MiB), `Rectangle2.0.5.dmg` (4.71 MiB), `Stats.dmg` (8.42 MiB) - all UDIF `koly` trailers VALID |
| **Total Package Inspection Time** | **0.50 ms** |
| **Install Dispatch Time** | **0.20 ms** |
| **Multi-App Launch (Safari + 3 Apps, simulated guest)** | **118.94 ms** (4 simulated windows) |
| **Multi-Window Frame Throughput** | **480 frames (1280x800) in 200.27 ms -> 2,397 aggregate FPS** |
| **Wire Bandwidth Reduction** | **1,875.00 MiB raw -> 3.36 MiB LZ4 + dirty-tile (558.7x reduction)** |

### 2. Multi-Threaded GPU & 1080p / 4K Tile Compositor Benchmark (`wsm gpu bench`)

| Workload | Threads | Cold / Full | Warm / Dirty Update | Bandwidth Saved |
|---|---|---|---|---|
| **MSL -> SPIR-V 1.5 (512 shaders)** | 8 (`rayon`) | **0.72 ms** (~713k shaders/sec) | **0.05 ms** (SHA-256 cache) | - |
| **1080p Surface (510 tiles, 7.91 MiB)** | 16 (`rayon`) | **1.14 ms** | **0.13 ms diff + 0.22 ms LZ4** | **96.4%** (2,461 B wire) |
| **4K Surface (2040 tiles, 31.64 MiB)** | 16 (`rayon`) | **3.21 ms** | **0.47 ms diff + 0.28 ms LZ4** | **99.1%** (2,461 B wire) |

---

## Releases and CI

- **CI ([.github/workflows/ci.yml](.github/workflows/ci.yml))** runs on every push and pull request, on `windows-latest` and `ubuntu-latest`: style checks, `cargo test --workspace`, `cargo clippy --workspace --all-targets` (`-D clippy::correctness`), release builds, `wsm doctor` and `wsm gpu bench`.
- **Release ([.github/workflows/release.yml](.github/workflows/release.yml))** runs when a `v*` tag is pushed. It builds the downloads listed under [Manual download](#manual-download), `install.ps1` / `install.sh`, `SHA256SUMS.txt`, and the GHCR Docker image. The release notes come from this version's section in [CHANGELOG.md](CHANGELOG.md) followed by the install guide in [.github/release-notes.md](.github/release-notes.md).

To publish a release, add a section for the version to `CHANGELOG.md`, bump `version` in `Cargo.toml`, then:

```bash
git tag v0.1.2
git push origin v0.1.2
```

---

## License

Dual-licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

Orchard is inspired by [mxhm11cr/WSM](https://github.com/mxhm11cr/WSM) (Apache-2.0). Release downloads contain only Orchard's own code. QEMU, the UEFI firmware and OpenCore are installed from their publishers (your distribution, the QEMU for Windows build, and the OpenCorePkg release) and are not redistributed by Orchard. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
