# Changelog

All notable changes to Orchard. The release workflow copies the section for each version
into its GitHub release notes.

## [Unreleased]

### Documentation
- Troubleshooting says how to see in `qemu.log` whether a slow disk makes Mac windows stand still. It needs reims-vgpu's nightly build of 2027-01-01 or later, and was not tried with a running macOS.

## [0.1.37] - 2027-01-01

None of these changes was tried with a running macOS. Each line says what was tested instead.

### Added
- Windows with more than one monitor: a Mac app opens on the monitor with the mouse pointer instead of always on the main one (after WSM 0.3.0). `[compositor] open_on` can also be `"main"` or `"last"`, the monitor the app's window was last on. Tested with a simulated macOS on a PC with two monitors, not with different scaling.
- Windows: `[compositor] keyboard_remap = "native"` now works there too, for Mac shortcuts and VoiceOver (after WSM 0.3.0): the Windows key is Command, Alt is Option and Ctrl stays Control. Orchard keeps Win and Alt+Tab from Windows while a Mac window is in front; tap the right Ctrl key to give them back. Which keys it takes is tested, not typing in a Mac app.
- `[automount] read_only = true` lets macOS read the host drives but not change them. Each shared folder keeps its own setting, and dragging files out of macOS still works. Tested with requests to the file server on Windows, not with Finder.

### Fixed
- On a macOS that is not in English, Orchard finds the windows of apps whose name macOS translates, such as Notes, by their files and bundle IDs (WSM pull request 366 has the same idea). Update the agent with `wsm agent install`. Compiled, not tested on such a macOS.
- `wsm login` saves a macOS password that you changed inside macOS (after WSM 0.3.0). Sign in once with `wsm login --password <new>`, and later sign-ins and the automatic login use it. If macOS refuses the saved password, the message says what to do. Tested with stand-ins for macOS's tools.
- Orchard puts back a part of the automatic login that macOS lost, once per macOS session and without a restart (after WSM 0.3.0). Automatic login that you turned off stays off, and nothing changes with FileVault on. Tested with stand-ins for macOS's tools, not against System Settings.
- If copying Apple's installer or installing from it fails, Orchard checks the package again against Apple's integrity data (after WSM 0.3.0). It deletes a damaged download and says so, and the next `wsm install-os` downloads a new one and starts over on an erased virtual disk. `wsm upgrade-macos` replaces a damaged download too. A package that you give with `--installer` is never deleted or changed. Tested with a simulated VM and Apple's real integrity data, not with a real installation.
- A read-only shared folder that is a whole drive could still be written through the drive's own path. Tested with requests to the file server on Windows.
- Unattended setup recognizes macOS's first screens on 21:9, 32:9 and very large monitors (after WSM 0.3.0). Tested with drawn screens from 1280x720 to 7680x4320, not on such a monitor.

### Documentation
- The README is a third of its size. What only it had is now in the docs: how Orchard works, benchmarks, audio in macOS and `wsm host-desktop`.

## [0.1.36] - 2026-12-31

### Changed
- New OpenCore boot images are built from OpenCorePkg 1.0.9 instead of 1.0.8. Existing images stay as they are; `wsm setup --rebuild-opencore` rebuilds one and keeps the Mac's identity. The image was built from the real release, but macOS was not started with it.

## [0.1.35] - 2026-12-31

Neither change was tried with a running macOS.

### Changed
- Windows: text that a password manager marks as private no longer goes to macOS by itself. Ctrl+V in a macOS window still pastes it (after WSM). Not tried with a password manager.

### Fixed
- Windows: Orchard could open the clipboard right after each copy, just when another Windows app needed it, so that Ctrl+V there did nothing. It now waits until the clipboard has been left alone for a second, or reads it as soon as a macOS window is in front (after WSM). The waiting rule is tested, not pasting between real apps.
- On a macOS that is not in English, Notification Center, the Dock and other parts of macOS could count as app windows, because Orchard knew them by their English names only (after WSM). Update the agent with `wsm agent install`. Not tested on such a macOS.

### Documentation
- `[compositor] clipboard_sync = false` also works on Windows. The docs still said it did not.

## [0.1.34] - 2026-12-31

None of these changes was tried with a running macOS yet. Each line says what was tested instead.

### Added
- Shutting down or restarting the PC, or signing out, first shuts macOS down (after WSM and reims-vgpu). Before, macOS lost its power. It gets about 30 seconds; Windows shows `Shutting macOS down safely` meanwhile, and `docker compose stop` now waits 60 seconds. When nothing can ask macOS, QEMU is closed. Tested with the messages Windows sends, a stand-in for QEMU on Linux, and a real QEMU that got Linux's signals; no PC was shut down.
- Linux desktops with systemd: macOS gets 50 seconds to shut down even where the distribution allows only 10 (CachyOS), after reims-vgpu. Tested with systemd and a stand-in for QEMU.
- A message on your desktop when macOS stands still because the drive is full or the hypervisor failed. Its windows only showed a frozen picture. When to show it is tested, not the message itself.
- `wsm` says when little memory is free as macOS starts, and counts up to 2.5 GB for its graphics on integrated GPUs (after reims-vgpu). The rule is tested, not on such a PC.
- `wsm status` says when a newer Orchard release is out and how to update. It asks GitHub at most once a day; turn it off with `[updates] check = false` or `WSM_NO_UPDATE_CHECK=1`. Tested without the network and with one real request.
- Your PC's Desktop, Documents and Downloads folders are linked into your macOS home folder, when macOS can see them (after WSM). There are no Finder sidebar entries. The guest script was run with zsh on Linux.
- When an app opens no window, Orchard says why: menu bar app, still loading, crashed, Apple silicon only, needs a newer macOS, or damaged (after WSM). Tested with stand-ins for macOS's tools.
- When macOS is at the login window, app launches say so and how to sign in (after WSM). Tested with a stand-in for the agent port, not with a real login window.
- Apps built only for Apple silicon are marked in `wsm apps` and get no launcher on Intel macOS (after WSM). The architecture check was not run.
- Linux with reims-vgpu: `wsm doctor`, `wsm gpu info` and `wsm gpu install` warn when `/dev/udmabuf` cannot be opened, and say how to fix it (after reims-vgpu). Not tried with a real device or in Docker.
- Installing macOS 13 or later on a CPU without AVX2 fails the preflight, and `wsm doctor` warns (after reims-vgpu). Not tried on such a CPU.
- Windows: `wsm diagnostics` lists the GPU hangs Windows recorded (after reims-vgpu). The list is tested, not a whole diagnostics run.

### Changed
- On macOS 26 and earlier, Orchard once turns on **Install macOS updates**, to stop a repeating update screen (after WSM), and turns off automatic downloads, so that macOS does not update and restart by itself. Only the script text is tested.
- Mac app windows no longer need `wsm trim` to behave: Orchard hides the Dock and desktop icons by itself, and once turns off widgets, click-to-reveal-desktop, Stage Manager, edge tiling, hot corners and window animations (after WSM). The script was run with stand-ins for macOS's commands.
- Orchard turns off automatic App Store app updates once, and reduces transparency. Security data updates are left as they are. Only the script text is tested.
- macOS 26 windows and menus get rounded corners shaped like macOS's own, on Windows and Linux (after WSM). Pixel tests only.
- `wsm self uninstall` also removes Orchard's shortcuts and file associations, and syncing launchers on Linux removes those an earlier sync of the same instance made for apps you deleted. Tested with temporary folders and registry keys, not a full uninstall.
- Newly set up Macs get their own network card address, matching their ROM, instead of the one every VM shared (after quickemu). Existing installs keep theirs. No new install was run.
- The virtual USB controller has 7 USB 2 and 7 USB 3 ports instead of 8 and 8, because macOS does not see a 16th (after reims-vgpu). The QEMU command is tested.

### Fixed
- Closing the terminal in which you ran `wsm`, or pressing Ctrl+C there later, no longer ends Orchard's daemon and macOS with it. Tested on Windows by closing a terminal: 0.1.31's daemon ended, this one stays.
- Wide Safari address bar suggestion lists stay in the Safari window (after WSM). Run `wsm agent bootstrap` so that tiling leaves them alone too. The viewer's rule is tested; the agent change was not compiled.
- Linux with reims-vgpu on a kernel older than 7.2: `[gpu] backend = "auto"` starts macOS with basic graphics and says why, as reims-vgpu's QEMU refuses such a kernel. `reims` still forces the GPU.
- Linux: launchers made for a named instance, or with `--config`, open that instance and carry its name. Before, they opened the default one, and two instances overwrote each other's. Sync once more with `wsm --instance <name> apps --sync-shortcuts`. The files are tested, not a click in a desktop.
- `Last exit` in `wsm status` no longer shows reims-vgpu's notes about the guest clock.
- An Owly that is too old for AirDrop is now reported as such. No released Owly works yet, and the docs say which source to build.

### Documentation
- Warnings about installing UsbDk (reports of Windows failing to boot), USB audio on Windows, two Liberator problems on macOS 27, shutting the PC down while macOS runs, changing the account's password inside macOS, and macOS updates possibly not being offered without reims-vgpu.

## [0.1.33] - 2026-12-30

Neither change was tried with a running macOS.

