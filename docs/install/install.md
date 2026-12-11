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

Orchard downloads a macOS recovery image from Apple's recovery servers and boots it, then you install macOS onto the virtual disk the same way you would on a Mac.

```text
wsm install-os --macos tahoe
```

`wsm --install` is the WSL-style spelling of the same command. `wsm install-os`:

1. Builds the OpenCore boot image if there is none yet (see [The OpenCore boot image](#the-opencore-boot-image) below).
2. Downloads `BaseSystem.dmg` for the chosen release from Apple and checks it against Apple's signed chunklist (a cached copy is checked again and replaced if it fails).
3. Converts it to a bootable image with `qemu-img`.
4. Creates the sparse virtual disk (`--disk-gb`, default 80, never less than 64).
5. Starts the VM and opens the macOS display window. Pass `--headless` to stay in the terminal and open the window later with `wsm view`.

In the macOS Recovery window:

1. Open **Disk Utility**, select the `QEMU HARDDISK` disk and erase it as **APFS**.
2. Quit Disk Utility and choose **Reinstall macOS** (or **Install macOS**). The installer downloads the rest of macOS from Apple and restarts several times.
3. Finish the macOS setup assistant and create your user account. Remember the password: `wsm login`, `wsm autologin` and `wsm trim` can use it later.

`--macos` accepts `tahoe` (26), `sequoia` (15), `sonoma` (14), `ventura` (13) and `monterey` (12), by name or number. The default is `tahoe`. See [macOS versions and the Apple SMC key](macos-versions.md).

### The OpenCore boot image

macOS starts through the OpenCore boot loader. Orchard builds its boot image on your machine; nothing from Apple is included:

1. It downloads the official OpenCorePkg 1.0.8 RELEASE zip from acidanthera's GitHub releases (BSD-3-Clause), checks its pinned SHA-256, and caches it in `runtime/opencore/` in the data folder.
2. It generates `config.plist` for the VM and checks it with OpenCore's own `ocvalidate`.
3. It writes a GPT disk image with a FAT32 EFI partition to `runtime/firmware/OpenCore.img` in the data folder.

The data folder is `%LOCALAPPDATA%\wsm-rs\wsm\data` on Windows and `~/.local/share/wsm` on Linux. If `vm.opencore_image` in `wsm.toml` already points to an existing image (for example the one from `reims-vgpu`), Orchard keeps it. To build a fresh image, run `wsm setup --rebuild-opencore`; it keeps the machine's SMBIOS UUID and ROM.

### `wsm setup`

`wsm setup` writes `wsm.toml`, builds the OpenCore boot image if it is missing, and records any power-user overrides (`--recovery-dmg`, `--disk-image`, `--qemu`, `--opencore`, `--ovmf-code`). With `--download` it only downloads and verifies `BaseSystem.dmg`; it does not create the disk or start the installer. `--check-only` resolves Apple's download URL without downloading. For a first install, use `wsm install-os`. It reuses a recovery image that `wsm setup --download` already downloaded.

## Step 5: Install the in-guest agent

`orchard-agent` is a small helper inside macOS. It runs commands for `wsm`, reports app windows so they can appear on your desktop, and mounts your host drives at `/Volumes/Host`. Most `wsm` features need it.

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

If macOS stops at the login screen, sign in from the terminal with `wsm login`, or turn on automatic login:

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

Orchard has no self-update command yet. To update:

1. Stop macOS and the daemon with `wsm shutdown`, then run the installer command again. It downloads the latest release and replaces the files in the install folder. (On Windows a running program cannot be overwritten, which is why `wsmd.exe` must be stopped first.)
2. Update the agent inside macOS to the version that ships with the new `wsm`:

   ```text
   wsm update
   ```

   `wsm update` is the same as `wsm agent install` (and `wsm --update`). It uploads the agent source, compiles it in macOS (about a minute) and restarts it.

Check the [Release notes](../release-notes.md) for changes. macOS itself updates through Software Update inside macOS. `wsm upgrade-macos` lists Apple's full macOS installers and, with `--version <x> --fetch`, downloads one.

## Uninstall

There is no `wsm uninstall` command. Remove Orchard by hand:

1. Stop everything: `wsm shutdown`.
2. Delete the macOS instance and its disk if you no longer need it: `wsm unregister macOS` (asks you to type the name, or pass `--yes`). Instances you imported have their own names (list them with `wsm list`), and their disks live in the folder you gave `wsm import`.
3. Remove the files:

   | | Windows | Linux |
   |---|---|---|
   | Programs | `%LOCALAPPDATA%\wsm-rs\bin` | `~/.local/bin/wsm`, `~/.local/bin/wsmd` |
   | Configuration, SMC key, instances | `%APPDATA%\wsm-rs\wsm\config` | `~/.config/wsm` |
   | Disk images, recovery downloads, runtime | `%LOCALAPPDATA%\wsm-rs\wsm\data` | `~/.local/share/wsm` |

4. Remove the install folder from your `PATH`: on Windows from the user `Path` environment variable, on Linux the `# Orchard (wsm-rs)` line the installer added to your shell profile.
5. On Windows, delete the **Orchard macOS Apps** Start Menu folder if you synced shortcuts, and any Desktop shortcuts made by `wsm shortcut`. `wsm register-shell` adds per-user (HKCU) file associations for `.dmg`, `.pkg` and `.app`; there is no command to remove them yet.
