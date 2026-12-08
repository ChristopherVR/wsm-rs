<div align="center">

# Orchard (`wsm-rs`)

### Windows & Linux Subsystem for macOS

**Run macOS applications directly on your Windows or Linux desktop with hardware-accelerated Metal 3 (`reims-vgpu`) and seamless native app windows.**

[![CI](https://github.com/ChristopherVR/wsm-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/ChristopherVR/wsm-rs/actions/workflows/ci.yml)
[![Release](https://github.com/ChristopherVR/wsm-rs/actions/workflows/release.yml/badge.svg)](https://github.com/ChristopherVR/wsm-rs/actions/workflows/release.yml)
[![Rust](https://img.shields.io/badge/rust-1.85%2B%20(2024)-orange.svg)](https://www.rust-lang.org)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux-blue.svg)](#before-you-start)
[![Hypervisor](https://img.shields.io/badge/hypervisor-WHPX%20%7C%20KVM-green.svg)](#architecture)
[![GPU](https://img.shields.io/badge/vGPU-Metal%203%20%2F%20Vulkan-red.svg)](#benchmarks)
[![License](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-lightgrey.svg)](#license)

</div>

> [!WARNING]
> **Active Early Development:** Orchard (`wsm-rs`) is still in active development and should be considered experimental. You may encounter bugs, missing features, or compatibility issues across different Windows, Linux, and macOS versions.

---

Inspired by WSL/WSLg and [mxhm11cr/WSM](https://github.com/mxhm11cr/WSM), **Orchard (`wsm-rs`)** is a **macOS Subsystem** built in Rust for **Windows** and **Linux**. Rather than trapping macOS inside a full-screen VM viewer, Orchard runs macOS silently in the background and streams individual macOS applications (Safari, Xcode, Zed, VS Code, Terminal, App Store, and third-party `.app` bundles) directly onto your Windows (Win32/DWM DirectComposition) or Linux (Wayland/X11) desktop as native windows.

---

## Quick Start

### 1. Install `wsm` onto your `PATH`

Choose whichever install method fits your machine. All options put `wsm` (and `wsmd`) directly on your `PATH`.

#### Windows (PowerShell one-liner, recommended)

Downloads the latest GitHub Release into `%LOCALAPPDATA%\wsm-rs\bin` and adds it to your User `PATH` automatically:

```powershell
irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1 | iex
```

Need QEMU and OVMF UEFI firmware bundled too? Run the installer with `-Full`:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1))) -Full
```

#### Linux (Bash one-liner, recommended)

Downloads the latest GitHub Release into `~/.local/bin` and adds it to your shell `PATH`:

```bash
curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash
```

Pass `--full` to download the all-in-one bundle with QEMU and OVMF included:

```bash
curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash -s -- --full
```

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

Orchard includes a built-in pure-Rust Apple Recovery downloader (`osrecovery.apple.com`) and OpenCore/OVMF configurator:

```bash
# Download official macOS Sequoia recovery and configure the VM automatically
wsm setup --macos sequoia --download

# Optional: configure hands-free automatic login so macOS boots straight to ready
wsm autologin --user <your-macos-user> --password <your-password>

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
wsm resources --cpus 8 --ram-gb 16 --display 1920x1080
wsm compact
wsm upgrade-macos --version 26.7.3 --fetch
```

When you close all macOS app windows and leave Orchard idle, `wsmd` automatically pauses the VM and reclaims memory via VirtIO ballooning. Running `wsm run <app>` or `wsm start` wakes it back up automatically.

---

## Features

- **True Subsystem Experience (Windows & Linux)**: Individual macOS app windows stream directly to Windows (Win32 / D3D11 / DirectComposition) and Linux (Wayland `xdg-shell` / X11) with rounded corners, native move/resize, and hover macOS menu bar strip.
- **Native WHPX + `reims-vgpu` Metal 3 (60 Hz)**: Supports hardware-accelerated Metal 3 over host Vulkan GPUs (e.g. NVIDIA RTX / AMD Radeon) with 60 Hz display refresh, native audio (`virtio-sound-pci`), and GPU-accelerated Safari, Zed (GPUI Metal 3), and VS Code.
- **Native Launcher & Explorer Integration**: Extracts `.icns` artwork into Windows `.ico` Start Menu launchers and Linux `.desktop` entries, plus HKCU Explorer context menus (`wsm register-shell`).
- **First-Class Apple Package Support**: Inspects and installs `.dmg` (UDIF `koly` verified), `.pkg` (XAR verified), `.app`, `.zip`, and `.xip` packages with quarantine stripping, `lipo` architecture checks, and automated Xcode first-launch setup (`wsm install`).
- **Seamless Safari & WebKit Testing + Built-in MCP Server**: Dedicated `wsm safari <url> [--webdriver]` command AND a native `wsm mcp` stdio server with 50 `@playwright/mcp`-compatible tools driving real Apple Safari 18.6+ via `safaridriver`.
- **Shared Filesystem & `wslpath`-Style Bridge**: Translates host and guest paths bidirectionally via `wsm path` and supports two-way drag-and-drop plus loop-free clipboard sync.
- **Idle Auto-Pause & Memory Ballooning**: Pauses the background macOS VM when idle (while staying awake whenever any app window is open via viewer heartbeats) and reclaims RAM via VirtIO ballooning.
- **Docker & CI Support**: Reproducible Linux container image ([Dockerfile](Dockerfile) + [docker-compose.yml](docker-compose.yml)) with `/dev/kvm`, `/dev/dri` Vulkan passthrough, Wayland/X11 forwarding, and `safaridriver` on port `4444`.

---

## Before You Start

### Windows Requirements
- **OS**: 64-bit Windows 10 (21H2 or newer) or Windows 11
- **Virtualization**: Intel VT-x / AMD-V enabled in BIOS + **Windows Hypervisor Platform (WHPX)** enabled
- **Memory**: 8 GB RAM minimum (16 GB+ recommended for Xcode / multi-app workflows)
- **Graphics**: Vulkan-capable GPU with current drivers (`vulkan-1.dll`)
- **Runtime**: QEMU x86_64 (bundled via `install.ps1 -Full`, or `reims-vgpu` for Metal 3 GPU acceleration)

### Linux Requirements
- **OS**: 64-bit Linux kernel with **KVM** (`/dev/kvm`) and optional `vhost-vsock` (`/dev/vhost-vsock`)
- **Display & Audio**: Wayland (`xdg-shell`) or X11, plus PipeWire or PulseAudio
- **Memory**: 8 GB RAM minimum (16 GB+ recommended)
- **Graphics**: Vulkan-capable GPU (`libvulkan.so.1` / Mesa or vendor ICD)
- **Runtime**: QEMU x86_64 (`qemu-system-x86_64`) + OVMF firmware

---

## AI Agent Browser Automation (`wsm mcp` - Playwright MCP Parity for Real Safari)

Orchard includes a built-in, zero-dependency stdio MCP server (`wsm mcp`) with **50 `@playwright/mcp`-compatible tools** driving **real Apple `Safari.app`** via `safaridriver` (automatically waking macOS, bootstrapping `safaridriver` + port forwarding, and exposing `localhost:<port>` dev servers).

Add Orchard to any MCP client (Antigravity, Claude Code, Cursor, VS Code):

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

Supported tool groups:
- **Navigation & Tabs**: `browser_navigate`, `browser_navigate_back`, `browser_tabs`, `browser_resize`, `browser_wait_for`, `browser_close`
- **Accessibility Snapshots & Media**: `browser_snapshot` (YAML ARIA tree with `[ref=eN]` handles and optional `[box=x,y,w,h]`), `browser_take_screenshot` (inline PNG), `browser_pdf_save`, `browser_console_messages`, `browser_network_requests`, `browser_evaluate`
- **Interaction**: `browser_click`, `browser_type`, `browser_fill_form`, `browser_select_option`, `browser_hover`, `browser_drag`, `browser_press_key`, `browser_handle_dialog`, `browser_file_upload`
- **Vision / Coordinate Mouse**: `browser_mouse_move_xy`, `browser_mouse_click_xy`, `browser_mouse_down`, `browser_mouse_up`, `browser_mouse_drag_xy`, `browser_mouse_wheel`
- **Storage & Verification**: `browser_cookie_*`, `browser_localstorage_*`, `browser_sessionstorage_*`, `browser_verify_element_visible`, `browser_verify_text_visible`, `browser_verify_value`, `browser_verify_list_visible`, `browser_highlight`, `browser_hide_highlight`, `browser_generate_locator`, `browser_emulate_media`

---

## Automated Releases (CI/CD)

Orchard uses GitHub Actions for continuous verification and automated releases:

- **CI ([.github/workflows/ci.yml](.github/workflows/ci.yml))**: Runs on every push and pull request across `windows-latest` and `ubuntu-latest` (style checks, `cargo test --workspace`, `cargo clippy --workspace --all-targets` with `-D clippy::correctness`, release builds, and `wsm doctor` / `wsm gpu bench`).
- **Release ([.github/workflows/release.yml](.github/workflows/release.yml))**: Automatically builds Windows and Linux standalone binaries (`wsm`, `wsmd`), all-in-one QEMU+OVMF bundles (`.zip` / `.tar.gz`), `install.ps1` / `install.sh`, `SHA256SUMS.txt`, and the GHCR Linux KVM Docker image whenever a `v*` tag is pushed (or triggered manually via **Actions -> Release -> Run workflow**):

```bash
git tag v0.1.0
git push origin v0.1.0
```

---

## Docker and CI Support

Docker packages the **Orchard subsystem runtime** (`wsmd`, `wsm`, QEMU x86_64, OVMF, Vulkan ICDs) for reproducible Linux desktops and CI/CD runners:

```bash
docker compose up --build
```

- **Linux hosts & CI runners**: Passes `/dev/kvm`, `/dev/dri` (Vulkan GPU), and `/tmp/.X11-unix` / Wayland sockets into the container via [docker-compose.yml](docker-compose.yml).
- **Windows hosts**: Use native `wsm.exe` / `wsmd.exe` with WHPX for the lowest-latency Win32/DWM seamless desktop experience.

---

## Benchmarks

Measured with `cargo build --release` on Windows 11 Pro N (AMD Ryzen 7 9800X3D, 16 logical CPUs, WHPX Ready, NVIDIA GeForce RTX 5080, Vulkan 1.4.341).

### 1. Real macOS `.dmg` Package & Multi-Window Benchmark (`wsm bench-apps`)

| Metric | Result |
|---|---|
| **Real macOS Packages Verified** | `Alacritty-v0.17.0.dmg` (5.85 MiB), `Rectangle2.0.5.dmg` (4.71 MiB), `Stats.dmg` (8.42 MiB) - all UDIF `koly` trailers VALID |
| **Total Package Inspection Time** | **0.50 ms** |
| **Install Dispatch Time** | **0.20 ms** |
| **Multi-App Launch (Safari + 3 Apps)** | **118.94 ms** (4 active seamless windows) |
| **Multi-Window Frame Throughput** | **480 frames (1280x800) in 200.27 ms -> 2,397 aggregate FPS** |
| **Wire Bandwidth Reduction** | **1,875.00 MiB raw -> 3.36 MiB LZ4 + dirty-tile (558.7x reduction)** |

### 2. Multi-Threaded GPU & 1080p / 4K Tile Compositor Benchmark (`wsm gpu bench`)

| Workload | Threads | Cold / Full | Warm / Dirty Update | Bandwidth Saved |
|---|---|---|---|---|
| **MSL -> SPIR-V 1.5 (512 shaders)** | 8 (`rayon`) | **0.72 ms** (~713k shaders/sec) | **0.05 ms** (SHA-256 cache) | - |
| **1080p Surface (510 tiles, 7.91 MiB)** | 16 (`rayon`) | **1.14 ms** | **0.13 ms diff + 0.22 ms LZ4** | **96.4%** (2,461 B wire) |
| **4K Surface (2040 tiles, 31.64 MiB)** | 16 (`rayon`) | **3.21 ms** | **0.47 ms diff + 0.28 ms LZ4** | **99.1%** (2,461 B wire) |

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

## CLI Reference

```text
wsm doctor                                       Diagnose WHPX/KVM, Vulkan, reims-vgpu Metal 3, and QEMU readiness
wsm setup [--macos sequoia|sonoma|ventura|tahoe] One-step managed runtime setup & Apple Recovery download
wsm start | stop | pause | resume | status       Manage the background macOS runtime via wsmd
wsm view                                         Open the full macOS desktop viewer
wsm run <app|dmg|pkg|bundle-id> [args...]        Launch a macOS app seamlessly (auto-resumes & waits past boot)
wsm safari [url] [--webdriver]                   Launch Safari for WebKit testing (+ optional safaridriver :4444)
wsm mcp [--webdriver-url URL]                    Start Playwright-MCP-compatible stdio MCP server for real Safari
wsm shell [--gui]                                Open an inline macOS zsh shell (or seamless Terminal.app with --gui)
wsm apps [--sync-shortcuts]                      List installed macOS apps & sync Start Menu / .desktop launchers
wsm install <file.dmg|pkg|app|zip|xip>           Install Apple packages into macOS (incl. Xcode first-launch)
wsm exec -- <cmd> [args...]                      Execute a command inside macOS
wsm path <path> [--to-host]                      Translate Windows/Linux <-> macOS paths (wslpath-style)
wsm resources [--cpus N] [--ram-gb G]            Inspect or update VM vCPUs, RAM, display resolution, and UI scale
wsm trim [--undo]                                Disable or restore background macOS bloat daemons & Spotlight
wsm sim-tune                                     Optimize iOS Simulator / CoreSimulator for vGPU
wsm autologin --user <u> --password <p>          Configure hands-free macOS automatic login (kcpassword)
wsm register-shell [--unregister]                Register Windows Explorer context menus for .dmg/.pkg/.app
wsm compact                                      Reclaim unused blocks from macos.qcow2
wsm upgrade-macos [--version X] [--fetch]        Upgrade macOS in-place (e.g. macOS 26 Tahoe)
wsm vm-cmd                                       Print the exact configured QEMU WHPX/KVM command line
wsm diagnostics                                  Generate a redacted diagnostics bundle for troubleshooting
wsm gpu info | bench                             Inspect Vulkan vGPU & run multi-threaded benchmarks
wsm bench-apps [dir] [--frames N]                Benchmark real .dmg/.pkg/.app packages + Safari
```

---

## License

Dual-licensed under **MIT** or **Apache-2.0**.
