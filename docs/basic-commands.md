---
title: Basic commands
nav_order: 6
---

# Basic commands

`wsm` is Orchard's command line. It has named subcommands (`wsm start`, `wsm run`, ...) and also accepts the same shapes as `wsl.exe` (`wsm -l -v`, `wsm --shutdown`, `wsm ls -la`). This page lists every command with its important options, grouped by task. `wsm --help` and `wsm <command> --help` show the full help on your machine, in [12 languages](config.md#cli-language).

Commands are shown as you type them in PowerShell, Command Prompt or a Linux shell. On Windows, `wsm` and `wsm.exe` are the same.

## Options for every command

| Option | Meaning |
|---|---|
| `--instance <NAME>` | Run the command against another macOS instance. WSL's `-d <distro>`; `wsm -d <NAME> ...` and `wsm --distribution <NAME> ...` also work. Without it, `wsm` uses the default instance (see `wsm list`). |
| `--config <CONFIG>` | Use a specific `wsm.toml` file instead of the instance's own. |
| `-h`, `--help` | Show help. |
| `-V`, `--version` | Show the `wsm` version. |

## Run macOS programs from the host

[![Everyday wsm commands](media/basic-commands.gif)](media/basic-commands.mp4)

### `wsm` (no arguments)

```text
wsm
```

Opens an interactive macOS zsh shell inside your current terminal, like plain `wsl`. Ctrl+C and window resizing work. Leading options apply: `wsm --cd D:\src` starts the shell in that folder, and `wsm -d <instance>` picks the instance.

### `wsm <program> [args]`

```text
wsm sw_vers
wsm ls -la
wsm -- ls -la
wsm -e ls -la
```

Any first word that is not a `wsm` command runs as a program inside macOS. The program's output and exit code come back to your host terminal. `--`, `-e` and `--exec` force this even if the program name matches a `wsm` command.

By default the program starts in the macOS path of your current host folder (for example `/Volumes/Host/D/src/app` when you are in `D:\src\app`), if that folder is reachable from macOS. Options before the program:

| Option | Meaning |
|---|---|
| `-u <USER>`, `--user <USER>` | Run as another macOS user, through `sudo -n` (works only when `sudo` needs no password prompt). |
| `--cd <DIR>` | Start in this folder. Host paths such as `C:\src` are translated. |
| `-d <NAME>`, `--instance <NAME>` | Use another instance. |

### `wsm exec`

```text
wsm exec [--user <USER>] [--cwd <DIR>] [--timeout <SECONDS>] <COMMAND> [ARGS]...
```

Place Orchard options before the program name. For example, `wsm exec --timeout 30 git --help` gives Git 30 seconds to show its help. Every flag after the program name goes to the program. The default timeout is 7200 seconds.

Use `--user` or `-u` to select the macOS user. Use `--cwd` or `--cd` to set the working folder. Orchard translates host paths. The short form `wsm <program>` starts in your current host folder when it is shared. With `wsm exec`, you need to request that folder explicitly. A single quoted command can use zsh pipes, as in `wsm exec "ls | wc -l"`.

### `wsm shell`

```text
wsm shell [--cd <DIR>] [--gui] [--win-frame]
```

Opens the inline macOS zsh shell (the same as plain `wsm`). `--gui` opens the macOS Terminal app as its own window instead, and `--win-frame` gives that window a standard Windows title bar.

## Install wsm itself

| Command | What it does |
|---|---|
| `wsm self install [--dir <folder>] [--no-qemu]` | Copy this `wsm` (and `wsmd`) to `%LOCALAPPDATA%\wsm-rs\bin` or `~/.local/bin`, add it to `PATH`, and on Windows install QEMU with winget if missing. Double-clicking `wsm.exe` does the same. |
| `wsm self uninstall [--dir <folder>]` | Remove `wsm` and the `PATH` entry. macOS instances and settings are kept. |

## Install and set up macOS

