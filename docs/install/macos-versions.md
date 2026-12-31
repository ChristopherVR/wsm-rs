---
title: macOS versions and the Apple SMC key
parent: Install
nav_order: 4
---

# macOS versions and the Apple SMC key

## Supported macOS versions

Orchard's virtual machine is an Intel (x86_64) Mac. It runs the macOS releases that still support Intel Macs:

| `--macos` value | Also accepted | Release |
|---|---|---|
| `tahoe` | `26` | macOS 26 Tahoe (default) |
| `sequoia` | `15` | macOS 15 Sequoia |
| `sonoma` | `14` | macOS 14 Sonoma |
| `ventura` | `13` | macOS 13 Ventura |
| `monterey` | `12` | macOS 12 Monterey |

Pass the value to `wsm install-os` (or `wsm --install`) or to `wsm setup`, for example:

```text
wsm install-os --macos sequoia
```

Values are case-insensitive. When you leave out `--macos`, both commands use `tahoe`. Any other value is rejected with the list above.

`wsm list --online` (`wsm -l -o`) prints the same five releases and marks Tahoe as the default.

Every release is downloaded from Apple's public recovery servers (`osrecovery.apple.com`) and checked against Apple's signed chunklist before use. The recovery image then downloads the full macOS installer from Apple during installation.

### Which version should I pick?

- **macOS 26 Tahoe** if you need Xcode 26 or the newest Safari.
- An older release if a tool you depend on needs it, or if you want to test against an older Safari and WebKit.

The demo recordings in the README were made with macOS 15 on Windows. An installed macOS 15 has also been verified booting through Orchard's generated OpenCore image on KVM. Orchard's own status table lists 12 through 26 as supported on both Windows and Linux hosts; not every combination has been tested end to end.

### Upgrading macOS later

Use Software Update inside macOS as usual for updates within a release. `wsm upgrade-macos` upgrades a VM on an older release to the newest macOS 26 Tahoe in place. It downloads Apple's full installer (about 17.5 GB) on the host, like `wsm install-os` (several connections, checked against Apple's integrity data, kept for later installs and instances), plugs it into the running VM as a read-only USB disk, expands it in macOS and starts it. macOS restarts on its own to finish (30 to 60 minutes). If the host cannot hand the installer over, macOS downloads it through Software Update instead, which is several times slower. macOS needs about 40 GB free. `--list` only lists the installers Apple offers, `--fetch` only downloads, and `--version <version>` picks another version.

**Software Update may not offer macOS updates on basic graphics or WSL2.** This is inferred from reims-vgpu and not verified in Orchard. reims-vgpu measured that Apple offers no macOS update to the Mac model Orchard also presents (`iMac20,1`) while macOS hides that it runs in a VM, which Orchard does by default ([`vm.hide_hypervisor`](../config.md)). Its `RgfxGate.kext` lets the update services see the VM ([known issues](https://github.com/steelbrain/reims-vgpu/blob/main/docs/known-issues.md), [source](https://github.com/steelbrain/reims-vgpu/blob/main/guest/rgfxgate/src/rgfx_vm_present.h)), and a setup without that driver has nothing to do this. Software Update may list Safari updates only, without reporting an error.

To move from an older release to macOS 26, `wsm upgrade-macos` does not depend on that offer: it downloads Apple's full installer on the host. It does nothing by default when macOS 26 is already installed, so it is not a way to get newer macOS 26 updates.

### Automatic macOS updates

Orchard turns on **Install macOS updates** once in macOS 26 and earlier, because macOS 26 can otherwise keep showing an **Update Mac Automatically** screen (as WSM found). At the same time it turns off automatic **downloads**, so that macOS does not update and restart by itself and lose unsaved work. It needs administrator rights in macOS. Update checks and security data updates are not changed. None of this has been tried with a running macOS.

You choose when to update, in Software Update. With `reims-vgpu`, a new macOS build may not work with reims-vgpu's macOS drivers. To change these settings, open `wsm view`, then **System Settings > General > Software Update**, and the settings for automatic updates. Orchard does not change them again.

## macOS 27 and later

**macOS 27 and later cannot be installed directly in Orchard.** Apple made them Apple silicon (arm64) only, and an arm64 Mac cannot be virtualized on a Windows or Linux PC. macOS 26 Tahoe is the newest release Orchard installs.

`wsm` refuses these releases up front instead of failing partway through a download: `--macos 27` (or any version from 27 up, or its name) for `wsm install-os` and `wsm setup`, and `--version 27.x` for `wsm upgrade-macos`, stop with a message that points you to `--macos tahoe`.

An **experimental conversion** of a working macOS 26 runtime exists: `wsm macos27 build` (Windows with the `reims-vgpu` runtime only). It uses the third-party Liberator kit, which is licensed for noncommercial use only, lowers SIP and turns off code-signing enforcement, and takes several hours. See [macOS 27 (experimental)](macos-27.md) before you try it.

## The Apple SMC key

While macOS boots, it checks that the Mac's System Management Controller (SMC) returns a specific 64-character key. Real Macs hold it in two SMC keys, `OSK0` and `OSK1`. QEMU's virtual SMC has to return the same text, or macOS stops early in boot.

The key is Apple's text, so **Orchard does not include it, and this documentation does not either.** You get it once (from an Intel Mac, or from public sources if you have no Mac; see [No Mac?](../apple-smc-key.md#no-mac)) and store it locally:

| Host | File |
|---|---|
| Windows | `%APPDATA%\wsm-rs\wsm\config\apple-smc-key.txt` |
| Linux | `~/.config/wsm/apple-smc-key.txt` (or `$XDG_CONFIG_HOME/wsm/`) |

Or set the `WSM_APPLE_SMC_KEY` environment variable, which is convenient for CI and Docker.

`wsm` checks the key against a SHA-256 checksum (which does not reveal the key), so `wsm doctor` reports `READY`, `MISSING` (with the path it looked in) or `INVALID` before you try to boot. `wsm setup` warns if the key is missing but still downloads macOS; the first boot needs it. `wsm` never prints the key: `wsm vm-cmd` shows `osk=<apple-smc-key>` in its place.

[The Apple SMC key](../apple-smc-key.md) explains how to read the key from an Intel Mac and the forms you can paste it in.

## Licensing

Orchard does not include macOS. `wsm` downloads it from Apple on your behalf. Apple's macOS license agreement permits running macOS only on Apple-branded hardware, and supplying the key from your own Mac does not change that. You are responsible for complying with the license terms that apply to you. See [Legal](../legal.md).
