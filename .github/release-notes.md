## Install

**Windows 10/11 (x64)**: run this in PowerShell:

```powershell
irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1 | iex
```

The installer puts `wsm` and `wsmd` in `%LOCALAPPDATA%\wsm-rs\bin` and adds that folder to your `PATH`. If QEMU is missing, it installs the official QEMU for Windows build with `winget` (Windows asks for permission once). Orchard does not include QEMU.

Or, without the script: download `orchard-windows-x64.zip` below, extract it, and **double-click `wsm.exe`** (or run `.\wsm.exe self install`). It installs from the files you downloaded.

macOS itself runs through QEMU inside WSL 2 with KVM, or through the separately installed `reims-vgpu` runtime (GPU acceleration). Stock QEMU on Windows Hypervisor Platform does not boot macOS. Without `reims-vgpu`, set up WSL 2 once: `wsl --install`, then `sudo apt install qemu-system-x86` inside WSL. The installer tells you when this is missing.

**Linux (x86_64)**: run:

```bash
curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash
```

The installer puts `wsm` and `wsmd` in `~/.local/bin`. QEMU and the UEFI firmware come from your distribution. Install them if you don't have them yet:

| Distribution | Command |
|---|---|
| Ubuntu, Debian | `sudo apt install qemu-system-x86 qemu-utils ovmf libxkbcommon-x11-0` |
| Fedora | `sudo dnf install qemu-system-x86 qemu-img edk2-ovmf libxkbcommon-x11` |
| Arch | `sudo pacman -S qemu-desktop edk2-ovmf libxkbcommon-x11` |
| openSUSE | `sudo zypper install qemu-x86 qemu-tools qemu-ovmf-x86_64` |

To install this exact release instead of the latest one, pass the version:

- Windows: `& ([scriptblock]::Create((irm https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.ps1))) -Version {{TAG}}`
- Linux: `curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash -s -- --version={{TAG}}`

## Set up macOS

1. Check that your machine is ready: `wsm doctor`
2. Save the Apple SMC key (from any Intel Mac, or from the public sources the guide lists if you have no Mac). Orchard does not include it, and macOS will not boot without it. [Where to find it and where to put it](https://github.com/ChristopherVR/wsm-rs/blob/main/docs/apple-smc-key.md).
3. Download macOS from Apple and install it: `wsm install-os` (add `--macos sequoia` for another release). This also builds the OpenCore boot image from the official OpenCorePkg release.
4. Open a macOS app on your desktop: `wsm run safari`

Plain `wsm` opens a macOS shell. The [README](https://github.com/ChristopherVR/wsm-rs#readme) has the full guide and demo videos.

## Which file do I need?

Most people only need the install command above. The files below are for manual installs.

| File | What it is |
|---|---|
| `orchard-windows-x64.zip` | Windows x64: `wsm.exe`, `wsmd.exe` and `install.ps1`. Extract and double-click `wsm.exe` to install. Needs QEMU for Windows installed to its default folder (`winget install SoftwareFreedomConservancy.QEMU`). |
| `orchard-linux-x64.tar.gz` | Linux x86_64: `wsm` and `wsmd`. Needs glibc 2.35+ (Ubuntu 22.04+, Debian 12+, Fedora 36+) and QEMU and OVMF from your distribution. |
| `orchard-agent-macos-x86_64` | The helper that runs inside macOS. `wsm install-os` downloads it and checks its hash; you never need it by hand. |
| `install.ps1`, `install.sh` | The installers that the commands above run. |
| `SHA256SUMS.txt` | Checksums of the five downloads, the inventory and its SBOM attestation. |
| `orchard.cdx.json` | CycloneDX inventory of the downloads, files inside the archives and locked Rust packages. |
| `orchard-provenance.sigstore.json`, `orchard-sbom.sigstore.json` | Attestation bundles for offline verification. |

## Requirements

- Windows 10 21H2+ or 11 with WSL 2 and KVM (or the `reims-vgpu` runtime with Windows Hypervisor Platform), or Linux with KVM (`/dev/kvm`).
- 8 GB of RAM at minimum (16 GB recommended). Virtualization must be turned on in the BIOS.
- macOS 12 Monterey through 26 Tahoe. macOS 27 cannot be installed directly; `wsm macos27` can convert a macOS 26 install as an experimental, noncommercial option (see the docs).

## Verify a download

Windows: `Get-FileHash orchard-windows-x64.zip -Algorithm SHA256`

Linux: `sha256sum -c --ignore-missing SHA256SUMS.txt`

Compare the result with `SHA256SUMS.txt`. The installers do this check automatically.

To verify the build provenance, run `gh attestation verify SHA256SUMS.txt --repo ChristopherVR/wsm-rs --signer-workflow ChristopherVR/wsm-rs/.github/workflows/release.yml`. See [offline verification](https://christophervr.github.io/wsm-rs/install/manual/#verify-build-provenance) for the downloaded bundles.

## Licenses

Orchard is MIT or Apache-2.0, and its downloads contain only Orchard's own code. QEMU, the UEFI firmware and OpenCore are installed from their publishers, not redistributed (see [THIRD_PARTY_NOTICES.md](https://github.com/ChristopherVR/wsm-rs/blob/main/THIRD_PARTY_NOTICES.md)). Orchard does not include macOS: `wsm install-os` downloads it from Apple, and you are responsible for complying with Apple's license terms. Orchard is not affiliated with Apple.
