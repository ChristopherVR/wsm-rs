---
title: Install on Linux hosts
parent: Install
nav_order: 3
---

# Install on Linux hosts

Orchard runs on x86_64 Linux with KVM. macOS apps open as native Wayland or X11 windows. This page covers what is specific to Linux; the overall flow is in [Install Orchard](install.md).

## Requirements

| | Requirement |
|---|---|
| CPU and kernel | x86_64 with Intel VT-x or AMD-V turned on, and KVM (`/dev/kvm`). `/dev/vhost-vsock` is optional. |
| C library | glibc 2.35 or newer: Ubuntu 22.04+, Debian 12+, Fedora 36+ and similar. The v0.1.0 binaries needed glibc 2.43; v0.1.1 and later need 2.35. |
| Display | A Wayland compositor with `xdg-shell`, or X11 |
| Audio | PipeWire or PulseAudio |
| GPU | A Vulkan loader (`libvulkan.so.1`) with a Mesa or vendor driver |
| Memory | 8 GB minimum, 16 GB or more recommended |
| Runtime | QEMU (`qemu-system-x86_64`, `qemu-img`) and OVMF UEFI firmware from your distribution |

musl-based distributions such as Alpine are not supported by the release binaries. Build from source there (see [Manual installation steps](manual.md#step-6-build-from-source-optional)).

## Install Orchard

```bash
curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash
```

This installs `wsm` and `wsmd` into `~/.local/bin` and adds that folder to your `PATH` in `~/.zshrc`, `~/.bashrc` or `~/.profile` if needed. Set `WSM_INSTALL_DIR` or pass `--dir=<path>` to install elsewhere, and `--version=<tag>` (or `WSM_VERSION`) for a specific release:

```bash
curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash -s -- --version=v0.1.2 --dir="$HOME/bin"
```

With [Homebrew on Linux](https://docs.brew.sh/Homebrew-on-Linux), install and update Orchard with `brew` instead:

```bash
brew install ChristopherVR/orchard/orchard
```

The formula installs Homebrew's `qemu` as a dependency, which `wsm` uses when Homebrew's `bin` folder comes first on your `PATH`. The OVMF firmware and `/dev/kvm` access still come from the steps below. See [Install with a package manager](install.md#install-with-a-package-manager).

## Install QEMU and OVMF

The Linux release does not include QEMU or OVMF. A QEMU binary copied from another system does not run reliably, so Orchard uses your distribution's packages. The installer prints the right command if they are missing:

| Distribution | Command |
|---|---|
| Ubuntu, Debian | `sudo apt install qemu-system-x86 qemu-utils ovmf libxkbcommon-x11-0` |
| Fedora | `sudo dnf install qemu-system-x86 qemu-img edk2-ovmf libxkbcommon-x11` |
| Arch | `sudo pacman -S qemu-desktop edk2-ovmf libxkbcommon-x11` |
| openSUSE | `sudo zypper install qemu-x86 qemu-tools qemu-ovmf-x86_64` |

On other distributions, install the packages that provide `qemu-system-x86_64`, `qemu-img` and the x86_64 OVMF firmware.

X11 windows also need `libxkbcommon-x11.so.0`. Run `wsm doctor` in your desktop session to check the keyboard libraries. The commands above include the X11 package for Debian, Ubuntu, Fedora and Arch. You can omit it on Wayland-only and headless systems.

`wsm` looks for QEMU on your `PATH`, then in `/usr/bin` and `/usr/local/bin`. It looks for the OVMF code and variable files in these pairs, in order, and uses the first pair where both files exist:

| Code | Variables |
|---|---|
| `/usr/share/OVMF/OVMF_CODE_4M.fd` | `/usr/share/OVMF/OVMF_VARS_4M.fd` |
| `/usr/share/OVMF/OVMF_CODE.fd` | `/usr/share/OVMF/OVMF_VARS.fd` |
| `/usr/share/edk2/ovmf/OVMF_CODE.fd` | `/usr/share/edk2/ovmf/OVMF_VARS.fd` |
| `/usr/share/edk2/x64/OVMF_CODE.4m.fd` | `/usr/share/edk2/x64/OVMF_VARS.4m.fd` |
| `/usr/share/edk2-ovmf/x64/OVMF_CODE.fd` | `/usr/share/edk2-ovmf/x64/OVMF_VARS.fd` |
| `/usr/share/qemu/ovmf-x86_64-4m-code.bin` | `/usr/share/qemu/ovmf-x86_64-4m-vars.bin` |
| `/usr/share/qemu/ovmf-x86_64-code.bin` | `/usr/share/qemu/ovmf-x86_64-vars.bin` |

The system variables file is read-only, so on first start `wsm` copies it to a private, writable store (by default `~/.local/share/wsm/firmware/OVMF_VARS.fd`). If your firmware lives somewhere else, pass it with `wsm setup --ovmf-code <path>`.

## Give your user access to /dev/kvm

QEMU needs to open `/dev/kvm`. Check it:

```bash
ls -l /dev/kvm
```

On most distributions the device belongs to the `kvm` group. Add yourself to it, then log out and back in:

```bash
sudo usermod -aG kvm "$USER"
```

If `/dev/kvm` does not exist, turn on virtualization in the BIOS or UEFI settings and load the KVM module for your CPU (`kvm_intel` or `kvm_amd`). `wsm doctor` reports whether KVM is available.

## For GPU acceleration (reims-vgpu)

These apply only with [`reims-vgpu`](../gpu.md) installed:

- **Linux 7.2 or newer.** On an older kernel, `[gpu] backend = "auto"` starts macOS with basic graphics.
- **`/dev/udmabuf`** open for your user, on every GPU. `wsm doctor`, `wsm gpu info` and `wsm gpu install` warn when it is not. If the device is missing, load its module, now and at each boot:

  ```bash
  sudo modprobe udmabuf
  echo udmabuf | sudo tee /etc/modules-load.d/udmabuf.conf
  ```

  If it exists but you cannot open it, add yourself to the group that owns it (`ls -l /dev/udmabuf`, usually `kvm`), then sign out and in again. A desktop session may get access that an SSH session does not.

## Display: Wayland and X11

`wsm` picks Wayland when `WAYLAND_DISPLAY` is set and X11 when `DISPLAY` is set. Each macOS app window is a normal top-level window, so it moves, stacks and appears in the task switcher like any other app.

What to expect on Linux compared with Windows:

| Area | Linux behavior |
|---|---|
| Window corners | Rounded on Wayland. On X11 only when a compositing manager is running. |
| Menus and context menus | Shown as their own surfaces and can extend past the app window. Wayland handles integer output scales with buffer scale and fractional scales with `wp_viewporter`; compositors without those protocols clip menus to the window. |
| Drag and drop | Dropping files onto macOS apps and dragging files out of macOS work on Wayland and X11. X11 drag-out offers `text/uri-list` over XDND. There is no drag preview image on either. |
| App launchers | `wsm apps --sync-shortcuts` and `wsm shortcut` write `.desktop` entries to `$XDG_DATA_HOME/applications` (default `~/.local/share/applications`) and app icons to the `hicolor` icon theme under `$XDG_DATA_HOME/icons`. |
| Explorer integration | `wsm register-shell` is Windows only. |

Everything else in the [Project Status table](https://github.com/ChristopherVR/wsm-rs#project-status) (background VM, `wsm view`, inline shell, Safari WebDriver and MCP, host drives at `/Volumes/Host`, localhost forwarding, interop, idle auto-pause) is marked as working on both hosts.

## Host files inside macOS

On Linux, the whole host file system appears in macOS under `/Volumes/Host/root`. For example, `/srv/app` on the host is `/Volumes/Host/root/srv/app` in macOS:

```bash
wsm path /srv/app
```

See [Working across file systems](../filesystems.md).

## Containers and CI

The repository's `Dockerfile` and `docker-compose.yml` package `wsm`, `wsmd`, QEMU and OVMF for Linux desktops and CI runners, passing `/dev/kvm`, `/dev/dri` and the Wayland or X11 sockets into the container. The default compose service runs a simulator smoke test, not a real macOS guest. See [Docker and CI](../tutorials/docker-ci.md).

## Next steps

Continue with [Step 2 of Install Orchard](install.md#step-2-check-that-your-machine-is-ready): `wsm doctor`, the Apple SMC key, then `wsm install-os`.
