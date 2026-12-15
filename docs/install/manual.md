---
title: Manual installation steps
parent: Install
nav_order: 2
---

# Manual installation steps

The [one-line installers](install.md) are the easiest way to install Orchard. Follow this page if you cannot pipe a script into your shell, want to pick the install folder yourself, already have QEMU, or are building from source.

## Step 1: Turn on the hypervisor

### Windows: WSL 2 with KVM, or reims-vgpu

Stock QEMU on Windows Hypervisor Platform (WHPX) does not boot macOS. On Windows, macOS runs either in QEMU inside WSL 2 with KVM, or in the third-party `reims-vgpu` runtime. See [Install Orchard](install.md#windows) for the difference.

1. Make sure virtualization (Intel VT-x or AMD-V) is turned on in your PC's BIOS or UEFI settings. Task Manager shows **Virtualization: Enabled** on the **Performance > CPU** page when it is.
2. For QEMU in WSL 2: run `wsl --install`, restart if asked, then run `sudo apt install qemu-system-x86` inside WSL. Check that `/dev/kvm` exists there.
3. For `reims-vgpu`: turn on the **Windows Hypervisor Platform** optional feature from **Turn Windows features on or off**, restart, and install `reims-vgpu` as described in [GPU acceleration](../gpu.md).

### Linux: KVM

1. Turn on virtualization in the BIOS or UEFI settings.
2. Check that `/dev/kvm` exists. If it does not, load the module for your CPU (`sudo modprobe kvm_intel` or `sudo modprobe kvm_amd`).
3. Make sure your user can open `/dev/kvm`. See [Install on Linux hosts](linux-hosts.md#give-your-user-access-to-devkvm).

## Step 2: Download a release

Open the [latest release](https://github.com/ChristopherVR/wsm-rs/releases/latest) and download the file for your host:

| File | What it is |
|---|---|
| `orchard-windows-x64.zip` | Windows x64: `wsm.exe`, `wsmd.exe`, `install.ps1`, `INSTALL.txt`, the README and license files. QEMU is installed separately (Step 5). |
| `orchard-linux-x64.tar.gz` | Linux x86_64: `wsm` and `wsmd`. Needs glibc 2.35+ (Ubuntu 22.04+, Debian 12+, Fedora 36+) and QEMU and OVMF from your distribution. |
| `install.ps1`, `install.sh` | The installer scripts that the one-line commands run. |
| `SHA256SUMS.txt` | SHA-256 checksums of the downloads and inventory, including its SBOM attestation when present. |
| `orchard.cdx.json` | CycloneDX inventory of the five downloads, archive contents and locked Rust packages. |
| `orchard-provenance.sigstore.json`, `orchard-sbom.sigstore.json` | GitHub attestation bundles for releases that include the inventory. |

Also download `SHA256SUMS.txt`.

> **Note:** This page describes v0.1.3 and later. v0.1.0 to v0.1.2 also had a Windows zip with QEMU included, `orchard-windows-x64-no-qemu.zip` and `source-qemu-for-windows.tar.xz`; releases up to v0.1.1 used other file names (for example `orchard-wsm-windows-x86_64-full.zip`). The installers still understand them, and a QEMU-included zip from v0.1.2 or older still works.

## Step 3: Verify the download

Compare the file's SHA-256 checksum with the line for it in `SHA256SUMS.txt`.

Windows (PowerShell):

```powershell
Get-FileHash orchard-windows-x64.zip -Algorithm SHA256
```

Linux, with `SHA256SUMS.txt` in the same folder as the download:

```bash
sha256sum -c --ignore-missing SHA256SUMS.txt
```

Do not use the file if the checksum does not match.

### Verify build provenance

For releases that include the inventory, use the [GitHub CLI](https://cli.github.com/manual/gh_attestation_verify) to check that the Orchard release workflow produced your download. Replace the zip name with the file you downloaded.

```sh
gh attestation verify orchard-windows-x64.zip --repo ChristopherVR/wsm-rs --signer-workflow ChristopherVR/wsm-rs/.github/workflows/release.yml
```

For offline verification, fetch the trusted roots on a connected machine using `gh attestation trusted-root > trusted_root.jsonl`. Transfer that file securely along with the download and `orchard-provenance.sigstore.json`. On the offline machine run

```sh
gh attestation verify orchard-windows-x64.zip --repo ChristopherVR/wsm-rs --signer-workflow ChristopherVR/wsm-rs/.github/workflows/release.yml --bundle orchard-provenance.sigstore.json --custom-trusted-root trusted_root.jsonl
```

The same command verifies `SHA256SUMS.txt` or `orchard.cdx.json` when you substitute that filename for the zip. The separate `orchard-sbom.sigstore.json` binds the inventory to the two archives, two installer scripts and macOS agent. The inventory covers all entries in `Cargo.lock`, including build, development and platform-specific dependencies. It excludes software installed separately, such as QEMU, firmware and macOS.

## Step 4: Extract and put `wsm` on your `PATH`

Each archive unpacks into a single folder named after it.

### Windows

Extract the zip. It holds one folder, `orchard-windows-x64`, with `wsm.exe`, `wsmd.exe`, `install.ps1`, `INSTALL.txt`, the README and the license files. Then install it in any of these ways; they all do the same thing:

- **Double-click `wsm.exe`.** A console window shows the install steps and waits for Enter when it is done.
- In PowerShell, in the extracted folder: `.\wsm.exe self install`
- In PowerShell, in the extracted folder: `.\install.ps1` (it finds `wsm.exe` next to it and does not download anything)

They copy `wsm.exe` and `wsmd.exe` to `%LOCALAPPDATA%\wsm-rs\bin`, add that folder to your user `PATH`, and install QEMU for Windows with winget when no QEMU is found (skip that with `--no-qemu`, or `-NoQemu` for the script). Use `--dir <folder>` to install somewhere else. `wsm self uninstall` reverses it and keeps your macOS instances.

You can also run `wsm.exe` straight from the extracted folder without installing it.

### Linux

```bash
tar -xzf orchard-linux-x64.tar.gz
./orchard-linux-x64/wsm self install
```

`wsm self install` copies `wsm` and `wsmd` to `~/.local/bin` (or `--dir <folder>`) and prints the QEMU and OVMF packages your distribution needs. If `~/.local/bin` is not on your `PATH`, it prints the `export PATH=...` line to add to your shell profile.

Check the result with `wsm --version`.

## Step 5: QEMU and UEFI firmware

Orchard runs macOS in QEMU (x86_64) and boots it with OVMF, the EDK2 UEFI firmware.

### Windows

Orchard does not include QEMU. Install the official QEMU for Windows build to its default folder:

```powershell
winget install SoftwareFreedomConservancy.QEMU
```

or download it from <https://qemu.weilnetz.de/w64/>. `wsm` then finds `C:\Program Files\qemu\qemu-system-x86_64.exe`, `qemu-img.exe` and the UEFI firmware that comes with it (`share\edk2-x86_64-code.fd` and `share\edk2-i386-vars.fd`) on its own, and keeps a private copy of the variable store. `wsm install-os` needs `qemu-img.exe` from this install even when macOS itself runs in WSL 2 or `reims-vgpu`.

`wsm` looks for `qemu-system-x86_64.exe` in this order:

1. `%WSM_RUNTIME_DIR%\qemu\`, if you set the `WSM_RUNTIME_DIR` environment variable;
2. next to `wsm.exe`: `runtime\qemu\`, `qemu\`, or the same folder;
3. Orchard's managed runtime folder under `%LOCALAPPDATA%\wsm-rs\wsm\data\runtime\`;
4. every folder on your `PATH`;
5. `C:\Program Files\qemu\`, `C:\msys64\ucrt64\bin\` and `C:\msys64\mingw64\bin\`.

If you copy `OVMF_CODE.fd` and `OVMF_VARS.fd` into a firmware folder (`%WSM_RUNTIME_DIR%\firmware\`, `runtime\firmware\` next to `wsm.exe`, or `%LOCALAPPDATA%\wsm-rs\wsm\data\runtime\firmware\`), `wsm` uses those instead. To point at a QEMU binary or firmware file directly, use:

```text
wsm setup --qemu "C:\path\to\qemu-system-x86_64.exe" --ovmf-code "C:\path\to\OVMF_CODE.fd"
```

`wsm doctor` shows which QEMU it found.

Without `reims-vgpu`, macOS runs in QEMU inside WSL 2, so also install QEMU there: `sudo apt install qemu-system-x86` in your default WSL distribution.

### Linux

The Linux release does not bundle QEMU or OVMF. Install them from your distribution:

| Distribution | Command |
|---|---|
| Ubuntu, Debian | `sudo apt install qemu-system-x86 qemu-utils ovmf libxkbcommon-x11-0` |
| Fedora | `sudo dnf install qemu-system-x86 qemu-img edk2-ovmf libxkbcommon-x11` |
| Arch | `sudo pacman -S qemu-desktop edk2-ovmf libxkbcommon-x11` |
| openSUSE | `sudo zypper install qemu-x86 qemu-tools qemu-ovmf-x86_64` |

`wsm` finds the distribution's OVMF files automatically and keeps its own writable copy of the UEFI variable store. See [Install on Linux hosts](linux-hosts.md) for the exact paths it checks.

## Step 6: Build from source (optional)

With the [Rust toolchain](https://rustup.rs/) (1.88 or newer) installed, `cargo install` puts `wsm` and `wsmd` into `~/.cargo/bin`:

```bash
git clone https://github.com/ChristopherVR/wsm-rs.git
cd wsm-rs
cargo install --path crates/wsm-cli
cargo install --path crates/wsm-daemon
```

You then provide QEMU and OVMF yourself, as described above.

## Step 7: Continue with macOS setup

Run `wsm doctor`, save the [Apple SMC key](../apple-smc-key.md), and continue from [Step 2 of Install Orchard](install.md#step-2-check-that-your-machine-is-ready).
