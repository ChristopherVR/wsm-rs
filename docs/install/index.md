---
title: Install
nav_order: 4
has_children: true
---

# Install

Installing Orchard has two parts:

1. **Install the host tools.** `wsm` (the command line) and `wsmd` (the background daemon) go onto your Windows or Linux machine. One command does this on either host. Orchard does not include QEMU: the Windows installer installs the official QEMU for Windows build, and on Linux you use your distribution's packages. On Windows, macOS runs in QEMU inside WSL 2 with KVM, or in the optional `reims-vgpu` runtime.
2. **Set up macOS.** Orchard does not include macOS. You supply the Apple SMC key (from an Intel Mac, or from public sources if you have no Mac), then `wsm install-os` downloads macOS recovery from Apple, creates the virtual disk, builds the OpenCore boot image and starts the installer.

| Page | What it covers |
|---|---|
| [Install Orchard](install.md) | Requirements, the one-line installers, package managers (winget, Scoop, Chocolatey, Homebrew on Linux), setting up macOS, first start and first app, updating and uninstalling |
| [Manual installation steps](manual.md) | Downloading a release archive yourself, checking checksums, `PATH`, installing QEMU and firmware yourself |
| [Install on Linux hosts](linux-hosts.md) | Distribution packages, `/dev/kvm` access, Wayland and X11, what differs from Windows |
| [macOS versions and the Apple SMC key](macos-versions.md) | Which macOS releases run, why macOS 27 cannot be installed directly, and what the SMC key is |
| [macOS 27 (experimental)](macos-27.md) | `wsm macos27`: converting a macOS 26 runtime to macOS 27 with the third-party Liberator kit, its costs, security and license |
| [The Apple SMC key](../apple-smc-key.md) | Where to find the key on your Mac and where to save it |

Orchard is experimental. Read [What is Orchard?](../about.md) for the current state of the project before you start.
