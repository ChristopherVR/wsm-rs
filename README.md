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
  <a href="#cli-reference">CLI&nbsp;reference</a> ·
  <a href="CHANGELOG.md">Changelog</a>
</p>

**Orchard** (`wsm-rs`) is a macOS subsystem written in Rust. Like WSL and WSLg, it keeps the guest operating system in the background. Launch a macOS app from the Start menu or your Linux app launcher, switch to its window with Alt+Tab and drag files into it.

> [!IMPORTANT]
> Orchard is experimental. Check [requirements](#requirements) and [known limitations](#project-status) before installing. Orchard is independent of Apple and does not include macOS. Apple's macOS license restricts use to Apple-branded hardware. Review the [licensing notes](https://christophervr.github.io/wsm-rs/legal/) and follow the terms that apply to you.

<details>
<summary><a name="contents"></a><b>Contents</b></summary>

| Task | Reference |
| --- | --- |
| Get started | [Demos](#see-it-in-action) · [Quick start](#quick-start) · [Features](#features) · [Platform support](#project-status) |
| Let Mac apps use your PC | [ChatGPT Skydive and similar apps](#chatgpt-skydive-and-other-mac-apps-that-use-your-pc) |
| Work in the terminal | [WSL equivalents](#using-wsm-like-wsl) · [CLI reference](#cli-reference) |
| Build and test | [iOS Simulator](#ios-simulator-wsm-ios) · [Safari MCP](#ai-agents-driving-safari-wsm-mcp) · [Audio and host desktop](#audio-and-the-host-desktop) · [Docker and CI](#docker-and-ci-support) |
| Explore the project | [Architecture](#architecture) · [Benchmarks](#benchmarks) · [Releases](#releases-and-ci) · [License](#license) |

</details>

## See it in action

[![VS Code for macOS, a SwiftUI app, Safari and Calculator running side by side on Windows](docs/media/showcase-apps.gif)](docs/media/showcase-apps.mp4)

In this [desktop recording](docs/media/showcase-apps.mp4), VS Code edits a project on drive D: and Safari reloads a page served by Windows. Each app runs in macOS 15 under WHPX and appears in its own Windows 11 window. Select any 1.5x preview for the full recording.

<details>
<summary><b>Test a local site in Safari with WebDriver or an AI agent</b></summary>

### Test a Windows dev server in real Safari with WebDriver

```bash
wsm safari http://localhost:3000 --webdriver
```

Orchard forwards the host server into macOS and exposes `safaridriver` at `http://127.0.0.1:4444`. Run Selenium or WebdriverIO on the host. [Follow the Safari tutorial](https://christophervr.github.io/wsm-rs/tutorials/safari-webdriver/).

[![Safari loading a local site under WebDriver control](docs/media/safari-webdriver.gif)](docs/media/safari-webdriver.mp4)

### Let an AI agent drive real Safari

Connect an MCP client to [`wsm mcp`](#ai-agents-driving-safari-wsm-mcp) to inspect and interact with the page. [Try the example](examples/mcp-safari).

[![An MCP client controlling Safari](docs/media/mcp-safari.gif)](docs/media/mcp-safari.mp4)

</details>

<details>
<summary><b>Launch apps, drag files between systems and install a disk image</b></summary>

### Launch apps from the Start menu

`wsm apps --sync-shortcuts` creates shortcuts with each app's original icon. Use `wsm run Calculator` to launch one directly.

[![Start menu shortcuts and app windows](docs/media/start-menu-shortcuts.gif)](docs/media/start-menu-shortcuts.mp4)

### Drag and drop between Windows and macOS

Drop a file from Explorer onto a macOS app or drag a file from Finder into Explorer.

[![Moving files between Explorer and Finder](docs/media/drag-and-drop.gif)](docs/media/drag-and-drop.mp4)

### Install a `.dmg` from Windows

`wsm install` transfers the disk image and installs the app in macOS. Open it with `wsm run`.

[![Installing an app from a disk image](docs/media/install-dmg.gif)](docs/media/install-dmg.mp4)

</details>

<details>
<summary><b>Use the macOS shell, share host files and build a SwiftUI app</b></summary>

### WSL-style CLI

Check status, translate paths with `wsm path`, access host drives and forward local ports. [Compare commands with WSL](#using-wsm-like-wsl).

[![Host drives, path translation and localhost forwarding](docs/media/wsl-style-cli.gif)](docs/media/wsl-style-cli.mp4)

### A macOS shell in your terminal

Run `wsm` to enter zsh. The shell follows your terminal size, handles Ctrl+C and can run host programs.

[![An interactive macOS shell on Windows](docs/media/macos-shell.gif)](docs/media/macos-shell.mp4)

### Build a SwiftUI app from a Windows folder

Keep the source on Windows, compile it with the macOS toolchain and launch the app on your desktop. [Try the SwiftUI example](examples/hello-swiftui).

[![Building and running a SwiftUI app](docs/media/build-swiftui-app.gif)](docs/media/build-swiftui-app.mp4)

</details>

## ChatGPT Skydive and other Mac apps that use your PC

Mac apps that see the screen and use the mouse and keyboard for you can work in your **Windows** apps. ChatGPT with Skydive is set up by default.

Double-click ChatGPT and start Skydive. Orchard starts macOS in the background, opens ChatGPT in its own Windows window and shows Skydive your main display while it runs. Skydive's control bar floats on your Windows desktop, and its clicks and typing go to your real Windows apps. No Mac desktop appears. Sharing stops when you close Skydive or ChatGPT.

- **Needs** a Windows host, `wsm gpu install --download` and macOS 26. Tested with an NVIDIA GPU. AMD and Intel GPUs may work with reims-vgpu of 2026-12-28 or later, but are untested.
- **While it runs, Skydive has the same control of Windows as you.** An icon near the clock shows when sharing is on.
- **Works for other apps too.** Add an app and its helper to [`share_desktop_with`](docs/config.md), or empty the list to turn sharing off.
- OpenAI ends support for ChatGPT on Intel Macs, the version Orchard runs, on January 15, 2027.

[Set up ChatGPT Skydive on Windows](https://christophervr.github.io/wsm-rs/tutorials/chatgpt-skydive/)

## Quick start

### Requirements

Both hosts need an x86-64 CPU with virtualization enabled, a Vulkan GPU with current drivers, at least 8 GB of RAM (16 GB recommended) and room for the macOS disk. The default 80 GiB sparse disk grows as you use it. You'll also need an [Apple SMC key](docs/apple-smc-key.md).

| Host | Runtime and desktop |
| --- | --- |
| [Windows 10 21H2 or newer, or Windows 11](#windows-powershell) | QEMU in WSL 2 with KVM, or the optional `reims-vgpu` runtime on WHPX. The installer also installs QEMU for Windows for `qemu-img` and UEFI firmware. Stock QEMU on WHPX alone cannot boot macOS. |
| [Linux with glibc 2.35 or newer](#linux-bash) | KVM (`/dev/kvm`), QEMU x86_64 and OVMF. Use Wayland or X11 with PipeWire or PulseAudio. See the [Linux host guide](https://christophervr.github.io/wsm-rs/install/linux-hosts/) for device permissions. |

### 1. Install `wsm` onto your `PATH`

#### Windows (PowerShell)

```powershell
irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1 | iex
```

The installer puts `wsm` and `wsmd` in `%LOCALAPPDATA%\wsm-rs\bin` and installs [QEMU for Windows](https://qemu.weilnetz.de/w64/) with `winget` if needed. Without `reims-vgpu`, run `wsl --install`, restart if prompted, then run `sudo apt install qemu-system-x86` in your Ubuntu WSL distribution.

<details>
<summary>Skip the QEMU step on Windows</summary>

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1))) -NoQemu
```

</details>

#### Linux (Bash)

```bash
curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash
```

The installer puts `wsm` and `wsmd` in `~/.local/bin`. Install QEMU and OVMF using your distribution's packages.

| Distribution | Command |
|---|---|
| Ubuntu, Debian | `sudo apt install qemu-system-x86 qemu-utils ovmf libxkbcommon-x11-0` |
| Fedora | `sudo dnf install qemu-system-x86 qemu-img edk2-ovmf libxkbcommon-x11` |
| Arch | `sudo pacman -S qemu-desktop edk2-ovmf libxkbcommon-x11` |
| openSUSE | `sudo zypper install qemu-x86 qemu-tools qemu-ovmf-x86_64` |

<details>
<summary>Package managers, manual downloads and building from source</summary>

#### Package managers

| Package manager | Host | Command |
|---|---|---|
| winget | Windows | `winget install ChristopherVR.Orchard` (pending approval in [microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs)) |
| Scoop | Windows | `scoop bucket add orchard https://github.com/ChristopherVR/scoop-orchard`, then `scoop install orchard/orchard` (add QEMU with `scoop install main/qemu`) |
| Chocolatey | Windows | `choco install orchard` (pending the first moderated publish on community.chocolatey.org) |
| Homebrew | Linux | `brew install ChristopherVR/orchard/orchard` (OVMF still comes from your distribution, see the table above) |

winget and Chocolatey install QEMU for Windows as a dependency, Homebrew installs its own `qemu`. See [Install with a package manager](https://christophervr.github.io/wsm-rs/install/install/#install-with-a-package-manager).

#### Manual download

Every [release](https://github.com/ChristopherVR/wsm-rs/releases/latest) has one archive per platform.

| File | Contents |
|---|---|
| `orchard-windows-x64.zip` | Windows x64: `wsm.exe`, `wsmd.exe` and `install.ps1`. Double-click `wsm.exe` to install. Needs [QEMU for Windows](https://qemu.weilnetz.de/w64/) installed to its default folder (`winget install SoftwareFreedomConservancy.QEMU`). |
| `orchard-linux-x64.tar.gz` | Linux x86_64, `wsm` and `wsmd`. Install with `./wsm self install`. |

#### Install from source with Cargo (Windows or Linux)

If you have the [Rust toolchain](https://rustup.rs/) installed, `cargo install` puts `wsm` and `wsmd` in `~/.cargo/bin`.

```bash
git clone https://github.com/ChristopherVR/wsm-rs.git
cd wsm-rs
cargo install --path crates/wsm-cli
cargo install --path crates/wsm-daemon
```

</details>

### 2. Check host readiness

Open a new terminal. Save the [Apple SMC key](docs/apple-smc-key.md) next to `wsm.toml` in `apple-smc-key.txt`, or set `WSM_APPLE_SMC_KEY`. Orchard does not include the key.

```bash
wsm --version
wsm doctor
```

Check the hypervisor, QEMU, Vulkan and SMC key results. [Troubleshoot missing prerequisites](https://christophervr.github.io/wsm-rs/troubleshooting/) before continuing.

### 3. Set up macOS

> [!WARNING]
> A fresh install erases the target **virtual disk**. Back up anything you need on that disk first.

```bash
wsm install-os
```

After you accept Apple's license, Orchard downloads macOS Tahoe from Apple and builds a boot image from [OpenCorePkg](https://github.com/acidanthera/OpenCorePkg). Run `wsm status` in another terminal to follow progress.

Two things keep the install fast. Orchard downloads Apple's full installer on the host over several connections, checking every chunk, and keeps it, so later installs and instances need no macOS download. On Windows, new disks go into Orchard's own small WSL distribution, which has a current QEMU and a Linux file system several times faster than the Windows drive. See [faster installs](https://christophervr.github.io/wsm-rs/install/install/#the-full-installer-cache).

The managed installer creates the `orchard` account with automatic login and installs `orchard-agent`. Check it with `wsm agent status`. For guided installs and development builds without a prebuilt agent, follow the [manual agent steps](#manual-agent-setup) before launching apps.

<details>
<summary>Choose a macOS release, use a custom disk or repair an existing install</summary>

To install Sequoia with a 120 GiB virtual disk, use this command instead of the default install.

```bash
wsm install-os --macos sequoia --disk-gb 120
```

To reuse a full installer from another PC, run `wsm install-os --macos tahoe --installer ./InstallAssistant.pkg`. Orchard checks the package against Apple's online catalog for the chosen release and reads it in place. Leave the file available until setup finishes. Recovery and other setup files may still need a network connection.

Use `--manual` for guided installation or `--accept-macos-license` for unattended scripts. To supply your own recovery image, disk or QEMU binary, configure the paths with `wsm setup`.

```bash
wsm setup --recovery-dmg ./MyRecovery.dmg --disk-image ./macos.qcow2 --qemu /usr/bin/qemu-system-x86_64
```

If macOS is already installed but account or agent setup failed, save your work before running `wsm repair`. It restarts macOS and repeats the account and agent setup. See the [installation guide](https://christophervr.github.io/wsm-rs/install/install/) for recovery options.

</details>

<details>
<summary><a name="manual-agent-setup"></a>Install or update <code>orchard-agent</code> inside macOS</summary>

The agent runs commands, reports app windows and mounts host drives. If `wsm agent status` already answers, setup is complete.

For a manual install, run `xcode-select --install` in macOS Terminal. Then run the following command on the host and paste the printed command into macOS Terminal.

```bash
wsm agent bootstrap
```

Allow the requested folder access in macOS. To update the agent later, run these commands on the host.

```bash
wsm agent install
wsm agent status
```

</details>

### 4. Open your first app

```bash
wsm run Safari
```

For a site running on port 3000 on your host, open the URL directly.

```bash
wsm safari http://localhost:3000
```

Orchard starts or resumes macOS when needed. After the last app, shell, command and WebDriver session close, `wsmd` pauses the idle guest. On Windows, the host compresses the memory macOS does not use, which gives about 5 GB of the default 8 GB back; on Linux, the guest keeps it until it stops.

## Features

| On your desktop | In your terminal |
| --- | --- |
| Open an interactive macOS shell | `wsm` |
| Add macOS apps to Start or the Linux application menu | `wsm apps --sync-shortcuts` |
| Install a `.dmg`, `.pkg`, `.app`, `.zip` or `.xip` from the host | `wsm install ./MyApp.dmg` |
| Translate a host path into a path under `/Volumes/Host` | `wsm path C:\src` |
| Register Windows Explorer actions for Apple packages | `wsm register-shell` |
| Run [Safari WebDriver tests](https://christophervr.github.io/wsm-rs/tutorials/safari-webdriver/) | `wsm safari http://localhost:3000 --webdriver` |
| Open ChatGPT, ready for [Skydive to work in Windows apps](https://christophervr.github.io/wsm-rs/tutorials/chatgpt-skydive/) (or double-click its shortcut) | `wsm run ChatGPT` |
| Check the background runtime | `wsm status` |
| Sign in to iCloud, Messages and FaceTime | `wsm apple-id sign-in` |
| AirDrop files to and from iPhones (supported Wi-Fi card needed) | `wsm airdrop send photo.jpg` |

### iMessage, FaceTime and AirDrop

Each VM gets its own real-format Mac identity: an `iMac20,1` serial number and matching board serial, a unique ROM and system UUID, and a network card that reports as built-in. Apple's activation checks for these before Messages and FaceTime work. Set your Apple Account once, as `[apple_id] account` in `wsm.toml` or `WSM_APPLE_ID`, then run `wsm apple-id sign-in`. It opens the sign-in screen with your account typed in, and you enter the password and verification code there. Orchard never stores the password.

The VM has no Wi-Fi radio, so AirDrop runs on the host through [Owly](https://github.com/t4t5/owly), an open AirDrop implementation. iPhones see your PC in their share sheet. macOS asks **Accept** or **Decline** and saves the files to `~/Downloads`. To send, use **Send with AirDrop (via PC)** in Finder or `wsm airdrop send`. You need a Wi-Fi card that Owly supports; on Windows, that is a USB adapter forwarded into WSL. The iPhone must be set to **Everyone for 10 minutes**.

See [AirDrop and Apple Account](https://christophervr.github.io/wsm-rs/airdrop/).

[Host files and clipboard](https://christophervr.github.io/wsm-rs/filesystems/) · [Swift and Xcode](https://christophervr.github.io/wsm-rs/tutorials/xcode-and-swift/) · [Docker and CI](#docker-and-ci-support) · [Benchmarks](#benchmarks)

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

**Desktop differences.** On X11, rounded corners need a compositing manager. On Wayland, menus can extend past the app window at integer and fractional scales on compositors with the necessary scaling protocols. See [Linux host setup](https://christophervr.github.io/wsm-rs/install/linux-hosts/) and [GPU acceleration](https://christophervr.github.io/wsm-rs/gpu/).

## Using `wsm` like `wsl`

`wsm` accepts the same command shapes as `wsl.exe`, so scripts and muscle memory carry over.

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

## AI agents driving Safari (`wsm mcp`)

`wsm mcp` starts a stdio MCP server with 50 `@playwright/mcp`-compatible tools. It wakes macOS, starts `safaridriver` and forwards your local dev server to Safari.

Add Orchard to any MCP client (Claude Code, Cursor, VS Code, Antigravity). For Claude Code, run the following command.

```bash
claude mcp add orchard-safari -- wsm mcp
```

Or add it to the client's JSON configuration.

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

In Safari, open **Safari -> Settings -> Developer** and enable **Allow remote automation**.

### Server options

- `--webdriver-url <URL>`: WebDriver endpoint (default `http://127.0.0.1:4444`, forwarded from macOS `safaridriver`).
- `--output-dir <DIR>`: where screenshots, PDFs, and saved snapshots go (default `<temp>/wsm-mcp-output`). File names requested by the MCP client are confined to this directory, so a page under test cannot steer the agent into writing elsewhere on the host.
- `browser_file_upload` accepts host paths: each file is copied into macOS (via the host bridge) before it is handed to Safari.

The first tool call boots or resumes macOS if needed, which can take a few minutes from a cold start. Start the VM ahead of time with `wsm start` if your MCP client has a short tool timeout.

<details>
<summary>Supported tool groups</summary>

- **Navigation & Tabs**: `browser_navigate`, `browser_navigate_back`, `browser_tabs`, `browser_resize`, `browser_wait_for`, `browser_close`
- **Accessibility Snapshots & Media**: `browser_snapshot` (YAML ARIA tree with `[ref=eN]` handles and optional `[box=x,y,w,h]`), `browser_take_screenshot` (inline PNG), `browser_pdf_save`, `browser_console_messages`, `browser_network_requests`, `browser_evaluate`
- **Interaction**: `browser_click`, `browser_type`, `browser_fill_form`, `browser_select_option`, `browser_hover`, `browser_drag`, `browser_press_key`, `browser_handle_dialog`, `browser_file_upload`
- **Vision / Coordinate Mouse**: `browser_mouse_move_xy`, `browser_mouse_click_xy`, `browser_mouse_down`, `browser_mouse_up`, `browser_mouse_drag_xy`, `browser_mouse_wheel`
- **Storage & Verification**: `browser_cookie_*`, `browser_localstorage_*`, `browser_sessionstorage_*`, `browser_verify_element_visible`, `browser_verify_text_visible`, `browser_verify_value`, `browser_verify_list_visible`, `browser_highlight`, `browser_hide_highlight`, `browser_generate_locator`, `browser_emulate_media`

</details>

## Audio and the host desktop

Orchard gives macOS a microphone and speakers, and can show your Windows desktop inside macOS so Mac apps that operate the screen can use Windows windows.

1. **Audio.** QEMU's sound cards have no macOS driver, so without Orchard Audio macOS has no audio devices at all. `wsm agent install` (or `wsm update`) installs it: a Core Audio plug-in, with no kernel extension and no SIP change. Check it with `wsm exec -- system_profiler SPAudioDataType`, which should list **Orchard Audio** as the default input and output. wsmd opens the host microphone only while a Mac app records, and plays Mac audio on the host's default speakers. The first time an app records, allow the microphone when macOS asks.
2. **Host desktop.** Run `wsm host-desktop`. Your main Windows display fills the hidden macOS screen, where Mac apps, including ChatGPT Skydive, can see it and use the mouse and keyboard. You keep working on your normal desktop, with no window showing macOS. Add `--all-displays` to share every display; the picture is then smaller and harder for an app to read. The app gets the same control of Windows as you, so share only while you need it. Orchard's own windows are left out of the shared picture. Mac Command becomes the Windows key and Option becomes Alt. `wsm host-desktop --stop` ends the session. It needs interop on (`[interop] enabled = true`), listens only on loopback through Orchard's relay, and uses a new random password each time. Windows hosts only for now.

Notes:

- ChatGPT Skydive shares your desktop by itself, so it needs no `wsm host-desktop`. See [ChatGPT Skydive and other Mac apps that use your PC](#chatgpt-skydive-and-other-mac-apps-that-use-your-pc). Its video needs a low-latency hardware H.264 encoder, which macOS gets from reims-vgpu through NVENC on an NVIDIA GPU. On AMD and Intel it depends on the GPU's driver, and Skydive is untested there. Check it with `wsm gpu encoder`. Tested on macOS 26.7.5 with a GeForce RTX 5080. See [Low-latency video encoding](https://christophervr.github.io/wsm-rs/gpu/#low-latency-video-encoding).
- Without reims-vgpu, macOS in Orchard draws without a GPU, so apps that sample the screen under the pointer (Digital Color Meter, Magnifier) crash macOS's window server, which signs you out. orchard-agent quits them as soon as they start on a Mac without a GPU. With an older agent, hold Shift while you sign in if you are signed out repeatedly: macOS then skips reopening the apps from your last session.

## CLI reference

Run `wsm help` to browse commands or `wsm help macos27 startup` for a specific command. Help, setup and diagnostics support [12 languages](docs/config.md#cli-language). Set `WSM_LANG` to override your system language. Commands, options and JSON fields stay the same.

### Apps and files

| Command | What it does |
| --- | --- |
| `wsm run <app\|dmg\|pkg\|bundle-id> [args...]` | Launch a macOS app seamlessly (auto-resumes & waits past boot) |
| `wsm safari [url] [--webdriver]` | Launch Safari for WebKit testing (+ optional safaridriver :4444) |
| `wsm host-desktop [--all-displays] [--stop]` | Show the host desktop in macOS Screen Sharing so Mac apps can operate host windows |
| `wsm shell [--gui]` | Open an inline macOS zsh shell (or seamless Terminal.app with --gui) |
| `wsm apps [--sync-shortcuts]` | List installed macOS apps & sync Start Menu / .desktop launchers |
| `wsm install <file.dmg\|pkg\|app\|zip\|xip>` | Install Apple packages into macOS. Open Xcode to review its license or opt in with `--accept-xcode-license` |
| `wsm exec [-u USER] [--cd DIR] -- <cmd> [args]` | Run a command in macOS (also `wsm <cmd>`) |
| `wsm path <path> [--to-host]` | Translate Windows/Linux <-> macOS paths (wslpath-style) |
| `wsm mount-host` | Mount host drives at /Volumes/Host now (normally automatic) |
| `wsm register-shell` | Register Windows Explorer context menus for .dmg/.pkg/.app |

### Setup and instances

| Command | What it does |
| --- | --- |
| `wsm doctor` | Diagnose WHPX/KVM, Vulkan, reims-vgpu Metal 3, and QEMU readiness |
| `wsm macos27 status` | Check the [experimental macOS 27 build](docs/install/macos-27.md), selected boot image and running version |
| `wsm macos27 startup [--reopen-apps on\|off]` | Measure time until the guest agent responds and optionally change app restoration at sign-in |
| `wsm install-os [--macos tahoe\|sequoia\|...]` | First install: download macOS from Apple, create the disk, build OpenCore, boot the installer |
| `wsm setup [--download] [--download-installer] [--rebuild-opencore]` | Write wsm.toml, download the recovery image or Apple's full installer only, or rebuild the OpenCore image |
| `wsm wsl install \| status \| move-disk \| uninstall` | Windows: Orchard's own WSL distribution with a current QEMU and a fast Linux disk for macOS |
| `wsm apple-id sign-in \| status` | Sign macOS in to your Apple Account (iCloud, Messages, FaceTime) |
| `wsm airdrop setup \| status \| devices \| send \| doctor` | AirDrop through a Wi-Fi card on the host ([Owly](https://github.com/t4t5/owly)) |
| `wsm start \| stop \| pause \| resume` | Manage the background macOS runtime via wsmd |
| `wsm status [--json]` | VM state, resources, agent and integration settings (`wsm --status`) |
| `wsm list \| shutdown \| export \| import` | WSL-style instance management (`-l -v`, `--shutdown`, `--export`, `--import`) |
| `wsm unregister <i> [--yes] \| set-default <i>` | Delete an instance / make it the default (`--unregister`, `-s`) |
| `wsm agent install \| status \| bootstrap` | Install, inspect or first-time bootstrap orchard-agent (`wsm --update`) |
| `wsm view` | Show the macOS desktop for setup or troubleshooting |
| `wsm login [--password-stdin]` | Unlock a running Mac with its saved account or supply a password for this sign-in |
| `wsm browser [macos\|copy\|windows]` | Show or change how [ChatGPT and Codex sign-in links](docs/interop.md#chatgpt-and-codex-sign-in) open |
| `wsm autologin --user <u> --password <p>` | Configure hands-free macOS automatic login (kcpassword) |

### Development and diagnostics

| Command | What it does |
| --- | --- |
| `wsm mcp [--webdriver-url URL] [--output-dir DIR]` | Start the Safari MCP server |
| `wsm ios setup \| list \| boot [device] \| open <url> \| install <app> \| launch <id> \| screenshot [file] \| shutdown` | Run the iOS Simulator (needs full Xcode) as a native window |
| `wsm sim-tune` | Optimize iOS Simulator / CoreSimulator for vGPU |
| `wsm resources [--cpus N] [--memory MiB] [--resolution WxH] [--ui-scale S]` | Inspect or update CPUs, memory, resolution and scale |
| `wsm trim [--force]` | Disable optional background services and Spotlight indexing |
| `wsm compact` | Reclaim unused blocks from macos.qcow2 (`--free-space`: in seconds, while macOS runs; `--installers`: delete the kept macOS installers) |
| `wsm upgrade-macos [--version X] [--fetch] [--list]` | Upgrade macOS in place to the newest macOS 26 Tahoe |
| `wsm vm-cmd` | Print the exact configured QEMU WHPX/KVM command line |
| `wsm diagnostics` | Generate a redacted diagnostics bundle for troubleshooting |
| `wsm gpu info \| bench` | Inspect Vulkan vGPU & run multi-threaded benchmarks |
| `wsm gpu install [--download] [--remove]` | Give macOS a Metal GPU on the host graphics card with reims-vgpu, from its install or a downloaded release |
| `wsm gpu encoder` | Test the low-latency video encoder in macOS that ChatGPT Skydive and video calls need |
| `wsm bench-apps [dir] [--frames N]` | Measure package inspection and simulated frame throughput |

## Docker and CI support

The [Docker image](Dockerfile) packages `wsm`, `wsmd`, QEMU, OVMF and Vulkan drivers. Run the [Compose](docker-compose.yml) smoke test with the built-in simulator.

```bash
docker compose up --build
```

A macOS guest still needs hardware virtualization. On Linux, provide `/dev/kvm`, a provisioned disk and the relevant GPU and display sockets, then remove `--simulator` from the service command. On Windows, run `wsm.exe` and `wsmd.exe` directly for native windows. [Docker and CI guide](https://christophervr.github.io/wsm-rs/tutorials/docker-ci/)

## Architecture

`wsm` sends commands to `wsmd` on the host. Inside macOS, `orchard-agent` launches apps, reports their windows and mounts host drives. The host compositor presents each app alongside your other windows.

```mermaid
flowchart TB
    subgraph Host["Windows or Linux"]
        CLI["wsm"] -->|JSON-line RPC| Daemon["wsmd"]
        Daemon --> Runtime["QEMU with KVM or WHPX"]
        Daemon --> Windows["Win32, Wayland or X11"]
        Daemon --> Bridge["Files, clipboard and shortcuts"]
    end
    subgraph Guest["macOS"]
        Agent["orchard-agent"] <--> Apps["Safari, Terminal and other apps"]
        Driver["safaridriver"] --> Apps
    end
    Daemon <-->|WSM1| Agent
    CLI -.->|WebDriver on port 4444| Driver
    classDef host fill:#241d57,stroke:#afa2ff,color:#fff9ed
    classDef guest fill:#541c48,stroke:#ff91a1,color:#fff9ed
    class CLI,Daemon,Runtime,Windows,Bridge host
    class Agent,Apps,Driver guest
```

The display pipeline uses 64 × 64 tiles, CRC32 change detection and LZ4 compression. Optional `reims-vgpu` provides Metal 3 acceleration through Vulkan. See [GPU architecture](https://christophervr.github.io/wsm-rs/gpu/) for details.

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

## Releases and CI

[![CI](https://github.com/ChristopherVR/wsm-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/ChristopherVR/wsm-rs/actions/workflows/ci.yml)
[![Release](https://github.com/ChristopherVR/wsm-rs/actions/workflows/release.yml/badge.svg)](https://github.com/ChristopherVR/wsm-rs/actions/workflows/release.yml)

[CI](.github/workflows/ci.yml) checks style, runs the Rust tests and builds the workspace on Windows and Linux. Building from source requires [Rust 1.88 or newer](https://rustup.rs/).

After CI passes on `main`, the [release workflow](.github/workflows/auto-release.yml) checks for changes that ship to users. It bumps the version, dates the [changelog](CHANGELOG.md) and tags the release. Documentation-only changes skip the release. The [packaging workflow](.github/workflows/release.yml) publishes [downloads](https://github.com/ChristopherVR/wsm-rs/releases/latest), checksums, installers and a container image.

[Contributing](https://christophervr.github.io/wsm-rs/contributing/) · [Report an issue](https://github.com/ChristopherVR/wsm-rs/issues) · [Release notes](https://github.com/ChristopherVR/wsm-rs/releases)

## License

Dual-licensed under either of [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

Orchard is inspired by [mxhm11cr/WSM](https://github.com/mxhm11cr/WSM) (Apache-2.0). Release downloads contain only Orchard's own code. QEMU, the UEFI firmware and OpenCore are installed from their publishers (your distribution, the QEMU for Windows build, and the OpenCorePkg release) and are not redistributed by Orchard. See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).

Apple, macOS, Safari, Xcode, Metal and Finder are trademarks of Apple Inc.

<p align="center"><a href="https://christophervr.github.io/wsm-rs/"><img src="docs/assets/apple.svg" width="32" alt="Orchard documentation"></a></p>
