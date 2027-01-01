# Third-Party Notices

Orchard (`wsm-rs`) source code is dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE).
The components below are not part of Orchard's source code. They keep their own licenses.

## Release downloads

Since v0.1.3, every release download (`orchard-windows-x64.zip`, `orchard-linux-x64.tar.gz`)
contains only Orchard's own `wsm` and `wsmd`, its documentation and its license files. No
third-party binaries are redistributed:

- **QEMU and the UEFI firmware (OVMF / EDK2)** come from their publishers. On Linux they are
  your distribution's packages. On Windows the installer installs the official QEMU for Windows
  build (<https://qemu.weilnetz.de/w64/>, GPL-2.0, with its EDK2 firmware under
  BSD-2-Clause-Patent) with `winget`; its publisher provides its source.
- **OpenCore** is downloaded from the official OpenCorePkg release at setup time (see below).

### Earlier releases that bundled QEMU

The Windows archives of v0.1.0 to v0.1.2 (`orchard-wsm-windows-x86_64-full.zip` and the v0.1.2
`orchard-windows-x64.zip`) included QEMU (GPL-2.0, some parts LGPL-2.1 and others) and OVMF
(BSD-2-Clause-Patent), with license texts in `runtime/licenses/`. The v0.1.0 and v0.1.1 Linux
archives included Ubuntu's QEMU and OVMF. Those releases keep their corresponding source
attached as release assets (`source-qemu-for-windows.tar.xz`, `qemu-source-windows.tar.xz`,
`qemu-ovmf-source-linux.tar`).

### Written offer

For at least three years after the date of each of those releases, the Orchard maintainers
will give any third party, for a charge no more than our cost of physically performing the
source distribution, a complete machine-readable copy of the corresponding source code of the
GPL-licensed software (QEMU and its GPL/LGPL libraries) shipped in that release, on a medium
customarily used for software interchange. To request it, open an issue at
<https://github.com/ChristopherVR/wsm-rs/issues> titled "GPL source request" and name the
release tag. This offer is valid for anyone who received the binaries.

## Used but not redistributed

