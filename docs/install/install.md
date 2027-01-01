---
title: Install Orchard
parent: Install
nav_order: 1
---

# Install Orchard

This page takes you from a clean Windows or Linux machine to a macOS app open on your desktop. It assumes you use the one-line installer. To place the files yourself, see [Manual installation steps](manual.md).

> **Warning:** Orchard is in early development. Expect bugs and missing features. Back up anything important before you rely on it.

## Prerequisites

### Both hosts

- A 64-bit x86 PC with hardware virtualization (Intel VT-x or AMD-V) turned on in the BIOS or UEFI settings.
- 8 GB of RAM at minimum. 16 GB or more is recommended, especially for Xcode or several apps at once. Orchard gives macOS 8192 MiB by default.
- A Vulkan-capable GPU with current drivers.
- Free disk space for the macOS disk image. `wsm install-os` creates an 80 GiB sparse disk by default (minimum 64 GiB), which only takes host space as macOS fills it.
- **The Apple SMC key**, from an Intel Mac or, without a Mac, from the public sources the key page lists. Orchard does not include it and macOS will not boot without it. See [The Apple SMC key](../apple-smc-key.md).

### Windows

- 64-bit Windows 10 version 21H2 or newer, or Windows 11.
- **QEMU for Windows**, from its publisher. The installer adds it with `winget`. Orchard uses its `qemu-img.exe` (for `wsm install-os`) and its UEFI firmware.
- **A runtime that boots macOS.** Stock QEMU on Windows Hypervisor Platform (WHPX) does not boot macOS: it hangs right after the macOS kernel starts. Use one of these:
  - **QEMU inside WSL 2 with KVM** (free, the default when `reims-vgpu` is missing). Orchard runs `qemu-system-x86_64` inside your default WSL distribution.
  - **The third-party `reims-vgpu` runtime.** It brings its own patched QEMU that runs on WHPX and adds Metal GPU acceleration. It is installed separately; `wsm.toml` points at its files. See [GPU acceleration](../gpu.md).

To set up WSL 2 with QEMU, run in PowerShell:

```powershell
wsl --install
```

Restart if asked, then install QEMU inside the WSL distribution (Ubuntu by default):

```bash
sudo apt install qemu-system-x86
```

You do not need to configure KVM yourself. Orchard turns on `kvm.ignore_msrs` and gives itself access to `/dev/kvm` in WSL when it starts the VM, and passes the firmware and disk paths as `/mnt/c/...` paths. Check that `/dev/kvm` exists inside WSL (`ls -l /dev/kvm`); WSL 2 exposes it when nested virtualization is available.

The `reims-vgpu` runtime needs **Windows Hypervisor Platform** turned on: open **Turn Windows features on or off**, tick **Windows Hypervisor Platform**, click OK and restart.

Orchard picks the runtime itself: `reims-vgpu` on WHPX when it is installed, otherwise QEMU in WSL 2. Set the environment variable `WSM_HYPERVISOR=wsl` or `WSM_HYPERVISOR=whpx` to override the choice. `wsm doctor` (below) shows which one it found.

### Linux

- An x86_64 Linux kernel with KVM, so that `/dev/kvm` exists and your user can open it. `/dev/vhost-vsock` is optional.
- glibc 2.35 or newer: Ubuntu 22.04+, Debian 12+, Fedora 36+ and similar.
- A Wayland compositor (with `xdg-shell`) or an X11 session, and PipeWire or PulseAudio for sound.
- QEMU (`qemu-system-x86_64`, `qemu-img`) and OVMF UEFI firmware from your distribution.

[Install on Linux hosts](linux-hosts.md) has the package commands and `/dev/kvm` permission steps.

## Step 1: Install the host tools

### Windows

Run this in PowerShell (no administrator rights needed):

```powershell
irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1 | iex
```

The installer:

