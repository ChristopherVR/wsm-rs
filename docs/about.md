---
title: What is Orchard?
nav_order: 2
---

# What is Orchard?

Orchard (`wsm-rs`) is a macOS subsystem for Windows and Linux. It runs macOS in a virtual machine that stays out of sight in the background, and it shows individual macOS apps (Safari, Terminal, Finder, Xcode tools, third-party `.app` bundles) as ordinary windows on your Windows or Linux desktop. You control it with `wsm`, a command line that accepts the same command shapes as WSL's `wsl`.

The idea is the one WSL brought to Linux: instead of a separate machine in a full-screen viewer, macOS becomes something you call from your normal terminal, file manager and Start Menu.

> **Note:** Orchard is in active early development and should be treated as experimental. See [Project status](#project-status) for what works today.

## What you can do with Orchard

[![macOS apps as Windows windows, from the Start Menu](media/start-menu-shortcuts.gif)](media/start-menu-shortcuts.mp4)

- **Run macOS apps as native windows.** `wsm run safari` opens just that app in its own window that moves, resizes and Alt+Tabs like any other window. `wsm view` shows the full macOS desktop when you want it.
- **Use a macOS shell from your terminal.** Plain `wsm` opens zsh inside macOS. `wsm ls -la` runs one macOS command and passes its output and exit code back.
- **Reach your host files from macOS.** Host drives are mounted in macOS at `/Volumes/Host` (for example `/Volumes/Host/C/...` on Windows), and `wsm path` translates paths in both directions, like `wslpath`. See [Working across file systems](filesystems.md).
- **Run host programs from macOS.** With interop (on by default), `notepad.exe` or `wsmhost <program>` in macOS runs the program on the host. See [Interop](interop.md).
- **Install Apple packages from the host.** `wsm install` takes `.dmg`, `.pkg`, `.app`, `.zip` and `.xip` files. `wsm apps --sync-shortcuts` adds macOS apps to the Start Menu (Windows) or as XDG `.desktop` entries (Linux) with their icons. See [Run macOS GUI apps](gui-apps.md).
- **Test websites in real Safari.** `wsm safari <url> --webdriver` starts Safari with `safaridriver` forwarded to port 4444, and `wsm mcp` lets AI agents drive Safari over MCP. See [Safari and WebDriver testing](tutorials/safari-webdriver.md) and [AI agents with MCP](tutorials/ai-agents-mcp.md).
- **Build Swift and SwiftUI apps** from a host folder with the Xcode Command Line Tools. See [Build apps with Swift and Xcode](tutorials/xcode-and-swift.md).
- **Run the iOS Simulator** (`wsm ios`), which needs full Xcode. See [iOS Simulator](tutorials/ios-simulator.md).
- **Run several macOS instances** side by side, and back them up or clone them with `wsm --export` and `wsm --import`. See [Manage instances](instances.md).

## How it works

Orchard has four main parts:

| Part | Where it runs | What it does |
|---|---|---|
| `wsm` | Host | The command line. It starts `wsmd` automatically when needed. |
| `wsmd` | Host | The background daemon. It starts, pauses and resumes the VM, serves your host drives to macOS, forwards ports and draws the app windows. |
| QEMU | Host | Runs the macOS VM with hardware virtualization: KVM on Linux; on Windows, KVM inside WSL 2, or WHPX with the third-party `reims-vgpu` QEMU build. UEFI firmware (OVMF/EDK2) and the OpenCore boot loader start macOS. |
| `orchard-agent` | Inside macOS | A small helper that runs commands, reports open windows and mounts host drives. You install it once with `wsm agent bootstrap`; later updates come from the host with `wsm agent install` (or `wsm --update`). |

When you open a macOS app, the agent tells `wsmd` where that app's windows are, and `wsmd` shows each one as its own host window: Win32 with DirectComposition on Windows, Wayland or X11 on Linux. Keyboard, mouse, clipboard and drag and drop go back into macOS.

It also works the other way round. Mac apps that operate the screen, such as ChatGPT Skydive, can see your main Windows display and use your Windows apps, and their control bar floats on your Windows desktop. See [ChatGPT Skydive on Windows](tutorials/chatgpt-skydive.md).

The VM runs an Intel (x86_64) Mac. macOS boots only when the virtual System Management Controller (SMC) returns Apple's SMC key, which Orchard does not ship: you get it once, from an Intel Mac or, without a Mac, from public sources. See [The Apple SMC key](apple-smc-key.md).

When nothing is using macOS (no app windows, viewer, shell, running command or WebDriver session), `wsmd` pauses the VM after 300 seconds by default (`idle_pause_secs` in `wsm.toml`) so it stops using host CPU. Any `wsm` command that needs macOS resumes it. On Windows, Orchard also offers the memory macOS does not use to the host; see the [FAQ](faq.md#how-much-memory-does-orchard-use).

## Windows and Linux hosts

Orchard supports both hosts with the same `wsm` commands.

| | Windows host | Linux host |
|---|---|---|
| Where macOS runs | QEMU inside WSL 2 with KVM, or `reims-vgpu` on Windows Hypervisor Platform (stock QEMU on WHPX does not boot macOS) | QEMU with KVM (`/dev/kvm`) |
| App windows | Win32 + DirectComposition, rounded corners | Wayland or X11 |
| QEMU and UEFI firmware | Not included in Orchard. The installer installs the official QEMU for Windows build with `winget` (`-NoQemu` skips it); WSL 2 needs its own `qemu-system-x86` package | From your distribution's packages |
| OpenCore boot image | Built on your machine from the official OpenCorePkg release by `wsm install-os` | Same |
| Install location (installer) | `%LOCALAPPDATA%\wsm-rs\bin` | `~/.local/bin` |
| Launchers | Start Menu shortcuts, Explorer handlers (`wsm register-shell`) | XDG `.desktop` entries |

On Linux, a few window details differ (rounded corners on X11 need a compositing manager, drag-out shows no preview image). The [Project status table in the README](https://github.com/ChristopherVR/wsm-rs#project-status) lists them. See [Install Orchard](install/install.md) and [Linux hosts](install/linux-hosts.md).

## Project status

Working on both hosts today: the background VM with start, stop, pause and resume; seamless app windows; the full desktop viewer; the inline shell; launchers; Safari WebDriver and the MCP server; host drives at `/Volumes/Host`; the WSL-style CLI; localhost forwarding; interop; Mac apps that use your Windows desktop (Windows hosts); idle auto-pause; building with Swift and the Command Line Tools.

Not yet verified or limited:

- **ChatGPT Skydive:** needs a Windows host with `reims-vgpu`, and is tested with an NVIDIA GPU on macOS 26. Other GPUs may work with reims-vgpu of 2026-12-28 or later, but are untested. See [ChatGPT Skydive on Windows](tutorials/chatgpt-skydive.md).
- **Full Xcode:** `wsm install Xcode_<version>.xip` installs it and leaves license review and setup to Xcode by default. However, Xcode itself has not been verified end to end, because it needs an Apple ID to download.
- **iOS Simulator:** built in, but not verified end to end for the same reason.
- **Memory reclaim:** on Windows hosts, Windows compresses the memory macOS does not use. On Linux hosts, the VM keeps its memory until it stops.
- **Metal acceleration:** only when the separately installed third-party `reims-vgpu` QEMU device is present. See [GPU acceleration](gpu.md).
- **macOS versions:** 12 Monterey through 26 Tahoe. macOS 27 and later cannot be installed directly, because they require Apple silicon; an experimental conversion exists (see [macOS 27 (experimental)](install/macos-27.md)). See [Supported macOS versions](install/macos-versions.md).

## What Orchard is not

- **It is not a way to run macOS without a VM.** macOS apps need the Darwin kernel, so Orchard always runs a real macOS installation in a hardware-virtualized VM. The Docker image packages the host side (`wsm`, `wsmd`, QEMU, OVMF); it does not replace the VM. See [Docker and CI](tutorials/docker-ci.md).
- **It is not a desktop VM viewer.** The macOS desktop stays hidden unless you ask for it with `wsm view`.
- **It does not include macOS or any Apple software.** `wsm install-os` fetches macOS from Apple's recovery servers on your behalf, and you supply the SMC key yourself.
- **It is not an Apple or Microsoft product.** Orchard is an independent open source project, inspired by WSL and by [mxhm11cr/WSM](https://github.com/mxhm11cr/WSM).

> **Important:** Apple's macOS license agreement only permits running macOS on Apple-branded hardware. You are responsible for complying with the license terms that apply to you. See [Legal and licensing](legal.md).

## Next steps

- [Install Orchard](install/install.md)
- [Orchard and WSL compared](compare.md)
- [Basic commands](basic-commands.md)
- [Frequently asked questions](faq.md)
