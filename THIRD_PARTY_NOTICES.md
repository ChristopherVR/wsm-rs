# Third-Party Notices

Orchard (`wsm-rs`) source code is dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
The components below are not part of Orchard's source code. They keep their own licenses.

## Redistributed in the all-in-one release bundles

| Component | License | Where its license ships | Source |
|---|---|---|---|
| QEMU (`qemu-system-x86_64`, `qemu-img`, and on Windows its runtime DLLs) | GPL-2.0 (some parts LGPL-2.1 and others) | `runtime/licenses/QEMU-*` in each bundle, with the exact version in `runtime/licenses/QEMU-VERSION.txt` | <https://www.qemu.org/download/> (source tarballs for every release) |
| OVMF / EDK2 UEFI firmware | BSD-2-Clause-Patent | `runtime/licenses/OVMF-copyright` (Linux bundle); QEMU's `share/` data (Windows bundle) | <https://github.com/tianocore/edk2> |

The Windows bundle takes QEMU from the Windows QEMU builds (<https://qemu.weilnetz.de/>) of an
official QEMU release (never a development snapshot), so the upstream release tarball is its source. The Linux bundle takes QEMU and OVMF from Ubuntu
packages; their exact versions are recorded in `runtime/licenses/PACKAGE-VERSIONS.txt`, and the
corresponding source is available with `apt-get source qemu edk2`.

### Corresponding source (GPL-2.0)

Every GitHub release publishes the corresponding source of the GPL software it bundles as
release assets next to the binaries (GPL-2.0 section 3(a)):

- `qemu-ovmf-source-linux.tar` - the exact Ubuntu source packages (`apt-get source qemu edk2`)
  of the QEMU and OVMF binaries in the Linux bundle.
- `qemu-source-windows.tar.xz` - the upstream QEMU release tarball matching the version in the
  Windows bundle's `runtime/licenses/QEMU-VERSION.txt`.

### Written offer

For at least three years after the date of each Orchard release, and for as long as we offer
spare parts or support for it, the Orchard maintainers will give any third party, for a charge
no more than our cost of physically performing the source distribution, a complete
machine-readable copy of the corresponding source code of the GPL-licensed software (QEMU and
its GPL/LGPL libraries) shipped in that release, on a medium customarily used for software
interchange. To request it, open an issue at <https://github.com/ChristopherVR/wsm-rs/issues>
titled "GPL source request" and name the release tag. This offer is valid for anyone who
received the binaries.

## Used but not redistributed

| Component | License | Notes |
|---|---|---|
| macOS | Apple software license agreement | Downloaded by the user from Apple's recovery servers. Not included in Orchard. |
| `reims-vgpu` | See its project | Optional QEMU vGPU device that provides Metal acceleration. Installed separately. |
| OpenCore | BSD-3-Clause | Optional bootloader supplied by the user (`wsm setup --opencore`). |

## Embedded data

| Data | Source | License |
|---|---|---|
| Apple chunklist RSA public keys (used to verify macOS recovery downloads) | [OpenCorePkg](https://github.com/acidanthera/OpenCorePkg) `OcAppleKeysLib.c` | BSD-3-Clause |

## Inspiration

Orchard is inspired by [mxhm11cr/WSM](https://github.com/mxhm11cr/WSM) (Apache-2.0), a macOS
subsystem for Windows. Orchard is an independent Rust implementation. Where Orchard
reimplements behavior documented by WSM (guest trim and simulator tuning profiles, window
rounding, Finder metadata handling on host shares), credit goes to the WSM authors.

## Rust dependencies

Rust crate dependencies and their licenses are listed in `Cargo.lock` and can be audited with
`cargo about` or `cargo deny check licenses`.
