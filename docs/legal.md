---
title: Legal and licensing
nav_order: 24
---

# Legal and licensing

This page summarizes the licenses that apply to Orchard and to the software it uses, as stated in the repository. It is not legal advice. The authoritative texts are the license files and [THIRD_PARTY_NOTICES.md](https://github.com/ChristopherVR/wsm-rs/blob/main/THIRD_PARTY_NOTICES.md) in the repository.

## Orchard's license

Orchard's source code is dual-licensed under either of the following, at your option:

- the [MIT license](https://github.com/ChristopherVR/wsm-rs/blob/main/LICENSE-MIT), or
- the [Apache License, Version 2.0](https://github.com/ChristopherVR/wsm-rs/blob/main/LICENSE-APACHE).

This covers Orchard's own code: `wsm`, `wsmd`, `orchard-agent` and the other crates and scripts in the repository. Rust crate dependencies keep their own licenses; they are listed in `Cargo.lock` and can be audited with `cargo about` or `cargo deny check licenses`.

## Third-party software in the downloads

Since v0.1.3, every release download (`orchard-windows-x64.zip`, `orchard-linux-x64.tar.gz`) contains only Orchard's own code: `wsm`, `wsmd`, the README and the license files. No third-party binaries are redistributed.

| Component | License | How it gets to your machine |
|---|---|---|
| QEMU | GPL-2.0 (some parts LGPL-2.1 and others) | On Windows, the installer installs the official QEMU for Windows build (<https://qemu.weilnetz.de/w64/>) with `winget`; its publisher provides its source. On Linux and inside WSL 2, your distribution's package. |
| OVMF / EDK2 UEFI firmware | BSD-2-Clause-Patent | Comes with QEMU for Windows (its `share` folder), or your distribution's OVMF package. |
| [OpenCorePkg](https://github.com/acidanthera/OpenCorePkg) 1.0.8 | BSD-3-Clause | `wsm install-os` and `wsm setup` download the official release from acidanthera's GitHub (SHA-256 pinned) and build the OpenCore boot image on your machine. The OpenCorePkg license text is written into the image (`LICENSE-OpenCorePkg.txt`). You can also bring your own image (`wsm setup --opencore`). |
| `reims-vgpu` | See its project | Optional QEMU build with a vGPU device for Metal acceleration, installed separately. |
| macOS | Apple's software license agreement | You download it from Apple's recovery servers (`wsm install-os`). Not included in Orchard. |

### Earlier releases that bundled QEMU

The Windows archives of v0.1.0 to v0.1.2 included QEMU and OVMF, with license texts in `runtime/licenses/`. The v0.1.0 and v0.1.1 Linux archives included Ubuntu's QEMU and OVMF. Those releases keep their corresponding source attached as release assets: `source-qemu-for-windows.tar.xz` (v0.1.2), `qemu-source-windows.tar.xz` (v0.1.0 and v0.1.1) and `qemu-ovmf-source-linux.tar` (v0.1.0 and v0.1.1).

For those releases, the maintainers also make a written offer, valid for at least three years after each release, to provide the GPL source on request for no more than the cost of distribution. To request it, open an issue at <https://github.com/ChristopherVR/wsm-rs/issues> titled "GPL source request" and name the release tag. The full terms are in [THIRD_PARTY_NOTICES.md](https://github.com/ChristopherVR/wsm-rs/blob/main/THIRD_PARTY_NOTICES.md#written-offer).

### Embedded data

`wsm` embeds Apple's chunklist RSA public keys to verify macOS recovery downloads. They come from `OcAppleKeysLib.c` in [OpenCorePkg](https://github.com/acidanthera/OpenCorePkg) (BSD-3-Clause).

## Apple software

**Orchard ships no Apple software.**

- **macOS** is downloaded from Apple by you. `wsm install-os` fetches it directly from Apple's public recovery servers on your behalf and verifies it.
- **The Apple SMC key** that macOS checks while booting is Apple's text, so Orchard does not include it. You get it yourself (from an Intel Mac, or from the public sources listed on the key page) and store it on your own machine; `wsm` never commits, uploads or prints it. See [The Apple SMC key](apple-smc-key.md).
- **Xcode** is downloaded by you from Apple with your Apple ID; the iOS Simulator runtime is fetched from Apple through Xcode (`wsm ios setup`).

Apple's macOS license agreement only permits running macOS on Apple-branded hardware. Supplying the SMC key from your own Mac does not change that. **You are responsible for complying with the license terms that apply to you**, including Apple's terms for macOS, Xcode and any other Apple software you install.

## Trademarks

Apple, macOS, Safari, Xcode, Metal and Finder are trademarks of Apple Inc. Windows and WSL are trademarks of Microsoft Corporation. Other names may be trademarks of their respective owners. They are used here only to describe what Orchard works with.

## Affiliation

Orchard is an independent open source project. It is not affiliated with, endorsed by or sponsored by Apple Inc. or Microsoft Corporation. It is inspired by WSL and by [mxhm11cr/WSM](https://github.com/mxhm11cr/WSM) (Apache-2.0), and is an independent Rust implementation.
