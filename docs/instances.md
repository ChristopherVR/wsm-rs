---
title: Import, export and manage instances
nav_order: 17
---

# Import, export and manage instances

An Orchard *instance* is one macOS virtual machine: its own disk image, its own `wsm.toml`, and its own block of loopback ports. Instances are Orchard's version of WSL distributions. You can keep several (for example one per macOS version, or a clean one for testing), back them up, clone them, and run them side by side.

## The default instance and where instances live

| Instance | Settings | Disk |
|---|---|---|
| `macOS` (built in) | The default `wsm.toml` (`%APPDATA%\wsm-rs\wsm\config\wsm.toml` on Windows, `~/.config/wsm/wsm.toml` on Linux) | `disk_image` in that file, by default under the data folder |
| Each imported instance `<name>` | `<config folder>/instances/<name>/wsm.toml`, plus private firmware copies in the same folder | The folder you gave `wsm --import`, or the original file with `--in-place` |

The `macOS` instance is listed once its `wsm.toml` or disk exists. See [Advanced settings configuration](config.md#where-wsmtoml-lives) for the folders.

## List instances

![wsm -l -v, wsm --list --online and wsm --status](media/basic-commands.png)

```bash
wsm -l              # same as: wsm list / wsm --list
wsm -l -v           # name, state, vCPUs, RAM and disk path; * marks the default
wsm -l --running    # only running or paused instances
wsm -l -q           # names only
wsm -l -o           # macOS releases that can be downloaded and installed
```

States are `Running`, `Paused`, `Starting`, `Stopping`, `Stopped` and `Error`. An instance whose daemon is not running is shown as `Stopped`.

## Choose an instance

Every command works on the default instance unless you name another:

```bash
wsm -d dev                  # macOS shell in "dev"
wsm -d dev start
wsm -d dev sw_vers
wsm --instance dev status   # --instance works with any subcommand
```

`-d <name>` (also `--distribution <name>`) is the WSL form and goes before the command. `--instance <name>` is a global option accepted anywhere on the command line.

### Set the default

```bash
wsm -s dev            # same as: wsm set-default dev / wsm --set-default dev
wsm -s macOS          # back to the built-in instance
```

The choice is stored in a `default-instance` file in the config folder.

## Start and stop

| Command | Effect |
|---|---|
| `wsm start` / `wsm -d <name> start` | Boot the instance (or resume it if paused) |
| `wsm stop` / `wsm -d <name> stop` | Ask macOS to shut down, wait for it, and stop QEMU. Exit code 3 means that macOS did not shut down in time and its power was cut. |
| `wsm --shutdown` | Gracefully stop every running or paused instance |
| `wsm -t <name>` (`--terminate`) | Stop that instance immediately (`stop --force`), without letting macOS shut down. Use it only when macOS does not respond. |

Most commands that need macOS (`wsm run`, `wsm exec`, `wsm shell`, ...) start or resume the instance automatically.

## Export an instance

```bash
wsm stop
wsm --export macOS D:\backup\macos-15.tar     # disk and settings
wsm --export macOS D:\backup\macos-15.qcow2   # disk only
```

- The instance must be stopped (`Stopped` or `Error`). Export refuses to copy a running or paused disk.
- A file name ending in `.qcow2` (any case) gets a plain copy of the disk image.
- Any other name gets a `tar` archive holding the instance's `wsm.toml` and its disk image. It is not compressed. Orchard uses the system `tar`, which ships with Windows 10 and later and with every Linux distribution.
- The export is as large as the disk image file. Run `wsm compact` first to make it smaller (see [Manage disk space](disk-space.md)).

## Import an instance

```bash
wsm --import <name> <install folder> <file> [--in-place]
```

```bash
# Restore or clone from an export
wsm --import dev D:\vms\dev D:\backup\macos-15.tar

# Register a copy of a bare disk image
wsm --import sonoma D:\vms\sonoma D:\images\sonoma.qcow2

# Use a disk image where it is, without copying it
wsm --import big E:\unused E:\vms\big.qcow2 --in-place
```

What import does:

| File | Result |
|---|---|
| `.tar` from `wsm --export` | Unpacked into the install folder. The disk is the `.qcow2` file found there. From the exported `wsm.toml` it keeps `vcpus`, `memory_mb`, `display_resolution`, `network_mode` and the whole `[compositor]` section. |
| `.qcow2` | Copied to `<install folder>/macos.qcow2`. All settings start from the defaults. |
| `.qcow2` with `--in-place` | Registered at its current path; nothing is copied. The install folder still becomes the instance's data folder (see below). |

The install folder is also the instance's data folder (`data_dir` in its `wsm.toml`): `wsm -d <name> install-os` keeps that instance's recovery image, setup progress, `orchard` account file and `logs/provision.log` there, so installing a second instance never touches the first one's files.

Every other setting of the new instance starts from the defaults, including `[[shared_folders]]`, `[devices]`, `[interop]`, `[automount]` and the idle times. Set them again in the new instance's `wsm.toml` if you had changed them.

Rules and limits:

- **Names** use letters, digits, `-`, `_` and `.`, up to 64 characters, and cannot start with `.`. `macOS` and names already in use are refused.
- **Ports.** Each imported instance gets the next free block, index 1 to 99: control port `47900 + 10 x N` and the following ports, VNC `5900 + N`, WebDriver `44440 + N`. The import prints the control and VNC addresses. At most 99 imported instances. See [Networking](networking.md#reserved-ports).
- **Firmware isolation.** The UEFI variable store (`OVMF_VARS`) and the OpenCore boot disk are copied into the instance's folder, so two instances never write the same NVRAM or boot image. The read-only UEFI code (`OVMF_CODE`) stays shared. The copies come from the firmware the default instance is configured with. If the firmware did not exist yet at import time, the copies are made the first time the instance is used; if you later point an instance at a new OpenCore image (`wsm -d <name> setup --opencore <file>`), that file is copied in the same way.

Start the new instance with `wsm -d <name>`.

### Clone an instance

Export and import under a new name:

```bash
wsm stop
wsm --export macOS D:\backup\base.tar
wsm --import test D:\vms\test D:\backup\base.tar
wsm -d test
```

The clone is a full copy of the disk, including the macOS user account, installed apps and `orchard-agent`.

### Bring your own disk

A `qcow2` disk with macOS installed (for example one you prepared with another QEMU setup) can be imported like an export, with or without `--in-place`. To point the default instance at a different disk instead, use `wsm setup --disk-image <path>`. `orchard-agent` must be installed inside it before Orchard can launch apps or run commands (see [Install Orchard](install/install.md)).

## Unregister (delete) an instance

```bash
wsm --unregister dev          # asks you to type the name to confirm
wsm --unregister dev --yes    # no prompt (required when not run from a terminal)
```

- The instance must be stopped.
- The disk image file is deleted, then the instance's folder under `instances/` (its `wsm.toml` and firmware copies).
- **With `--in-place` imports, the original `.qcow2` you registered is deleted**, because that file is the instance's disk. Export it first if you want to keep it.
- Other files in the install folder you gave `wsm --import` are not removed.
- If the instance was the default, the default goes back to `macOS`.
- Unregistering `macOS` deletes only its disk and keeps its `wsm.toml`. Reinstall with `wsm --install`.

## Running instances side by side

Instances have separate disks, settings, firmware copies and port blocks, so several can run at once, each with its own `wsmd`. Memory adds up: each running instance holds its full `memory_mb` (see [Manage disk space](disk-space.md#memory)).

Shared between all instances:

- the data folder: the agent token, drag and drop staging (`drops/`), the downloaded recovery image, shader and icon caches, and logs;
- the host drives served to each instance (each has its own WebDAV and drops ports).

One known limit: with the `reims-vgpu` device, the current code always puts QEMU's VNC display on port `5900`, whatever `vnc_addr` says. Two instances that both use `reims-vgpu` therefore cannot run at the same time.

## Related pages

- [Basic commands](basic-commands.md)
- [Manage disk space](disk-space.md)
- [Advanced settings configuration](config.md)
- [Orchard and WSL compared](compare.md)