| Component | License | Notes |
|---|---|---|
| macOS | Apple software license agreement | Downloaded by the user from Apple's recovery servers. Not included in Orchard. |
| [Liberator](https://github.com/nullmoth/liberator) v3.0.0-beta.12 (nullmoth) | PolyForm Noncommercial 1.0.0 | Downloaded on demand inside macOS by the experimental `wsm macos27 build` from its official GitHub release and checked against pinned SHA-256 values (see `scripts/macos27/orchard27-build.sh`). Not redistributed and not relicensed: Orchard's MIT/Apache-2.0 license does not extend to it, and it may be used for noncommercial purposes only. Copyright and terms remain with nullmoth. |
| Apple macOS 27.2 Kernel Debug Kit and macOS 27 IPSW | Apple software license agreement | Used only by `wsm macos27 build`: the user downloads the KDK from developer.apple.com and passes it with `--kdk`; Liberator downloads the IPSW inside the user's macOS. Not included in Orchard. |
| `reims-vgpu` | See its project | Optional QEMU build with a vGPU device that provides Metal acceleration. Installed separately by the user. |
| QEMU, OVMF / EDK2 | GPL-2.0 / BSD-2-Clause-Patent | Installed from their publishers (see above). |
| [OpenCorePkg](https://github.com/acidanthera/OpenCorePkg) 1.0.9 (acidanthera) | BSD-3-Clause | Downloaded by `wsm setup` / `wsm install-os` at setup time from the official acidanthera GitHub release (SHA-256 pinned) to build the local OpenCore boot image. You can also bring your own image (`wsm setup --opencore`). Orchard does not redistribute it. The OpenCorePkg license text is written into the boot image (`LICENSE-OpenCorePkg.txt`) and the download cache. |

## Embedded data

| Data | Source | License |
|---|---|---|
| Apple chunklist RSA public keys (used to verify macOS recovery downloads) | [OpenCorePkg](https://github.com/acidanthera/OpenCorePkg) `OcAppleKeysLib.c` | BSD-3-Clause |

## Adapted code

| Files | Source | License |
|---|---|---|
| `scripts/macos27/*` (macOS 27 build, remove-26, tune and first-login scripts), `crates/wsm-cli/src/macos27.rs` (build steps, output parsers, state machine), `apply_macos27_boot_config` in `crates/wsm-integration/src/opencore.rs` | [WSM](https://github.com/mxhm11cr/WSM) (mxhm11cr), commit `458e134`: `src/wsm-guest/macos27/` and `src/wsm-runtime/include/wsm/macos27.hpp`, `src/wsm-runtime/src/macos27_build.cpp`. Copyright 2026 mxhm11cr and WSM contributors. Modified by Orchard contributors; each file says so. | Apache-2.0 |

## Inspiration

Orchard is inspired by [mxhm11cr/WSM](https://github.com/mxhm11cr/WSM) (Apache-2.0), a macOS
subsystem for Windows. Orchard is an independent Rust implementation. Where Orchard
reimplements behavior documented by WSM (guest trim and simulator tuning profiles, window
rounding, Finder metadata handling on host shares), credit goes to the WSM authors.

Parts adapted from WSM's Apache-2.0 code (Copyright 2026 mxhm11cr and WSM contributors),
modified for Orchard, carry an attribution comment and remain under Apache-2.0 terms:

- `crates/wsm-integration/src/guest_settings.rs`: the scroll-direction step (WSM
  `wsm-trim.sh`, #173), the window behaviour settings (WSM `wsm-trim.sh`; Reduce Transparency at
  first setup also after `wsm-offline-setup.sh`), the screensaver keys (WSM PR #25), the Setup Assistant `DidSee*` key
  list (WSM `wsm-offline-setup.sh`), and the guest time zone sequence (WSM PR #229,
  `host_timezone.hpp`).
- `crates/wsm-integration/src/provision/screen.rs`: recognising Recovery's main window, and with
  it starting a broken-off installation again (WSM PR #302, rewritten in Rust).
- `crates/wsm-cli/src/parity.rs`, `scripts/provision/orchard-setup.sh` and
  `scripts/macos27/orchard27-build.sh`: keeping the login window's preferences readable (WSM PR
  #344).
- `scripts/orchard-agent.swift`: the iOS Simulator tuning steps (WSM `wsm-sim-tune.sh`).
- `crates/wsm-cli/src/corners.rs`: the continuous corner curve and the macOS 26 corner radii
  (WSM `window_pixels.hpp` and `window_streamer.cpp`, #288, rewritten in Rust).
- `crates/wsm-daemon/src/session_end.rs`: shutting macOS down when Windows ends the session (WSM
  `wsmd.cpp`, rewritten in Rust).
- `crates/wsm-cli/src/clip_wait.rs` and the background clipboard sync in `viewer.rs`: waiting
  before a new Windows clipboard is read, and leaving private text alone (WSM `services.cpp`,
  #338, rewritten in Rust).
- `crates/wsm-cli/src/app_check.sh`: finding out why an app opened no window (WSM
  `wsm-app-check.sh`, #155).
- `crates/wsm-cli/src/viewer.rs` and `scripts/orchard-agent.swift`: telling a toolbar list from
  a window of its own (WSM `window_streamer.cpp`, #162).

`crates/wsm-hypervisor/src/usb.rs` adapts the iPhone / iPad auto-attach behavior of WSM's
`src/wsm-runtime/include/wsm/usb_bridge.hpp` (Apache-2.0): the iOS product ID range, attaching
by vendor and product ID so QEMU follows a re-enumerating phone, keeping a device on the host
until it is unplugged, bounded retries and resetting on QEMU restart. The file is modified (a
Rust rewrite with other changes) and says so. WSM's NOTICE: "WSM - Windows Subsystem for macOS.
Copyright 2026 mxhm11cr and WSM contributors. https://github.com/mxhm11cr/WSM. Original WSM code
and documentation are licensed under Apache-2.0, unless a file states otherwise."

Parts adapted from WSM, Copyright 2026 mxhm11cr and WSM contributors, licensed under the
Apache License 2.0 and modified for Orchard (each file carries a header saying so):

- `crates/wsm-gpu/src/vulkan_probe.rs`: the device-level Vulkan floor check (Vulkan 1.3,
  `VK_INCOMPLETE` handling), from `src/wsm-core/src/host_probe.cpp`.
- `crates/wsm-core/src/gpu_fallback.rs`: the QEMU log markers for GPU faults and the
  "restart once, then switch to VMware SVGA" rule, from
  `src/wsm-runtime/include/wsm/graphics_fallback.hpp`.
- `crates/wsm-integration/src/win_shell.rs`: the order of the taskbar relaunch properties,
  from `src/wsm-compositor/src/compositor.cpp`.
- `crates/wsm-integration/src/guest_settings.rs`: links in the macOS home folder to the host's
  Desktop, Documents and Downloads (`window_streamer.cpp`), and turning on automatic macOS
  update installation (`wsm-trim.sh`).
- `crates/wsm-integration/src/auto_login.rs`: putting back a missing automatic login, from
  `src/wsm-runtime/src/runtime_password.cpp`.

Reimplemented from WSM's documented behavior without copying code: the port move in steps
of 100 (`crates/wsm-core/src/ports.rs`, after WSM PR #118) and the setup preflight checks
(`crates/wsm-core/src/preflight.rs`).

The unattended macOS install follows WSM's provisioner (`src/wsm-runtime/src/provisioner.cpp`,
`src/wsm-runtime/include/wsm/provision_policy.hpp`, `src/wsm-guest/wsm-offline-setup.sh`, and
WSM PRs #33, #99 and #103), Apache-2.0, Copyright 2026 mxhm11cr and WSM contributors. Orchard's
files are independent implementations of that behavior, modified for Orchard, and each carries a
header naming the WSM source it follows:

- `scripts/provision/orchard-setup.sh`: the Recovery steps (erase by exclusion, target volume
  check, `startosinstall`) and the offline first-boot setup (`dscl -f` account, Setup Assistant
  keys, `kcpassword` automatic login), after `wsm-offline-setup.sh` and the provisioner's
  scripts.
- `crates/wsm-integration/src/provision/`: the colour verdict read from the Terminal window, the
  geometry-only first-run card detection and its timing rules (WSM PR #99), the install and
  first sign-in policies including the one cold restart after 300 seconds (WSM PR #103), and the
  setup USB stick (WSM PR #33, built here as a FAT32 disk image instead of QEMU vvfat).
- `crates/wsm-hypervisor/src/keys.rs`: the US keyboard qcode table and typing pace for QMP
  `input-send-event`.
- `crates/wsm-cli/src/provision.rs`: the stage driver.

Orchard does not include WSM's Setup Assistant screenshot templates or test fixtures; it detects
the first-run screen by geometry and the agent's report only.

WSM's NOTICE file reads (its title dash replaced by a colon):

```text
WSM: Windows Subsystem for macOS
Copyright 2026 mxhm11cr and WSM contributors
https://github.com/mxhm11cr/WSM

Original WSM code and documentation are licensed under Apache-2.0, unless a
file states otherwise. Preserve applicable copyright, license and attribution
notices when redistributing it, and identify modified files as required by
that license. This notice does not replace the license terms.
```

## Rust dependencies

Rust crate dependencies and their licenses are listed in `Cargo.lock` and can be audited with
`cargo about` or `cargo deny check licenses`.
