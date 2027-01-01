<h1 align="center">
  <a href="https://christophervr.github.io/wsm-rs/"><img src=".github/readme/orchard.svg" width="100%" alt="Orchard"></a>
</h1>

<p align="center">
  <strong>Run macOS apps on Windows and Linux.</strong><br>
  Open Safari beside your editor, build SwiftUI apps from a host folder, run macOS commands in your terminal,<br>
  or let ChatGPT Skydive for Mac work in your Windows apps.
</p>

<p align="center">
  <a href="#quick-start"><img src=".github/readme/install.svg" alt="Install Orchard"></a>
  <a href="https://christophervr.github.io/wsm-rs/"><img src=".github/readme/docs.svg" alt="Read the docs"></a>
</p>

<p align="center">
  <a href="https://github.com/ChristopherVR/wsm-rs/releases/latest">Downloads</a> ·
  <a href="#see-it-in-action">Demos</a> ·
  <a href="#project-status">Platform&nbsp;support</a> ·
  <a href="https://christophervr.github.io/wsm-rs/basic-commands/">Commands</a> ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

**Orchard** (`wsm-rs`) is a macOS subsystem written in Rust. Like WSL and WSLg, it keeps the guest operating system in the background. Launch a macOS app from the Start menu or your Linux app launcher, switch to its window with Alt+Tab and drag files into it.

