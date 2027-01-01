---
title: Advanced settings configuration
nav_order: 15
---

# Advanced settings configuration

Orchard keeps all of its settings in one TOML file, `wsm.toml`. It plays the role of both of WSL's files: the global `.wslconfig` (VM resources, networking) and the per-distribution `wsl.conf` (automount, interop). Each [instance](instances.md) has its own `wsm.toml`.

## CLI language

Set `WSM_LANG` to choose the language for command help, prompts, progress, status and CLI errors. Use `$env:WSM_LANG = "de"` in PowerShell or `WSM_LANG=ja wsm macos27 --help` in a Linux shell. Supported values include `en`, `zh-CN`, `hr`, `de`, `es`, `fr`, `it`, `pt-BR`, `pl`, `ru`, `ja` and `ko`.

Orchard checks `WSM_LANG`, `LC_ALL`, `LC_MESSAGES` and `LANG` in order, then the Windows user locale on Windows. Unrecognized languages fall back to English. Commands, flags, confirmation words such as `yes`, JSON fields and saved state stay the same. Guest output, license text and some low-level diagnostics keep their original language.

`wsm help`, `wsm help macos27 startup` and `wsm macos27 startup --help` run locally, even when macOS is stopped. To pass the word `help` to macOS, use `wsm -- help`. You can change languages between setup steps and run `wsm status` to read progress in the new language.

## Where `wsm.toml` lives

| Host | Default instance (`macOS`) | Imported instance `<name>` |
|---|---|---|
| Windows | `%APPDATA%\wsm-rs\wsm\config\wsm.toml` | `%APPDATA%\wsm-rs\wsm\config\instances\<name>\wsm.toml` |
| Linux | `~/.config/wsm/wsm.toml` (`$XDG_CONFIG_HOME/wsm/` when set) | `~/.config/wsm/instances/<name>/wsm.toml` |

Every command accepts `--config <path>` to use a different file, and `--instance <name>` (or the WSL form `-d <name>`) to use an instance's file:

```bash
wsm --config ./test.toml status
wsm -d dev resources --cpus 4
```

The file can be a symbolic link, for example into a dotfiles repository: commands that change a setting write to the file it names.

Orchard also keeps runtime data (disk images, firmware, logs, caches, the agent token) in a separate data folder:

| Host | Data folder |
|---|---|
| Windows | `%LOCALAPPDATA%\wsm-rs\wsm\data` |
| Linux | `~/.local/share/wsm` (`$XDG_DATA_HOME/wsm/` when set) |

The [Apple SMC key](apple-smc-key.md) file, `apple-smc-key.txt`, goes in the same folder as `wsm.toml`.

## Create the file with `wsm init`

If there is no `wsm.toml`, Orchard runs with built-in defaults. `wsm init` writes those defaults (or, if a file already exists, its current values) to disk so you can edit them:

```bash
wsm init
```

It also writes `opencore-config.plist` next to `wsm.toml` and prints the QEMU command line the settings produce. `wsm setup` and `wsm install-os` (`wsm --install`) save the file too.

Two things to know when editing by hand:

- **Start from a generated file.** A whole section that is left out (including `[[shared_folders]]`) takes its default values. Inside a section you do write, most keys have no fallback: if a key marked "required" below is missing, every `wsm` command stops with `failed to parse TOML config`. Only the keys marked "optional" may be left out.
- **Comments do not survive.** `wsm init`, `wsm resources`, `wsm devices` and `wsm setup` rewrite the whole file from the parsed values.

## Applying changes

`wsmd`, the background daemon, reads `wsm.toml` once, when it starts, and uses that copy for the life of the process. Restarting only the VM (`wsm stop`, then `wsm start`) does **not** pick up edits. To apply changes, run:

```text
wsm --shutdown
```

This stops every instance's VM and its daemon, like `wsl --shutdown` does for `.wslconfig`. The next `wsm` command that needs macOS starts a fresh daemon, which reads the edited file. `wsm resources` and `wsm devices` print the same reminder after they save a change.

The exceptions are settings the `wsm` command reads itself each time it runs: `[compositor]` keys used by the Linux viewer (applied the next time a window opens) and `[[shared_folders]]` as used by `wsm path`, `--cd` and `--cwd` translation. The share served to macOS still needs `wsm --shutdown`.

