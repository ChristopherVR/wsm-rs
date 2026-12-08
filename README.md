<div align="center">

# Orchard (`wsm-rs`)

### Windows & Linux Subsystem for macOS

**Run macOS applications directly on your Windows or Linux desktop, with a background hardware-accelerated runtime and seamless native app windows.**

[![Rust](https://img.shields.io/badge/rust-1.85%2B%20(2024)-orange.svg)](https://www.rust-lang.org)
[![Platforms](https://img.shields.io/badge/platforms-Windows%20%7C%20Linux-blue.svg)](#before-you-start)
[![Hypervisor](https://img.shields.io/badge/hypervisor-WHPX%20%7C%20KVM-green.svg)](#architecture)
[![GPU](https://img.shields.io/badge/vGPU-Metal%20to%20Vulkan-red.svg)](#benchmarks)
[![Docker](https://img.shields.io/badge/docker-KVM%20%2B%20Vulkan-2496ED.svg)](#docker-and-ci-support)
[![License](https://img.shields.io/badge/license-MIT%20%2F%20Apache--2.0-lightgrey.svg)](#license)

</div>

> [!WARNING]
> **Active Early Development:** Orchard (`wsm-rs`) is still in active development and should be considered experimental. You may encounter bugs, missing features, or compatibility issues across different Windows, Linux, and macOS versions.

---

Inspired by WSL/WSLg and [mxhm11cr/WSM](https://github.com/mxhm11cr/WSM), **Orchard (`wsm-rs`)** is a true **macOS Subsystem** built in Rust for both **Windows** and **Linux**. Rather than trapping macOS inside a clunky full-screen virtual machine window, Orchard runs the Darwin runtime silently in the background and streams individual macOS app windows directly onto your native taskbar, dock, and desktop compositor.

It is engineered from the ground up for **multi-threaded performance**, **feature parity**, and effortless **Safari / WebKit and macOS app testing** on non-Mac hardware.

---

## Features

- **True Subsystem Experience (Windows & Linux)**: Individual macOS app windows stream directly to Windows (Win32 / DWM) and Linux (Wayland `xdg-shell` / X11) without a full macOS desktop window getting in the way.
- **Native Launcher & Icon Integration**: Automatically extracts `.icns` artwork from macOS `.app` bundles into Windows `.ico` Start Menu launchers and Linux freedesktop.org `.desktop` entries.
- **First-Class Apple Package Support**: Inspect and install `.dmg` (UDIF `koly` trailer verified), `.pkg` (XAR `xar!` verified), and `.app` (`Info.plist` XML & binary) directly from Windows or Linux.
- **Multi-Threaded Metal-to-Vulkan vGPU**: Parallel `rayon` MSL-to-SPIR-V 1.5 shader translation with a concurrent SHA-256 `DashMap` shader cache and dynamic Vulkan loader probing (`vulkan-1.dll` / `libvulkan.so.1`).
- **64x64 Dirty-Tile Compositing & LZ4 Framing**: Splits window surfaces into parallel 64x64 tiles with CRC32 diffing and automatic LZ4 compression over the `WSM1` binary protocol, cutting host-guest bandwidth by over 96%.
- **Seamless Safari & WebKit Testing**: Dedicated `wsm safari <url> [--webdriver]` command with automatic QEMU port forwarding (`127.0.0.1:4444 -> guest:4444`) for Selenium and WebDriver automation.
- **Shared Filesystem & `wslpath`-Style Bridge**: Exposes Windows drives (`C:\...` <-> `/Volumes/Host/C/...`) and Linux directories (`/home/...` <-> `/Volumes/Host/root/...`) bidirectionally via `wsm path`.
- **Smart Keyboard & Clipboard Sync**: Maps Windows Virtual Keys and Linux `evdev` scancodes to macOS Carbon `kVK_*` keycodes with per-app `Cmd <-> Ctrl` remapping (automatically exempting `Terminal.app`, `iTerm2`, and `Warp`), plus loop-free SHA-256 clipboard sync with automatic file-path rewriting.
- **Idle Auto-Pause & Memory Ballooning**: Async QMP controller pauses the background macOS runtime and reclaims RAM via VirtIO ballooning when idle, waking instantly when you launch an app.
- **Docker & CI Support**: Reproducible Linux container image (`Dockerfile` + `docker-compose.yml`) with `/dev/kvm`, `/dev/dri` Vulkan passthrough, Wayland/X11 forwarding, and exposed `safaridriver` port `4444`.

---

## Before You Start

### Windows Requirements
- **OS**: 64-bit Windows 10 (21H2 or newer) or Windows 11
- **Virtualization**: Hardware virtualization (Intel VT-x / AMD-V) enabled in BIOS + **Windows Hypervisor Platform (WHPX)** enabled
- **Memory**: 6 GB RAM minimum (16 GB+ recommended for Xcode / multi-app workflows)
- **Graphics**: Vulkan-capable GPU with current drivers (`vulkan-1.dll`)
- **Runtime**: QEMU x86_64 (`qemu-system-x86_64.exe`) for full macOS VM boot (not required for `wsm demo` or `wsm bench-apps`)

### Linux Requirements
- **OS**: 64-bit Linux kernel with **KVM** (`/dev/kvm`) and optional `vhost-vsock` (`/dev/vhost-vsock`)
- **Display & Audio**: Wayland (`xdg-shell`) or X11, plus PipeWire or PulseAudio
- **Memory**: 6 GB RAM minimum (16 GB+ recommended)
- **Graphics**: Vulkan-capable GPU (`libvulkan.so.1` / Mesa or vendor ICD)
- **Runtime**: QEMU x86_64 (`qemu-system-x86_64`) + OVMF firmware

---

## Quick Start

### 1. Build from Source

```bash
cargo build --workspace --release
```

### 2. Verify Host Readiness

```bash
./target/release/wsm doctor
```

Checks WHPX (Windows) or KVM (Linux), Vulkan loader and API version, QEMU binary discovery, display server, audio backend, and recommended vCPU/RAM allocation.

### 3. Run the Local Subsystem Demo (No macOS Image Required)

```bash
./target/release/wsm demo
```

Boots the full in-process `wsmd` + `wsm-agent` subsystem over framed `WSM1` duplex transport, discovers macOS apps, launches **Safari** and **Xcode**, translates Metal shaders to SPIR-V, composites dirty tiles, executes a guest command, and prints live vGPU and latency telemetry.

### 4. One-Step Managed Setup & Drop-a-DMG Run

Users do **not** need to configure OpenCore, UEFI firmware, or QEMU flags manually. Orchard includes a built-in pure-Rust Apple Recovery downloader (`osrecovery.apple.com`) while still allowing power users to bring their own images, QEMU binary, or UEFI firmware:

```bash
# Zero-config: resolve and download official macOS Sequoia directly from Apple
./target/release/wsm setup --macos sequoia --download

# Or verify Apple Recovery CDN resolution without downloading the full image
./target/release/wsm setup --macos sequoia --check-only

# Power-user route: bring your own recovery DMG, disk image, QEMU, or firmware
./target/release/wsm setup --recovery-dmg ./MyRecovery.dmg --disk-image ./macos.qcow2 --qemu /usr/bin/qemu-system-x86_64

# Drop any macOS .dmg, .pkg, or .app directly onto the CLI (auto-starts wsmd)
./target/release/wsm run ./Alacritty-v0.17.0.dmg
```

---

## Testing Safari & WebKit on Windows and Linux

Orchard treats **Safari testing** as a core subsystem workflow:

```bash
# Launch Safari seamlessly pointed at your local dev server
wsm safari http://localhost:3000

# Launch Safari and start safaridriver on port 4444 for automated WebDriver tests
wsm safari https://webkit.org --webdriver
```

QEMU automatically forwards `127.0.0.1:4444` to `safaridriver` inside macOS, so Selenium, WebdriverIO, or custom WebDriver test suites running on Windows or Linux can drive real macOS Safari directly.

---

## Docker and CI Support

Docker does not replace hardware virtualization (macOS still requires a Darwin kernel under KVM/WHPX), but it cleanly packages the entire **Orchard subsystem runtime** (`wsmd`, `wsm`, QEMU x86_64, OVMF, Vulkan ICDs) for reproducible Linux desktops and CI/CD pipelines:

```bash
# Start the containerized subsystem (exposes control plane :47900 and safaridriver :4444)
docker compose up --build
```

- **Linux hosts & CI runners**: Passes `/dev/kvm`, `/dev/dri` (Vulkan GPU), and `/tmp/.X11-unix` / Wayland sockets into the container via [docker-compose.yml](docker-compose.yml) and [Dockerfile](Dockerfile).
- **Windows hosts**: Use native `wsmd.exe` with WHPX for the lowest-latency Win32/DWM seamless desktop experience, or use Docker Desktop + WSL2 (with nested KVM) for headless CI WebDriver runs.

---

## Benchmarks

Measured with `cargo build --release` on Windows 11 Pro N (16 logical CPUs, WHPX Ready, Vulkan 1.4.341).

### 1. Real macOS `.dmg` Package & Multi-Window Benchmark (`wsm bench-apps`)

Tested locally against 3 real open-source macOS `.dmg` releases downloaded from GitHub (`Alacritty-v0.17.0.dmg`, `Rectangle2.0.5.dmg`, `Stats.dmg`) alongside **Safari**:

| Metric | Result |
|---|---|
| **Real macOS Packages Verified** | `Alacritty-v0.17.0.dmg` (5.85 MiB), `Rectangle2.0.5.dmg` (4.71 MiB), `Stats.dmg` (8.42 MiB) - all UDIF `koly` trailers VALID |
| **Total Package Inspection Time** | **0.50 ms** |
| **Install Dispatch Time** | **0.20 ms** |
| **Multi-App Launch (Safari + 3 Apps)** | **118.94 ms** (4 active seamless windows) |
| **Metal -> Vulkan vGPU Cache** | 4 cmd buffers, 4 draws, 3 cache hits / 1 miss (Vulkan 1.4.341) |
| **Multi-Window Frame Throughput** | **480 frames (1280x800) in 200.27 ms -> 2,397 aggregate FPS** |
| **Wire Bandwidth Reduction** | **1,875.00 MiB raw -> 3.36 MiB LZ4 + dirty-tile (558.7x reduction)** |

### 2. Multi-Threaded GPU & 1080p / 4K Tile Compositor Benchmark (`wsm gpu bench`)

| Workload | Threads | Cold / Full | Warm / Dirty Update | Bandwidth Saved |
|---|---|---|---|---|
| **MSL -> SPIR-V 1.5 (512 shaders)** | 8 (`rayon`) | **0.72 ms** (~713k shaders/sec) | **0.05 ms** (SHA-256 cache) | - |
| **1080p Surface (510 tiles, 7.91 MiB)** | 16 (`rayon`) | **1.14 ms** | **0.13 ms diff + 0.22 ms LZ4** | **96.4%** (2,461 B wire) |
| **4K Surface (2040 tiles, 31.64 MiB)** | 16 (`rayon`) | **3.21 ms** | **0.47 ms diff + 0.28 ms LZ4** | **99.1%** (2,461 B wire) |

Run these benchmarks locally:

```bash
./target/release/wsm gpu bench --shaders 512 --width 3840 --height 2160
./target/release/wsm bench-apps bench-apps --frames 120
```

---

## Architecture

```mermaid
flowchart LR
    subgraph Host["Windows (WHPX / Win32 / WASAPI) or Linux (KVM / Wayland / PipeWire)"]
        CLI["wsm CLI"] -->|JSON-line RPC| Daemon["wsmd (Async Tokio Daemon)"]
        Daemon --> Hypervisor["wsm-hypervisor (QEMU + QMP)"]
        Daemon --> Compositor["wsm-compositor (Win32 / Wayland / X11)"]
        Daemon --> VGPU["wsm-gpu (Rayon MSL->SPIR-V + 64x64 Tile Engine)"]
        Daemon --> Integration["wsm-integration (Shortcuts, Clipboard, Audio, FS, .dmg/.pkg)"]
    end

    subgraph Guest["macOS Guest Runtime (OpenCore + OVMF)"]
        Agent["wsm-agent"]
        Apps["Safari / Xcode / Terminal / .app Bundles"]
        SafariDriver["safaridriver (:4444)"]
        Agent <--> Apps
    end

    Daemon <==>|"WSM1 Binary Protocol (7 Channels, CRC32, LZ4) + SHM Ring"| Agent
    CLI -.->|"WebDriver http://127.0.0.1:4444"| SafariDriver
```

### Workspace Crates

| Crate | Purpose |
|---|---|
| `wsm-proto` | 20-byte binary framed wire protocol (`WSM1`) across 7 multiplexed channels with CRC32 and automatic LZ4 compression. |
| `wsm-core` | Cross-platform `wsm.toml` config, Windows/Linux capability probing, lock-free telemetry, and memory-mapped `ShmSurfaceRing`. |
| `wsm-hypervisor` | Tuned QEMU + OpenCore + OVMF command builder (WHPX & KVM), async QMP client, and in-process simulator backend. |
| `wsm-gpu` | Multi-threaded MSL-to-SPIR-V 1.5 compiler & validator, SHA-256 `DashMap` shader cache, Vulkan loader probe, and parallel 64x64 tile engine. |
| `wsm-compositor` | Seamless window registry, Win32/DWM, Linux Wayland/X11, and Headless backends, plus Win VK / Linux evdev -> macOS `kVK_*` keymap. |
| `wsm-integration` | `.app`/`Info.plist`, `.icns` -> PNG/`.ico`, `.dmg`/`koly`, `.pkg`/`xar!` parsers, `wslpath` bridge, shortcuts, clipboard, audio, and OpenCore generator. |
| `wsm-guest-agent` | `wsm-agent` macOS guest daemon and in-process simulator. |
| `wsm-daemon` | `wsmd` multi-threaded async host daemon. |
| `wsm-cli` | Unified `wsm` CLI. |

---

## CLI Reference

```text
wsm doctor                                  Diagnose Windows (WHPX) or Linux (KVM) host readiness
wsm setup [--macos sequoia|sonoma|ventura]  One-step managed runtime setup (zero manual bootloader config)
wsm start | stop | pause | resume | status  Manage the background macOS runtime via wsmd
wsm apps [--sync-shortcuts]                 List macOS apps & sync Start Menu / .desktop entries
wsm run <app.dmg|pkg|app|bundle-id>         Drop a .dmg/.pkg/.app or bundle ID to install & run seamlessly
wsm safari [url] [--webdriver]              Launch Safari for WebKit testing (+ optional safaridriver)
wsm install <file.dmg|pkg|app>              Inspect & install Apple packages into macOS
wsm exec <cmd> [args...]                    Execute a command inside macOS
wsm path <path> [--to-host]                 Translate Windows/Linux <-> macOS paths (wslpath-style)
wsm gpu info | bench                        Inspect Vulkan vGPU & run multi-threaded benchmarks
wsm bench-apps [dir] [--frames N]           Benchmark real .dmg/.pkg/.app packages + Safari
wsm demo [--native-windows]                 Run the full in-process subsystem demo
```

---

## License

Dual-licensed under **MIT** or **Apache-2.0**.