> [!IMPORTANT]
> Orchard is experimental. Check [requirements](#requirements) and [known limitations](#project-status) before installing. Orchard is independent of Apple and does not include macOS. Apple's macOS license restricts use to Apple-branded hardware. Review the [licensing notes](https://christophervr.github.io/wsm-rs/legal/) and follow the terms that apply to you.

## See it in action

[![VS Code for macOS, a SwiftUI app, Safari and Calculator running side by side on Windows](docs/media/showcase-apps.gif)](docs/media/showcase-apps.mp4)

In this [desktop recording](docs/media/showcase-apps.mp4), VS Code edits a project on drive D: and Safari reloads a page served by Windows. Each app runs in macOS 15 under WHPX and appears in its own Windows 11 window.

| More demos | Recording |
| --- | --- |
| [Test a Windows dev server in real Safari](https://christophervr.github.io/wsm-rs/tutorials/safari-webdriver/) with WebDriver | [Watch](docs/media/safari-webdriver.mp4) |
| [Let an AI agent drive Safari](https://christophervr.github.io/wsm-rs/tutorials/ai-agents-mcp/) over MCP ([example](examples/mcp-safari)) | [Watch](docs/media/mcp-safari.mp4) |
| [Launch Mac apps from the Start menu](https://christophervr.github.io/wsm-rs/gui-apps/#start-menu-shortcuts-windows) | [Watch](docs/media/start-menu-shortcuts.mp4) |
| [Drag files between Explorer and Finder](https://christophervr.github.io/wsm-rs/gui-apps/#drag-and-drop) | [Watch](docs/media/drag-and-drop.mp4) |
| [Install a `.dmg` from Windows](https://christophervr.github.io/wsm-rs/gui-apps/#install-apps) | [Watch](docs/media/install-dmg.mp4) |
| [Use a macOS shell in your terminal](https://christophervr.github.io/wsm-rs/interop/#interactive-shell) | [Watch](docs/media/macos-shell.mp4) |
| [Use `wsm` the way you use `wsl`](https://christophervr.github.io/wsm-rs/compare/) | [Watch](docs/media/wsl-style-cli.mp4) |
| [Build a SwiftUI app from a Windows folder](https://christophervr.github.io/wsm-rs/tutorials/xcode-and-swift/) ([example](examples/hello-swiftui)) | [Watch](docs/media/build-swiftui-app.mp4) |

## What it does

- **Mac apps as normal windows.** `wsm run Safari` opens one app in its own window. `wsm apps --sync-shortcuts` adds them all to the Start menu or your Linux app launcher.
- **macOS in your terminal.** `wsm` opens zsh, and `wsm <command>` runs one command and returns its exit code. Your drives are at `/Volumes/Host`, and servers in macOS answer on `localhost`.
- **Real Safari for web developers.** `wsm safari http://localhost:3000 --webdriver` starts `safaridriver` on port 4444. `wsm mcp` gives an AI agent [50 browser tools](https://christophervr.github.io/wsm-rs/tutorials/ai-agents-mcp/).
- **Apple packages from the host.** `wsm install MyApp.dmg` also takes `.pkg`, `.app`, `.zip` and `.xip` files.
- **Mac apps that use your Windows apps.** [ChatGPT Skydive](https://christophervr.github.io/wsm-rs/tutorials/chatgpt-skydive/) sees your main display and controls your real Windows apps while it runs. It needs macOS 26 and a GPU set up with `wsm gpu install --download`, and is tested on NVIDIA. OpenAI ends support for ChatGPT on Intel Macs, the version Orchard runs, on January 15, 2027.
- **Quiet in the background.** macOS pauses when nothing uses it and wakes when you open an app.

Also available: the [iOS Simulator](https://christophervr.github.io/wsm-rs/tutorials/ios-simulator/), [iMessage, FaceTime and AirDrop](https://christophervr.github.io/wsm-rs/airdrop/), [Metal graphics](https://christophervr.github.io/wsm-rs/gpu/), [USB devices](https://christophervr.github.io/wsm-rs/devices/) and [several Macs side by side](https://christophervr.github.io/wsm-rs/instances/). [Project status](#project-status) says what has been verified.

## Quick start

### Requirements

Both hosts need an x86-64 CPU with virtualization enabled, a Vulkan GPU with current drivers, at least 8 GB of RAM (16 GB recommended) and room for the macOS disk, which grows up to 80 GiB by default. You also need an [Apple SMC key](docs/apple-smc-key.md), which Orchard does not include.

| Host | What runs macOS |
| --- | --- |
| Windows 10 21H2 or newer, or Windows 11 | QEMU in WSL 2 with KVM, or the optional [`reims-vgpu`](https://christophervr.github.io/wsm-rs/gpu/) on WHPX. Stock QEMU on WHPX cannot boot macOS. |
| Linux with glibc 2.35 or newer | QEMU with KVM and OVMF. See the [Linux host guide](https://christophervr.github.io/wsm-rs/install/linux-hosts/). |

### 1. Install `wsm`

**Windows (PowerShell)**

```powershell
irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1 | iex
```

Without `reims-vgpu`, also run `wsl --install`, restart if prompted, then `sudo apt install qemu-system-x86` in your Ubuntu WSL distribution.

**Linux (Bash)**

```bash
curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash
sudo apt install qemu-system-x86 qemu-utils ovmf libxkbcommon-x11-0   # Ubuntu, Debian
```

[Other Linux distributions](https://christophervr.github.io/wsm-rs/install/linux-hosts/), [Scoop, Homebrew and winget](https://christophervr.github.io/wsm-rs/install/install/#install-with-a-package-manager), and [manual downloads or Cargo](https://christophervr.github.io/wsm-rs/install/manual/) have their own instructions.

### 2. Check your PC

Save the [Apple SMC key](docs/apple-smc-key.md) as `apple-smc-key.txt` next to `wsm.toml`, or set `WSM_APPLE_SMC_KEY`. Then open a new terminal.

```bash
wsm doctor
```

[Fix what it reports](https://christophervr.github.io/wsm-rs/troubleshooting/) before you go on.

### 3. Install macOS

> [!WARNING]
> A fresh install erases the target **virtual disk**. Back up anything you need on that disk first.

```bash
wsm install-os
```

After you accept Apple's license, Orchard downloads macOS Tahoe from Apple, installs it and creates the `orchard` account. `wsm status` in another terminal shows the progress. The [installation guide](https://christophervr.github.io/wsm-rs/install/install/#step-4-install-macos) covers other macOS versions, larger disks, offline installers and repairs.

### 4. Open your first app

```bash
wsm run Safari
```

If it does not open, check `wsm agent status`. Builds from source may need the [agent installed by hand](https://christophervr.github.io/wsm-rs/install/install/#step-5-install-the-in-guest-agent).

## Project status

| Capability | Windows | Linux |
| --- | --- | --- |
| Background macOS runtime | QEMU in WSL 2 with KVM, or `reims-vgpu` on WHPX | QEMU with KVM |
| Individual app windows | Win32 and DirectComposition | Wayland and X11 |
| App shortcuts and icons | Start menu | XDG `.desktop` entries |
| Drag and drop | Both directions | Both directions, without a drag preview when dragging out of macOS |
| Safari, WebDriver and MCP | Working | Working |
| ChatGPT Skydive | Working on macOS 26 with an NVIDIA GPU and `reims-vgpu` | Not tested |
| Mac apps that use your host apps (`wsm host-desktop`) | Working, automatic for ChatGPT Skydive | Not available |
| App windows match the monitor scale | Working, with a Retina picture on `reims-vgpu` | Follows the compositor |
| Host drives, clipboard and localhost forwarding | Working | Working |
| Swift and SwiftUI with Command Line Tools | Working | Working |
| Metal 3 acceleration | Optional `reims-vgpu` | Optional `reims-vgpu` |
| Full Xcode and iOS Simulator | Awaiting end-to-end verification | Awaiting end-to-end verification |
| iMessage and FaceTime | Mac identity and built-in network card in place; sign-in awaiting end-to-end verification | Same |
| AirDrop | Experimental: needs a USB Wi-Fi adapter that Owly supports, forwarded into WSL | Experimental: needs a Wi-Fi card that Owly supports |

**macOS versions.** Orchard runs an Intel Mac guest from macOS 12 Monterey through 26 Tahoe. macOS 27 requires Apple silicon and cannot be installed directly. An [experimental conversion](https://christophervr.github.io/wsm-rs/install/macos-27/) is available on Windows with `reims-vgpu`.

Linux differs in [a few window details](https://christophervr.github.io/wsm-rs/install/linux-hosts/#display-wayland-and-x11).

## Documentation

| Topic | Pages |
| --- | --- |
| Everyday use | [Commands](https://christophervr.github.io/wsm-rs/basic-commands/) · [Mac apps](https://christophervr.github.io/wsm-rs/gui-apps/) · [Files](https://christophervr.github.io/wsm-rs/filesystems/) · [Interop](https://christophervr.github.io/wsm-rs/interop/) · [Networking](https://christophervr.github.io/wsm-rs/networking/) |
| Setup | [Install](https://christophervr.github.io/wsm-rs/install/install/) · [macOS versions](https://christophervr.github.io/wsm-rs/install/macos-versions/) · [Settings](https://christophervr.github.io/wsm-rs/config/) · [Disk space](https://christophervr.github.io/wsm-rs/disk-space/) · [Instances](https://christophervr.github.io/wsm-rs/instances/) |
| Hardware | [GPU](https://christophervr.github.io/wsm-rs/gpu/) · [Audio and devices](https://christophervr.github.io/wsm-rs/devices/) · [AirDrop and Apple Account](https://christophervr.github.io/wsm-rs/airdrop/) |
| Tutorials | [Safari and WebDriver](https://christophervr.github.io/wsm-rs/tutorials/safari-webdriver/) · [AI agents (MCP)](https://christophervr.github.io/wsm-rs/tutorials/ai-agents-mcp/) · [ChatGPT Skydive](https://christophervr.github.io/wsm-rs/tutorials/chatgpt-skydive/) · [Swift and Xcode](https://christophervr.github.io/wsm-rs/tutorials/xcode-and-swift/) · [iOS Simulator](https://christophervr.github.io/wsm-rs/tutorials/ios-simulator/) · [Docker and CI](https://christophervr.github.io/wsm-rs/tutorials/docker-ci/) |
| Help | [FAQ](https://christophervr.github.io/wsm-rs/faq/) · [Troubleshooting](https://christophervr.github.io/wsm-rs/troubleshooting/) · [Orchard and WSL compared](https://christophervr.github.io/wsm-rs/compare/) |
| Project | [How it works](https://christophervr.github.io/wsm-rs/architecture/) · [Benchmarks](https://christophervr.github.io/wsm-rs/benchmarks/) · [Contributing](https://christophervr.github.io/wsm-rs/contributing/) · [Changelog](CHANGELOG.md) |

[![CI](https://github.com/ChristopherVR/wsm-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/ChristopherVR/wsm-rs/actions/workflows/ci.yml)
[![Release](https://github.com/ChristopherVR/wsm-rs/actions/workflows/release.yml/badge.svg)](https://github.com/ChristopherVR/wsm-rs/actions/workflows/release.yml)

## License

Dual-licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

Orchard is inspired by [mxhm11cr/WSM](https://github.com/mxhm11cr/WSM) (Apache-2.0). Release downloads contain only Orchard's own code. QEMU, the UEFI firmware and OpenCore are installed from their publishers (your distribution, the QEMU for Windows build, and the OpenCorePkg release) and are not redistributed by Orchard. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

Apple, macOS, Safari, Xcode, Metal and Finder are trademarks of Apple Inc.

<p align="center"><a href="https://christophervr.github.io/wsm-rs/"><img src="docs/assets/apple.svg" width="32" alt="Orchard documentation"></a></p>
