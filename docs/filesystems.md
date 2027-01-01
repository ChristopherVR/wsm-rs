---
title: Working across file systems
nav_order: 7
---

# Working across file systems

macOS runs in its own virtual disk, but your Windows or Linux files are never far away. This page covers how host files appear inside macOS, how to translate paths between the two sides, and how files move with `wsm install`, drag and drop, and the clipboard.

## Where things live

| Files | Where they are stored | How to reach them from the other side |
|---|---|---|
| Your Windows or Linux files | The host disk | Inside macOS at `/Volumes/Host/...` |
| macOS system, apps and home folder | The instance's virtual disk (`macos.qcow2`) | No host mount; copy files out with drag and drop or the clipboard |

Unlike WSL, the guest disk is not exposed to the host as a network share. Files you create in the macOS home folder stay inside the virtual disk; to work on a project from both sides, keep it on the host and open it in macOS through `/Volumes/Host`.

## Host drives in macOS

[![Host files in macOS and back, with wsm path](media/host-files.gif)](media/host-files.mp4)

`wsmd` (the host daemon) serves your host drives over a small WebDAV server, and `orchard-agent` inside macOS mounts that share at `/Volumes/Host`. It is the equivalent of WSL's `/mnt/c`.

| Host | Appears in macOS as |
|---|---|
| Windows drive `C:\` | `/Volumes/Host/C` |
| Windows drive `D:\` (and every other drive letter) | `/Volumes/Host/D`, ... |
| Linux root `/` | `/Volumes/Host/root` |
| Each `[[shared_folders]]` entry (see below) | `/Volumes/Host/<name>` |

By default there is one shared folder: your host home folder (`%USERPROFILE%` on Windows, `~` on Linux) at `/Volumes/Host/Home`. So on Windows the same file is reachable as both `/Volumes/Host/C/Users/<you>/notes.txt` and `/Volumes/Host/Home/notes.txt`.

On Windows, drive letters are re-read while `wsmd` runs: a USB stick plugged in or a network drive mapped after startup shows up under `/Volumes/Host` within a couple of seconds.

### Automatic mounting

The share is mounted automatically whenever macOS starts, like WSL's automount. `wsmd` checks every 10 seconds while the VM is running and mounts it again after macOS restarts or the agent is updated. It is controlled by `wsm.toml`:

```toml
[automount]
enabled = true   # default
```

To mount the share right away, or to see why it failed, run:

```bash
wsm mount-host     # same as: wsm --mount
```

It prints the result as JSON, including an error message if the bridge was not reachable. Mounting needs `wsmd` running and `orchard-agent` installed (see [Install Orchard](install/install.md)). The first time, macOS asks whether the agent may access network volumes: click **Allow**.

### Desktop, Documents and Downloads

After mounting the share, `wsmd` puts links to your host folders in the macOS home folder: **Windows Desktop**, **Windows Documents** and **Windows Downloads** (**Linux Desktop** and so on on a Linux host). Open them in Finder's home folder, or in an Open or Save dialog.

- The folders are the ones your host reports (Windows Known Folders, XDG user directories), so a folder redirected to OneDrive or another drive is followed.
- A folder macOS cannot see gets no link: for example one on a network path without a drive letter, or, with `drives = false`, one outside your shared folders.
- Each link is made once. A link you delete stays deleted, and anything already in your macOS home folder under that name is left alone. A link is not updated if you later move the host folder. To have Orchard make a link again, delete it and the file of the same name in `~/Library/Application Support/Orchard/host-folder-links` in macOS, then restart macOS.
- No links are made with `[automount] enabled = false`.
- Orchard does not add them to Finder's sidebar, because macOS has no built-in command for that. To add one, drag it to **Favorites** in the sidebar.
- macOS's own Desktop, Documents and Downloads, and where apps save by default, are unchanged.

### Shared folders and read-only shares

Add `[[shared_folders]]` entries to `wsm.toml` to expose extra host folders under their own names. A file written by `wsm init` already contains the `host-home` entry; add yours after it:

```toml
[[shared_folders]]
tag = "datasets"
host_path = 'D:\datasets'
guest_mount = "/Volumes/Host/Datasets"
read_only = true
```

| Key | Meaning |
|---|---|
| `tag` | A label for the entry. Required, but not used for naming. |
| `host_path` | The host folder to share. |
| `guest_mount` | Only its last component matters: the share appears at `/Volumes/Host/<last component>`. Use a path under `/Volumes/Host`. |
| `read_only` | When `true`, every write through the share is refused. |

Rules the bridge applies:

- A share whose name is a single letter (Windows) or `root` (Linux) is skipped, because those names belong to the drives. A second share with the same name (compared case-insensitively) is skipped too.
- A read-only share stays read-only even through the drive it lives on: with the example above, writing to `/Volumes/Host/D/datasets/...` is refused as well.
- The top level of `/Volumes/Host` and the share roots themselves cannot be deleted, moved or replaced.
- Symbolic links and junctions that point outside a share are not followed, listed or served.

### Share only some folders

By default macOS can read and write every drive of your PC, as WSL can. To keep a slip in a Mac app away from the rest of your files, turn the drives off and share only what you need:

```toml
[automount]
drives = false
```

`/Volumes/Host` then holds only the `[[shared_folders]]`. Remove the `host-home` entry too if macOS should not see your home folder.

- Opening or dropping a file, `wsm install <file>` and `--cd` work only for files inside a shared folder.
- This guards against mistakes, not against hostile software: while [interop](interop.md) is on, a program in macOS can run programs on your PC, which reach every file. Set `[interop] enabled = false` as well for that.

### Read-only drives

To let Mac apps open the files on your drives but not change or delete them, make all drives read-only:

```toml
[automount]
read_only = true   # default: false
```

`wsmd` then refuses every write to `/Volumes/Host/C`, `/Volumes/Host/D` and so on (`/Volumes/Host/root` on Linux), also on a drive you plug in later. Finder may not show that a drive is read-only: saving or copying to it then fails with an error.

**A `[[shared_folders]]` entry keeps its own `read_only`**, so you can leave single folders writable:

- `wsm init` writes a `host-home` entry with `read_only = false`. Your home folder, with your Desktop and Documents, stays writable at `/Volumes/Host/Home` until you set that to `true` or remove the entry. In a `wsm.toml` without any `[[shared_folders]]`, the home folder is shared too, and follows `[automount] read_only`.
- A writable folder is writable by its own name only: with `D:\projects` shared as `Projects`, macOS can write to `/Volumes/Host/Projects` but not to `/Volumes/Host/D/projects`. `wsm path`, `--cd` and files you open from the host use the name of the shared folder.
- The links to your [Desktop, Documents and Downloads](#desktop-documents-and-downloads) go through a shared folder where one contains them, and through the drive otherwise. So they are writable or not like that folder.

What does not go through `/Volumes/Host` works as before, also with read-only drives: dragging files out of macOS and copying them in Finder (both arrive in `drops/from-macos` in the host data folder), `wsm install`, and screenshots that `wsm` saves on the host. A Mac app that saves its own screenshots or files to a host drive needs a writable shared folder.

As with `drives = false`, this guards against mistakes, not against hostile software: while [interop](interop.md) is on, a program in macOS can run programs on your PC, which can write anywhere you can.

Shared folders are read when `wsmd` starts. See [Applying changes](config.md#applying-changes) for how to restart it.

## Performance and freshness

- **Host edits show up right away.** macOS's WebDAV client normally caches file attributes and contents for about a minute. `wsmd` watches the host folders macOS has recently read and tells the agent to drop those caches about 150 ms after a change, so a file saved in a Windows or Linux editor is current in macOS almost immediately.
- **Network drives are the exception.** Mapped network drives and UNC paths are not watched (a recursive watch over SMB is expensive and unreliable), so edits there can take up to about a minute to appear in macOS.
- **Every file operation crosses the VM boundary.** The share is HTTP over QEMU's user-mode network, so it is slower than the macOS disk. Work that touches many small files (large `git` repositories, package installs, build output) runs faster on the macOS disk. A small SwiftUI app builds from a host folder in about 3 seconds ([example](tutorials/xcode-and-swift.md)).
- **Saving many small files is the slowest part.** macOS sends about 11 requests for each new file. On one Windows PC, saving 250 small files took 7 seconds, reading them 1.4 seconds, and listing them 0.3 seconds. New files up to 4 MiB are written straight to their place. Larger files, and files that replace existing content, are written next to it first, so a broken connection never leaves half a file.
- **On Windows, folder watches never lock your folders.** `wsmd` watches the volume root rather than the folders themselves, so Explorer and `git` can still rename and move folders macOS is using. The only side effect: a USB drive macOS recently read cannot be ejected until about 5 minutes after macOS stops using it.

## File names, case and metadata

Files on the share live on the host file system, so the host's rules apply:

- **Case sensitivity** follows the host: case-insensitive on NTFS (Windows), case-sensitive on typical Linux file systems. The names under `/Volumes/Host` itself (`C`, `Home`, ...) match in any case.
- **Windows naming rules.** On a Windows host the bridge refuses names that Windows cannot store: names containing `: < > " | ? *` or control characters, names ending in a dot or space, and reserved device names such as `CON`, `PRN`, `AUX`, `NUL`, `COM1` and `LPT1`.
- **Finder metadata never reaches the host.** `.DS_Store`, AppleDouble `._*` files, `.Spotlight-V100`, `.Trashes`, `.fseventsd` and similar files are kept in `wsmd`'s memory instead of being written to your drives. A consequence: extended attributes, Finder tags and resource forks set on host files are not stored on the host, and are lost when `wsmd` restarts.
- **Properties are not persisted.** File properties macOS tries to set through WebDAV are accepted and ignored. Ownership and Unix permissions are not carried over the share.

