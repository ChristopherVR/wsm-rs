---
title: Manage disk space
nav_order: 16
---

# Manage disk space

Each macOS instance lives in a single `qcow2` virtual disk file on the host. This page shows where that file is, how big it gets, how to shrink it with `wsm compact`, what `wsm trim` does (and does not do), how memory is handled, and how to back an instance up.

## Where the disk image is

The path is the `disk_image` key under `[vm]` in the instance's `wsm.toml` (see [Advanced settings configuration](config.md)). For the default instance it is:

| Host | Default disk image |
|---|---|
| Windows | `%LOCALAPPDATA%\wsm-rs\wsm\data\images\macos.qcow2` |
| Linux | `~/.local/share/wsm/images/macos.qcow2` |

Imported instances keep their disk in the folder you gave `wsm --import` (or where it already was, with `--in-place`). `wsm -l -v` lists every instance with its disk path:

```bash
wsm -l -v
```

## How big the disk is

![Space inside macOS and the size of the disk image on the host](media/disk-space.png)

`wsm --install` (`wsm install-os`) creates the disk as a sparse `qcow2` file:

```bash
wsm --install --disk-gb 120
```

| Setting | Value |
|---|---|
| Default size | 80 GiB (`--disk-gb`), enough for macOS plus Xcode |
| Minimum | 64 GiB; smaller values are raised to 64 |

