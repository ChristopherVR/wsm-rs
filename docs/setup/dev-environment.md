---
title: Set up a development environment
nav_order: 5
---

# Set up a development environment

Once macOS is installed (see [Install Orchard](../install/install.md)), a few steps make it a comfortable place to build and test software from your Windows or Linux machine. This page covers the macOS user account, keeping macOS and Orchard up to date, Apple's developer tools, Homebrew, terminals, editors, Git, and VM resources.

## Your macOS user account and password

You create a macOS user account in the setup assistant at the end of the macOS installation. It is a normal macOS administrator account, separate from your Windows or Linux account. Orchard uses it as follows:

- `wsm`, `wsm shell` and `wsm <program>` run as this user.
- `wsm login` types the password at the macOS login screen for you (it asks with hidden input, or reads one line from standard input with `--password-stdin`).
- `wsm autologin --user <name>` sets up automatic login so macOS starts straight to the desktop. Without `--user` it assumes a user named `orchard`, and without `--password` it asks for the password. `wsm autologin --disable` turns it off.
- `wsm -u root <command>` (or `wsm exec --user root`) runs a command as another user through `sudo -n`. Because `-n` never prompts, this only works when `sudo` does not need a password at that moment. Use `sudo` inside `wsm shell` when it does.

If you forget the password, reset it from macOS Recovery as you would on a Mac. Orchard cannot recover it.

## Keep macOS up to date

Install macOS updates with **System Settings > General > Software Update** inside macOS (open the full desktop with `wsm view`), or with `softwareupdate` in a macOS shell.

`wsm upgrade-macos` upgrades a VM on an older release to the newest macOS 26 Tahoe in place. It downloads Apple's full installer (about 17.5 GB) on the host, like `wsm install-os` (several connections, checked against Apple's integrity data, kept for later installs and instances), plugs it into the running VM as a read-only USB disk, expands it in macOS and starts it. macOS restarts on its own to finish (30 to 60 minutes). If the host cannot hand the installer over, macOS downloads it through Software Update instead, which is several times slower. macOS needs about 40 GB free. `--list` only lists the installers Apple offers, `--fetch` only downloads, and `--version <version>` picks another version. Orchard cannot run macOS 27 or later; see [macOS versions](../install/macos-versions.md).

## Keep orchard-agent up to date

`orchard-agent` is the helper inside macOS that runs commands, reports windows and mounts host drives. Each `wsm` release ships a matching agent. After you update Orchard on the host, update the agent:

```text
wsm update
```

`wsm update` is the same as `wsm agent install` and `wsm --update`. It uploads the agent source, compiles it inside macOS (about a minute) and restarts it. `wsm agent status` shows the running agent's version and what is keeping macOS busy.

## Xcode Command Line Tools or full Xcode