## Translate paths with `wsm path`

`wsm path` is Orchard's `wslpath`: it translates a host path to the macOS path the bridge serves, or back with `--to-host`.

```powershell
PS> wsm path D:\src\app
/Volumes/Host/D/src/app

PS> wsm path C:\Users\me\Documents\report.txt
/Volumes/Host/Home/Documents/report.txt

PS> wsm path --to-host /Volumes/Host/D/src/app
D:\src\app

PS> wsm path --to-host /Volumes/Host/Home/Documents/report.txt
C:\Users\me\Documents\report.txt
```

On a Linux host:

```bash
$ wsm path /home/me/src/app
/Volumes/Host/Home/src/app

$ wsm path /etc/hosts
/Volumes/Host/root/etc/hosts

$ wsm path --to-host /Volumes/Host/root/var/log
/var/log
```

How the translation works:

- The most specific (longest) matching shared folder wins, which is why paths under your home folder translate to `/Volumes/Host/Home/...` rather than `/Volumes/Host/C/Users/...`.
- It is purely textual. It does not check that the file exists and does not resolve relative paths, so pass absolute paths.
- `--to-host` leaves paths outside `/Volumes/Host` (and outside any configured `guest_mount`) unchanged.
- There is no `wsm path` inside macOS. From a macOS shell, use the `/Volumes/Host/...` form directly.