| Command | What it does |
|---|---|
| `wsm doctor` | Checks the host: WHPX, KVM in WSL 2 or KVM on Linux, Vulkan, the optional `reims-vgpu` device, QEMU, display server, audio, recommended vCPUs and RAM, and the Apple SMC key. |
| `wsm install-os [--macos <RELEASE>] [--disk-gb <N>] [--headless]` | The first-install command. Builds the OpenCore boot image if needed, downloads macOS recovery from Apple, converts it, creates the virtual disk (default 80 GiB, minimum 64) and boots the installer in a display window. `--headless` keeps it in the background. WSL form: `wsm --install`. |
| `wsm setup --macos <RELEASE> --download-installer` | Only downloads Apple's full installer for the release (about 15 GB) into the shared cache, so a later `wsm install-os` copies it instead of downloading macOS inside the VM. See [The full installer cache](install/install.md#the-full-installer-cache). |
| `wsm wsl install\|status\|move-disk\|uninstall` | Windows: Orchard's own WSL distribution, with a current QEMU and the macOS disk on a fast Linux file system. See [Orchard's WSL distribution](install/install.md#orchards-wsl-distribution-windows). |
| `wsm setup [--macos <RELEASE>] [--download] [--check-only]` | Writes `wsm.toml`, builds the OpenCore boot image if it is missing and, with `--download`, only fetches and verifies the macOS recovery image. `--check-only` only resolves Apple's download URL. It does not create the disk; use `wsm install-os` for a first install. |
| `wsm setup --rebuild-opencore` | Rebuilds the OpenCore boot image from the pinned OpenCorePkg release, keeping the machine's SMBIOS UUID, ROM, serial and MLB (an image with OpenCore's placeholder serial gets a real one, which iMessage and FaceTime need). See [The OpenCore boot image](install/install.md#the-opencore-boot-image). |
| `wsm apple-id sign-in [--account <EMAIL>]` | Opens the Apple Account sign-in in macOS and types the account (from `--account`, `WSM_APPLE_ID` or `[apple_id] account`); you type the password and verification code in the window. `wsm apple-id status` shows the signed-in account. See [AirDrop and Apple Account](airdrop.md). |
| `wsm airdrop setup\|status\|devices\|send\|doctor` | AirDrop through a supported Wi-Fi card on the host. See [AirDrop and Apple Account](airdrop.md). |
| `wsm setup --recovery-dmg <PATH> --disk-image <PATH> --qemu <PATH> --opencore <PATH> --ovmf-code <PATH>` | Power-user overrides: your own recovery or installer image, disk image, QEMU binary, bootloader image or UEFI firmware. Any subset can be given. |
| `wsm init [--write-opencore]` | Writes `wsm.toml` and prints the QEMU command the configuration produces. `--write-opencore` also writes the generated OpenCore `config.plist` to `opencore-config.plist` next to `wsm.toml`. |
| `wsm login [--password-stdin] [--wait-secs <N>]` | Resumes a paused Mac and checks its console. If locked, uses the matching saved account or prompts with hidden input. `--password-stdin` reads one line instead. Waits up to 30 seconds by default for the desktop to unlock. An unlocked desktop receives no keystrokes. If you supply a new password for the account Orchard created and macOS confirms it, Orchard saves it. |
| `wsm browser [macos\|copy\|windows]` | Shows the [ChatGPT and Codex sign-in preference](interop.md#chatgpt-and-codex-sign-in) without waking macOS. Choose the Mac browser, copied links on Windows or automatic handoff to Windows. |
| `wsm autologin [--user <USER>] [--password <PW>] [--disable]` | Turns macOS automatic login on (default user `orchard`) or off. Once per macOS session, `wsmd` puts back a part of it that macOS lost; what you turned off stays off. |
| `wsm agent bootstrap` | First install of `orchard-agent`: stages it on the host bridge and prints a line to paste into macOS Terminal. |
| `wsm agent install` | Updates and restarts the running agent. Compiles locally when Swift is available. Otherwise verifies and installs the Intel agent from the matching release. |
| `wsm update` | Same as `wsm agent install`. WSL form: `wsm --update`. |
| `wsm agent status` | Shows the agent's version and what is keeping macOS busy. |
| `wsm upgrade-macos [--version <VERSION>] [--fetch] [--list]` | Upgrades macOS in place to the newest macOS 26 Tahoe (downloads Apple's full installer, about 17.5 GB, and starts it). `--list` only lists installers, `--fetch` only downloads. macOS 27 and later are refused. |
| `wsm macos27 status\|startup` | The experimental macOS 27 build, and how long macOS takes to start. See [macOS 27](install/macos-27.md). |
| `wsm trim [--password <PW>] [--force]` | Turns off background macOS services (Spotlight indexing, Siri, tips, widgets and others) to lower idle CPU use. |

`--macos` takes `tahoe` (default), `sequoia`, `sonoma`, `ventura` or `monterey`, or the numbers 26, 15, 14, 13, 12. See [macOS versions](install/macos-versions.md).

## Start, stop and check status

| Command | What it does |
|---|---|
| `wsm start [--gui] [--win-frame]` | Starts `wsmd` if needed and boots macOS in the background. `--gui` also opens the full macOS desktop window. |
| `wsm stop [--force]` | Asks macOS to shut down, waits for it, and stops the VM of the current instance. If macOS does not shut down within 90 seconds, its power is cut and the exit code is 3 (see [Stopping macOS](troubleshooting.md#wsm-stop-says-that-macos-did-not-shut-down)). `--force` cuts the power at once. |
| `wsm shutdown` | Gracefully stops every instance's VM and its `wsmd` daemon. The next command starts a fresh daemon that reads `wsm.toml` again, so this is how configuration changes take effect. WSL form: `wsm --shutdown`. |
| `wsm -t <NAME>` | Stops one instance (`wsm --instance <NAME> stop --force`). WSL form: `--terminate`. |
| `wsm pause` / `wsm resume` | Pauses the VM's vCPUs so it uses no host CPU, and resumes it. Orchard also does this automatically when macOS is idle. |
| `wsm status [--json]` | Shows the VM state, resources, agent and integration settings. `--json` prints the raw daemon status. WSL form: `wsm --status`. |
| `wsm view [--addr <ADDR>] [--win-frame]` | Opens the full macOS desktop in a window for a running VM. |
| `wsm daemon [--headless]` | Runs `wsmd` in the foreground. `wsm` starts it automatically when needed; `--headless` is for Docker and CI. |

## Run macOS apps

| Command | What it does |
|---|---|
| `wsm run <TARGET> [ARGS]...` | Opens a macOS app as its own window on your desktop, resuming or starting macOS if needed. `TARGET` is an app name (`safari`, `Notes`), a bundle identifier, or a `.dmg`, `.pkg` or `.app` path. |
| `wsm run <TARGET> --gui` | Forces a separate window, for example `wsm run Terminal --gui` (without `--gui`, `wsm run Terminal`, `zsh`, `bash` or `shell` opens the inline shell instead). |
| `wsm run <TARGET> --win-frame` | Wraps the app in a standard Windows title bar instead of macOS window chrome. |
| `wsm run --window-id <ID> <TARGET>` | Attaches to one specific macOS window. Used internally for windows that pop out of an app. |
| `wsm windows` | Lists the macOS app windows the agent reports. |
| `wsm apps [--sync-shortcuts]` | Lists installed macOS apps. `--sync-shortcuts` creates a launcher with the app's icon for every app: in the **Orchard macOS Apps** Start Menu folder on Windows, as `.desktop` entries on Linux. |
| `wsm shortcut <APP> [--desktop]` | Creates a Start Menu launcher for one app that opens only that app. `--desktop` also puts a shortcut on the Desktop. |
| `wsm install <PATH> [--inspect-only]` | Installs a `.dmg`, `.pkg`, `.app`, `.zip` or `.xip` from the host into macOS. Use `--accept-xcode-license` only to accept the license for this Xcode installation and run first-launch setup. `--inspect-only` checks the package on the host without installing. |
| `wsm host-desktop [--all-displays] [--stop]` | Windows only: shows your main display to the Mac apps running in Orchard, so apps that operate the screen can use your Windows apps. ChatGPT Skydive does not need it: Orchard shares by itself while Skydive runs. See [ChatGPT Skydive on Windows](tutorials/chatgpt-skydive.md). |
| `wsm register-shell` | Windows only: adds per-user Explorer handlers so double-clicking a `.dmg`, `.pkg` or `.app` opens it with Orchard. |

See [Run macOS GUI apps](gui-apps.md).

## Files and paths

| Command | What it does |
|---|---|
| `wsm path <PATH>` | Translates a host path to its macOS path, for example `D:\src\app` to `/Volumes/Host/D/src/app` on Windows, or `/srv/app` to `/Volumes/Host/root/srv/app` on Linux. |
| `wsm path <PATH> --to-host` | Translates a macOS path back to the host path. |
| `wsm mount-host` | Mounts the host drives at `/Volumes/Host` now and syncs network settings in macOS. This normally happens automatically when macOS starts. WSL form: `wsm --mount`. |

See [Working across file systems](filesystems.md).

## Manage instances

An instance is one macOS VM with its own disk, `wsm.toml` and block of local ports, like a WSL distribution. The built-in instance is called `macOS`.

| Command | WSL form | What it does |
|---|---|---|
| `wsm list [-v] [--running] [-q]` | `wsm -l -v`, `wsm --list --running` | Lists instances. `-v` adds a table with state, vCPUs, RAM and disk path (the default instance is marked `*`), `--running` shows only running or paused ones, `-q` prints names only. |
| `wsm list --online` | `wsm -l -o` | Lists the macOS releases that can be installed. |
| `wsm export <NAME> <FILE>` | `wsm --export <NAME> <FILE>` | Exports a stopped instance to a `.tar` archive (disk and `wsm.toml`), or only its disk if `FILE` ends in `.qcow2`. |
| `wsm import <NAME> <INSTALL_DIR> <FILE> [--in-place]` | `wsm --import ...` | Creates an instance from an exported `.tar` or a `.qcow2` disk, in `INSTALL_DIR`. `--in-place` registers a `.qcow2` where it is instead of copying it. |
| `wsm unregister <NAME> [--yes]` | `wsm --unregister <NAME>` | Permanently deletes a stopped instance and its disk. Asks you to type the name unless you pass `--yes`. |
| `wsm set-default <NAME>` | `wsm -s <NAME>` | Makes an instance the default. |

Export and unregister need the instance to be stopped (`wsm -t <NAME>`). See [Manage macOS instances](instances.md).

## Configuration and resources

| Command | What it does |
|---|---|
| `wsm resources` | Shows vCPUs, memory, display resolution, UI scale and idle settings. WSL-style alias: `wsm --manage`. |
| `wsm resources --cpus <N> --memory <MiB> --resolution <WxH> --ui-scale <S>` | Changes them (vCPUs 2 to 16, memory from 4096 MiB, UI scale `auto` or 100 to 300 in steps of 25). Run `wsm --shutdown` to apply; the next command starts macOS with the new settings. |
| `wsm resources --disk-gb <GiB>` | Makes the macOS disk larger. macOS must be shut down. See [Make the disk larger](disk-space.md#make-the-disk-larger). |
| `wsm compact` | Compacts the macOS disk image with zstd compression to reclaim host disk space. The VM must be stopped. |
| `wsm compact --free-space` | Frees the space of files deleted in macOS, in seconds and while macOS runs. See [Manage disk space](disk-space.md). |
| `wsm compact --installers` | Deletes Apple's full macOS installers (about 15 GB each) kept for later installs. |
| `wsm vm-cmd` | Prints the exact QEMU command line for the current configuration (the Apple SMC key is replaced by a placeholder). |

Most settings live in `wsm.toml`. See [Advanced settings configuration](config.md) and [Manage disk space](disk-space.md).

## Devices

```text
wsm devices list
wsm devices enable <KIND> [--usb <VID:PID>]
wsm devices disable <KIND>
wsm devices attach <VID:PID>
wsm devices detach <VID:PID>
```

`KIND` is `audio`, `mic`, `bluetooth` or `webcam`. `list` shows the current passthrough settings and detects host audio, Bluetooth, webcam and USB devices. `--usb` passes a specific USB device through for Bluetooth or a webcam. `attach` and `detach` pass any host USB device by vendor and product ID (for example `05ac:12a8`). See [Connect devices](devices.md).

## Safari, WebDriver, MCP and the iOS Simulator

| Command | What it does |
|---|---|
| `wsm safari [URL] [--webdriver] [--win-frame]` | Opens Safari as a native window (default URL `https://webkit.org`). `--webdriver` also starts `safaridriver` on port 4444 for Selenium and other WebDriver clients. |
| `wsm mcp [--webdriver-url <URL>] [--output-dir <DIR>]` | Runs a stdio MCP server, compatible with the Playwright MCP tool set, that drives real Safari through `safaridriver`. Screenshots, PDFs and snapshots go to `--output-dir` (default `<temp>/wsm-mcp-output`). |
| `wsm ios setup` | Checks for Xcode and downloads the iOS Simulator runtime if it is missing. |
| `wsm ios list` | Lists simulator devices. |
| `wsm ios boot [DEVICE] [--headless]` | Boots a simulator (default: an iPhone on the newest iOS) as a native window. `DEVICE` is a name, partial name or UDID. |
| `wsm ios open <URL>` | Opens a URL in Mobile Safari on the booted simulator. Host `localhost` URLs work. |
| `wsm ios install <APP>` | Installs a simulator build (`.app`) from a host path. |
| `wsm ios launch <BUNDLE_ID>` | Launches an installed app. |
| `wsm ios screenshot [FILE]` | Saves a PNG of the simulator to a host file (default `simulator.png`). |
| `wsm ios shutdown` | Shuts down every simulator and quits Simulator.app. |
| `wsm sim-tune` | Tunes booted simulators for lower CPU use. `wsm ios boot` applies it automatically. |

The iOS Simulator needs full Xcode and has not been verified end to end yet. See [Safari and WebDriver testing](tutorials/safari-webdriver.md), [AI agents and MCP](tutorials/ai-agents-mcp.md) and [iOS Simulator](tutorials/ios-simulator.md).

## Diagnostics and benchmarks

| Command | What it does |
|---|---|
| `wsm doctor` | Host readiness check (see above). |
| `wsm diagnostics` | Writes a redacted report (host capabilities, `wsm.toml`, QEMU and serial logs, a GPU check with `reims-vgpu`) to your Desktop for bug reports. |
| `wsm gpu info` | Probes the Vulkan loader and host GPU. |
| `wsm gpu install [--download] [--remove]` | Gives macOS a Metal GPU on the host graphics card with `reims-vgpu`. See [GPU acceleration](gpu.md#install). |
| `wsm gpu encoder` | Tests the low-latency video encoder that ChatGPT Skydive and video calls need. |
| `wsm gpu bench [--shaders <N>] [--width <W>] [--height <H>]` | Benchmarks Orchard's shader translation and dirty-tile compositor on the host (defaults: 256 shaders, 1920x1080). |
| `wsm bench-apps [DIR] [--frames <N>]` | Inspects real `.dmg`, `.pkg` and `.app` files in `DIR` (default `bench-apps`) and benchmarks the frame pipeline on a built-in simulator, not real macOS. |

See [Troubleshooting](troubleshooting.md).

## WSL to Orchard quick reference

| WSL | Orchard |
|---|---|
| `wsl` | `wsm` |
| `wsl <command>` / `wsl -- <command>` / `wsl -e <command>` | `wsm <command>` / `wsm -- <command>` / `wsm -e <command>` |
| `wsl --cd <dir>` | `wsm --cd <dir>` |
| `wsl -u <user>` | `wsm -u <user>` |
| `wsl -d <distro>` | `wsm -d <instance>` or `wsm --instance <instance>` |
| `wsl --install` | `wsm --install` (`wsm install-os`) |
| `wsl -l -v`, `wsl -l --running`, `wsl -l -o` | `wsm -l -v`, `wsm -l --running`, `wsm -l -o` |
| `wsl --status` | `wsm --status` |
| `wsl --update` | `wsm --update` (updates `orchard-agent` in macOS, not the host tools) |
| `wsl --shutdown` | `wsm --shutdown` |
| `wsl -t <distro>` | `wsm -t <instance>` |
| `wsl --export` / `--import` | `wsm --export` / `--import` |
| `wsl --unregister <distro>` | `wsm --unregister <instance>` |
| `wsl -s <distro>` | `wsm -s <instance>` |
| `wsl --mount` | `wsm --mount` (mounts the host drives in macOS; attaching a physical disk, as WSL's `--mount` does, has no Orchard equivalent) |
| `wsl --manage` | `wsm --manage` (shows or changes VM resources) |
| `wslpath` | `wsm path` |

See [Orchard and WSL compared](compare.md) for the bigger picture.