### Added
- Linux: when Linux ended QEMU because memory ran short, `Last exit` in `wsm status` and the error of the waiting command say so, and what to do. Before, they showed only `SIGKILL` or unrelated lines of QEMU's log (after reims-vgpu). Tested on Linux with a small program in place of QEMU that really ran out of its memory limit; A kill by systemd-oomd, and QEMU inside WSL on Windows, are not recognized.
- Linux: `wsm diagnostics` lists whether KVM may leave interrupts to the CPU (AMD's AVIC, Intel's IPI virtualization), as macOS can behave differently then (after reims-vgpu). Tested with made-up settings.

## [0.1.32] - 2026-12-29

None of these changes was tried with a running macOS. Each is covered by unit tests with made-up values.

### Added
- `wsm resources --memory` prints a note when macOS gets more than half of your PC's memory, or more than 16 GB, and less than 16 GB is left for everything else. A reims-vgpu user's PC with 32 GB swapped, and macOS stuttered, with 16 GB for macOS. Orchard's default of 8 GB never gets the note, and nothing is refused.

### Changed
- `wsm diagnostics` gives reims-vgpu's GPU check 90 seconds instead of 30, and names the tests that had no time left. A graphics driver that has not cached its shaders yet is slow, not broken (after reims-vgpu, whose releases after 2026-12-28 also go on longer).

### Fixed
- Linux: `wsm doctor` and `wsm gpu info` tell you to join the group of `/dev/dri/renderD*` only if it is `render`, `video` or `kvm`. In a container it could be another one, such as `kmem` or `disk`, which opens far more than the GPU (after reims-vgpu).

## [0.1.31] - 2026-12-28

### Fixed
- Linux on Wayland: a macOS window no longer freezes when the desktop keeps all the image buffers it was given, which left it deaf to clicks, keys and closing. It now draws the newest picture as soon as it gets a buffer back (reims-vgpu found the problem in its own app on KDE Plasma). Reproduced and tested with a simulated macOS on the Weston desktop, with the return of buffers held back on purpose; not tried on KDE Plasma or with a real macOS. With `WSM_VIEWER_SOFTBUFFER=1` the freeze is still possible.

## [0.1.30] - 2026-12-28

None of these changes was tried with a running macOS yet. Each line says what was tested instead.

### Added
- `wsm status` and `wsm gpu info` say when your PC's graphics driver was updated while macOS ran, so that heavy GPU work can fail until you restart macOS. It needs reims-vgpu's release of 2026-12-28 or later. Tested with a made-up log line.
- `wsm diagnostics` runs reims-vgpu's own GPU check (from its release of 2026-12-28) and puts the result in the report, so a GPU driver that computes or decodes wrongly shows up. It takes some seconds and is stopped after 30. Tested on a GeForce RTX 5080.
- Your PC does not go to sleep by itself while `wsm install-os`, `wsm repair`, `wsm compact`, `wsm wsl move-disk` or `wsm macos27 build` works (after reims-vgpu). Closing the lid and your own Sleep still work. Windows accepts the request in a test; the Linux tools were not tried on a real desktop.

### Changed
- `wsm stop` says when macOS did not shut down within 90 seconds and QEMU was closed, names what can hold a shutdown up, and exits with code 3. A failed stop now exits with 1 instead of 0 (after reims-vgpu). An older `wsm` with a newer `wsmd` shows the same text but exits with 0. Tested on Linux with a small program in place of QEMU.
- `wsm macos27 remove-26`, the end of a macOS 27 build and the docs say that apps, documents and settings from macOS 26 are not copied to macOS 27 and are deleted with macOS 26 (after WSM 0.2.9).
- The macOS 27 build and its docs warn to leave FileVault off in macOS 27, which may not start again with it on. This rests on reports to Liberator.
- With reims-vgpu, QEMU opens the sound devices in macOS's own format (48 kHz, 32-bit float) instead of converting to 44.1 kHz, 16-bit, which cut loud samples. QEMU accepts the options for Windows sound; PipeWire was not tried, and nobody listened to it yet.
- Linux with reims-vgpu: all CPUs of the PC prepare macOS's memory at a start, not only as many as macOS has. The time saved was not measured.

