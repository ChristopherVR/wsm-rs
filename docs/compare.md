---
title: Orchard and WSL compared
nav_order: 20
---

# Orchard and WSL compared

Orchard is modeled on WSL: `wsm` accepts the same command shapes as `wsl`, an Orchard *instance* plays the role of a WSL distribution, and `wsm.toml` plays the role of `.wslconfig` and `wsl.conf`. The guest is very different, though: a full macOS virtual machine instead of a Linux distribution. This page maps the commands and compares the features.

## Command mapping

[![WSL-style commands in Orchard](media/wsl-style-cli.gif)](media/wsl-style-cli.mp4)

`wsm` rewrites WSL-style arguments into its own subcommands, so either form works. The right-hand column shows the subcommand each form runs.

| WSL | Orchard | Runs | Notes |
|---|---|---|---|
| `wsl` | `wsm` | `wsm shell` | Interactive zsh inside macOS, in this terminal. |
| `wsl <command> [args]` | `wsm <command> [args]` | `wsm exec` | Output and exit code pass through. Starts in the macOS path of your current host folder. |
| `wsl -- <command>` / `wsl -e <command>` / `--exec` | `wsm -- <command>` / `wsm -e <command>` / `--exec` | `wsm exec` | Use `--` when the program name is also a `wsm` subcommand (for example `install` or `path`). |
| `wsl --cd <dir>` | `wsm --cd <dir>` | `wsm shell --cd` or `wsm exec --cwd` | Host paths are translated, for example `C:\src` to `/Volumes/Host/C/src`. |
| `wsl -u <user>` / `--user` | `wsm -u <user>` / `--user` | `wsm exec --user` | Runs as another macOS user through `sudo -n`. |
| `wsl -d <distro>` / `--distribution` | `wsm -d <instance>` / `--distribution` | `--instance <name>` | Every subcommand also accepts `--instance <name>`. |
| `wsl -l` / `--list` | `wsm -l` / `--list` | `wsm list` | |
| `wsl -l -v` / `--verbose` | `wsm -l -v` | `wsm list --verbose` | |
| `wsl -l --running` | `wsm -l --running` | `wsm list --running` | |
| `wsl -l -q` / `--quiet` | `wsm -l -q` | `wsm list --quiet` | |
| `wsl -l -o` / `--online` | `wsm -l -o` | `wsm list --online` | Lists the macOS releases that can be installed. |
| `wsl --install` | `wsm --install` | `wsm install-os` | Downloads macOS recovery from Apple, creates the disk and boots the installer. Default release `tahoe`; `--macos`, `--disk-gb`, `--headless`. |
| `wsl --shutdown` | `wsm --shutdown` | `wsm shutdown` | Stops every running instance. |
| `wsl -t <distro>` / `--terminate` | `wsm -t <instance>` / `--terminate` | `wsm stop --force` | |
| `wsl --export <distro> <file>` | `wsm --export <instance> <file>` | `wsm export` | A `.tar` archive, or only the disk if the file name ends in `.qcow2`. WSL's `--vhd` option has no equivalent. |
| `wsl --import <distro> <dir> <file>` | `wsm --import <instance> <dir> <file>` | `wsm import` | Accepts a `.tar` export or a `.qcow2` disk. |
| `wsl --import-in-place <distro> <file>` | `wsm --import <instance> <dir> <file.qcow2> --in-place` | `wsm import --in-place` | Registers a `.qcow2` disk where it is instead of copying it. |
| `wsl --unregister <distro>` | `wsm --unregister <instance>` | `wsm unregister` | Deletes the instance and its disk. Asks for confirmation unless you pass `--yes`. |
| `wsl -s <distro>` / `--set-default` | `wsm -s <instance>` / `--set-default` | `wsm set-default` | |
| `wsl --status` | `wsm --status` | `wsm status` | `--json` prints the raw daemon status. |
| `wsl --update` | `wsm --update` | `wsm update` | **Different meaning:** updates `orchard-agent` inside macOS to match this `wsm`, not Orchard itself. To update Orchard, re-run the installer. |
| `wsl --mount` | `wsm --mount` | `wsm mount-host` | **Different meaning:** mounts the host drives at `/Volumes/Host` inside macOS now (normally automatic). It does not attach a physical disk. |
| `wsl --manage <distro> ...` | `wsm --manage` | `wsm resources` | **Different options:** shows or sets vCPUs, memory, display resolution and UI scale (`--cpus`, `--memory`, `--resolution`, `--ui-scale`). `--disk-gb` is WSL's `--resize`, but only makes the disk larger. |
| `wsl --version` | `wsm --version` | | |
| `wsl --help` | `wsm --help` | | |
| `wslpath <path>` | `wsm path <path>` | `wsm path` | Host to macOS by default; `--to-host` goes the other way. |
| `.wslconfig` / `wsl.conf` | `wsm.toml` | `wsm init` | One file per instance. See [Advanced settings configuration](config.md). |