`wsm --cd <dir>` and `wsm exec --cwd <dir>` use the same translation, and they do resolve relative host paths against your current folder. See [Interoperability](interop.md).

## Copy installers into macOS with `wsm install`

[![Install a dmg from the host](media/install-dmg.gif)](media/install-dmg.mp4)

`wsm install <file>` transfers a package from the host and installs it inside macOS in one step:

```bash
wsm install ./Rectangle.dmg
wsm install D:\Downloads\Xcode_16.xip
wsm install ./build/MyApp.app
wsm install ./tool.pkg --inspect-only   # check the file on the host, do not install
```

Supported formats: `.dmg`, `.pkg`, `.mpkg`, `.zip`, `.xip`, `.tar` (also `.tar.gz`, `.tgz`, `.tar.xz`, `.tar.bz2`) and `.app` bundles. The file is staged in the host data folder under `drops/to-macos`, downloaded by macOS from `wsmd`'s drops server, and the staged copy is deleted afterwards. A host-side `.app` folder is packed with `tar` for the trip. Apps are copied to `/Applications` with the quarantine attribute removed. Installing `.pkg` files runs `sudo -n installer`, so it needs passwordless `sudo` for your macOS user. See [Run macOS GUI apps](gui-apps.md) for more.

## Drag and drop

[![Drag and drop between the host and macOS](media/drag-and-drop.gif)](media/drag-and-drop.mp4)

Drag and drop works in both directions between host windows and macOS app windows, on Windows and on Linux (Wayland and X11).

**Host to macOS.** Drop files from Explorer or your Linux file manager onto a macOS window:

| Where you drop | Where the file lands in macOS | What happens |
|---|---|---|
| A seamless app window (`wsm run`, Start Menu shortcut) | `~/Orchard/Drops` | The file opens in that app. Safari opens it in a new tab of its front window. |
| The full desktop viewer (`wsm view`) | The folder of the front Finder window, or `~/Orchard/Drops` if no Finder window is open | Saved only |

Dropped files are copies: editing them in macOS does not change the host original. Only files can be dropped into macOS; dropping a folder does not transfer it. To work on host files in place, open them from `/Volumes/Host` instead.

**macOS to host.** Drag files out of Finder (or another macOS app) onto Explorer or your Linux file manager. The agent uploads each file to the host data folder under `drops/from-macos`, then the host completes the drag from there. Folders are zipped first and arrive as `<name>.zip`. On Linux, drag-out works on Wayland and X11 (X11 offers `text/uri-list` over XDND); there is no drag preview image on either.

The staging folders are not cleaned up automatically. See [Manage disk space](disk-space.md#other-files-orchard-keeps).

## Clipboard

While a macOS window (a seamless app or `wsm view`) is open, Orchard syncs the clipboard in both directions:

- **Text** is synced both ways, checked about three times a second. On Windows, text you copy goes to macOS once the clipboard has been left alone for a second, or as soon as a macOS window is in front, so that Orchard does not get in the way of a paste between Windows apps.
- **Files from macOS to the host**: files you copy in Finder, and files you place in `~/Orchard/Export`, are uploaded to the host (every 3 seconds) and put on the host clipboard as files, ready to paste into Explorer or a Linux file manager.
- **Files from the host to macOS** are not synced through the clipboard. Use drag and drop or `/Volumes/Host`.

On Windows, text that a password manager marks as private is not synced by itself. Ctrl+V in a macOS window still pastes it.

`[compositor] clipboard_sync = false` in `wsm.toml` turns clipboard sync off.

## Related pages

- [Interoperability](interop.md): run macOS commands from the host and host programs from macOS
- [Advanced settings configuration](config.md): every `wsm.toml` key
- [Troubleshooting](troubleshooting.md)