## Change resources with `wsm resources`

![wsm resources](media/resources.png)

`wsm resources` shows or changes the most common settings without editing the file:

```bash
wsm resources                                 # show current values
wsm resources --cpus 8 --memory 16384
wsm resources --resolution 2560x1440
wsm resources --ui-scale 150
wsm resources --disk-gb 160                   # make the macOS disk larger
```

| Option | Key | Accepted values |
|---|---|---|
| `--cpus <N>` | `[vm] vcpus` | 2 up to the host's logical CPU count, at most 16 |
| `--memory <MiB>` | `[vm] memory_mb` | 4096 up to the host's RAM minus a reserve (a third of host RAM, at least 4096 MiB), at most 65536. Rounded down to a multiple of 256. Prints a note when that is more than both 8192 MiB and half of the PC's RAM (counted up to 16 GiB), and leaves the PC less than 16 GiB. |
| `--resolution <WxH>` | `[vm] display_resolution` | At least `800x600`, or `native` for the size of the PC's main screen |
| `--ui-scale <S>` | `[compositor] ui_scale` | `auto`, or 100 to 300 in steps of 25 |
| `--disk-gb <GiB>` | none: it changes the disk image | More than the disk has now, at most 8192. macOS must be shut down. See [Make the disk larger](disk-space.md#make-the-disk-larger). |

Without options it also prints the idle auto-pause and idle shutdown times. Changes are written to `wsm.toml` and take effect after `wsm --shutdown` (see [Applying changes](#applying-changes)). `wsm --manage` is accepted as a WSL-style alias for `wsm resources`.

## Idle auto-pause and memory

When nothing is using macOS, `wsmd` pauses the VM's vCPUs so it stops using host CPU. Every 15 seconds it checks, and it pauses only when all of these hold:

- no `wsm` command has talked to the daemon for `idle_pause_secs` (`wsm status` does not count),
- no Orchard window (seamless app or `wsm view`) has sent a heartbeat in the last 45 seconds,
- `orchard-agent` answers and reports no open app windows, no `wsm shell` sessions, no running `wsm exec` commands and no WebDriver sessions.

Because the agent must answer, macOS is never paused while it is booting or installing. Any `wsm` command that needs macOS resumes it.

macOS touches nearly all of its memory while it starts, whether it needs it or not. On Windows, Orchard offers that memory back to the host (`release_memory`, not when QEMU runs inside WSL2): when macOS is paused, 3 minutes after it starts, and then at most every 30 minutes while it holds more than half of `memory_mb`. Windows compresses the pages macOS leaves unused, and macOS gets a page back as soon as it needs it. With 8192 MiB and macOS 26, an idle VM went from 9.0 GB to about 0.5 GB in Task Manager. The compressed pages still take space, so the host gained about 5 GB, within 30 seconds. After a resume, a command answered in 0.5 seconds. Windows can still need room for all of `memory_mb` in its commit limit (RAM plus page file).

On Linux, the VM keeps its memory while it exists. To free all of the memory on either host, let Orchard stop the VM after it has been paused for a while:

```toml
[vm]
idle_pause_secs = 300      # pause after 5 idle minutes (0 = never pause)
idle_shutdown_secs = 1800  # then shut down after 30 more minutes paused (0 = never)
```

`idle_shutdown_secs` only applies when auto-pause is on, and shuts macOS down gracefully. The next command boots it again, which takes much longer than a resume.

## `wsm.toml` reference

Every key the current code defines. "Required" keys must be present in the file; "optional" keys fall back to the default shown. Keys marked "not used" are accepted and saved but have no effect in the current code.

### `[vm]`

| Key | Type | Default | Meaning |
|---|---|---|---|
| `name` | string | `"wsm-macos-default"` | QEMU's `-name` for the VM. Imported instances use the instance name. Required. |
| `vcpus` | integer | Half the host's logical CPUs, between 2 and 16 | Virtual CPUs. QEMU gets an even count (an odd value is rounded down). Required. |
| `memory_mb` | integer | `8192` | Guest RAM in MiB. Required. |
| `disk_image` | path | `<data>/images/macos.qcow2` | The macOS disk. See [Manage disk space](disk-space.md). Required. |
| `data_dir` | path | Not set (the shared data folder) | Where this instance keeps its install-time files: `runtime/recovery`, `runtime/setup-state.json`, `runtime/macos-account.json`, the setup stick and `logs/provision.log`. `wsm --import` sets it to the instance's install folder. See [Instances](instances.md). |
| `install_media` | path | none | macOS installer or recovery image (`.dmg`, `.iso` or raw `.img`) to boot while the disk is still empty (smaller than 2 GiB). Ignored once macOS is installed. Optional. |
| `work_disk` | path | none | Extra qcow2 disk attached as a VirtIO disk while it exists. `wsm macos27 build` sets it for its temporary work disk and removes it when the build is done ([macOS 27 (experimental)](install/macos-27.md)). Optional. |
| `opencore_image` | path | `OpenCore.qcow2` in the firmware folder; `wsm install-os` and `wsm setup` set it to the image they build, `<data>/runtime/firmware/OpenCore.img` | OpenCore boot disk. An existing image you configure (for example the `reims-vgpu` one) is kept. See [The OpenCore boot image](install/install.md#the-opencore-boot-image). Required. |
| `ovmf_code` | path | `OVMF_CODE.fd` in the firmware folder if it exists; otherwise the firmware installed with QEMU (`C:\Program Files\qemu\share\edk2-x86_64-code.fd` on Windows, the distribution's OVMF on Linux) | UEFI firmware code. Required. |
| `ovmf_vars` | path | `OVMF_VARS.fd` in the firmware folder | UEFI variable store (writable). When `ovmf_code` is the firmware installed with QEMU, a private copy is made from its template on first start. Required. |
| `qemu_binary` | path | none (Orchard finds QEMU itself; see `wsm doctor`) | QEMU executable to use. Optional. |
| `reims_rom` | path | `ReimsGraphics.rom` if the `reims-vgpu` runtime is installed | Enables the third-party `reims-vgpu` Metal device. See [GPU acceleration](gpu.md). Optional. |
| `display_resolution` | string | `"1920x1080"` | Virtual display size, `WxH`, or `native`: the size of the PC's main screen, read each time macOS starts (1920x1080 if it cannot be read or is outside 1024x720 to 7680x4320). Applied only with `reims-vgpu`. With basic graphics macOS keeps the size the firmware sets at boot and offers no other. Optional. |
| `mac_address` | string | unset | The network card's address. Setup records one, equal to the Mac's ROM, only for a new Mac (no boot image and no installed disk yet). Unset keeps QEMU's `52:54:00:12:34:56`. Changing it makes macOS see another network card. Optional. |
| `network_mode` | string | `"user-slirp"` | `user-slirp`, `bridged` or `virtio-vhost`. Only `user-slirp` works with Orchard's integration. See [Networking](networking.md#other-network-modes). Required. |
| `idle_pause_secs` | integer | `300` | Pause the idle VM after this many seconds. `0` disables auto-pause. Required. |
| `idle_shutdown_secs` | integer | `0` | Shut down a VM that has been auto-paused this many seconds. `0` disables. Optional. |
| `localhost_forwarding` | boolean | `true` | Forward TCP servers listening in macOS to the same port on host `127.0.0.1`. See [Networking](networking.md#reach-macos-servers-from-the-host). Optional. |
| `hide_hypervisor` | boolean | `true` | Make `kern.hv_vmm_present` read 0 in macOS with a kernel patch in the OpenCore image. macOS 14 and later refuse Apple Account sign-in (iCloud, Messages, FaceTime, App Store) on a machine that reports a hypervisor. Changes take effect after `wsm setup --rebuild-opencore`. Optional. |
| `disk_bus` | string | `"virtio"` | How the installed macOS disk is attached. `virtio` is the fastest. `sata` is for a macOS that does not start from a VirtIO disk. The installer always uses SATA. Optional. |
| `enable_iothreads` | boolean | `true` | Give a `virtio` disk its own QEMU I/O thread. Only for QEMU on Linux and in WSL2: QEMU on Windows reads more slowly with it. Required. |
| `release_memory` | boolean | `true` | Windows: give RAM that macOS touched but does not use back to the host, when macOS is paused, 3 minutes after it starts, and then at most every 30 minutes. See [Idle auto-pause and memory](#idle-auto-pause-and-memory). Optional. |
| `pin_vcpus` | boolean | `true` | Not used. Required. |

The firmware folder is the first that exists of: `$WSM_RUNTIME_DIR/firmware`, `runtime/firmware` next to the `wsm` executable, `<data>/runtime/firmware`; otherwise `<data>/firmware`. When the `reims-vgpu` runtime is installed under `<data>/runtime/reims-vgpu`, the defaults for `opencore_image`, `ovmf_code`, `ovmf_vars`, `qemu_binary` and `reims_rom` point into it.

### `[gpu]`

All keys required.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `backend` | string | `"auto"` | Guest graphics. `auto`: `reims-vgpu` when it is installed, a host GPU passes the Vulkan check (Vulkan 1.3 and `shaderInt64`), and no automatic fallback is recorded; basic graphics otherwise. `reims`: always `reims-vgpu` when installed, even if the check fails. `basic`: VMware SVGA without the host GPU. The older values `vulkan` and `software` mean `reims` and `basic`. See [GPU acceleration](gpu.md#which-graphics-macos-gets). |
| `shader_worker_threads` | integer | Half the logical CPUs, between 2 and 8 | Threads for Metal-to-SPIR-V shader translation (`wsm-shader-*`). |
| `tile_worker_threads` | integer | Logical CPUs, between 2 and 16 | Threads for dirty-tile diffing (`wsm-tile-*`). |
| `shader_cache_dir` | path | `<data>/cache/shaders` | On-disk shader cache. |
| `max_shader_cache_entries` | integer | `4096` | Shader cache size limit. |
| `target_fps` | integer | `60` | Not used. |
| `enable_dirty_tile_compression` | boolean | `true` | Not used. |
| `tile_size` | integer | `64` | Tile edge in pixels for framebuffer diffing. |

### `[compositor]`

All keys required except `ui_scale` and `open_on`.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `seamless_mode` | boolean | `true` | Not used. |
| `high_dpi` | boolean | `true` | Not used. |
| `keyboard_remap` | string | `"swap-cmd-ctrl"` | `swap-cmd-ctrl`: Ctrl acts as Cmd in macOS apps. `native`: the Windows/Super key is Cmd, Alt is Option and Ctrl stays Ctrl. See [Mac keyboard](gui-apps.md#mac-keyboard). |
| `remap_exempt_bundles` | list of strings | `["com.apple.Terminal", "com.googlecode.iterm2", "dev.warp.Warp-Stable"]` | Bundle IDs where Ctrl is never swapped (terminals need a real Ctrl). Linux only. |
| `clipboard_sync` | boolean | `true` | Sync the clipboard while a macOS window is open. |
| `sync_desktop_shortcuts` | boolean | `true` | Not used. Create launchers with `wsm apps --sync-shortcuts`. |
| `ui_scale` | string | `"auto"` | Detail of the macOS display on Windows with `reims-vgpu`. `auto` uses Retina (2x) when a monitor is scaled above 100%, a number above `100` always does, and `100` never does. Needs `display_resolution` 1920x1080 and applies when macOS starts. The size of the windows always follows the monitor they are on. Not used on Linux. Optional. |
| `open_on` | string | `"pointer"` | Windows: the monitor that Mac windows open on. `pointer`: the one with the mouse pointer. `main`: the main one. `last`: the one the app's window was on when it was last closed. On Linux the desktop decides. Optional. |

### `[audio]`

All keys required.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `enabled` | boolean | `true` | Master switch for the VM's audio device. |
| `sample_rate` | integer | `48000` | Host audio stream sample rate. |
| `channels` | integer | `2` | Host audio stream channels. |
| `target_latency_ms` | integer | `15` | Host audio buffer target. |
| `enable_microphone` | boolean | `true` | Allow audio input (also needs `[devices] audio_input`). |

### `[devices]`

Optional section; every key is optional. Usually changed with `wsm devices`; see [Connect USB and other devices](devices.md).

| Key | Type | Default | Meaning |
|---|---|---|---|
| `audio_output` | boolean | `true` | Pass host audio output to macOS. |
| `audio_input` | boolean | `true` | Pass the host microphone to macOS. |
| `bluetooth_passthrough` | boolean | `false` | Pass a USB Bluetooth adapter through. |
| `bluetooth_usb` | string | none | The adapter's USB ID, `"vid:pid"` in hex (for example `"8087:0033"`). |
| `webcam_passthrough` | boolean | `false` | Pass a USB webcam through. |
| `webcam_usb` | string | none | The webcam's USB ID, `"vid:pid"`. |
| `usb_passthrough` | list of strings | `[]` | More USB devices to pass through, each `"vid:pid"`. |
| `auto_attach_ios` | boolean | `true` | Give iPhones and iPads (Apple `05ac:1290` to `05ac:12bf`) to macOS automatically while it runs. See [iPhone and iPad](devices.md#iphone-and-ipad). |
| `auto_attach_ios_recovery` | boolean | `false` | Also follow Apple devices into recovery (`05ac:1281`) and DFU (`05ac:1227`) mode, for restores from Finder in macOS. Only used when `auto_attach_ios` is on. |
| `keep_on_host` | list of strings | `[]` | USB devices (`"vid:pid"`) that are never attached automatically. `wsm devices detach ID --keep-on-host` adds one. |

### `[[shared_folders]]`

An array of tables; the key `shared_folders` itself is required (an empty list is allowed). Each entry exposes a host folder in macOS under `/Volumes/Host`. The default list has one entry, `host-home`, for your host home folder at `/Volumes/Host/Home`. See [Working across file systems](filesystems.md#shared-folders-and-read-only-shares).

| Key | Type | Meaning |
|---|---|---|
| `tag` | string | A label. Required, not used for naming. |
| `host_path` | path | Host folder to share. |
| `guest_mount` | string | Its last component is the name under `/Volumes/Host`. |
| `read_only` | boolean | Refuse every write through the share. |

### `[daemon]`

`control_addr`, `guest_agent_addr`, `qmp_addr` and `worker_threads` are required; the rest are optional. Imported instances get a different block of ports; see [Networking](networking.md#reserved-ports).

| Key | Type | Default | Meaning |
|---|---|---|---|
| `control_addr` | string | `"127.0.0.1:47900"` | Where `wsmd` listens for `wsm` commands. |
| `guest_agent_addr` | string | `"127.0.0.1:47901"` | Host end of the `orchard-agent` forward. |
| `qmp_addr` | string | `"127.0.0.1:47902"` | QEMU QMP monitor. The default (any `host:port` value) means a private socket `run/qmp-<port>.sock` in the data folder, not a TCP port. `"unix:<path>"` sets the socket path. `"tcp:<host>:<port>"` restores the old unauthenticated TCP monitor (not recommended). See [Networking](networking.md#security-of-the-host-side-ports). |
| `worker_threads` | integer | `0` | Not used. |
| `vnc_addr` | string | `"127.0.0.1:5900"` | QEMU VNC display that Orchard's windows read from. |
| `webdriver_port` | integer | `4444` | Host port forwarded to `safaridriver` (macOS port 4444). |
| `bridge_drops_port` | integer | `47905` | Host bridge drops server (drag and drop, `wsm install`, interop). |
| `bridge_webdav_port` | integer | `47906` | Host bridge WebDAV server mounted as `/Volumes/Host`. |

Keep these on loopback. If you move `bridge_drops_port`, run `wsm agent install` afterwards so macOS learns the new port.

### `[interop]`

Optional section.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `enabled` | boolean | `true` | Let macOS run host programs (`wsmhost`, `*.exe` in zsh). Any software in macOS can then run programs on the host as you. See [Interoperability](interop.md). |
| `share_desktop_with` | table | `ChatGPT = "Skydive"`, `Codex = "Skydive"` | Windows: Mac apps whose helper operates the screen, as `App = "process name of the helper"`. While the app is open in its own window and the helper runs, the main display is shared with macOS. The helper can then see and control Windows as you, so only add apps you trust with that. An app that operates the screen itself is its own helper. A table you write replaces the default one. Needs `enabled`. With `{}`, share by hand with `wsm host-desktop`. |

### `[automount]`

Optional section.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `enabled` | boolean | `true` | Mount the host drives at `/Volumes/Host` whenever macOS starts, and [link your Desktop, Documents and Downloads](filesystems.md#desktop-documents-and-downloads) into the macOS home folder. With `false`, mount on demand with `wsm mount-host`. |
| `drives` | boolean | `true` | Give macOS every host drive (`/` on Linux). With `false`, `/Volumes/Host` holds only your `[[shared_folders]]`. See [Share only some folders](filesystems.md#share-only-some-folders). |
| `read_only` | boolean | `false` | Refuse every write from macOS to the host drives. Each `[[shared_folders]]` entry keeps its own `read_only`, also the `host-home` entry that `wsm init` writes. See [Read-only drives](filesystems.md#read-only-drives). |

### `[input]`

Optional section.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `natural_scrolling` | boolean | `false` | macOS "natural" scrolling. With `false` the mouse wheel and touchpad scroll the same way as on Windows and Linux. Orchard writes the setting in macOS when this value changes, so a choice you make later in macOS System Settings stays until you change this value. |

### `[guest]`

Optional section. Settings Orchard keeps in step between the host and macOS.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `sync_time_zone` | boolean | `true` | Give macOS the host's time zone when macOS starts and whenever the host's zone changes (Windows zones are mapped to their IANA names, such as `Europe/Berlin`). A zone you pick in macOS stays until the host's zone changes; `wsm trim --force` applies the host's zone again. Changing the zone needs administrator rights in macOS: it works on its own when `sudo` needs no password, otherwise run `wsm trim --password` once. |

`wsmd` reads `[input]` and `[guest]` when it starts (see [Applying changes](#applying-changes)); `wsm trim` applies them right away.

### `[airdrop]`

Optional section. AirDrop through a Wi-Fi card on the host with [Owly](https://github.com/t4t5/owly). See [AirDrop and Apple Account](airdrop.md).

| Key | Type | Default | Meaning |
|---|---|---|---|
| `enabled` | boolean | `false` | Run Owly's AirDrop receiver while `wsmd` runs, and accept sends from macOS. |
| `command` | list of strings | `[]` | How to run Owly. Empty: `owly` on Linux, `wsl.exe -- owly` on Windows. |
| `adapter_usb` | string | none | Windows: the USB Wi-Fi adapter (`vid:pid`) that usbipd-win forwards into WSL before Owly starts. |
| `name` | string | the host name | The name iPhones see. |
| `accept` | `"ask"` or `"always"` | `"ask"` | `ask` shows **Accept** and **Decline** in macOS for each transfer; `always` accepts every transfer. |

### `[apple_id]`

Optional section.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `account` | string | none | The Apple Account `wsm apple-id sign-in` types (`WSM_APPLE_ID` and `--account` win over it). The password is never read from `wsm.toml`. |

### `[updates]`

Optional section.

| Key | Type | Default | Meaning |
|---|---|---|---|
| `check` | boolean | `true` | Let `wsm status` say when a newer Orchard release exists, and how to update. At most once a day it sends a plain `GET` to `https://api.github.com/repos/ChristopherVR/wsm-rs/releases/latest` with the `User-Agent` `orchard-wsm/<version>`, and gives up after 2 seconds. The answer, or the failure, is kept in `cache/latest-release.json` in the data folder, shared by all instances. Orchard does not update itself. There is no request or notice with `--json`, when the output is not a terminal, or when the `CI` environment variable is set. `false` turns it off for this instance; `WSM_NO_UPDATE_CHECK=1` turns it off for all. |

### macOS settings Orchard applies

Besides `[input]` and `[guest]`, `wsmd` applies these in macOS once per macOS session (and `wsm agent install` and `wsm trim` apply them right away), so seamless windows never go black or locked after a while:

- The screensaver is off (`com.apple.screensaver idleTime 0`) and asks for no password.
- `orchard-agent` holds a "prevent display sleep" power assertion while it runs, which needs no administrator rights. With administrator rights Orchard also sets `pmset displaysleep 0` and turns off the screen lock (`DisableScreenLock`).
- Setup Assistant's screens are marked as seen (the `DidSee*` keys for macOS 14 to 26, and the version keys), once per macOS build, so the screens it shows after a macOS update do not appear over your apps.
- The Dock stays hidden and the desktop icons off, except while `wsm view --desktop` shows them.
- Once, so that a change you make later in macOS stays: no desktop widgets, click-to-reveal-desktop, Stage Manager, edge tiling, hot corners or window animations; Control+Command+F for every app's Enter and Exit Full Screen menu item; Reduce Transparency (macOS may refuse this one outside a new install); and, with administrator rights, no automatic App Store app updates.
- Once, with administrator rights, on macOS 26 and earlier: **Install macOS updates** is turned on, also if it was off before, so that macOS does not keep asking to **Update Mac Automatically**, and automatic downloads are turned off, so that macOS does not update and restart by itself; see [macOS updates](install/macos-versions.md#automatic-macos-updates). Update checks and security data updates are not changed.

## Example

Commonly changed keys, shown as excerpts. They are not a complete file on their own (the required keys of `[vm]`, `[gpu]`, `[compositor]`, `[audio]` and `[daemon]` are left out): generate a complete file with `wsm init`, then change these values in it.

```toml
[vm]
vcpus = 8
memory_mb = 16384
idle_pause_secs = 600
idle_shutdown_secs = 3600
localhost_forwarding = true
hide_hypervisor = true

[compositor]
keyboard_remap = "swap-cmd-ctrl"
clipboard_sync = true

[[shared_folders]]
tag = "projects"
host_path = 'D:\projects'
guest_mount = "/Volumes/Host/Projects"
read_only = false

[interop]
enabled = true
share_desktop_with = { ChatGPT = "Skydive", Codex = "Skydive" }

[automount]
enabled = true

[input]
natural_scrolling = false

[guest]
sync_time_zone = true
```

## Environment variables

| Variable | Effect |
|---|---|
| `WSM_RUNTIME_DIR` | Look for firmware in `$WSM_RUNTIME_DIR/firmware` first. |
| `WSM_NO_UPDATE_CHECK` | Set to any value, such as `1`, to stop `wsm status` looking for newer Orchard releases. See [`[updates]`](#updates). |
| `WSM_APPLE_SMC_KEY` | The Apple SMC key, instead of `apple-smc-key.txt`. See [Apple SMC key](apple-smc-key.md). |
| `WSM_APPLE_ID` | The Apple Account for `wsm apple-id sign-in`. |
| `WSM_APPLE_ID_PASSWORD` | The Apple Account password for `wsm apple-id sign-in` to type. Read from the environment only, never stored. |
| `WSM_WSL_DISTRO` | Windows: the WSL distribution QEMU runs in. Empty means the default distribution; unset means Orchard's own distribution when it is installed. |
| `WSM_AGENT_BINARY` | Path of an x86_64 `orchard-agent` binary for `wsm install-os` and `wsm repair` to put on macOS, instead of the release asset (for development builds). |

## Files `wsm install-os` keeps

All in the instance's data folder (the shared data folder for the built-in `macOS` instance, `data_dir` for an imported one):

| File | Contents |
|---|---|
| `runtime/setup-state.json` | The unattended install's stage, percent, retry counters and last error. `wsm install-os` continues from it; `wsm status` shows it. |
| `runtime/license-acceptance.json` | When and how you accepted Apple's macOS licence (prompt or `--accept-macos-license`), for which release and `wsm` version. |
| `runtime/macos-account.json` | The `orchard` account's user name and random password, readable only by you. |
| `runtime/setup/orchard-setup.img` | The read-only USB stick with the setup scripts; it exists only while the install runs and is deleted after the first-boot setup. |
| `logs/provision.log` | Every stage, typed command and result. `logs/failure-screen.png` is the screen when a stage failed. |
| `runtime/setup/installer.json` | Which cached full installer the install attaches to the VM (see [The full installer cache](install/install.md#the-full-installer-cache)). |
| `cache/macos-installers/` | Apple's full installers, in the default instance's data folder, shared by every instance. |
| `cache/orchard-agent/<version>/` | The prebuilt orchard-agent downloaded from the release, after its SHA-256 matched `SHA256SUMS.txt`. |

## Related pages

- [Manage disk space](disk-space.md)
- [Import, export and manage instances](instances.md)
- [Networking](networking.md)
- [Troubleshooting](troubleshooting.md)