These WSL commands have no Orchard equivalent: `--set-version`, `--set-default-version`, `--debug-shell`, `--unmount`, and the `--install` options for choosing a distribution source (`--web-download`, `--from-file`, `--location` and similar).

For everyday use, see [Basic commands](basic-commands.md).

## Feature comparison

| Feature | WSL 2 | Orchard |
|---|---|---|
| Guest operating system | Linux distributions | macOS 12 Monterey to 26 Tahoe (Intel x86_64) |
| Kernel | Microsoft-built Linux kernel in a lightweight utility VM | The real macOS (Darwin) kernel in a full QEMU VM |
| Host operating systems | Windows | Windows and Linux |
| Hypervisor | Hyper-V virtual machine platform | QEMU with KVM: on Linux directly, on Windows inside WSL 2. Or the third-party `reims-vgpu` QEMU build on WHPX |
| Where the guest comes from | Distribution packages from a store or download | macOS recovery downloaded from Apple by `wsm install-os`; you also supply the Apple SMC key ([details](apple-smc-key.md)) |
| Several guests side by side | Yes, distributions | Yes, instances, each with its own disk, `wsm.toml` and block of loopback ports ([details](instances.md)) |
| GUI apps as native windows | WSLg | Built in: Win32 + DirectComposition on Windows, Wayland or X11 on Linux ([details](gui-apps.md)) |
| Full guest desktop | Not provided | `wsm view` |
| Shell in the current terminal | `wsl` | `wsm` (zsh) |
| Host files in the guest | `/mnt/c` and similar | `/Volumes/Host/C` and similar (`[automount] enabled = true` by default) ([details](filesystems.md)) |
| Guest files from the host | `\\wsl$` network share | No network share of the macOS disk; drag files out of Finder onto the host, or keep your work in a host folder that macOS sees under `/Volumes/Host` |
| Path translation | `wslpath` | `wsm path` |
| Run host programs from the guest | Interop, on by default | Interop, on by default (`notepad.exe` or `wsmhost <program>`; `[interop] enabled = false` turns it off) ([details](interop.md)) |
| Guest apps that operate host windows | Not provided | Mac apps such as ChatGPT Skydive can see and use your Windows desktop, on Windows hosts ([details](tutorials/chatgpt-skydive.md)) |
| Localhost forwarding | Yes | Yes, `[vm] localhost_forwarding = true` by default; ports already in use on the host are skipped ([details](networking.md)) |
| Clipboard and drag and drop | Clipboard | Two-way clipboard sync and two-way drag and drop |
| Launcher integration | Start Menu entries for Linux GUI apps | Start Menu shortcuts (Windows) or XDG `.desktop` entries (Linux) with app icons (`wsm apps --sync-shortcuts`, `wsm shortcut`) |
| Installing guest software | The distribution's package manager | `wsm install` for `.dmg`, `.pkg`, `.app`, `.zip` and `.xip` from the host, or anything inside macOS |
| GPU acceleration | GPU compute and Direct3D-backed Mesa | Metal only with the separately installed third-party `reims-vgpu` QEMU device ([details](gpu.md)) |
| Hardware passthrough | USB through usbipd-win | `wsm devices`: audio output, microphone, Bluetooth, webcam and USB devices by VID:PID ([details](devices.md)) |
| Idle behavior | The VM shuts down after a timeout and its memory is returned over time | The VM pauses after 300 s idle (`idle_pause_secs`) and uses no CPU. On Windows, the host compresses its memory. `idle_shutdown_secs` can stop it later to free all of it |
| Memory reclaim while running | Yes | Windows hosts: yes, by letting Windows compress what macOS does not use ([details](config.md#idle-auto-pause-and-memory)). Linux hosts: no |
| Disk format | `ext4.vhdx` | `macos.qcow2`, compacted with `wsm compact` ([details](disk-space.md)) |
| Backup and clone | `--export` / `--import` | `--export` / `--import` (`.tar` or `.qcow2`) |
| Licensing of the guest | Each distribution's own licenses | Apple's macOS license, which only permits running macOS on Apple-branded hardware ([details](legal.md)) |

## When to use which

Orchard does not replace WSL. Use WSL for Linux development on Windows. Use Orchard when you need something only macOS provides: Safari and WebKit, Swift and the Xcode toolchains, or a specific macOS app such as ChatGPT with Skydive. Both can run on the same Windows machine, since both use the Windows hypervisor.
