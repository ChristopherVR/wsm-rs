---
title: macOS 27 (experimental)
parent: Install
nav_order: 5
---

# macOS 27 (experimental)

{: .warning }
> **Experimental and unsupported.** `wsm macos27` has not been verified end to end in Orchard. It uses a third-party kit under a **noncommercial** license, it **lowers macOS security**, and it takes several hours. Use it only on a test system you can rebuild.

macOS 27 and later run only on Apple silicon, so `wsm install-os`, `wsm setup` and `wsm upgrade-macos` refuse them: macOS 27 cannot be installed directly in Orchard's Intel (x86_64) virtual Mac. What exists instead is an experimental **conversion of a working macOS 26 Tahoe runtime**, `wsm macos27`, ported from [WSM](https://github.com/mxhm11cr/WSM) 0.2.7. It is available only on Windows hosts that run macOS 26 on the `reims-vgpu` GPU runtime.

## How it works

The conversion runs inside your macOS 26, through orchard-agent, using [Liberator](https://github.com/nullmoth/liberator) by nullmoth (release `v3.0.0-beta.12`; a build that began with beta 8 ends with it). Liberator:

- builds x86_64 kernel collections for macOS 27 from Apple's **macOS 27.2 Kernel Debug Kit** (KDK),
- downloads Apple's macOS 27 IPSW (arm64, about 27 GB) and lays macOS 27 down as a second system next to macOS 26 on the same disk,
- runs macOS 27's arm64 programs through its own ARM-to-x86 binary translator ("a2x").

`wsm macos27 build` runs 15 steps:

| Step | Where | What it does |
|---|---|---|
| preflight | host | Checks the requirements below, the KDK's SHA-256 and that sudo works in macOS |
| workdisk | host | Copies the OpenCore image twice (an unchanged macOS 26 copy for Recovery and a working copy), creates a sparse 120 GB qcow2 work disk and attaches it (`vm.work_disk`) |
| prepare | macOS 26 | Formats the empty work disk as `OrchardWork` and mounts OpenCore's partition |
| sip | macOS 26 | Sets `csr-active-config` to `0x00000A03` in macOS 26's OpenCore config and restarts |
| fetch | macOS 26 | Downloads Liberator from its GitHub release and checks the pinned SHA-256 values |
| kdk | macOS 26 | Copies your KDK from the host bridge, checks its SHA-256 and expands it |
| collections | macOS 26 | Builds macOS 27's kernel collections from your KDK, with no network access for the kit |
| stage | macOS 26 | Stages macOS 27's OpenCore config next to macOS 26's |
| laydown | macOS 26 | Downloads the IPSW and creates the `macOS 27` volumes |
| install | macOS 26 | Installs Liberator's system part into macOS 27 |
| fixconfig | macOS 26 | Adapts the staged config to reims-vgpu (see below) |
| data | macOS 26 | Carries automatic login and orchard-agent over to macOS 27, skips Setup Assistant. Your apps, documents and settings are **not** copied: they stay in macOS 26 |
| activate | macOS 26 | Makes macOS 27's OpenCore config the active one |
| firstboot | host | Restarts and waits up to 90 minutes for macOS 27 |
| finish | host | Applies a performance profile in macOS 27, then removes the work disk |

The step reached is saved in `<disk image folder>\<image name>-macos27\build.json`. If anything stops the build (an error, closing the terminal, a restart of Windows), run `wsm macos27 build` again: it resumes at that step, and background steps that were still running inside macOS carry on where they were.

The `fixconfig` changes to macOS 27's OpenCore configuration are the ones WSM makes: Liberator's NVIDIA driver (`NVRM.kext`) is disabled, reims-vgpu's `Graft.kext`, `ReimsGraphics.kext` and `RgfxGate.kext` get `MaxKernel` 99.99.99, the KDK's `AppleGraphicsDeviceControl`, `IOAcceleratorFamily2` and `AppleGPUWrangler` kexts are injected (`MinKernel` 27.0.0), `a2x_hangwd=0` is added to the boot arguments, the picker is hidden, and the configuration is named `ORCHARD27` so that macOS 26's boot entry is hidden from it alone. Orchard's OpenCore generator can produce the same values (`generate_opencore_config_plist_with(.., macos27: true)` in `wsm-integration`).

## Requirements

- A **Windows** host with the **`reims-vgpu`** runtime active (`vm.reims_rom`), and macOS 26 running on it. Linux hosts, WSL 2 KVM and the `vmware-svga` display cannot run macOS 27: Liberator and the graphics setup depend on reims-vgpu's Metal driver.
- orchard-agent running in macOS 26, an administrator password for sudo, and automatic login turned on (`wsm autologin`).
- About **100 GB free** on the drive holding the disk image, and about **40 GB free inside macOS 26** (macOS 27's volumes go into the same disk).
- **Apple's Kernel Debug Kit** `Kernel_Debug_Kit_27.2_build_26B123.dmg`. Download it yourself from [developer.apple.com/download/all](https://developer.apple.com/download/all/) (free Apple Developer sign-in) and pass it with `--kdk`. Its SHA-256 must be `c582c072188a15d8dbe0b878ab84563af8fb2baa25da2ea9565140de3df2228c`. Orchard does not download the KDK and does not let Liberator fetch it from another host.

`wsm macos27 status` shows build progress, the selected OpenCore image, the version reported by orchard-agent, GPU losses and the files the build keeps. Before the build finishes it also lists the requirements.

## Running it

```text
wsm macos27 build --kdk C:\Users\you\Downloads\Kernel_Debug_Kit_27.2_build_26B123.dmg
```

`wsm` shows the warning on this page and asks you to type `accept`. In scripts, pass `--accept-liberator-license` instead (and `--password` for sudo in macOS). Keep the terminal open: the build takes several hours, and `wsm` keeps macOS from pausing while it runs.

After the build, macOS 26 is still on the disk, with your apps and files. The build does not copy them, and `remove-26` deletes them for good, so copy what you want to keep first. macOS 27 does not mount macOS 26's Data volume by itself; use Disk Utility for that. Once macOS 27 works for you, reclaim about 60 GB:

```text
wsm macos27 remove-26
wsm compact
```

`remove-26` must run from a booted macOS 27. It shows what it would delete and asks you to type `yes` (or pass `--yes`). It deletes macOS 26's System and Data volumes, with the apps, documents and settings on them, by volume group, never by name or number, and keeps macOS 26's Recovery folder under macOS 27's group.

## Measure startup and control app restoration

Run `wsm macos27 startup` with the system image selected. The command starts a stopped instance or resumes a paused instance. It reports the initial VM state and the elapsed time from the readiness request to the first successful orchard-agent response. It leaves the guest running. This measurement excludes the time to open a window and render its contents.

The timer starts after Orchard reads the VM state. A paused instance resumes before Orchard probes the agent. Startup and build preflight reuse the version in the first successful reply. If the reply lacks a clear version, Orchard checks `sw_vers` separately, outside the startup timer.

To inspect a paused instance without waking it, run `wsm macos27 status`. Orchard reads the saved build progress and reports the pause without waiting for a response from macOS.

Startup measurements, build checks and inline shells leave the display alone. For window launches, orchard-agent 2.1.4 reports whether the main display is already active. This skips a separate `caffeinate -u -t 1` command when the display is awake. Older agents still use that command. Run `wsm agent install` to update an existing installation.

For a cold-start comparison, first save your work and run `wsm stop`. After the instance stops, run `wsm macos27 startup`. Repeat on the same host with the same VM settings. Compare only results marked `cold start`. For a separate resume measurement, use `wsm pause` followed by `wsm macos27 startup`.

Restoring a previous session can make macOS translate and launch apps you do not intend to use. Newly converted instances disable automatic app restoration when neither loginwindow restore preference has been set. Existing installations retain their settings. To change this for the signed-in user, run one of these commands.

```text
wsm macos27 startup --reopen-apps off
wsm macos27 startup --reopen-apps on
```

Changes take effect at the **next sign-in**. These commands leave login items and open windows alone. Running `startup` without `--reopen-apps` does not write preferences.

## Costs

- **Time.** Several hours of sustained CPU and disk work. The 40 to 60 minute macOS 26 setup estimate does not apply.
- **Allow time for sign-in.** The conversion allows 90 minutes for the first boot. On subsequent cold starts, commands such as `wsm run` and `wsm safari` wait up to 35 minutes for orchard-agent. A command joining an ongoing boot subtracts the VM uptime from that allowance, with a minimum wait budget of three minutes. A paused instance gets the usual three minutes to resume. These are time limits, not measured startup times.
- **Check progress.** The CLI reports elapsed minutes while waiting. Press Ctrl+C to cancel the wait in a terminal. This leaves the guest running. Use `wsm status` or `wsm view --no-wait` to inspect sign-in immediately. A first-login watchdog ends stuck setup helpers. Prefer `wsm pause` over shutting down when you plan to return soon.
- **Disk.** About 100 GB while it builds, then macOS 26 and 27 side by side until you run `remove-26`.
- **GPU only.** macOS 27 needs reims-vgpu. Do not switch the runtime to the `vmware-svga` display.

## Security

macOS 27 built this way runs with **SIP lowered** (`csr-active-config` `0x00000A03`) and **code-signing enforcement turned off**. Liberator modifies the system volume. Treat the VM as a test system: do not keep secrets in it, and do not rely on it for security testing. Safari and WebKit behavior may differ from a real Mac, so confirm important results on Apple hardware.

Leave FileVault off (see [Known limitations](#known-limitations)), so the disk is not encrypted inside macOS. To protect it, encrypt the host drive that holds the disk image, for example with BitLocker.

## Recovery

The build saves the original macOS 26 OpenCore image for Recovery. To select that image, shut down Orchard and run the following commands.

```powershell
wsm --shutdown
wsm macos27 boot-image recovery
wsm start
```

When finished, run `wsm --shutdown`, then `wsm macos27 boot-image system` and `wsm start`. The selector updates `vm.opencore_image` for the chosen instance. It leaves the disk and both saved images unchanged. The generic `wsm setup --rebuild-opencore` command refuses to overwrite these images.

### Graphics recovery

Orchard requires reims-vgpu on WHPX for the macOS 27 system image. After a device loss, wsmd requests an orderly shutdown and retries on the GPU up to three times in a rolling 24-hour period. On the fourth loss it requests shutdown and stops retrying. If the guest does not shut down, the watchdog leaves the process running. Check `wsm doctor` and `wsm diagnostics` before trying again. Use `wsm gpu reset` to clear the selected instance's retry history after correcting the problem.

## Known limitations

- Spotlight, Books, Journal, Maps, Reminders and Voice Memos do not work (from Liberator's own documentation). Liberator is a beta.
- With Liberator beta 12, opening **System Settings > Users & Groups** restarts macOS 27, and a click on the Weather widget did too for one user. This is a known problem without a fix yet ([Liberator #102](https://github.com/nullmoth/liberator/issues/102)).
- With Liberator beta 12, emptying the Trash can crash Finder or show meaningless text in its question, by one user's report on a real Mac. Finder comes back by itself; try again ([Liberator #131](https://github.com/nullmoth/liberator/issues/131)).
- With Liberator beta 12, a downloaded universal app can stop opening: Liberator converts ARM-only helpers inside it, which breaks the app's signature. Reported by one user on real hardware, with a proposed patch that is not merged ([Liberator #95](https://github.com/nullmoth/liberator/issues/95)).
- With Liberator beta 12, the memory use of WindowServer and other system processes can keep growing until macOS runs out. Restart macOS 27 from time to time. Reported on real hardware, not in a VM ([Liberator #99](https://github.com/nullmoth/liberator/issues/99)).
- **Leave FileVault off in macOS 27.** Liberator's start-up path cannot read a Data volume that was encrypted during setup, and macOS 27 then does not start ([Liberator #3](https://github.com/nullmoth/liberator/issues/3)). Liberator advises against FileVault during setup and allows it only once the machine is known to start; Orchard has not tested it at all. If macOS 27 does start with FileVault on, one user's way back was to leave it running until the encryption has finished, then turn FileVault off in **System Settings > Privacy & Security**.
- Upstream WSM fully tested this on one NVIDIA-equipped PC. Orchard's port is unverified: in particular, whether orchard-agent (built in macOS 26) starts under macOS 27's translator, and whether Liberator's kernel collection script accepts the KDK you supply without downloading one. If macOS 27 boots but orchard-agent does not answer, open the desktop with `wsm view`, install the agent with `wsm agent bootstrap`, and run `wsm macos27 build` again to finish.
- A newer Liberator release needs testing before the pinned version can change.

## License

- **Liberator** is licensed under [PolyForm Noncommercial 1.0.0](https://github.com/nullmoth/liberator/blob/main/LICENSE) (Copyright NullMoth Systems). It is **for noncommercial use only**, even though Orchard itself is MIT or Apache-2.0 and allows commercial use. Orchard does not include, redistribute or relicense Liberator: the build downloads it inside your macOS from its official release and checks the pinned SHA-256 values. You accept its license when you run `wsm macos27 build`.
- **Apple software.** Orchard does not include or download the KDK, and the macOS 27 IPSW is downloaded from Apple by Liberator on your machine. Apple's license terms permit running macOS only on Apple-branded hardware; you are responsible for complying with the terms that apply to you. See [Legal](../legal.md).
- **WSM.** The guest scripts and the build logic are adapted from WSM (Apache-2.0); see [THIRD_PARTY_NOTICES.md](https://github.com/ChristopherVR/wsm-rs/blob/main/THIRD_PARTY_NOTICES.md).
