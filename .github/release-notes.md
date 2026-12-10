## Install

**Windows 10/11 (x64)**: run this in PowerShell:

```powershell
irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1 | iex
```

The installer puts Orchard, QEMU and UEFI firmware in `%LOCALAPPDATA%\wsm-rs\bin` and adds that folder to your `PATH`.

**Linux (x86_64)**: run:

```bash
curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash
```

The installer puts `wsm` and `wsmd` in `~/.local/bin`. QEMU and the UEFI firmware come from your distribution. Install them if you don't have them yet:

| Distribution | Command |
|---|---|
| Ubuntu, Debian | `sudo apt install qemu-system-x86 qemu-utils ovmf` |
| Fedora | `sudo dnf install qemu-system-x86 qemu-img edk2-ovmf` |
| Arch | `sudo pacman -S qemu-desktop edk2-ovmf` |
| openSUSE | `sudo zypper install qemu-x86 qemu-tools qemu-ovmf-x86_64` |

To install this exact release instead of the latest one, pass the version:

- Windows: `& ([scriptblock]::Create((irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1))) -Version {{TAG}}`
- Linux: `curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash -s -- --version={{TAG}}`

## Set up macOS

1. Check that your machine is ready: `wsm doctor`
2. Save the Apple SMC key from a Mac you own. Orchard does not include it, and macOS will not boot without it. [Where to find it and where to put it](https://github.com/ChristopherVR/wsm-rs/blob/main/docs/apple-smc-key.md).
3. Download macOS from Apple and configure the VM: `wsm setup --macos sequoia --download`
4. Start macOS and open an app on your desktop: `wsm start`, then `wsm run safari`

Plain `wsm` opens a macOS shell. The [README](https://github.com/ChristopherVR/wsm-rs#readme) has the full guide and demo videos.

## Which file do I need?

Most people only need the install command above. The files below are for manual installs.

| File | What it is |
|---|---|
| `orchard-windows-x64.zip` | **Windows, everything included** (recommended). `wsm.exe`, `wsmd.exe`, QEMU and UEFI firmware. Unzip it anywhere and run `wsm.exe`. |
| `orchard-windows-x64-no-qemu.zip` | Windows, only `wsm.exe` and `wsmd.exe`, for use with a QEMU you installed yourself. |
| `orchard-linux-x64.tar.gz` | Linux x86_64: `wsm` and `wsmd`. Needs glibc 2.35+ (Ubuntu 22.04+, Debian 12+, Fedora 36+) and QEMU and OVMF from your distribution. |
| `install.ps1`, `install.sh` | The installers that the commands above run. |
| `SHA256SUMS.txt` | Checksums of every file. |
| `source-qemu-for-windows.tar.xz` | Source code of the QEMU included in the Windows zip (GPL-2.0). You don't need it to use Orchard. |

## Requirements

- Windows 10 21H2+ or 11 with Windows Hypervisor Platform turned on, or Linux with KVM (`/dev/kvm`).
- 8 GB of RAM at minimum (16 GB recommended). Virtualization must be turned on in the BIOS.
- macOS 12 Monterey through 26 Tahoe. macOS 27 and later need Apple silicon and cannot run in Orchard.

## Verify a download

Windows: `Get-FileHash orchard-windows-x64.zip -Algorithm SHA256`

Linux: `sha256sum -c --ignore-missing SHA256SUMS.txt`

Compare the result with `SHA256SUMS.txt`. The installers do this check automatically.

## Licenses

Orchard is MIT or Apache-2.0. The Windows zip includes QEMU (GPL-2.0), and its source is attached as `source-qemu-for-windows.tar.xz` (see [THIRD_PARTY_NOTICES.md](https://github.com/ChristopherVR/wsm-rs/blob/main/THIRD_PARTY_NOTICES.md)). Orchard does not include macOS: `wsm setup` downloads it from Apple, and you are responsible for complying with Apple's license terms. Orchard is not affiliated with Apple.