1. Downloads `SHA256SUMS.txt` and `orchard-windows-x64.zip` from the latest GitHub release and checks the zip against its checksum. It stops if they do not match.
2. Unpacks `wsm.exe`, `wsmd.exe`, the README and the license files into `%LOCALAPPDATA%\wsm-rs\bin`.
3. Adds `%LOCALAPPDATA%\wsm-rs\bin` to your user `PATH` and to the current PowerShell session.
4. If QEMU is not installed, installs the official QEMU for Windows build with `winget install SoftwareFreedomConservancy.QEMU` (Windows may ask for permission). Its UEFI firmware comes with it, and `wsm` finds both in `C:\Program Files\qemu` on its own. Orchard does not include QEMU.
5. If neither `reims-vgpu` nor QEMU with KVM in WSL is present, prints how to set up WSL 2 (see [Windows](#windows) above). Then it prints `wsm --version` and the next steps.

To skip the QEMU step (for example, because you install QEMU yourself), pass `-NoQemu`:

```powershell
& ([scriptblock]::Create((irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1))) -NoQemu
```

Other installer parameters: `-Version <tag>` installs a specific release instead of the latest, and `-InstallDir <path>` installs somewhere else.

**Without the script:** download `orchard-windows-x64.zip` from the [latest release](https://github.com/ChristopherVR/wsm-rs/releases/latest), extract it, and double-click `wsm.exe` (or run `.\wsm.exe self install`). It does steps 2 to 5 above with the files you downloaded. See [Manual installation](manual.md).

### Linux

Run:

```bash
curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash
```

The installer:

1. Downloads `SHA256SUMS.txt` and `orchard-linux-x64.tar.gz` from the latest release and verifies the archive (it needs `sha256sum` or `shasum`).
2. Installs `wsm` and `wsmd` into `~/.local/bin`.
3. If `~/.local/bin` is not on your `PATH`, appends an `export PATH=...` line to `~/.zshrc`, `~/.bashrc` or `~/.profile`.
4. Checks for `qemu-system-x86_64` and an OVMF firmware file. If either is missing it prints the exact package command for your distribution (apt, dnf, pacman or zypper).

Options, passed after `bash -s --`: `--version=<tag>` and `--dir=<path>`. For example, to install a specific release:

```bash
curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash -s -- --version=v0.1.2
```

The Linux release does not bundle QEMU or OVMF. Install them from your distribution as described in [Install on Linux hosts](linux-hosts.md).

### Install with a package manager

Instead of the installer scripts you can install Orchard with a package manager. It then updates Orchard together with your other packages. Each package installs only `wsm` and `wsmd`; continue with [Step 2](#step-2-check-that-your-machine-is-ready) afterwards. You do not need `wsm self install`.

| Package manager | Host | Install | Update |
|---|---|---|---|
| [winget](https://learn.microsoft.com/windows/package-manager/) | Windows | `winget install ChristopherVR.Orchard` | `winget upgrade ChristopherVR.Orchard` |
| [Scoop](https://scoop.sh/) | Windows | `scoop bucket add orchard https://github.com/ChristopherVR/scoop-orchard`<br>`scoop install orchard/orchard` | `scoop update orchard` |
| [Homebrew](https://brew.sh/) | Linux | `brew install ChristopherVR/orchard/orchard` | `brew upgrade orchard` |

- **winget** installs QEMU for Windows (`SoftwareFreedomConservancy.QEMU`) as a dependency. The package is waiting for approval in [microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs); until it is merged, use the installer script.
- **Scoop** does not install QEMU for you. Install it with `scoop install main/qemu` (or with winget). `wsm` finds QEMU in Scoop's `apps\qemu\current` folder, in `C:\Program Files\qemu` and on `PATH`.
- Chocolatey is not a supported distribution channel: the community repository rejected Orchard and submission has been discontinued.
- **Homebrew** (Linux only; Orchard does not run on macOS hosts) installs Homebrew's `qemu` as a dependency. The UEFI firmware still comes from your distribution: `sudo apt install ovmf` (Debian, Ubuntu), `sudo dnf install edk2-ovmf` (Fedora) or `sudo pacman -S edk2-ovmf` (Arch). Your user also needs access to `/dev/kvm`; see [Install on Linux hosts](linux-hosts.md).

Before you update Orchard with any of them, stop macOS with `wsm shutdown`, then run `wsm update` afterwards to update the agent inside macOS (see [Updates](#updates)). To uninstall, use the package manager's uninstall command (`winget uninstall`, `scoop uninstall`, `brew uninstall`); your macOS instances and settings are kept, see [Uninstall](#uninstall).

### Check the install

Open a new terminal and run:

```text
wsm --version
```

## Step 2: Check that your machine is ready

[![wsm doctor checking a Windows host](../media/doctor.gif)](../media/doctor.mp4)

```text
wsm doctor
```

`wsm doctor` reports the hypervisor (WHPX, KVM in WSL 2, or KVM on Linux), the Vulkan loader and GPU, whether the optional `reims-vgpu` Metal device is installed, where it found QEMU, the display server and audio backend, the recommended vCPU and RAM allocation, and the state of the Apple SMC key. Fix anything it reports as missing before you continue.

## Step 3: Save the Apple SMC key

Get the 64-character key (see [The Apple SMC key](../apple-smc-key.md), including [No Mac?](../apple-smc-key.md#no-mac)) and save it on one line in `apple-smc-key.txt` next to `wsm.toml`:

| Host | File |
|---|---|
| Windows | `%APPDATA%\wsm-rs\wsm\config\apple-smc-key.txt` |
| Linux | `~/.config/wsm/apple-smc-key.txt` |

You can set the `WSM_APPLE_SMC_KEY` environment variable instead. [The Apple SMC key](../apple-smc-key.md) explains how to read it. Run `wsm doctor` again: the `Apple SMC key` line should say `READY`.

## Step 4: Install macOS

Orchard downloads a macOS recovery image from Apple's recovery servers, boots it, and installs macOS onto the virtual disk without you clicking anything.

```text
wsm install-os --macos tahoe
```

`wsm --install` is the WSL-style spelling of the same command. First it shows the link to Apple's macOS software licence agreement and asks you to type `yes`: the unattended install runs Apple's installer with `--agreetolicense`, which accepts that agreement for you. Pass `--accept-macos-license` to accept it without the question (for scripts). Your answer is recorded in `runtime/license-acceptance.json`. Then `wsm install-os`:

1. Builds the OpenCore boot image if there is none yet (see [The OpenCore boot image](#the-opencore-boot-image) below).
2. Downloads `BaseSystem.dmg` for the chosen release from Apple and checks it against Apple's signed chunklist (a cached copy is checked again and replaced if it fails).
3. Converts it to a bootable image with `qemu-img` and creates the sparse virtual disk (`--disk-gb`, default 80, never less than 64). On Windows with the WSL2 backend, the disk goes into [Orchard's WSL distribution](#orchards-wsl-distribution-windows).
4. Downloads Apple's full installer for the release on the host (see [The full installer cache](#the-full-installer-cache)), or reuses the copy from an earlier install.
5. Boots macOS Recovery with a small read-only USB stick holding Orchard's setup scripts, opens Terminal by typing into the VM's keyboard, erases the 80 GiB disk as APFS `Macintosh HD`, copies the full installer onto it and runs Apple's installer (`startosinstall`), which restarts several times.
6. When macOS has installed, it starts the disk's own Recovery once more and sets macOS up offline: the account `orchard` with a random password, automatic login, no password for `sudo`, every Setup Assistant screen marked as seen, and orchard-agent with its token.
7. Starts macOS and waits until orchard-agent answers from the signed-in desktop.

It prints the stage, percent and elapsed time as it goes, for example `[Installing macOS] 61% (installing, disk 14.2 GiB) - 42m10s`. The whole install takes about 1 to 2 hours, mostly Apple's download. The PC does not go to sleep by itself meanwhile, but closing the lid still works as usual. Leave the VM's keyboard alone while Orchard types into Recovery (`wsm view` shows the screen). `wsm status` shows the progress from another terminal, and everything is logged to `logs/provision.log` in the data folder.

If a stage fails, `wsm install-os` stops with the reason, saves the screen as `logs/failure-screen.png` and keeps its progress in `runtime/setup-state.json`. Run `wsm install-os` again to continue from that stage (it does not erase an installed disk again).

Orchard saves the account in the instance's private `runtime/macos-account.json`. Run `wsm login` to unlock the matching account. The command checks the active macOS session and the password field before typing. It changes the saved file only when you supply a new password for that account, with `--password`, `--password-stdin` or at the prompt, and macOS confirms it.

### The full installer cache

Inside the VM, macOS can only download through QEMU's user-mode network, which is much slower than the host's own connection (18 MiB/s in the VM against 60 MiB/s on the host, measured on one PC). So `wsm install-os` downloads Apple's full installer (`InstallAssistant.pkg`, about 15 GB for macOS 15) on the host first:

- It looks up the newest full installer for the release in Apple's software update catalog, and downloads it over 8 connections. Every 10 MiB chunk is checked against Apple's integrity data. An interrupted download resumes where it stopped.
- The package is attached to the VM as a read-only disk. Recovery copies it to `Macintosh HD`, expands it with Apple's `installer` (which checks the package's Apple signature) and runs its `startosinstall`, so macOS needs no download.
- It is kept in `cache/macos-installers` in the data folder (the default instance's data folder, also for other instances) and reused by every later install. A newer macOS version replaces it.
- If Recovery cannot copy the package, if `startosinstall` fails, or if macOS restarts into Recovery instead of installing, Orchard checks the package on the host again against Apple's integrity data. This takes a minute or more, so it happens only after such a failure. A damaged package is deleted from `cache/macos-installers`. After a failed copy, Recovery downloads macOS instead. After a failed installation, setup stops and says so: run `wsm install-os` again, which downloads a new package and starts over on an erased disk. A package of your own (`--installer`) is never deleted or changed; setup then says that your file is damaged.
- If the catalog cannot be reached, the drive has too little space, or the copy fails in Recovery, the install falls back to Recovery downloading macOS as before.

`wsm setup --macos <RELEASE> --download-installer` downloads it ahead of time. `--no-installer-cache` skips it. `wsm compact --installers` deletes the kept installers to free the space.

### Orchard's WSL distribution (Windows)

With the WSL2 backend, QEMU runs inside WSL. WSL reaches the Windows drive through a file-sharing layer that is much slower than its own Linux disk: on one PC, writes were 5 times slower and small random reads about 160 times slower. Linux distributions also ship old QEMUs (Ubuntu 22.04: QEMU 6.2).

So for a new install, `wsm install-os` creates a small WSL distribution named `Orchard` (Alpine Linux with a current QEMU from Alpine's packages, 11.1 in December 2026). Its disk file is in `wsl/Orchard` in the data folder. The macOS disk and the recovery image go inside it, at `\\wsl.localhost\Orchard\var\lib\orchard\images\<VM name>\`, which `wsm.toml` names as `disk_image`. Orchard then runs QEMU in this distribution, also for VMs whose disks stay on the Windows drive. Your own WSL distributions are not changed.

| Command | What it does |
| --- | --- |
| `wsm wsl install` | Creates the distribution (`wsm install-os` does it when needed). |
| `wsm wsl status` | Whether it exists, its QEMU version, and where this instance's disk is. |
| `wsm wsl move-disk [--delete-original]` | Moves an existing macOS disk from the Windows drive into the distribution. macOS must be shut down. |
| `wsm wsl uninstall --yes` | Removes the distribution and every macOS disk inside it. |

`--no-wsl-distro` on `wsm install-os` keeps the disk on the Windows drive. `WSM_WSL_DISTRO=<name>` runs QEMU in another distribution (empty: the default distribution). Back up a disk inside the distribution like any other file: `copy \\wsl.localhost\Orchard\var\lib\orchard\images\wsm-macos-default\macos.qcow2 D:\backup\` while macOS is shut down, or `wsl --export Orchard orchard.tar`.

When the macOS Recovery for your release has no command-line installer, Orchard opens Apple's installer in a window instead: click **Continue**, **Agree**, choose **Macintosh HD** (already erased) and **Continue**. Orchard takes over again when macOS has installed.

### Guided install (`--manual`)

`wsm install-os --manual` keeps the older, guided install: it starts Recovery and opens its window, and you erase the disk, install macOS and create your account yourself:

1. Open **Disk Utility**, select the `APPLE SSD SM1024G` disk and erase it as **APFS**.
2. Quit Disk Utility and choose **Reinstall macOS** (or **Install macOS**). The installer downloads the rest of macOS from Apple and restarts several times.
3. Finish the macOS setup assistant and create your user account. Remember the password: `wsm login`, `wsm autologin` and `wsm trim` can use it later.

### `wsm repair`

`wsm repair` redoes only the first-boot setup on a disk that already holds macOS: it restarts macOS into the disk's Recovery and writes the `orchard` account (same password), automatic login, the Setup Assistant settings and orchard-agent again, then waits for the agent. Use it when macOS stops at Setup Assistant or the login window, or the agent is broken. On macOS 13 it also takes off the protection that Apple's installer left on folders such as `/Users` when an older Orchard installed it from the full installer. Save your work in macOS first: the VM restarts.

`--macos` accepts `tahoe` (26), `sequoia` (15), `sonoma` (14), `ventura` (13) and `monterey` (12), by name or number. The default is `tahoe`. See [macOS versions and the Apple SMC key](macos-versions.md).

### The OpenCore boot image

macOS starts through the OpenCore boot loader. Orchard builds its boot image on your machine; nothing from Apple is included:

1. It downloads the official OpenCorePkg 1.0.9 RELEASE zip from acidanthera's GitHub releases (BSD-3-Clause), checks its pinned SHA-256, and caches it in `runtime/opencore/` in the data folder.
2. It generates `config.plist` for the VM and checks it with OpenCore's own `ocvalidate`.
3. It writes a GPT disk image with a FAT32 EFI partition to `runtime/firmware/OpenCore.img` in the data folder.

The data folder is `%LOCALAPPDATA%\wsm-rs\wsm\data` on Windows and `~/.local/share/wsm` on Linux. If `vm.opencore_image` in `wsm.toml` already points to an existing image (for example the one from `reims-vgpu`), Orchard keeps it. To build a fresh image, run `wsm setup --rebuild-opencore`; it keeps the machine's SMBIOS UUID, ROM, serial number and board serial (MLB).

#### Machine identity (iMessage and FaceTime)

Each image Orchard builds gets its own identity as an `iMac20,1`: a random system UUID, a random 6-byte ROM, and a serial number and board serial (MLB) in Apple's real format, generated the same way as acidanthera's `macserial` tool. The network card is marked as built-in, so macOS reports `en0` as a built-in interface. Apple's iMessage and FaceTime need all of this to activate.

Images built by Orchard 0.1.7 and earlier carry OpenCore's placeholder serial (`W00000000001`), which Apple rejects. Run `wsm setup --rebuild-opencore` once (with macOS shut down) to give the image a real serial and MLB; the UUID and ROM stay the same, so macOS keeps its settings. If `vm.opencore_image` points to an image from `reims-vgpu` instead, a rebuild replaces it with Orchard's image, which does not include reims-vgpu's graphics kexts: set `SystemSerialNumber` and `MLB` in that image's own `config.plist` instead.

The serial is random, so it is unlikely but possible that it belongs to a real Mac. If Apple's [Check Coverage](https://checkcoverage.apple.com) page recognises it, rebuild with a new identity: move the image away and run `wsm setup --rebuild-opencore`.

### `wsm setup`

`wsm setup` writes `wsm.toml`, builds the OpenCore boot image if it is missing, and records any power-user overrides (`--recovery-dmg`, `--disk-image`, `--qemu`, `--opencore`, `--ovmf-code`). With `--download` it only downloads and verifies `BaseSystem.dmg`; it does not create the disk or start the installer. `--check-only` resolves Apple's download URL without downloading. For a first install, use `wsm install-os`. It reuses a recovery image that `wsm setup --download` already downloaded.

## Step 5: Install the in-guest agent

`orchard-agent` is a small helper inside macOS. It runs commands for `wsm`, reports app windows so they can appear on your desktop, and mounts your host drives at `/Volumes/Host`. Most `wsm` features need it.

The unattended `wsm install-os` already installed it: it downloads the prebuilt x86_64 agent of your `wsm` version from the GitHub release and checks it against the release's `SHA256SUMS.txt`. Skip to step 6 when `wsm agent status` answers. A development build has no release, so `wsm install-os` finishes without the agent and says so; then (and after `wsm install-os --manual`) install it as follows. Allow the folder access macOS asks for the first time an app uses your host drives.

1. In macOS, open Terminal and install the Xcode Command Line Tools, which the agent needs to compile:

   ```bash
   xcode-select --install
   ```

2. On the host, with the VM running (`wsm start` if it is not), stage the agent:

   ```text
   wsm agent bootstrap
   ```

   It prints a one-line command. Paste that line into Terminal in macOS. It downloads the agent from the host bridge, compiles it and starts it.
3. macOS asks whether the agent may use your host drives and your Desktop, Documents and Downloads folders. Click **Allow** for each.
4. Check it on the host:

   ```text
   wsm agent status
   ```

## Step 6: Start macOS and open an app

```text
wsm start
wsm run safari
```

`wsm start` starts `wsmd` if needed and boots macOS in the background. `wsm run` opens one app as its own window on your desktop, without the macOS desktop around it. Plain `wsm` opens a macOS shell in your terminal.

If the desktop locks, run `wsm login`. For the first sign-in after boot, orchard-agent may be offline. Use `wsm view` to select the account and focus the password field before supplying a password. `wsm login` prompts with hidden input when it cannot use a saved account. Scripts can supply one line with `--password-stdin`.

To sign in automatically at startup, run the following command.

```text
wsm autologin --user <your-macos-user>
```

`wsm autologin` asks for the password with hidden input if you leave out `--password`.

To put every macOS app in the Start Menu (Windows) or your application menu (Linux):

```text
wsm apps --sync-shortcuts
```

Next, read [Basic commands](../basic-commands.md) and [Set up a development environment](../setup/dev-environment.md).

## Updates

Orchard does not update itself. When a newer release exists, `wsm status` says so and names the command for Scoop, Homebrew and the installer scripts, or links the release page. It asks GitHub at most once a day; see [`[updates]`](../config.md#updates) to turn this off. To update:

1. Stop macOS and the daemon with `wsm shutdown`, then run the installer command again (or your package manager's update command, see [Install with a package manager](#install-with-a-package-manager)). It downloads the latest release and replaces the files in the install folder. (On Windows a running program cannot be overwritten, which is why `wsmd.exe` must be stopped first.)
2. Update the agent inside macOS to the version that ships with the new `wsm`:

   ```text
   wsm update
   ```

   `wsm update` is the same as `wsm agent install` (and `wsm --update`). It uploads the agent source, compiles it in macOS (about a minute) and restarts it.

Check the [Release notes](../release-notes.md) for changes. macOS itself updates through Software Update inside macOS. To move a VM installed with an older release to macOS 26 Tahoe, run `wsm upgrade-macos`; see [macOS versions](macos-versions.md#upgrading-macos-later).

## Uninstall

1. Stop everything: `wsm shutdown`.
2. Delete the macOS instance and its disk if you no longer need it: `wsm unregister macOS` (asks you to type the name, or pass `--yes`). Instances you imported have their own names (list them with `wsm list`), and their disks live in the folder you gave `wsm import`.
3. Run `wsm self uninstall` (add `--dir <path>` if you installed somewhere else). It removes:

   - `wsm`, `wsmd` and the README and license files from the install folder;
   - the launchers Orchard made: on Windows the Start Menu, Desktop and pinned taskbar shortcuts of macOS apps, on Linux the `.desktop` entries and their icons;
   - on Windows, the per-user `.dmg`, `.pkg` and `.app` handlers of `wsm register-shell`, and the install folder from your user `PATH`.

   Launchers and handlers that run another copy of `wsm` which still exists are left alone. On Windows the running `wsm.exe` cannot delete itself: it is renamed to `wsm.old`, which you can delete afterwards.

4. On Linux, remove the `# Orchard (wsm-rs)` line the installer added to your shell profile.
5. To remove the rest, delete these folders:

   | | Windows | Linux |
   |---|---|---|
   | Configuration, SMC key, instances | `%APPDATA%\wsm-rs\wsm\config` | `~/.config/wsm` |
   | Disk images, recovery downloads, runtime | `%LOCALAPPDATA%\wsm-rs\wsm\data` | `~/.local/share/wsm` |

If you installed with a package manager, uninstall the package instead of step 3. The package manager does not remove launchers or file associations: delete the **Orchard macOS Apps** Start Menu folder (Linux: the `Orchard.macOS.App.*.desktop` entries in `~/.local/share/applications`) and any Desktop shortcuts yourself.