The size is the most the disk can hold, not what it uses on the host. The file starts small and grows as macOS writes data. Full Xcode alone needs tens of GiB, and `wsm upgrade-macos` copies a full macOS installer of about 17.5 GB into macOS (and keeps a copy in Orchard's installer cache on the host), so plan for growth.

### Make the disk larger

Shut macOS down and name the new size:

```bash
wsm --shutdown
wsm resources --disk-gb 160
```

This changes only the size of the disk, not what the image takes on the host. macOS uses the new space after you run these commands in one Terminal window in macOS, one at a time (Orchard prints them too):

```bash
D=$(diskutil info / | awk '/Physical Store/ {print $NF}'); echo $D
diskutil repairDisk ${D%s*}
diskutil apfs resizeContainer $D 0
```

1. Finds the partition that macOS is on, such as `disk1s2`. The number can change between starts.
2. Fits the partition map to the new size of the disk. It warns that it may erase a small partition: answer `y`.
3. Gives macOS the space. Without step 2, it changes nothing, although it says that it finished.

A disk can only grow. Make a backup first if macOS holds anything you cannot replace (`wsm --export`): growing the image is tested. The commands in macOS come from reims-vgpu, whose developers ran such commands on macOS 26.7.2, and have not been tried in Orchard yet.

`wsm setup --disk-image <path>` points an instance at a different, existing disk instead.

To see how full the disk is from inside macOS:

```bash
wsm df -h /
```

## Space you free in macOS

When you delete files in macOS, macOS sends TRIM to the disk and Orchard releases the space inside the `qcow2` file. The image keeps the place reserved for later data at the same spot of the macOS disk, so a crash can never mix up old and new data. The host gets the space back:

- **On Linux**, right away.
- **On Windows**, when macOS stops (`wsm stop`, or a shutdown inside macOS). The image is then a sparse file: Explorer still shows the old length under **Size**, and what the file really takes under **Size on disk**. Images with internal snapshots or encryption are left alone.

This needs QEMU 8.1 or later: reims-vgpu's QEMU and the one in Orchard's own WSL distribution have it. With an older QEMU, or in another WSL distribution, use `wsm compact` instead.

macOS does not do this for files it deleted before the disk supported TRIM (Orchard 0.1.24 and older, or `disk_bus = "sata"`). To free that space once, run this while macOS runs:

```bash
wsm compact --free-space
wsm stop
```

It takes seconds and copies nothing: macOS reserves its free space, except for 4 GiB, and lets it go again. On a 90 GB test disk with 44 GiB free, this took 12 seconds and found 8 GiB in the image that macOS no longer used. It needs the default `disk_bus = "virtio"`.

## Shrink the image further with `wsm compact`

`wsm compact` rewrites the image and compresses the data:

```bash
wsm stop
wsm compact
```

What it does:

1. Refuses to run unless the VM is stopped (it checks both `wsmd` and the agent; a paused VM counts as running).
2. Converts the disk with `qemu-img convert` into a new file next to it (`macos.compact.qcow2`), skipping unallocated and all-zero blocks and compressing the data with zstd.
3. Verifies the new file with `qemu-img check` and waits until it is on the drive itself, so that a power cut cannot leave you without a whole disk.
4. Replaces the original and prints the size before and after. If the original changed or macOS started in the meantime, it stays.

While it runs, macOS cannot start from this disk, and the PC does not go to sleep by itself.

Things to know:

- **Free space.** The conversion writes a full copy before the original is removed, so the host drive needs room for the compacted image.
- **`qemu-img`.** It uses `qemu-img` next to the configured `qemu_binary`, then the one in the `reims-vgpu` runtime, then `qemu-img` on `PATH`.
- **What it can reclaim.** Blocks that are unallocated or contain only zeros, plus whatever compression saves. Run `wsm compact --free-space` first, or it keeps the data of files deleted before the disk supported TRIM.
- **Compression is not permanent.** Data macOS writes after compaction is stored uncompressed, so the file grows again with use.

## What `wsm trim` really does

Despite the name, `wsm trim` has nothing to do with SSD TRIM or disk space. It applies a guest performance profile inside macOS so the background VM uses less CPU and stays out of the way of seamless windows:

```bash
wsm trim
wsm trim --password '<macOS password>'   # also apply the system-level changes
```

It changes, for the signed-in macOS user:

- **Dock and windows**: hides the Dock, turns off window animations, desktop icons and widgets, Stage Manager, click-to-show-desktop and edge tiling, and stops apps from restoring windows at login.
- **Setup prompts**: suppresses the post-update Setup Assistant screens.
- **Background jobs**: disables and stops user agents for Siri, suggestions, Spotlight helpers, photo and media analysis, news, weather, Tips, Game Center, Home, notification center and crash reporting, while keeping App Store and Apple ID services enabled.

With `sudo` (`--password`, or passwordless `sudo` for your macOS user), it also:

- turns off display, system and disk sleep and Power Nap (`pmset`),
- mutes the startup chime,
- turns off Spotlight indexing on all volumes (`mdutil -a -i off`),
- turns off automatic macOS update checks and downloads, and Time Machine's offer to use new disks,
- disables system jobs for power and performance logging, analytics, spindump and Time Machine backups.

Without `sudo` access the system-level steps are skipped silently. The password is passed to macOS in the command environment, not written into the script. `--force` is accepted, but the current profile applies every rule on every run anyway.

Some of these changes reduce disk activity (no Spotlight index, no automatic update downloads), but `wsm trim` does not free disk space. To undo a change, reverse it inside macOS (for example `sudo mdutil -a -i on`).

## Memory

The VM's memory is set by `[vm] memory_mb` (default 8192 MiB; change it with `wsm resources --memory <MiB>`). How it behaves:

- **Idle auto-pause** stops the VM's vCPUs after `idle_pause_secs` (default 300) with nothing using macOS.
- **On Windows**, Orchard offers the memory macOS does not use to the host, when it is paused and also while it runs. Windows compresses it.
- **On Linux**, a running or paused VM keeps its RAM.
- **To release all of the RAM**, stop the VM: `wsm stop`, `wsm --shutdown`, or automatically with `idle_shutdown_secs` (shut down after the VM has been paused that long).
- With `reims-vgpu` on a Linux host, guest RAM is allocated up front when the VM starts.

See [Idle auto-pause and memory](config.md#idle-auto-pause-and-memory).

## Other files Orchard keeps

Besides the disk image, the data folder (`%LOCALAPPDATA%\wsm-rs\wsm\data` on Windows, `~/.local/share/wsm` on Linux) holds:

| Folder | Contents | Safe to delete? |
|---|---|---|
| `runtime/recovery` | The macOS recovery image (`BaseSystem.dmg`) and its bootable conversion (`BaseSystem.img`) | Used while a disk is still empty (under 2 GiB), and by the first-boot setup and `wsm repair` to start macOS Recovery. You can delete it after macOS is installed: `wsm repair` then uses the Recovery on the macOS disk, and `wsm install-os` (`wsm --install`) fetches the image again. |
| `drops/to-macos` | Copies of files you dropped onto macOS windows | Yes, while no drop is in progress. Not cleaned automatically. |
| `drops/from-macos` | Files dragged or copied out of macOS | Yes, once you have pasted or dropped them where you want them. Not cleaned automatically. |
| `cache/macos-installers` | Apple's full macOS installers (about 15 GB each), kept for later installs | Yes: `wsm compact --installers`. A later install downloads the one it needs again. |
| `cache/shaders`, `icons` | Shader cache and extracted app icons | Yes; they are rebuilt. |
| `logs` | `qemu.log` and other logs | Yes |
| `runtime/firmware`, `runtime/reims-vgpu` | Firmware and the optional `reims-vgpu` runtime | No |
| `agent-token` | Shared secret between the host and `orchard-agent` | No |

Inside macOS, dropped files collect in `~/Orchard/Drops`, and `~/Orchard/Export` holds files you placed there to copy to the host.

## Back up with export

Export the instance while it is stopped:

```bash
wsm stop                                  # shut it down gracefully
wsm --export macOS D:\backup\macos.tar    # disk + settings
wsm --export macOS D:\backup\macos.qcow2  # disk only
```

A `.tar` archive contains the disk and the instance's `wsm.toml`; a file name ending in `.qcow2` copies just the disk. Either way the export is a full copy of the image file, so compacting first makes it smaller. Restore with `wsm --import`. See [Import, export and manage instances](instances.md).

## Related pages

- [Advanced settings configuration](config.md)
- [Import, export and manage instances](instances.md)
- [Troubleshooting](troubleshooting.md)
