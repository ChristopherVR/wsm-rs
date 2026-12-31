---
title: Frequently asked questions
nav_order: 3
---

# Frequently asked questions

## General

### What is Orchard?

A macOS subsystem for Windows and Linux. It runs macOS in a background virtual machine and shows individual macOS apps as normal windows on your desktop, with a WSL-style command line called `wsm`. See [What is Orchard?](about.md).

### Who is Orchard for?

Mainly developers on Windows or Linux who need macOS for part of their work:

- web developers testing in real Safari and WebKit, manually or through WebDriver ([Safari and WebDriver testing](tutorials/safari-webdriver.md));
- teams that let AI agents drive Safari through MCP ([AI agents with MCP](tutorials/ai-agents-mcp.md));
- Swift and SwiftUI developers who keep their sources on the host ([Build apps with Swift and Xcode](tutorials/xcode-and-swift.md));
- anyone who needs to run a specific macOS app next to their Windows or Linux apps.

### Is Orchard a virtual machine?

Yes. macOS apps need the Darwin kernel, so Orchard runs a complete macOS installation in QEMU with hardware virtualization: KVM on Linux, and on Windows either KVM inside WSL 2 or the third-party `reims-vgpu` QEMU build on Windows Hypervisor Platform (WHPX). What Orchard adds is the integration around that VM: it keeps the macOS desktop hidden, shows each app as its own host window, mounts your host drives in macOS, forwards ports, and gives you the `wsm` command line. `wsm view` shows the full macOS desktop when you need it.

### Is Orchard ready for daily use?