| | Command Line Tools | Full Xcode |
|---|---|---|
| Size | Small download | Many gigabytes |
| Gives you | `clang`, `swift`, `swiftc`, `git`, `make`, the macOS SDK | Everything in the Command Line Tools, plus the Xcode app, `xcodebuild` with full project support, the iOS Simulator and its runtimes |
| Needed for | `orchard-agent` (required), Swift packages, SwiftUI apps built with `swiftc` or SwiftPM | `wsm ios`, Xcode projects, iOS and other non-macOS platforms |
| Install | `xcode-select --install` in macOS Terminal | Download `Xcode_<version>.xip` from [developer.apple.com](https://developer.apple.com/download/all/) with your Apple ID, then `wsm install Xcode_<version>.xip` from the host |

The Command Line Tools are already installed if you installed `orchard-agent`.

`wsm install` on an Xcode `.xip` expands it into macOS, installs Xcode and runs its first-launch setup. `wsm run Xcode` checks again each time (`xcodebuild -checkFirstLaunchStatus`) and installs Xcode's additional components when they are missing, for example after Xcode updates itself from the App Store, so Xcode does not stop at its "Install additional components" password dialog. This needs `sudo` without a password in macOS; otherwise Xcode asks for your password once. `wsm run Xcode` also warns when macOS has less than 8192 MiB of memory.

iOS Simulator devices are tuned for a VM without a GPU (Reduce Motion and Transparency, background indexing and analysis off) however they are started: `wsm ios boot`, Xcode's Run button, the Simulator menu or `simctl`. `orchard-agent` checks for newly booted devices every 20 seconds and tunes each device once. Building SwiftUI apps with the Command Line Tools works today (the [Swift and Xcode tutorial](../tutorials/xcode-and-swift.md) builds an example in about 3 seconds from a host folder). Full Xcode and the iOS Simulator have **not been verified end to end** yet, because Xcode requires an Apple ID download. Xcode 26 needs macOS 26 Tahoe.

## Homebrew

[Homebrew](https://brew.sh) works inside macOS as it does on a Mac. Open a macOS shell with `wsm`, paste the install command from brew.sh, and follow its instructions to add `brew` to your shell profile. After that you can call it from the host like any macOS program (`orchard-agent` also looks in the usual Homebrew locations when it resolves a program name):

```text
wsm brew install node
```

## Terminals

[![A macOS shell in a Windows terminal](../media/macos-shell.gif)](../media/macos-shell.mp4)

| You want | Run |
|---|---|
| A macOS zsh shell inside your current Windows or Linux terminal | `wsm` or `wsm shell` |
| The shell to start in a host folder | `wsm --cd D:\src\app` or `wsm shell --cd D:\src\app` (translated to `/Volumes/Host/D/src/app`) |
| One macOS command, with its output and exit code passed back | `wsm <program> [args]`, for example `wsm sw_vers` |
| The macOS Terminal app as its own window | `wsm shell --gui` or `wsm run Terminal --gui` |

The inline shell supports raw input, Ctrl+C and resizing with your terminal window on both Windows and Linux. `wsm <program>` starts in the macOS path of your current host folder when that folder is reachable from macOS, so `wsm swift build` in a project folder builds that project.

Keyboard: in macOS app windows Orchard maps **Ctrl to Cmd** by default, so Ctrl+C and Ctrl+V copy and paste as you expect on Windows or Linux. Terminal, iTerm2 and Warp are exempt, so Ctrl stays Ctrl there. This is configurable in `wsm.toml` (`[compositor] keyboard_remap` and `remap_exempt_bundles`); see [Advanced settings configuration](../config.md). The clipboard is shared between host and macOS.

## Editors

The usual setup is to keep your source code on the host, edit it with your normal editor, and build or run it in macOS.

1. Open the project in Visual Studio Code (or any editor) on Windows or Linux.
2. macOS sees the same files through the host bridge at `/Volumes/Host`: `D:\src\app` on Windows is `/Volumes/Host/D/src/app`, and `/srv/app` on Linux is `/Volumes/Host/root/srv/app`. `wsm path` translates in both directions:

   ```text
   wsm path D:\src\app
   wsm path /Volumes/Host/D/src/app --to-host
   ```

3. Build and run from the host terminal in the project folder, for example `wsm swift build` or `wsm xcodebuild ...`. Edits you save on the host are visible in macOS right away.

Host drives are mounted automatically whenever macOS starts (`[automount] enabled = true`). `wsm mount-host` mounts them again if needed. See [Working across file systems](../filesystems.md) for details and performance notes.

You can also run a macOS editor as its own window, for example `wsm run "Visual Studio Code"` after installing it with `wsm install`.

Dev servers work across the boundary: a server listening in macOS is reachable on the same port at `localhost` on the host, and `wsm safari http://localhost:3000` reaches a server running on the host. See [Networking](../networking.md).

## Git

Git is part of the Command Line Tools, so `git` works in macOS. For a repository on a host drive, pick one side to run Git on (usually the host, with your existing credentials and SSH keys) rather than mixing host Git and macOS Git on the same working copy. If you do run Git in macOS, set your identity there too:

```bash
git config --global user.name "Your Name"
git config --global user.email "you@example.com"
```

Credentials and SSH keys in macOS are separate from the ones on your host.

macOS can also run host programs (interop, on by default): in a macOS shell, `notepad.exe file.txt` or `wsmhost <program>` runs the program on the host in the matching host folder. Turn this off with `[interop] enabled = false` in `wsm.toml`. See [Interop](../interop.md).

## Resources: CPUs, memory and display

`wsm resources` shows the VM's vCPUs, memory, display resolution, UI scale and idle settings. Pass options to change them:

```text
wsm resources --cpus 8 --memory 16384 --resolution 2560x1440 --ui-scale auto
```

| Option | Range |
|---|---|
| `--cpus` | 2 up to the number of host logical CPUs, at most 16 |
| `--memory` | In MiB: 4096 up to what the host can spare (Orchard keeps back a third of host RAM, at least 4096 MiB), at most 65536 |
| `--resolution` | `WIDTHxHEIGHT`, for example `1920x1080` (default) or `2560x1440` |
| `--ui-scale` | `auto` (default; follows the Windows display scaling) or 100 to 300 in steps of 25 |

Changes are saved to `wsm.toml`. Run `wsm --shutdown` to apply vCPU, memory and resolution changes; the next command starts macOS with them.

Defaults: half the host's logical CPUs (between 2 and 16) and 8192 MiB of RAM. Xcode is much more comfortable with 16384 MiB or more.

When nothing is using macOS (no app windows, shells, commands or WebDriver sessions), Orchard pauses the VM after 300 seconds so it uses no host CPU, and any `wsm` command wakes it. Paused macOS **keeps its memory**: macOS has no VirtIO balloon driver, so the RAM is not returned to the host while the VM exists. Stop it with `wsm stop` or `wsm shutdown` to free the memory.

To reduce background CPU use inside macOS, run `wsm trim`. It turns off Spotlight indexing, Siri, tips, widgets and other background services. `--password` lets it disable system-level services that need `sudo`, and `--force` applies the profile again. `wsm trim` also applies the [macOS settings Orchard keeps](../config.md#macos-settings-orchard-applies) (scroll direction, no screensaver or display sleep, Setup Assistant keys) and the host's time zone; with `--password` it can also set what needs administrator rights (display sleep, screen lock, time zone).

## Next steps

- [Basic commands](../basic-commands.md)
- [Run macOS GUI apps](../gui-apps.md)
- [Build apps with Swift and Xcode](../tutorials/xcode-and-swift.md)
- [Safari and WebDriver testing](../tutorials/safari-webdriver.md)
- [Manage disk space](../disk-space.md)