### Fixed
- **`wsm stop` no longer cuts macOS's power after about 20 seconds** when QEMU's control socket is busy or gone. It keeps trying for 45 seconds, waits if macOS was already asked to shut down, and otherwise leaves macOS running and says so (after reims-vgpu). If one instance cannot be stopped, `wsm --shutdown` goes on with the others and then reports the error. Tested on Linux with a small program in place of QEMU; the change to `--shutdown` has no test.
- Windows: time your PC sleeps during `wsm stop` no longer uses up the 90 seconds macOS has to shut down (after reims-vgpu). The wait is tested, not a real sleep.
- **Disk safety:** `wsm compact` and `wsm wsl move-disk --delete-original` wait until the new disk is on the drive before they delete the old one, so that a power cut right after does not leave you without a whole disk (after reims-vgpu). No power cut was tried.
- **Disk safety:** macOS can no longer start from its disk on Windows while `wsm compact` rewrites it or `wsm wsl move-disk` copies it, which lost what macOS wrote in that time. On Linux and for a disk in WSL, `wsm compact` keeps the original if macOS started or the disk changed meanwhile. A second `wsm compact` stops. Tested with QEMU's own disk tools; `move-disk` as a whole was not run.
- **Disk safety:** after an unattended install that failed, or was closed at least 15 minutes ago, macOS's disk flushes reach the drive again the next time macOS starts. Before, they were dropped until the setup was finished, and a power cut could destroy the disk (after reims-vgpu). The QEMU command is tested.
- A UEFI variable store left incomplete by a killed QEMU or a power cut is repaired before macOS starts. Before, it could keep the VM from ever starting again, or lose the startup disk and boot arguments. The old file is kept as `OVMF_VARS.fd.broken`, and the first line of `qemu.log` says what was done (reims-vgpu found the problem). Tested with files of a real OVMF that was killed at that moment, not with macOS.
- `wsm status` and commands that wait for macOS say when KVM or the Windows Hypervisor Platform could not go on with macOS. `wsm stop` then closes QEMU at once and exits with code 3 (after reims-vgpu). Tested with a small program in place of QEMU, not with a real hypervisor failure.
- When QEMU fails, `Last exit` in `wsm status` and the error of the waiting command show QEMU's own last lines instead of only its exit status (after reims-vgpu). Tested with made-up logs and a process that fails.
- Punctuation and digits typed with a non-US keyboard layout (such as / # @ = on a German keyboard) arrive as typed when macOS uses the U.S. input source, and so do + and * on the number pad on Windows (after WSM PR #277). Characters outside ASCII, such as umlauts, are still not typed. Tested against a simulated US layout.
- Sideways scrolling with a tilt wheel or touchpad reaches macOS, sent as Shift + wheel because QEMU's virtual mouse has no sideways wheel (after WSM 0.2.8). Very fast sideways flings lose some distance.
- Fast scrolling no longer loses most of its distance: wheel notches are sent to macOS one at a time, 4 ms apart, because macOS hardly scrolls when several arrive together (measured by WSM). The timing is tested, not the distance.
- Dragging a file out of a macOS window no longer risks macOS dropping it where the pointer left the window: held keys are released first, and the mouse button only 100 ms after Escape (after reims-vgpu). We have not seen the problem in Orchard.
- Windows: a file dragged out of a macOS window and released over that same window is no longer copied back into macOS (after reims-vgpu). Other Orchard windows still accept it.
- When Apple's server breaks off the macOS Recovery download, `wsm install-os` and `wsm setup --download` go on from the last checked part by themselves instead of stopping (after quickemu). Tested with a local server that breaks off.
- macOS 13 installed from Apple's full installer no longer gets system-protected `/Users`, `/Applications` and `/Volumes` folders, which kept the account from getting a working home folder. `wsm repair` mends an installed macOS 13 (after reims-vgpu). Tested with stand-ins for Apple's tools.
- The commands that `wsm resources --disk-gb` prints can be pasted into macOS's Terminal, and they find the macOS disk themselves instead of assuming `disk0` (after reims-vgpu). Tested with a stand-in for `diskutil`.
- Windows: `wsm gpu install` no longer leaves you without reims-vgpu's QEMU when a virus scanner still reads the new files. It waits up to 30 seconds, and otherwise puts the previous version back. `wsm compact` waits in the same way (after reims-vgpu).
- `wsm gpu info`, `wsm gpu encoder` and the docs no longer say that low-latency H.264 needs an NVIDIA GPU and macOS 26: reims-vgpu of 2026-12-28 can also offer it on AMD and Intel, depending on the GPU's driver, and to macOS 12 and later. We have not tested the encoder there.
- `wsm diagnostics` hides public IP addresses on lines that also mention a version, a driver or Vulkan, addresses with a port appended by tcpdump, and IPv4 addresses written inside IPv6 ones. Reports you shared earlier may contain them.
- Linux: `wsm doctor` and `wsm gpu info` name the group to join (usually `render`) when no GPU is found because your user may not open `/dev/dri/renderD*` (after reims-vgpu). Tested in a container with a stand-in.
- Newer iPhones and iPads (USB IDs up to `05ac:12bf`) are recognised and given to macOS automatically (after reims-vgpu). Not tested with such a device.
- A `wsm.toml` that is a symbolic link, for example into a dotfiles repository, stays one when a command changes a setting (after reims-vgpu).

## [0.1.29] - 2026-12-28

### Added
- With reims-vgpu's release of 2026-12-28 or later, macOS starts sooner when your PC has not read its disk lately, such as after the PC itself started. QEMU notes what macOS reads while it starts and reads that ahead of it the next time. reims-vgpu measured 1.5 to 2 seconds on Linux with a fast SSD. We checked the option with that QEMU, but not yet with macOS in Orchard. Run `wsm gpu install --download` to get that release: on Windows, it also shows the desktop 4 to 5 seconds sooner by reims-vgpu's own measurement, and it fixes a macOS panic during heavy writes on slow drives.
- `wsm resources --disk-gb <GiB>` makes the macOS disk larger, and prints the commands with which macOS then takes the space (after reims-vgpu's `resize`). Growing the image is tested; the commands in macOS are not yet.
- `[automount] drives = false` shares only your `[[shared_folders]]` with macOS instead of every drive (asked for in WSM #337).

### Fixed
- `wsm gpu info` and `wsm gpu encoder` recognise the low-latency video encoder in reims-vgpu's release of 2026-12-28. They called that release too old, although it has the encoder.
- `wsm macos27 build`, `wsm autologin` and `wsm install-os` keep macOS's login preferences readable for the login window. If only root could read them, macOS would stop at the login window at every start (WSM PR #344).

## [0.1.28] - 2026-12-27

### Fixed
- Linux, and QEMU in WSL 2: when the drive with the macOS disk image is full, QEMU stops macOS until there is space again. Orchard now says so in `wsm status` and in commands that wait for macOS, and lets macOS go on where it was within about a minute after you freed some space. Before, `wsm status` said `Running` while macOS stayed frozen, and `wsm resume` did nothing. Tested with a small test program on a full drive in a real QEMU, not with macOS.
- Linux: a sound server (PipeWire) that hangs no longer keeps macOS from starting, and a QEMU that hangs no longer keeps `wsm` commands waiting without end (after reims-vgpu's fix for sound servers).

## [0.1.27] - 2026-12-26

### Added
- `wsm diagnostics` includes the text of macOS's last kernel panic, read from the VM's firmware variables. It is there even when macOS panics while it starts or is being installed. Tested with a made-up panic in OVMF's own variable store, not with one of a real macOS.
- Linux: `wsm doctor` warns when Linux does not use the CPU's own clock, usually because it found it unreliable. macOS can then restart over and over (found by reims-vgpu). `wsm diagnostics` names the clock Linux uses.

## [0.1.26] - 2026-12-25

### Added
- `wsm resources --resolution native` gives macOS the size of your PC's main screen, read each time macOS starts (after WSM PR #330).
- `wsm gpu install --download --nightly` takes reims-vgpu's newest nightly build, for fixes that are not in a weekly release yet.
- Windows: app windows can be resized from the top edge and the top corners too (WSM PR #290).

### Changed
- `wsm macos27 build` uses Liberator beta 12 instead of beta 8. Beta 9 closed three ways for a program in your macOS 27 account to become root. A build that began with beta 8 finishes with beta 8. We compared the scripts of both versions but have not run a whole macOS 27 build with beta 12 yet.

### Fixed
- `wsm install-os` notices when the installation stops and macOS sits in Recovery, and starts it again, up to three installations in all. Before, it waited there for up to 4 hours (WSM PR #302).
- Windows: dragging a window's corner takes hold of it a little further inside, where the round corners of macOS 26 windows are (WSM PR #290).
- `wsm devices` says so when an iPhone or iPad is attached through QEMU for Windows, where Finder and Xcode may not see it. This is a known problem without a fix yet (WSM #326).
- **Disk safety:** if QEMU crashed or was killed just after macOS deleted files, a deleted file's old place on the disk could show another file's data, which can damage the macOS disk. This affected 0.1.25. We found it in a test of the image format and have no report of it happening. Orchard now keeps deleted space reserved in the disk image (`discard-no-unref`, as reims-vgpu does) and still gives it back to your drive. With a QEMU older than 8.1, or in a WSL distribution other than Orchard's own, macOS no longer frees space inside the image while it runs; `wsm compact` still shrinks it.
- Windows: macOS starts when your Windows user name has letters outside English, such as José or Юзер. QEMU could not open its control socket or its files in such a folder (found through WSM #304 and #312). `wsm setup`, `wsm install-os` and `wsm compact` work there too.
- Windows: Orchard notices when QEMU leaks memory that Windows has already paged out, and shuts macOS down properly before QEMU runs out of memory and aborts. After a lost GPU, such an abort damaged the macOS disk of a WSM user (WSM #225).
- `wsm gpu install` leaves out the drivers for reims-vgpu's new virtual Wi-Fi card, which Orchard's Mac does not have. reims-vgpu builds from 2026-12-23 on include them.
- `wsm diagnostics` also hides your Apple Account and network addresses (hardware, IPv4 and IPv6), and your home folder in every way it can be written. Before, `wsm.toml` could put your Apple Account email into a report meant for a public issue. Reports you shared earlier may contain it.
- Linux: `wsm gpu install` says why reims-vgpu's QEMU does not start, such as a missing library or a Linux that is too old, and what to do. Before, it said that the QEMU was not reims-vgpu's. Tested with the loader's messages, not on each distribution.
- A file with an impossible date no longer breaks the listing of its shared folder in macOS.

## [0.1.25] - 2026-12-22

### Added
- `wsm compact --free-space` frees the space of files you deleted in macOS before this version, in seconds and without copying the disk image.
- `wsm compact --installers` deletes Apple's macOS installers (about 15 GB each) that Orchard keeps for later installs. `wsm install-os` and `wsm compact` say how much they take.

### Changed
- Windows: macOS no longer holds its full memory from the moment it starts. Orchard offers the part macOS does not use to Windows, which compresses it: when macOS is paused, 3 minutes after it starts, and then at most every 30 minutes. With 8 GB, an idle macOS went from 9.0 GB to about 0.5 GB in Task Manager, and the PC gained about 5 GB (the compressed memory still takes some space). `[vm] release_memory = false` turns it off.
- The installed macOS disk is attached through VirtIO instead of an emulated SATA controller, also with `reims-vgpu`. On Windows, macOS starts a few seconds sooner, reads small pieces of data more than twice as fast, and reads whole apps about 15% faster. If your macOS does not start from it, set `[vm] disk_bus = "sata"`.
- Commands that start macOS notice sooner that it is ready. Before, a check sent too early could hold them up for another 5 seconds.
- Files you delete in macOS free their space inside the disk image, so new data reuses it. On Windows, the image also gives that space back to your drive when macOS stops: in a test, deleting 2 GB made it 2.1 GB smaller.
- Saving new small files from macOS to a shared host folder is about three times as fast (7 instead of 22 seconds for 250 files).
- Mac app windows show what you type a little sooner: about 85 instead of 120 ms from key press to picture in a test on a busy PC. Changes that an app makes by itself after a quiet time show within about 0.2 seconds, where it could take up to 3.
- `wsm stop` wakes a paused macOS and shuts it down properly. Before, it waited 90 seconds and then switched macOS off.
- `wsm compact` reports what the disk image really takes on your drive.
- `wsm install-os` copies the downloaded installer into macOS about 2.5 times as fast (20 instead of 49 seconds for 2 GB on a SATA SSD), and macOS no longer waits for every write to reach your drive while Apple's installer runs. If your PC loses power during that step, start the installation again.
- `wsm install-os` and `wsm repair` start macOS Recovery for the first-boot setup without holding Cmd+R, when the recovery image is still on your PC. Missed keys could end an installation at this step after an hour or more.
- macOS asks for your PC's open ports once and is told when they change, instead of asking every 1.5 seconds. Run `wsm agent install` to update to orchard-agent 2.2.3.

## [0.1.24] - 2026-12-22

### Added
- Windows: open ChatGPT and start Skydive, and Orchard shares your main display with it by itself. No `wsm host-desktop` is needed. Sharing ends when Skydive or ChatGPT closes, and a notification area icon shows while it is on. **Skydive then has the same control of Windows as you.** The apps and their helpers are a setting, `[interop.share_desktop_with]`, so any Mac app that operates the screen can be added. Leave the table empty to turn this off.
- Windows: the control bar of ChatGPT Skydive, or of another helper named in `share_desktop_with`, floats on your Windows desktop while it uses it. Click and drag it there.
- `wsm gpu install --download` sets up GPU acceleration without building reims-vgpu yourself. It downloads a ready-built release from GitHub, checks its SHA-256 and installs it. `--from` also accepts an unpacked release.
- On hosts with an NVIDIA GPU, macOS 26 can get the low-latency H.264 encoder that ChatGPT Skydive and video calls open, through reims-vgpu builds from 2026-12-17 on. `wsm gpu info` shows whether your setup has it, and `wsm gpu encoder` tests it in macOS and says what is missing. Skydive runs on macOS 26.7.5 with a GeForce RTX 5080. See [Low-latency video encoding](https://christophervr.github.io/wsm-rs/gpu/#low-latency-video-encoding).

### Changed
- Windows: Mac app windows follow the scale of the monitor they are on, so on a 4K display at 150% their text and controls have the size they have in Windows apps. Before, they were drawn at 100% and looked small. `wsm view` opens at the matching size too.
- Windows: a Mac app's window keeps its own last picture while your desktop is shared. It could show your Windows desktop instead when ChatGPT voice started Skydive.
- Windows, with `reims-vgpu`: when a monitor is scaled above 100%, macOS starts with a Retina (2x) display, so the enlarged windows have the detail to stay sharp. It is chosen each time macOS starts. `wsm resources --ui-scale 100` keeps the 1x display, `200` always uses 2x. A display size set to anything but 1920x1080 is left as it is.
- Windows: an app opened from its shortcut shows that macOS is starting, and says why if it could not open. It also waits for apps that need longer to open right after macOS starts, where it used to give up.
- Start Menu and desktop shortcuts for a named instance open that instance and carry its name. Before, they opened the default one.
- `wsm autologin` uses the account that `wsm install-os` saved, so it does not ask for the password.
- `wsm host-desktop` fills the hidden macOS screen with your desktop, so ChatGPT Skydive and other Mac apps can work on it without a Screen Sharing window or `wsm view` on your screen. Orchard's own windows are left out of the picture.
- Mac app windows stay open while `wsm host-desktop` shares your desktop. Before, Orchard took them as closed and quit the app, which also ended a ChatGPT Skydive session. Click an app's window to use it. Click any Windows window to go back to sharing your desktop.
- When a Mac app clicks a spot on your shared desktop that an Orchard window covers, that window moves behind the others first, so the click reaches the window the Mac app sees.
- Windows: closing a Mac app that has a second window open, such as Web Inspector, no longer waits up to several seconds for the display driver before the app quits.
- `wsm host-desktop` shares only the main display, so text stays readable for Mac apps on PCs with several displays. Use `--all-displays` for the previous behavior.
- With reims-vgpu, macOS maps GPU memory in larger pieces (`clump_size=16`), which reims-vgpu measured as about 40% fewer mappings. Run `wsm gpu install` again to add it to an existing Mac.
- New macOS 27 builds no longer wait 240 seconds for the graphics system at every boot, and boot without printing kernel messages (from WSM 0.2.9).
- `wsm resources --resolution` says when the current graphics cannot use the resolution.

### Fixed
- An app opened while macOS is off appears up to a minute sooner. macOS reopened the last session's apps at login and held Orchard's agent back until they had all answered, or for 60 seconds. Orchard now turns that off with macOS's `ApplePersistence` setting, from the second start on. Mac apps also stop reopening their previous windows; to get that back, run `wsm exec defaults write -g ApplePersistence -bool true`.
- ChatGPT Skydive no longer times out the first time you start it. Orchard hid it for about five seconds while it was starting, because it was putting your desktop on the hidden macOS screen.
- Sharing your desktop works when Skydive has a window of its own open, such as its welcome window.
- When another program uses Orchard's control port, or Windows has reserved it, `wsm` says so instead of reporting only a failed connection.
- `wsm view` opens while macOS is starting or waiting at its sign-in screen, instead of giving up after 3 minutes.
- Pasting a password with Ctrl+V into the macOS lock screen or an administrator prompt types it, because those prompts can ignore Cmd+V. This covers US keyboard characters, up to 128 of them.
- Stopping macOS 15 or later without a working orchard-agent now uses macOS's shutdown keys when it ignores the power button. If macOS still does not stop, QEMU closes its disk before it exits instead of being killed.
- After the host GPU is lost, Orchard asks a hung macOS to shut down again instead of giving up after one try, and closes QEMU after the third. macOS 27 is only asked.
- Typing works in macOS windows while a Windows input method such as Pinyin is active.
- `wsm macos27` no longer turns off the services behind iCloud and the App Store. Run `wsm trim` to turn them back on in an existing Mac.
- `wsm install` no longer opens the developer tools prompt when it checks an app, and accepts Apple silicon apps on macOS 27.
- Closing menus no longer leave a faded copy behind. Run `wsm agent install` to update to orchard-agent 2.2.2.
- On Linux without a running PipeWire server (SSH, containers), macOS starts without host audio instead of failing.
- `wsm install-os` no longer fails with "Macintosh HD is not mounted and writable" when a command typed into Recovery arrives garbled. Recovery checks each command before it runs, and Orchard types a garbled one again, slower.
- `wsm agent install` no longer leaves macOS without a running agent when a command is still running in macOS during the update.
- `wsm install-os` checks the Apple SMC key before it downloads macOS, instead of failing after the download.
- `wsm install-os` stops early when the disk would go on a FAT32 drive, which cannot hold it.
- The QEMU log of the previous run is kept as `qemu-previous.log` and included in diagnostics.
- When Windows blocks QEMU, the error names Smart App Control, Group Policy or antivirus as the cause.

### Documentation
- New guide: [ChatGPT Skydive on Windows](https://christophervr.github.io/wsm-rs/tutorials/chatgpt-skydive/), also for other Mac apps that operate the screen.

## [0.1.23] - 2026-12-17

### Changed
- `wsm host-desktop` no longer names ChatGPT Skydive as an app that can use host windows.

### Documentation
- ChatGPT Skydive does not work in Orchard, and the README no longer gives steps for it. Skydive needs a low-latency hardware H.264 encoder. macOS has one only on Apple silicon and for Intel graphics, so it refuses low-latency sessions on a Mac whose GPU is presented as AMD, as reims-vgpu presents it. [GPU acceleration](https://christophervr.github.io/wsm-rs/gpu/#low-latency-video-encoding) explains the cause and the routes that were ruled out.

## [0.1.22] - 2026-12-17

### Added
- `wsm gpu install` gives macOS a Metal GPU on any host graphics card with a Vulkan 1.3 driver (NVIDIA, AMD or Intel) through reims-vgpu, installed separately. It copies reims-vgpu's QEMU, its device ROM and its three macOS kexts into Orchard's data folder, checks each kext against its SHA-256, and rebuilds the OpenCore boot image with them while keeping the Mac's identity. The GPU also gives macOS a hardware H.264 and HEVC encoder and decoder on the host GPU, and live screen streams, which ChatGPT Skydive needs. `wsm gpu install --remove` undoes it. See [GPU acceleration](https://christophervr.github.io/wsm-rs/gpu/).

## [0.1.21] - 2026-12-17

### Added
- macOS now has a microphone and speakers. QEMU's sound cards have no macOS driver, so macOS used to show no audio devices at all and voice features such as ChatGPT Skydive reported that no voice was detected. `wsm agent install` (or `wsm update`) now installs Orchard Audio, a Core Audio plug-in that needs no kernel extension and leaves SIP unchanged. wsmd opens the host microphone only while a Mac app is recording, and plays Mac audio on the host's default speakers. The VM does not auto-pause while audio is in use. `[devices] audio_input` and `audio_output` control each direction.
- `wsm host-desktop` shows the Windows desktop in macOS Screen Sharing, so Mac apps that operate the screen, such as ChatGPT Skydive, can see and use host windows. It runs only on request, listens on loopback with a new random password each time, and is refused while interop is off. `wsm host-desktop --stop` ends it. Windows hosts only for now.
- The README explains how to prepare ChatGPT Skydive in Orchard. Skydive itself does not work yet: it needs a live screen stream and the hardware video encoder, which macOS offers only with a Metal GPU.

### Fixed
- Opening Digital Color Meter or Magnifier no longer signs you out of macOS. Without a GPU, their screen sampling crashes macOS's window server, and macOS reopened them at every sign-in. orchard-agent now quits them as soon as they start on a Mac without a GPU.
- `wsm` no longer crashes with "failed printing to stdout" when its output goes to a command that stops reading early, such as `wsm agent install | head`.
- Under WSL, macOS no longer fails to start when WSLg's PulseAudio is not up yet, for example right after WSL starts. QEMU's sound card now uses no host audio backend there: macOS has no driver for it, and Orchard Audio carries the sound.

## [0.1.20] - 2026-12-15

### Fixed
- On Windows, apps opened from shortcuts can now show sign-in browsers, Skydive and secondary app windows even after Orchard closes its launch console.

## [0.1.19] - 2026-12-15

### Added
- `wsm browser` shows the sign-in browser for this Mac. On Windows, choose `copy` for copied ChatGPT or Codex sign-in links, or `windows` for automatic handoff with macOS approval. The default is `macos`.

### Fixed
- Browsers, Skydive setup and System Settings opened from a Mac app can now appear in their own host windows. Orchard reuses the existing Mac window and checks which window is in front before sending a close click.
- `wsm agent install` can update a Mac without developer tools using the matching release binary. Orchard checks the download and the uploaded file before installing it.
- Windows viewers respect the clipboard sync setting for background updates and keyboard shortcuts.
- Localhost forwarding checks port availability without opening a temporary network listener.

## [0.1.18] - 2026-12-15

### Fixed
- `wsm login` detects a locked Mac even while orchard-agent is online. It resumes a paused instance, uses its saved password for the matching account and verifies the desktop unlocked.
- The Chocolatey package includes only the install and upgrade hooks. It verifies the Windows download against its release checksum.

## [0.1.17] - 2026-12-15

This download includes the changes listed under 0.1.15 and 0.1.16. The earlier tags did not publish release downloads.

### Changed
- Orchard reuses the first guest response for startup checks and resumes paused guests before probing them. Window launches skip a one-second wake command when the display is active. Run `wsm agent install` to update an existing guest to orchard-agent 2.1.4.
- Installation checks, Recovery progress, first sign-in, USB devices and GPU diagnostics now use your CLI language. Set `WSM_LANG` to choose from 12 languages.
- On Windows, unchanged menus and popups can reuse their last DirectComposition frame.

### Fixed
- `wsm help <command>` now opens local help. Use `wsm -- help` to pass the word to macOS. CLI errors also explain invalid numbers and suggest where to put misplaced options.
- `wsm --terminate` rejects missing or conflicting instance names. `wsm exec` forwards flags after the program name, including `--help` and `--timeout`, to that program.
- `wsm status` and `wsm macos27 status` skip the guest connection when macOS is paused.
- `wsm ios setup` reports failed checks and download errors. It only starts a download when Xcode returns a recognizable list with no usable iOS runtime. Unrecognized output leaves the installation unchanged.
- Detached app windows, including Web Inspector, keep the selected instance. With orchard-agent 2.1.4, Windows and Linux show the menu bar only for the active macOS app. X11 popups follow their parent when it moves.
- On Linux, the viewer and `wsm doctor` identify missing keyboard libraries before window creation. The container includes the X11 keyboard library.
- Release inventories include the unique serial number required for GitHub to sign them.

## [0.1.16] - 2026-12-14

### Added
- Command and option help, prompts, status messages and CLI errors are available in 12 languages. Set `WSM_LANG` to choose a language.
- `wsm macos27 startup` measures time to the first guest agent response. Use `--reopen-apps off` or `--reopen-apps on` to change whether macOS restores apps at sign-in.

### Changed
- Experimental macOS 27 setup sends its helper scripts in one guest request. New conversions disable automatic app restoration at sign-in if neither restore preference is set.
- On Windows, seamless macOS apps skip redraws for changes outside their window and copy fewer pixels for title bar hit testing. The guest agent serializes each window update once.

### Fixed
- `wsm status --json` returns a JSON status record even when the daemon is unavailable.

## [0.1.15] - 2026-12-14

### Added
- Setup stage names, recovery prompts and subsystem startup progress support 12 languages. Set `WSM_LANG` to override the host language.
- Release downloads include a CycloneDX inventory, build provenance and attestation bundles for offline verification.

### Fixed
- Cold starts of experimental macOS 27 now allow up to 35 minutes for sign-in. Orchard shows progress, reports stopped guests and avoids launching an app twice after a failed start. Setup records guest agent and session readiness.
- Windows popups follow the app's scaling and clipping. Background windows stop sending delayed focus requests after you switch to another app.
- Non-Latin launcher names retain their identities. Icon caching distinguishes guest endpoints, refreshes stale images and skips transparent placeholders.

### Changed
- Xcode now presents its license and component setup on first launch. To explicitly accept the license for an unattended installation, use `wsm install Xcode.xip --accept-xcode-license`.

## [0.1.14] - 2026-12-14

### Changed
- `wsm upgrade-macos` gets Apple's macOS 26 installer on the host, the way `wsm install-os` does (several connections, checked against Apple's integrity data, cached for later installs and instances), and plugs it into the running VM as a read-only USB disk instead of downloading about 17.5 GB through the VM's network. That network measured 7.7 MB/s (about 38 minutes for the installer); the host download ran at 52 MiB/s on a test PC. If the disk cannot be used, macOS downloads the installer as before.

## [0.1.13] - 2026-12-14

### Added
- `wsm install-os --installer <InstallAssistant.pkg>` uses a local package in place. Orchard checks its size and SHA-256 chunks against the requested release in Apple's online catalog. Keep the package available until setup finishes.
- `wsm macos27 boot-image recovery` and `wsm macos27 boot-image system` select the saved OpenCore image for the next start after `wsm --shutdown`. The experimental build can resume a stopped or paused runtime. Status reports the selected image, running macOS version and GPU losses.
- When QEMU's resident memory exceeds the guest allocation by at least 4 GiB or half that allocation, whichever is greater, and less than 2 GiB remains available for two consecutive checks, wsmd requests a graceful shutdown. On WSL2 it measures QEMU and available memory inside Linux.

### Fixed
- The installer now waits for a quiet disk from the last 100 MiB of growth during a black first boot. Installation could previously wait four hours even after all writes finished.
- Windows and Linux confirm that app windows are unobstructed before caching their pixels. Windows follows guest stacking changes within adjacent Orchard windows, fits zoomed apps to the current monitor's work area and respects swapped mouse buttons during drags.
- QEMU logs and graphics recovery state belong to each instance. GPU monitoring reads new log entries incrementally, including faults buried by later output. macOS 27 requires reims-vgpu, retries up to three device losses in 24 hours and requests shutdown on the next loss. Its boot images are protected from generic OpenCore rebuilds.
- macOS 27 build steps preserve background failures and correct work directory permissions on resume. The sign-in watchdog now understands zero-padded elapsed times.
- `wsm diagnostics` reads only the requested tail of each log, keeping memory use bounded for large files.

## [0.1.12] - 2026-12-14

### Fixed
- macOS could not start on the WSL2 backend with WSL kernel 6.18 (WSL 3.0.5): that kernel builds KVM as a module and loads neither `kvm_amd` nor `kvm_intel`, so `/dev/kvm` was missing although nested virtualization works. Orchard now loads the module before it checks for `/dev/kvm` and before it starts QEMU.
- `wsm upgrade-macos` failed at the download with "invalid timeout_secs": it asked orchard-agent for more than its 2-hour limit.

## [0.1.11] - 2026-12-14

### Fixed
- On Windows without reims-vgpu, wsmd chose Windows QEMU (WHPX) whenever a single `wsl -e test -e /dev/kvm` check failed (WSL starting or busy). That QEMU cannot boot macOS: the VM stayed on the Apple logo and orchard-agent never answered. The check is now tried three times, and a disk inside Orchard's WSL distribution is never started on WHPX; wsmd says what to do instead.
- The port check before a command moved this instance's agent, VNC and WebDriver ports (by 100) while its own VM held them, when macOS was still booting and no wsmd was watching it. Every later command then looked for orchard-agent on a port nothing listened on ("orchard-agent is not reachable at 127.0.0.1:48101"). Ports now stay put while the instance's QEMU answers on its control socket. If yours moved, set `guest_agent_addr`, `vnc_addr` and `webdriver_port` in wsm.toml back to the values in the running QEMU's command line, or run `wsm shutdown` and start again.
- `wsm upgrade-macos` now resumes a paused VM (or starts a stopped one) and waits for orchard-agent, like other macOS commands.

## [0.1.10] - 2026-12-14

**Upgrading:** a VM installed with an older release (for example `--macos sequoia`) moves to macOS 26 Tahoe with `wsm upgrade-macos`. Current App Store apps and Xcode 26 need macOS 26.

### Changed
- `wsm upgrade-macos` now upgrades macOS in place to the newest macOS 26 Tahoe Apple offers: it downloads the full installer inside macOS and starts it with the account password `wsm install-os` created (or passwordless `sudo`), after checking for 40 GB of free space and asking for Apple's licence (`--accept-macos-license` to skip the question). It does nothing on macOS 26. `--list` keeps the old listing, `--fetch` only downloads. It used to suggest a fixed version and a `sudo` password (`orchard`) that Orchard's accounts do not have.

### Fixed
- `wsm install-os` (macOS 26 Tahoe by default) could install another release: it reused a Recovery downloaded for an earlier install of another release, which installs its own release when Apple's full installer cannot be copied in. The cached Recovery now records its release and is downloaded again when it does not match. Caches from earlier versions are downloaded again once.
- `wsm install-os` resumed an unfinished install of another release and ignored `--macos`. It now starts over when the installer had not started yet, and otherwise stops and says how to finish or replace that install.

## [0.1.9] - 2026-12-14

**Upgrading:** to sign in to an Apple Account in an existing VM, shut macOS down and run `wsm setup --rebuild-opencore` once. The machine keeps its serial number, board serial, UUID and ROM.

### Fixed
- Signing in to an Apple Account (System Settings, Messages, FaceTime, the App Store, `wsm apple-id sign-in`) failed with "An unknown error occurred" before the password was checked: macOS 14 and later refuse to provision a machine that reports a hypervisor (`AKAnisetteError -8008` in the log). Orchard's OpenCore image now makes `kern.hv_vmm_present` read 0, and orchard-agent turns hibernation off, which that relies on. Turn it off with `[vm] hide_hypervisor = false` and `wsm setup --rebuild-opencore`.
- `wsm apple-id sign-in` typed the account into nothing on macOS 15: System Settings opens the sign-in pane without focusing the email field. It now clicks the field first.

## [0.1.8] - 2026-12-14

**Upgrading:** to use iMessage or FaceTime in an existing VM, shut macOS down and run `wsm setup --rebuild-opencore` once. The machine keeps its UUID and ROM and gets a real serial number and board serial.

### Added
- iMessage and FaceTime support: the OpenCore image now gives each VM an `iMac20,1` serial number and matching board serial (MLB) in Apple's format, generated like acidanthera's `macserial`, instead of OpenCore's placeholders, and marks the network card as built-in so `en0` is reported as built-in. New ROM values are valid unicast MAC addresses.
- AirDrop (experimental, off by default): with a Wi-Fi card that [Owly](https://github.com/t4t5/owly) supports on the host (a USB adapter inside WSL2 on Windows), iPhones, iPads and Macs can AirDrop files to macOS, which asks Accept or Decline and saves them to `~/Downloads`. macOS sends files with the Finder Quick Action **Send with AirDrop (via PC)** or `orchard-airdrop`; the host with `wsm airdrop send`. Turn it on with `[airdrop] enabled = true` and run `wsm airdrop setup`.
- `wsm apple-id sign-in` opens the Apple Account sign-in in macOS and types the account from `--account`, `WSM_APPLE_ID` or `[apple_id] account` in wsm.toml (and the password only when `WSM_APPLE_ID_PASSWORD` is set; it is never stored). `wsm apple-id status` shows the signed-in account.

- Faster installs: `wsm install-os` downloads Apple's full macOS installer on the host over 8 connections (resumable, every 10 MiB chunk checked against Apple's integrity data), keeps it for later installs and instances, and Recovery copies it from a disk instead of downloading macOS through the VM's slower network. On a test PC the 15.6 GB macOS 15.8.3 installer took 285 seconds at 52 MiB/s, where the VM got 18 MiB/s. `wsm setup --download-installer` fetches it ahead of time; `--no-installer-cache` skips it. If it cannot be used, Recovery downloads macOS as before.
- Orchard's own WSL distribution (Windows, WSL2 backend): `wsm install-os` creates a small Alpine Linux distribution named `Orchard` with a current QEMU (11.1, instead of the 6.2 in Ubuntu 22.04) and puts new macOS disks and the recovery image on its Linux file system, which was 2.4 times faster for writes and about 150 times faster for small random reads than the Windows drive on the test PC. `wsm wsl status`, `wsm wsl move-disk` (for existing disks), `wsm wsl uninstall`; `--no-wsl-distro` keeps the old layout.

### Fixed
- macOS could not start on the WSL2 backend when `/dev/kvm` was not yet open to the WSL user: the check ran as root, which can always write, so access was never granted and QEMU failed with "Permission denied".
- A `wsm.toml` pointing to UEFI firmware, a QEMU or a reims-vgpu ROM that no longer exists (for example after removing reims-vgpu) now falls back to the defaults instead of leaving a VM that cannot start.
- On the WSL2 backend, QEMU's errors are now written to `logs/qemu.log` like on the other backends.
- On the WSL2 backend with WSL's default NAT networking, macOS could not reach wsmd's host bridge (`curl: (7) Failed to connect to 10.0.2.2 port 47905`), so `wsm install`, file drops and host drives failed. QEMU now hands each of those connections to a small relay started through WSL interop, and the bridge stays on Windows' loopback. Microsoft Word 16.115 installs and starts with `wsm install`.
- `wsm install-os` waited at macOS's first-run setup until its 4-hour limit on the 1280x800 install screen: Setup Assistant's 800x600 card was larger than the three fifths of the screen it accepted. Up to four fifths now counts.
- On the WSL2 backend, a QMP connection made while another client held QEMU's control socket (during `wsm install-os`, for example) waited forever and left its `wsl.exe` relay running. Hundreds piled up during a long install, until WSL refused new commands (`Wsl/Service/WSAENOBUFS`). The relay is now stopped when the handshake does not finish within 10 seconds.

### Changed
- The network card is always at PCI slot 3 (where it already was), so OpenCore's built-in property applies to it.
- The GitHub README now has an animated Orchard banner, demos grouped by task, and separate command tables for apps, setup and development.
- The Orchard documentation homepage now has an animated landscape, a motion toggle, and a demo player for macOS apps, Safari testing, and file transfers.

## [0.1.7] - 2026-12-11

### Changed
- Releases are automatic: after CI passes on a push to `main` that changes something users download or run (code, embedded scripts, installers, packaging, the Docker image, licenses), the version is bumped, the changelog dated, and the release tagged and published. Docs and other changes that do not ship never start one. `[skip release]`, `[release minor]` and `[release major]` in the last commit message control it.
- Chocolatey package: the description no longer contains a local URL, and the `qemu` dependency asks for version 2023.1.1 or later (QEMU 7.2+), as Chocolatey's package review recommends. A push that Chocolatey refuses with 403 while an earlier version is still in moderation is reported as a warning instead of failing the release.

## [0.1.6] - 2026-12-12

**Upgrading from 0.1.5:** run `wsm --shutdown` once so the new `wsmd` (which now shuts macOS down through the agent) replaces the old one.

### Added
- Showcase demo (`docs/media/showcase-apps`): VS Code for macOS, a SwiftUI app, Safari and Calculator side by side as Windows windows, in the README and the GUI apps page.

### Changed
- After submitting a new version to winget, the release workflow closes older open `ChristopherVR.Orchard` pull requests in microsoft/winget-pkgs, unless someone other than a bot or the author has commented on or reviewed them (`scripts/close-superseded-winget-prs.ps1`, which also takes `-DryRun`).

### Fixed
- `wsm -d <instance> install-os`, `wsm repair` and `wsm setup --download` kept their files (recovery image, setup state, `orchard` account, setup stick, `provision.log`) in the shared data folder, so installing a second instance resumed or reused the first one's state, and QEMU attached the setup stick to every instance. Each instance now has its own data folder (`data_dir` in its `wsm.toml`, set by `wsm --import` to the install folder).
- When the unattended install falls back to Apple's installer window, the `wsm view` it opens shows the instance being installed, not the default one.
- `wsm install-os --macos tahoe` (the default) downloaded macOS 15.4.1 Sequoia's Recovery: Apple answers Tahoe's board ID with Sequoia unless the request asks for the latest release. It now asks for it and gets macOS 26.6.2 (25G83).
- `wsm install-os`: it now recognises macOS 15.4 Recovery's Terminal (flat 30,30,30 grey; macOS 26's is slate), so it no longer gives up with "could not open Terminal in macOS Recovery" after the Terminal opened. That grey only counts where Terminal's window opens, because macOS 26's own Recovery windows use it too.
- `wsm install-os`: the end of the install is now recognised on macOS 15.4, whose Setup Assistant card is light grey (236,236,236) rather than white; before, the install stage waited at Setup Assistant until its 4 hour limit.
- `wsm install-os`: Setup Assistant's own log writes (a few KiB a minute) no longer count as the installer still writing, which kept the install stage from ever ending.
- `wsm stop`, `wsm --shutdown` and the repair's restart killed QEMU after 90 s on a signed-in macOS, which ignores the ACPI power button. wsmd now first asks macOS to shut down through orchard-agent (passwordless `sudo`, as `wsm install-os` sets up): a live stop took 15 s and closed the disk cleanly.
- `wsm repair` hung for 5 minutes and failed on an account that had already signed in: `dscl` asked for the old password on Recovery's Terminal. The setup script now passes the host's copy of it.
- A failed first-boot setup (`wsm install-os` or `wsm repair`) left the setup stick, which holds the account password and agent token, in the data folder: Windows does not delete a file QEMU has open. The VM is now stopped before the stick is removed.
- `wsm install-os`: macOS 15.4's Recovery lists the setup stick but does not mount it (`diskutil mount` fails for FAT there), so the account and orchard-agent setup could never run. The stick check now mounts it read-only with the kernel's msdos file system when it is missing.

## [0.1.5] - 2026-12-11

**Upgrading from 0.1.4:** run `wsm --shutdown` once so the new `wsmd` replaces the old one (the control plane now requires a signed request), then `wsm agent install` so macOS gets `orchard-agent` 2.1.3.

### Added
- iPhone and iPad passthrough for Xcode and Finder: while macOS runs, `wsmd` attaches Apple devices in normal mode (`05ac:1290` to `05ac:12af`) automatically. QEMU matches them by vendor and product ID, so it follows a phone through "Trust This Computer", unlock prompts and mode switches. Identical models are told apart by USB port. Attach attempts are bounded per device (reset by replugging) and start over when QEMU restarts. New `[devices]` keys: `auto_attach_ios` (default on), `auto_attach_ios_recovery` (default off) and `keep_on_host`; `wsm devices enable ios` / `disable ios`.
- `wsm devices attach` and `detach` change the running VM right away over QMP (`device_add` / `device_del`) and still save the setting for the next start. `attach --no-save` attaches for this session only; `detach` keeps the device on the host until it is unplugged, and `detach --keep-on-host` never attaches it automatically again. Both reject malformed IDs.
- `wsm devices list` shows the USB devices QEMU can see while macOS runs, which are attached, and what is missing on the host.
- WSL2 backend: `wsmd` forwards shared iPhones, iPads and configured USB devices into WSL with `usbipd attach --wsl --auto-attach`, explains the one-time `usbipd bind`, gives devices back to Windows when macOS stops, and keeps their `/dev/bus/usb` nodes open to QEMU inside WSL.
- Linux: udev rule `99-orchard-usb.rules` (in the Linux download and printed by `wsm devices udev-rule`) so QEMU can open Apple devices.
- `wsm doctor` checks USB passthrough prerequisites: UsbDk (Windows), usbipd-win (WSL2 backend), the Apple Mobile Device Service, the Linux udev rule, a host `usbmuxd` holding the phone, and access to plugged-in Apple devices. Attach errors say what to check on each host.
- Docker: documented `/dev/bus/usb` and `device_cgroup_rules: ["c 189:* rmw"]` for phones in the container.
- Mouse wheel and touchpad scroll like on Windows and Linux: Orchard turns off macOS natural scrolling once. New `[input] natural_scrolling` setting (default `false`).
- macOS follows the host's time zone (Windows zones are mapped to IANA names), when macOS starts and whenever the host's zone changes. New `[guest] sync_time_zone` setting (default `true`). Needs passwordless `sudo` in macOS, or `wsm trim --password` once.
- Seamless windows no longer go black or locked after a while: the macOS screensaver is off and asks for no password, and `orchard-agent` keeps the display awake with a power assertion (plus `pmset displaysleep 0` and no screen lock with administrator rights).
- Setup Assistant's screens (the `DidSee*` keys for macOS 14 to 26) are marked as seen once per macOS build, so the screens it shows after a macOS update do not cover your apps.
- iOS Simulator devices booted from Xcode, the Simulator menu or `simctl` are tuned automatically, not only those started with `wsm ios boot`.
- `wsm run Xcode` runs Xcode's first-launch setup again when it is needed (for example after Xcode updates) and warns when macOS has less than 8192 MiB of memory.
- Unattended `wsm install-os`: after you accept Apple's macOS licence (prompt, or `--accept-macos-license`), it boots Recovery, types into Terminal through QEMU's keyboard and reads each command's result from the screen colour, erases the disk as APFS `Macintosh HD`, runs Apple's `startosinstall`, then sets macOS up offline from the disk's Recovery: the `orchard` account with a random password (kept in `runtime/macos-account.json`), automatic login, passwordless `sudo`, Setup Assistant skipped, and orchard-agent with its token. It waits until the agent answers from the desktop, with one cold restart when macOS does not answer within 5 minutes, one restart for a stuck screen, and Setup Assistant skipped again through the agent. The setup scripts reach Recovery on a read-only USB stick; without it the short steps are typed.
- Resumable install: progress (stage, percent, elapsed time) is kept in `runtime/setup-state.json` and logged to `logs/provision.log`; a failure saves the screen as `logs/failure-screen.png`, and running `wsm install-os` again continues from the failed stage. `wsm status` shows the progress.
- `wsm install-os --manual` keeps the guided install (you click through Disk Utility, the installer and Setup Assistant).
- `wsm repair` redoes only the first-boot setup (account, automatic login, Setup Assistant, orchard-agent) on an installed disk.
- Releases include a prebuilt x86_64 `orchard-agent-macos-x86_64`, listed in `SHA256SUMS.txt`; `wsm install-os` checks its hash before putting it on macOS. `WSM_AGENT_BINARY` points at a local build instead.
- Windows taskbar identity for macOS app windows: each window carries its app's AppUserModelID plus relaunch properties (`wsm run "<App>"`, the app's name, and its cached `.ico`), so pinning a running Mac window pins that app instead of `wsm.exe`. Start Menu shortcuts carry the same AppUserModelID, so an app's shortcut and its windows share one taskbar button.
- Real GPU check: the Vulkan probe creates an instance and lists every physical GPU with its name, vendor, type, Vulkan version, driver version and `shaderInt64`. `reims-vgpu` needs Vulkan 1.3 and `shaderInt64` on a real GPU; `wsm gpu info` and `wsm doctor` show the devices, the result with its reason, and the graphics macOS will start with.
- `[gpu] backend` now works: `auto` (default), `reims` or `basic`. The older values `vulkan` and `software` still parse.
- Automatic fallback to basic graphics (VMware SVGA): with `backend = "auto"`, macOS starts without `reims-vgpu` when no GPU passes the check. `wsmd` watches the QEMU log for `reims-vgpu` GPU faults, restarts macOS once after a device loss, and switches to basic graphics after a second loss within a day or when the GPU is below the floor. The switch is kept in `gpu-fallback.json`; `wsm gpu reset` clears it.
- Port preflight: before `wsmd` or the VM starts, `wsm` checks every port the instance uses (control, agent, QMP, VNC, WebDriver, host bridge), including the ranges Windows reserves for Hyper-V, WSL 2 and WinNAT. A taken port moves to a free one 100 (or a multiple) higher; `wsm` prints the move and saves it in the instance's `wsm.toml`.
- `wsm install-os` preflight before anything is downloaded: free space on the disk image's drive (disk size plus the recovery image), memory (RAM and committable memory), hypervisor (WHPX, WSL 2 KVM, or `/dev/kvm` with permission), and `qemu-img`, each with a fix. `--force` continues anyway.
- `wsm view --desktop` shows the whole macOS desktop, Dock and desktop icons included, and hides them again when the window closes.
- Package managers: a Scoop bucket (`scoop bucket add orchard https://github.com/ChristopherVR/scoop-orchard`, `scoop install orchard/orchard`), a Homebrew tap for Linux (`brew install ChristopherVR/orchard/orchard`) and a Chocolatey package (`choco install orchard`, pending moderation). The release workflow regenerates the Scoop manifest and Homebrew formula with `scripts/new-scoop-manifest.ps1` and `scripts/new-homebrew-formula.ps1` and pushes them for each stable release, and builds the Chocolatey package with `scripts/new-chocolatey-package.ps1` (pushed when a `CHOCO_API_KEY` secret is set). Prerelease tags are published as GitHub prereleases and leave the package managers alone.
- `wsm` finds QEMU installed with Scoop (`%USERPROFILE%\scoop\apps\qemu\current`, `$env:SCOOP`, and the global Scoop folder) even before a new shell picks up the `PATH` change, uses the `qemu-img.exe` and UEFI firmware next to it, and `wsm self install` no longer installs a second QEMU with winget when Scoop's is present.

### Changed
- `wsm stop --force` pauses macOS and lets QEMU quit (closing the disk image cleanly), and kills QEMU only when it has not exited after 30 seconds.
- `wsmd` does not auto-pause macOS while `wsm install-os` is running.
- `wsmd` applies these macOS settings once per macOS session, and `wsm agent install` and `wsm trim` apply them right away.
- `orchard-agent` 2.1.3 (still protocol 2): `ping` and `version` report when the agent started, and its long-running loops release memory on every pass.
- `wsm install-os`, `wsm setup` and `wsm upgrade-macos` still refuse macOS 27 and later, but now say that it cannot be installed directly and point to `wsm macos27`.
- The xHCI controller has 8 USB 2 and 8 USB 3 ports (was 4 and 4 without `reims-vgpu`, 7 and 7 with it), so a phone fits next to keyboard, tablet, Bluetooth and webcam.
- USB devices on the QEMU command line get a stable id (`usb-05ac-12a8`) so they can be detached while macOS runs; duplicate and invalid IDs in `wsm.toml` are left out instead of stopping QEMU.
- Start Menu and Desktop shortcuts are written through the Windows shell (`IShellLinkW`) instead of a PowerShell script.
- `wsm.toml` is written atomically (temporary file, then rename), so a crash or a full disk never leaves a truncated config.
- With `reims-vgpu`, the VNC display follows `[daemon] vnc_addr` instead of always using port 5900.

### Fixed
- `wsm run <App> <file or folder>` opens the file or folder in that app. A folder used to open in Finder instead.
- `wsm run <App> <file or folder>` shows the window the app opened for that file or folder. If the app brings an existing window forward instead, that window is shown. When the app was already running, Orchard used to show the app's largest window instead (for example VS Code's Welcome page).
- Host drives (WebDAV): MOVE and COPY with `Overwrite: T` no longer delete the existing destination first. It is renamed aside, the new item is moved or copied into place, and only then is the old one deleted; if the rename fails (a file open in another Windows program, access denied) or a copy fails part way (disk full), the old item is put back.
- Host drives: COPY and moves between drives copy into a temporary name first, so a failed copy never leaves a partial file or folder under the destination name.
- Host drives: saving a file from macOS (PUT) writes the new content to a temporary file next to it and replaces the original only once the upload is complete. An interrupted save keeps the original. On Windows the replace uses `ReplaceFileW`, which keeps the file's attributes, ACL and creation time; a file another program holds open is updated in place once the upload is complete.
- Host drives: a MOVE between drives no longer deletes source members it could not copy (links that point outside the shared folder). They stay at the source and the reply is 207 Multi-Status listing them. Real files with Finder metadata names (for example `.hidden` or `Backups.backupdb`) are now moved too, as a move on the same drive does.
- Host drives: the bridge's temporary files are never listed in Finder.
- Host drives: a `Range` header with several ranges, or with a `+` sign, is ignored and the whole file is sent.
- `wsm view` and `wsm start --gui` talked to the default instance's agent port (47901) even for another instance.

### Security
- QEMU's QMP monitor no longer listens on TCP `127.0.0.1:47902`. QMP has no authentication and can run host commands, and a web page could reach a loopback TCP port. It is now an AF_UNIX socket in a folder only your account can open (`run/qmp-<port>.sock` in the data folder). With the WSL 2 KVM backend the socket is in your WSL home and `wsmd` reaches it through `wsl.exe` with `socat` or `python3`. On Windows this needs Windows 10 1803 or later and QEMU 7.2 or later. `qmp_addr = "tcp:..."` restores the old behavior.
- The `wsmd` control plane (`127.0.0.1:47900`) now requires every request to be signed with a per-user secret (`control-token` in the data folder, readable only by you). Other local accounts and web pages can no longer start, stop or run commands in macOS through it, and HTTP requests get no answer. `wsm` and `wsmd` must run as the same user; after updating, run `wsm --shutdown` once so an older `wsmd` is replaced.
- The Safari WebDriver relay inside macOS refuses requests from web pages (any `Origin` header, cross-site `Sec-Fetch-Site`, or a non-loopback `Host`), accepts connections only from the host forward or macOS loopback, and now lives in `~/Library/Application Support/Orchard/` instead of `/tmp`. An older relay is replaced the next time `wsm safari --webdriver` or `wsm mcp` starts WebDriver.
- orchard-agent's token-less bootstrap mode now answers only the host (`10.0.2.2`), and ends for good once a token has been installed (deleting the token file no longer reopens it). Run `wsm agent install` to update the agent.

### Experimental
- `wsm macos27 build|status|remove-26`: converts a working macOS 26 runtime into macOS 27 (Windows hosts with the `reims-vgpu` runtime only), ported from WSM 0.2.7. It uses the third-party Liberator kit by nullmoth (PolyForm Noncommercial 1.0.0, noncommercial use only), which the build downloads inside macOS from its official release and checks against pinned SHA-256 values; Orchard does not include it. The build asks you to accept Liberator's license and the security trade-offs (SIP lowered to `0x00000A03`, code-signing enforcement off) or takes `--accept-liberator-license`, needs Apple's macOS 27.2 Kernel Debug Kit that you download yourself (`--kdk`, SHA-256 checked), takes several hours, and resumes where it stopped when you run it again. See the new [macOS 27 (experimental)](https://christophervr.github.io/wsm-rs/install/macos-27/) page.
- `[vm] work_disk` attaches an extra qcow2 work disk as a VirtIO disk (used by the macOS 27 build).
- Orchard's OpenCore generator can apply the macOS 27 boot changes (`generate_opencore_config_plist_with`, `apply_macos27_boot_config`).

## [0.1.4] - 2026-12-11

### Added
- `wsm self install` and `wsm self uninstall`: install the `wsm` you downloaded without a script. It copies `wsm` and `wsmd` to `%LOCALAPPDATA%\wsm-rs\bin` (or `~/.local/bin`), adds the folder to `PATH`, and on Windows installs QEMU with winget when it is missing.
- Double-clicking `wsm.exe` in Explorer runs the same install and waits for Enter before closing.
- The Windows zip now contains `install.ps1` and `INSTALL.txt`. Run from the extracted folder, `install.ps1` installs those files instead of downloading them again. The Linux archive contains `INSTALL.txt`.
- winget manifests (package `ChristopherVR.Orchard`) are generated and validated for every release.
- Screenshots and short recordings on most documentation pages: `wsm doctor`, host files and `wsm path`, interop, localhost forwarding, everyday commands, resources, GPU, devices, disk space, and a Safari WebDriver walkthrough (also in the README).
- The Apple SMC key page explains how to get the key without a Mac.

### Changed
- SMC key error messages link to the online guide.
- Recordings linked from the documentation site now open there instead of returning 404.

## [0.1.3] - 2026-12-11

### Added
- Documentation site at https://christophervr.github.io/wsm-rs/, organized like Microsoft's WSL documentation.
- Demo videos for Start Menu shortcuts with standalone macOS app windows, and for drag and drop in both directions.
- `wsm install-os` and `wsm setup` build the OpenCore boot image automatically. They download the official OpenCorePkg 1.0.8 RELEASE zip from acidanthera's GitHub (SHA-256 pinned, BSD-3-Clause), cache it in `runtime/opencore/` in the data folder, generate `config.plist` (checked with OpenCore's `ocvalidate`), and write a GPT + FAT32 boot image to `runtime/firmware/OpenCore.img`. An existing `vm.opencore_image` (for example the `reims-vgpu` one) is kept. Nothing from Apple is included.
- `wsm setup --rebuild-opencore` rebuilds the OpenCore boot image and keeps the machine's SMBIOS UUID and ROM. `wsm init --write-opencore` writes the generated `config.plist`.

### Changed
- Windows: Orchard no longer includes QEMU. The release has one Windows archive, `orchard-windows-x64.zip`, with only `wsm.exe` and `wsmd.exe`. The installer installs the official QEMU for Windows build with `winget` when it is missing, and `wsm` uses the UEFI firmware that comes with it. Release downloads now contain only Orchard's own code, so there is no separate QEMU source download any more. Earlier full archives keep working.
- `wsm --shutdown` also stops `wsmd`, like `wsl --shutdown`, so the next command reads `wsm.toml` again. Commands that change settings now say to run it.
- `wsm shortcut` puts a Desktop shortcut only with `--desktop`. Before, the flag could not be turned off.
- The installers' next steps and the docs use `wsm install-os` for the first install. `wsm setup --download` only downloads the recovery image.
- Windows: `wsm apps --sync-shortcuts` creates real Start Menu shortcuts (`.lnk`, with each app's macOS icon) in the "Orchard macOS Apps" folder, named "<App> (macOS)" so they never clash with Windows apps such as Calculator or Maps. It removes shortcuts for apps that are no longer installed. Earlier versions wrote icon-less `.cmd` files into a "WSM macOS Apps" folder, which is now removed.
- `wsm apps --sync-shortcuts` prints a one-line summary instead of the full app list.
- `wsm apps` and `wsm shortcut` resume a paused VM first, like `wsm exec`.

### Fixed
- Opening a second macOS app closed the first app's window. Bringing an app forward hid every other macOS app, including ones shown as windows on the host.
- The first click on a macOS app window could land in another macOS app. This happened when a click activated the window without Windows sending an activation message (common for windows started from a terminal), and because macOS 14 and later ignore background activation requests. The window now notices it has become the foreground window, and waits briefly for the app to come forward before passing the click on. That also fixes dragging a file out of an app window that was not focused.
- Windows: a macOS app opened from a shortcut no longer leaves a console window behind.
- Linux: openSUSE's OVMF firmware (`qemu-ovmf-x86_64`) is found automatically.
- `wsm --list --online` marked Sequoia as the default release; the default is Tahoe.
- `wsm install-os` failed with "Block node is read-only": QEMU refuses a read-only IDE disk. The raw recovery image now gets a throwaway write layer (`snapshot=on`); the file itself is never changed.
- A `wsm.toml` that left out whole sections (including `[[shared_folders]]`) failed to load. Missing sections now take their defaults.
- Windows: debug builds of `wsm` (for example `cargo run`) overflowed the stack.

## [0.1.2] - 2026-12-11

### Changed
- Release downloads are reorganized and clearly named. There is one archive per platform, each unpacking into a single folder:
  - `orchard-windows-x64.zip`: everything included.
  - `orchard-windows-x64-no-qemu.zip`: `wsm` and `wsmd` only.
  - `orchard-linux-x64.tar.gz`.
- The Windows installer installs the complete bundle (with QEMU and UEFI firmware) by default. Pass `-NoQemu` for `wsm` and `wsmd` only. `-Full` is still accepted.
- Release notes now include installation steps, a guide to which file to download, and checksum instructions.

### Fixed
- Linux: the bundled QEMU could not start on any normal system because its shared libraries were missing, yet `wsm` preferred it over the system QEMU. Linux releases no longer bundle QEMU or OVMF. `wsm` now uses the distribution's packages and finds the distribution's OVMF firmware (Debian/Ubuntu, Fedora, Arch and openSUSE layouts). It keeps a private copy of the UEFI variable store.
- Linux: the installer no longer unpacks README, Dockerfile and runtime files into `~/.local/bin`. If QEMU or OVMF is missing, it prints the exact package install command for your distribution.

## [0.1.1] - 2026-12-10

### Fixed
- The Linux binaries now run on glibc 2.35 and newer: Ubuntu 22.04+, Debian 12+, Fedora 36+ and similar. The v0.1.0 binaries needed glibc 2.43.

## [0.1.0] - 2026-12-10

First public release.

### Added
- A background macOS VM (QEMU with WHPX on Windows, KVM on Linux) that pauses when idle and resumes on demand.
- Seamless per-app macOS windows on the Windows desktop (Win32 + DirectComposition) and on Linux (Wayland and X11), plus `wsm view` for the full desktop.
- A WSL-style CLI:
  - plain `wsm` opens a macOS shell;
  - `-d`, `-u`, `--cd`, `--list`, `--export`/`--import`, `--shutdown`;
  - `wsm path` translates paths.
- Host drives mounted automatically at `/Volumes/Host`, with host edits visible in macOS right away.
- Windows interop: run host programs from macOS (on by default).
- Localhost forwarding: dev servers on either side are reachable from the other.
- `wsm install` for `.dmg`, `.pkg`, `.app`, `.zip` and `.xip` files. Start Menu and XDG launchers with app icons.
- `wsm safari` with WebDriver on port 4444, and `wsm mcp`, an MCP server that lets AI agents drive real Safari.
- `wsm ios` for the iOS Simulator (requires full Xcode).
- `wsm setup --download` fetches macOS 12 to 26 from Apple's recovery servers and verifies the download.