Not yet. It is in active early development and should be treated as experimental. Most features work on both hosts, but full Xcode and the iOS Simulator have not been verified end to end. See the [Project status section](about.md#project-status).

### How is Orchard different from WSL?

The command line follows WSL closely, but the guest is a full macOS VM rather than a Linux distribution sharing a lightweight utility VM. The main practical differences are memory (macOS needs more of it, and only Windows hosts get unused memory back while it runs), boot time, and the need for an Apple SMC key. See [Orchard and WSL compared](compare.md).

### Can I use ChatGPT Skydive on Windows with it?

Yes, on a Windows host with `reims-vgpu` and macOS 26. It is tested with an NVIDIA GPU; AMD and Intel GPUs may work with reims-vgpu of 2026-12-28 or later, but are untested. Skydive can use your Windows apps as well as Mac ones, and Orchard shares your main display with it only while it runs. Other Mac apps that operate the screen can be added. See [ChatGPT Skydive on Windows](tutorials/chatgpt-skydive.md).

## Performance and resources

### How fast is it?

CPU-bound work runs under hardware virtualization (KVM, or WHPX with `reims-vgpu`), so the guest executes x86_64 code directly on your CPU rather than through emulation. As one data point, the `examples/hello-swiftui` app builds in about 3 seconds from a host folder.

Graphics depend on your setup. With the separately installed third-party `reims-vgpu` QEMU device, macOS gets Metal acceleration on your host's Vulkan GPU. Without it, macOS has no Metal acceleration. See [GPU acceleration](gpu.md).

The numbers in the README's Benchmarks section are host-side micro-benchmarks of Orchard's own code paths (`wsm gpu bench`, `wsm bench-apps`) using synthetic frames and the simulator backend. They are not measurements of macOS apps.

### How much memory does Orchard use?

The VM gets 8192 MiB (8 GiB) by default. You can change it with `wsm resources --memory <MiB>` (minimum 4096) or `memory_mb` under `[vm]` in `wsm.toml`. The host needs at least 8 GB of RAM; 16 GB or more is recommended for Xcode or several apps at once. When little memory is free as macOS starts, `wsm` says so and starts it anyway. On graphics without memory of their own, macOS's graphics can take up to 2.5 GB more.

When nothing is using macOS for 300 seconds (the default `idle_pause_secs`), `wsmd` pauses the VM so it uses no host CPU. On Windows, Orchard also offers the memory macOS does not use to the host, both then and while macOS runs. Windows compresses it: with the default 8 GB, an idle macOS gave about 5 GB back. On Linux, the VM keeps its RAM while it exists. To get all of it back:

- run `wsm stop` (or `wsm --shutdown` to stop every instance), or
- set `idle_shutdown_secs` under `[vm]` to shut down a paused VM after that many more seconds (0, the default, turns this off).

See [Advanced settings configuration](config.md).

### How many CPUs does the VM get?

By default, half of your logical CPUs, at least 2 and at most 16. Change it with `wsm resources --cpus <N>` (2 to 16).

### Why does the first command take a while?

If macOS is stopped, the first command that needs it boots the VM, which can take a few minutes from a cold start. A paused VM resumes quickly. Start it ahead of time with `wsm start` if a tool has a short timeout.

## Files and storage

### Where is the macOS disk stored?

The default instance's virtual disk is `macos.qcow2` in the `images` folder of Orchard's data directory:

| Host | Default disk |
|---|---|
| Windows | `%LOCALAPPDATA%\wsm-rs\wsm\data\images\macos.qcow2` |
| Linux | `~/.local/share/wsm/images/macos.qcow2` (or under `$XDG_DATA_HOME/wsm/`) |

The path is the `disk_image` key under `[vm]` in `wsm.toml`. Instances you import live in the folder you give to `wsm --import`. See [Manage disk space](disk-space.md) and [Manage instances](instances.md).

### Where is the configuration file?

| Host | `wsm.toml` |
|---|---|
| Windows | `%APPDATA%\wsm-rs\wsm\config\wsm.toml` |
| Linux | `~/.config/wsm/wsm.toml` (or under `$XDG_CONFIG_HOME/wsm/`) |

`wsm init` writes it. Any command accepts `--config <path>` to use another file.

### How big does the disk get, and can I shrink it?

`wsm install-os` creates an 80 GiB virtual disk by default (`--disk-gb`; at least 64 GiB is recommended). The `qcow2` file grows as macOS writes to it. `wsm compact` reclaims unused space while the VM is stopped. See [Manage disk space](disk-space.md).

### Can I reach my Windows or Linux files from macOS?

Yes. Host drives are mounted automatically at `/Volumes/Host` (for example `/Volumes/Host/C/...`), and edits on the host show up in macOS right away. `wsm path` translates paths in both directions. See [Working across file systems](filesystems.md).

## macOS and Apple

### Which macOS versions can I run?

macOS 12 Monterey through macOS 26 Tahoe. `wsm setup` and `wsm install-os` accept `--macos tahoe|sequoia|sonoma|ventura|monterey` (default `tahoe`). macOS 27 and later cannot be installed directly, because they require Apple silicon and Orchard's VM is an Intel (x86_64) Mac. An experimental conversion of a macOS 26 runtime exists on Windows with `reims-vgpu` (`wsm macos27`; see [macOS 27 (experimental)](install/macos-27.md)). See [Supported macOS versions](install/macos-versions.md).

### Where does macOS come from?

From Apple. `wsm install-os` downloads macOS from Apple's recovery servers, verifies the download and starts the installer. Orchard itself contains no macOS files. The OpenCore boot loader is downloaded from its official release and built into a boot image on your machine.

### Why do I need an Apple SMC key?

While it boots, macOS checks that the computer's System Management Controller returns a 64-character key. QEMU's virtual SMC has to return the same text, or macOS stops early in boot. The key is Apple's text, so Orchard does not include it. You get it once (from an Intel Mac, or from public sources if you have no Mac; see [No Mac?](apple-smc-key.md#no-mac)) and save it in `apple-smc-key.txt` next to `wsm.toml` (or set `WSM_APPLE_SMC_KEY`). `wsm doctor` reports whether it is `READY`, `MISSING` or `INVALID`. See [The Apple SMC key](apple-smc-key.md).

### Is running macOS this way allowed?

Apple's macOS license agreement only permits running macOS on Apple-branded hardware. Orchard does not change that, and you are responsible for complying with the license terms that apply to you. See [Legal and licensing](legal.md).

### Can I run iOS apps?

Only through Apple's iOS Simulator. `wsm ios` boots a simulator device as a native window, opens URLs in Mobile Safari, and installs and launches simulator builds (`.app`) you built. It needs full Xcode plus an iOS runtime (`wsm ios setup`), and it has not been verified end to end yet. The VM is an Intel Mac, so App Store iPhone and iPad apps, which need Apple silicon, do not run. See [iOS Simulator](tutorials/ios-simulator.md).

### Can I use iMessage, FaceTime and AirDrop?

iMessage and FaceTime: Orchard gives each VM what Apple's activation checks for (a unique serial number, board serial, ROM and system UUID, and a built-in `en0`), so you can sign in with your Apple ID in Messages and FaceTime. Apple can still refuse a sign-in from a new device for account reasons; if Messages says it cannot sign in, contact Apple Support with the code it shows. VMs from Orchard 0.1.7 and earlier need `wsm setup --rebuild-opencore` once first. See [Machine identity](install/install.md#machine-identity-imessage-and-facetime).

AirDrop works through a supported Wi-Fi card on the host, because the VM itself has no Wi-Fi radio. Orchard runs [Owly](https://github.com/t4t5/owly), an open AirDrop implementation, on the host (inside WSL2 on Windows, with a USB Wi-Fi adapter) and hands the files to macOS: received files land in `~/Downloads`, and **Send with AirDrop (via PC)** in Finder sends files. iPhones must be set to **Everyone for 10 minutes**. It is off by default and experimental. See [AirDrop and Apple Account](airdrop.md).

To sign macOS in to your Apple Account once, run `wsm apple-id sign-in` (see [Sign in to your Apple Account](airdrop.md#sign-in-to-your-apple-account)).

### Can I use Xcode?

The Xcode Command Line Tools work: you can build Swift and SwiftUI apps from a host folder. `wsm install Xcode_<version>.xip` installs full Xcode and leaves license review and setup to Xcode by default. However, full Xcode has not been verified end to end, because it needs an Apple ID to download. See [Build apps with Swift and Xcode](tutorials/xcode-and-swift.md).

## Graphics

### Does Orchard use my GPU?

Only for Metal, and only through `reims-vgpu`, a third-party QEMU device that is installed separately and is not part of Orchard. When it is installed, macOS gets Metal acceleration over your host's Vulkan GPU. `wsm doctor` reports whether `reims-vgpu` is ready, and `wsm gpu info` checks your Vulkan setup. See [GPU acceleration](gpu.md).

## Docker

### Can I run Orchard in Docker?

The repository has a `Dockerfile` and `docker-compose.yml` that package `wsm`, `wsmd`, QEMU and OVMF into a Linux image for Linux desktops and CI runners. The container still runs a macOS VM with KVM, so it needs `/dev/kvm` and a provisioned disk image. The default compose service runs the in-process simulator backend as a smoke test; to run real macOS you remove `--simulator` from the compose `command`. On Windows, run `wsm.exe` and `wsmd.exe` directly instead. See [Docker and CI](tutorials/docker-ci.md).

### Can Docker run macOS apps without a VM?

No. Containers share the host's Linux kernel, and macOS apps need the Darwin kernel. Docker only packages Orchard's host side.

## Cost, license and privacy

### Does Orchard cost anything?

No. Orchard is open source, dual-licensed under the MIT license or the Apache License 2.0, at your option. The Windows download also contains QEMU (GPL-2.0) and OVMF/EDK2 firmware (BSD-2-Clause-Patent), which keep their own licenses. macOS and Xcode are Apple software under Apple's terms. See [Legal and licensing](legal.md).

### Does Orchard collect data about me?

The project's code contains no analytics. `wsm status` asks GitHub at most once a day for the latest Orchard release, with a plain request that carries only Orchard's version in its `User-Agent` (GitHub sees your IP address, as with any download). `[updates] check = false` in `wsm.toml` or `WSM_NO_UPDATE_CHECK=1` [turns it off](config.md#updates). `wsm diagnostics` writes a report to your Desktop (or Orchard's `logs` folder) on your own machine. It contains host capability details, your `wsm.toml`, the tail of the QEMU and serial logs, and the text of macOS's last kernel panic if there is one, with your user name, home folder path, Apple Account and network addresses replaced. Nothing is uploaded; you decide whether to attach it to an issue. Read it first, since other details in your logs or configuration are not redacted.

The SMC key is kept in a local file or environment variable. `wsm` never prints it (`wsm vm-cmd` shows a placeholder in its place).

## Installing and removing

### How do I install Orchard?

Run the one-line installer for your host, or download a release archive. See [Install Orchard](install/install.md) and [Manual installation](install/manual.md).

### How do I update Orchard?

Re-run the installer, or download the newer release. Then run `wsm agent install` (or `wsm --update`) so the `orchard-agent` inside macOS matches the new `wsm`.

### How do I uninstall Orchard?

If you installed Orchard with a package manager, uninstall the package instead of step 4. Otherwise:

1. Stop every instance with `wsm --shutdown`.
2. Delete instances you imported with `wsm --unregister <instance>` (this deletes the instance and its disk).
3. Delete Orchard's data folder (this deletes the default macOS disk) and configuration folder, using the paths in [Where is the macOS disk stored?](#where-is-the-macos-disk-stored) and [Where is the configuration file?](#where-is-the-configuration-file).
4. Run `wsm self uninstall`. It removes `wsm` and `wsmd` from the install folder (`%LOCALAPPDATA%\wsm-rs\bin` on Windows, `~/.local/bin` on Linux), Orchard's launchers and, on Windows, the Explorer handlers of `wsm register-shell`. On Windows it also removes the folder from your `PATH`; the Linux installer may have added a `PATH` line to your shell profile, which you remove yourself. See [Uninstall](install/install.md#uninstall).

QEMU and OVMF packages you installed from your Linux distribution are not removed; uninstall them with your package manager if nothing else needs them.

## Getting help

### Something is not working. Where do I start?

Run `wsm doctor` to check the host, then see [Troubleshooting](troubleshooting.md). To report a bug, open an issue at <https://github.com/ChristopherVR/wsm-rs/issues> and attach the output of `wsm diagnostics` after reading it.
