---
title: Connect USB and other devices
nav_order: 18
---

# Connect USB and other devices

`wsm devices` configures which host hardware macOS can use: audio output, the microphone, a USB Bluetooth adapter, a USB webcam, iPhones and iPads, and any other USB device by vendor and product ID. Orchard passes USB devices to QEMU directly; with the WSL2 backend it forwards them into WSL with `usbipd-win` first.

> **Status:** device passthrough is not listed among the verified features in the README's Project Status. > The commands below write the settings and Orchard adds the matching QEMU devices, but whether a given device works inside macOS depends on QEMU's access to it on your host and on macOS having a driver for it.

## How it works

- `wsm devices enable` and `disable` edit `wsm.toml` (the `[devices]` and `[audio]` sections). They take effect after `wsm --shutdown`, which stops the VM and `wsmd`; the next command starts both with the new settings. `wsm devices` prints this reminder. See [Applying changes](config.md#applying-changes).
- `wsm devices attach` and `detach` also change the running VM right away (hot-plug over QEMU's control socket, QMP). When macOS is not running they only save the setting, and QEMU gets the device at the next start.
- USB devices are given to QEMU as `usb-host` devices on the VM's xHCI controller (7 USB 2 and 7 USB 3 ports), matched by vendor and product ID. Each has a stable QEMU device id (`usb-05ac-12a8`), so it can be removed again while macOS runs.
- iPhones and iPads are attached automatically while macOS runs; see [iPhone and iPad](#iphone-and-ipad).
- Each command works on the default instance, or on another with `-d <name>` / `--instance <name>`.

To check what QEMU will be given, print the full command line:

```bash
wsm vm-cmd
```

## List devices

![wsm devices list](media/devices.png)

```bash
wsm devices list
```

It prints the current passthrough settings, then the host hardware it can detect:

- **While macOS runs**: the USB devices QEMU itself can see, which of them are attached to macOS, which are attached automatically, which you kept on the host, and the last error for a device QEMU refused. Missing setup steps (UsbDk, a one-time `usbipd bind`) are listed as notes.
- **Windows**: audio endpoints, Bluetooth adapters, Apple devices and cameras (with their `vid:pid` USB IDs), read through PowerShell's `Get-PnpDevice`, and whether UsbDk and `usbipd-win` are installed.
- **Linux**: the output of `lsusb` (install `usbutils` if it is missing).

Use the IDs it shows with the commands below.

## Audio and microphone

```bash
wsm devices enable audio      # also: output, speakers
wsm devices enable mic        # also: microphone, input
wsm devices disable mic
wsm devices disable audio
```

Both are on by default. What QEMU gets:

| Host | Host audio backend |
|---|---|
| Windows | DirectSound |
| Linux | PipeWire |
| Inside WSL2 (KVM) | PulseAudio through WSLg |

| VM setup | macOS audio device |
|---|---|
| With `reims-vgpu` | `virtio-sound-pci` |
| Without it | Intel HDA (`ich9-intel-hda`) with an output-only codec, or a duplex codec when the microphone is enabled |

**In macOS:** QEMU's sound cards have no macOS driver, so without Orchard Audio macOS has no audio devices at all. `wsm agent install` (or `wsm update`) installs it: a Core Audio plug-in, with no kernel extension and no SIP change. Check it with `wsm exec -- system_profiler SPAudioDataType`, which should list **Orchard Audio** as the default input and output. wsmd opens the host microphone only while a Mac app records, and plays Mac audio on the host's default speakers. The first time an app records, allow the microphone when macOS asks.

`enable mic` turns on `[audio] enable_microphone` and `[devices] audio_input`. `disable audio` turns off audio output only; the audio device is removed entirely when both output and input are off, or when `[audio] enabled = false`.

**USB audio interfaces and headsets on Windows:** do not pass them through to macOS, as their sound may break up or stop. reims-vgpu traced one cause to QEMU for Windows picking up finished audio transfers as rarely as once a second ([commit 5a2f959d](https://github.com/steelbrain/reims-vgpu/commit/5a2f959dedf7550b2ccef72606c08e77bd1db9f6)). From the source, upstream QEMU has the same timing, and reims-vgpu's release `2026-12-28.5b25cbd` predates the fix. Neither project has confirmed the fix with a real device, and Orchard has not tested one. Instead, leave the device on Windows (`wsm devices detach <ID>` if you attached it), choose it as Windows' default sound output or input, and use macOS's virtual sound device.

## Bluetooth and webcam

Pass the USB ID of the adapter or camera from `wsm devices list`:

```bash
wsm devices enable bluetooth --usb 8087:0033    # also: bt
wsm devices enable webcam --usb 046d:085e       # also: camera
wsm devices disable bluetooth
wsm devices disable webcam
```

- Without `--usb`, `enable` turns the feature on but nothing is passed through until a USB ID is set (it keeps a previously set ID).
- `disable` turns the feature off and keeps the stored ID, so a later `enable` without `--usb` reuses it.
- Only USB devices can be passed through. Built-in Bluetooth or cameras that are not USB devices on the host cannot.
- While a device is passed to macOS, the host cannot use it.

## Other USB devices

```bash
wsm devices attach 1050:0407
wsm devices detach 1050:0407
```

- `attach` attaches the device to the running VM and adds the ID to `[devices] usb_passthrough`, so QEMU also gets it at every start. `--no-save` attaches it to the running VM only.
- `detach` removes it from the running VM and from `usb_passthrough`. The device stays with the host until it is unplugged, even if it would be attached automatically (iPhone, iPad). `--keep-on-host` also adds it to `[devices] keep_on_host`, so it is never attached automatically again.
- IDs are four hex digits, a colon and four hex digits (a `0x` prefix is accepted). Both commands reject anything else.
- QEMU matches the device by vendor and product ID, so it follows the device when it disconnects and comes back (for example after a reset).

## iPhone and iPad

For Xcode (run on device, "Devices and Simulators"), Finder sync and backups, Orchard gives iPhones and iPads to macOS like a USB cable to a Mac:

- While macOS runs, `wsmd` checks every 3 seconds for Apple devices in normal mode (USB IDs `05ac:1290` to `05ac:12bf`) and attaches each one it finds. The phone then shows up in macOS as if it was plugged into a Mac.
- The phone resets and comes back during "Trust This Computer", after unlock prompts, and when it switches to the mode Xcode uses. QEMU matches it by vendor and product ID only, so it follows the phone without a new attach. Two identical models are told apart by the USB port they are plugged into.
- `wsm devices detach 05ac:12a8` gives the phone back to the host until you unplug it. `wsm devices attach 05ac:12a8` hands it to macOS again.
- If QEMU refuses a phone three times, `wsmd` stops trying until it is unplugged and plugged in again; `wsm devices list` shows the error and what to check.
- When macOS (QEMU) restarts, everything is attached again from scratch.
- `wsm devices disable ios` turns auto-attach off (`[devices] auto_attach_ios = false`); `[devices] keep_on_host` excludes single devices. Devices in recovery or DFU mode (`05ac:1281`, `05ac:1227`) are followed only with `[devices] auto_attach_ios_recovery = true`, so a restore started on the host is not taken over by macOS.
- While macOS has the phone, the host cannot use it (no Apple Devices, iTunes or Finder on the host at the same time).

> **Status:** not yet verified with a real iPhone on every host. The prerequisites below are what QEMU needs to open the phone.
>
> **Known problem on Windows:** with QEMU for Windows (UsbDk), macOS can list the phone as a USB device while Finder and Xcode do not see it: the phone never completes the switch to the mode they use. A user of WSM reported it ([WSM #326](https://github.com/mxhm11cr/WSM/issues/326)); unplugging or attaching the phone again did not help there, and there is no fix yet. `wsm devices list` reminds you of this while such a phone is attached.

### Prerequisites on Windows (QEMU for Windows: WHPX or `reims-vgpu`)

1. **UsbDk.** Read [Before you install UsbDk](#before-you-install-usbdk) first. QEMU for Windows opens USB devices through the [UsbDk](https://github.com/daynix/UsbDk/releases) driver. Install the x64 MSI and reboot. `wsm doctor` reports whether it is installed. Orchard does not install it for you (it is a kernel filter driver).
2. **Let go of the phone on Windows.** Close Apple Devices, iTunes, 3uTools and similar apps. If QEMU still cannot take the phone, Windows' Apple Mobile Device Service may hold it: stop it in an administrator terminal with `sc stop "Apple Mobile Device Service"` (start it again when you want the phone back on Windows). `wsm doctor` says when the service runs.

#### Before you install UsbDk

UsbDk sits in Windows' USB driver stack, so a fault in it can stop Windows from starting or leave it without a working keyboard and mouse. Users have reported this with version 1.0.22, the latest release:

- Windows 11 24H2 no longer booted, and USB stayed dead after the driver was removed by hand; a restore point fixed it ([UsbDk #134](https://github.com/daynix/UsbDk/issues/134)).
- `DRIVER_POWER_STATE_FAILURE` crashes at startup and restart, and a very slow PC, on Windows 10 22H2 ([UsbDk #129](https://github.com/daynix/UsbDk/issues/129)).

Before you install it:

- Create a restore point, and make a recovery drive.
- Know how to remove it: uninstall it in **Settings > Apps > Installed apps** and reboot. If Windows does not start normally, users in those reports removed it from Safe Mode or recovery, for example with `UsbDkController.exe -u`, which did not finish cleanly for everyone. Do not only delete or disable the driver: users report that this can leave all USB devices dead.
- A UsbDk maintainer suggested [1.00.21](https://github.com/daynix/UsbDk/releases/tag/v1.00-21) for the power state crash, which they traced to a change in 1.0.22. It is not a confirmed fix for the boot failure.

### Prerequisites on Windows (WSL2 backend)

QEMU runs inside WSL2, so the phone has to reach WSL first. Orchard does this with [usbipd-win](https://github.com/dorssel/usbipd-win) 4 or later:

1. Install it: `winget install dorssel.usbipd-win`.
2. Share the phone once, in an administrator terminal. `usbipd list` shows its bus ID (for example `1-4`):

   ```powershell
   usbipd bind --busid 1-4
   ```

   Until then `wsm devices list` shows this command for every phone that is not shared yet.
3. That is all. While macOS runs, `wsmd` runs `usbipd attach --wsl --busid 1-4 --auto-attach` for each shared phone (and for the devices in `usb_passthrough`), which attaches it again after every reset. When macOS stops, or you detach the phone, `wsmd` gives it back to Windows (`usbipd detach`).

Inside WSL, the `/dev/bus/usb` device nodes belong to `root` and are created again each time the phone resets. While QEMU runs, `wsmd` keeps a small root helper in WSL that opens the nodes of Apple devices and configured devices to QEMU, and stops `usbmuxd` inside WSL if it is installed. Close Apple Devices and iTunes on Windows as well.

### Prerequisites on Linux

1. **Device access.** QEMU runs as your user, so it needs read/write access to the phone under `/dev/bus/usb`. Install the udev rule Orchard ships (`99-orchard-usb.rules` in the Linux download, or print it with `wsm devices udev-rule`):

   ```bash
   wsm devices udev-rule | sudo tee /etc/udev/rules.d/99-orchard-usb.rules
   sudo udevadm control --reload && sudo udevadm trigger
   ```

   Then unplug and replug the phone. The rule gives the logged-in user access (`uaccess`) and the `kvm` group access (for daemons and containers).
2. **usbmuxd.** If `usbmuxd` runs on the host (most desktops start it when a phone is plugged in), it holds the phone and QEMU cannot claim it. Stop it while macOS uses the phone, and mask it until the next reboot so plugging in does not start it again:

   ```bash
   sudo systemctl stop usbmuxd
   sudo systemctl mask --runtime usbmuxd     # undo: sudo systemctl unmask --runtime usbmuxd
   ```

`wsm doctor` checks both and lists Apple devices it can or cannot open. For Docker, see [Docker and CI](tutorials/docker-ci.md#iphone-and-ipad-in-the-container).

### Limits

- AirDrop, iPhone Mirroring, Handoff and other Continuity features need Apple's own wireless hardware and do not work.
- Only USB works; Wi-Fi pairing with Xcode is up to macOS and your network.

## Host requirements and limits

- **QEMU must be able to open the device.** Orchard does not install drivers. On Windows, QEMU for Windows needs the UsbDk driver. On Linux, the user running QEMU needs access to the device under `/dev/bus/usb`: the udev rule above covers Apple devices; add a line with your device's `idVendor` for others. The [iPhone and iPad](#iphone-and-ipad) prerequisites apply to every USB device.
- **WSL2 backend.** The device must be shared once with `usbipd bind` (administrator); `wsmd` then forwards devices in `usb_passthrough` into WSL while macOS runs.
- **macOS drivers.** macOS must support the device. The VM presents an Intel Mac, so devices that need Apple silicon or Apple's own hardware will not work.
- **No storage passthrough needed for files.** To use files on a USB drive, plug it into the host: it appears in macOS under `/Volumes/Host/<drive letter>` (Windows) or `/Volumes/Host/root/...` (Linux) through the host share. See [Working across file systems](filesystems.md).

## Configuration keys

All of these live in the `[devices]` and `[audio]` sections of `wsm.toml`; see the [reference](config.md#devices).

| Key | Set by |
|---|---|
| `[devices] audio_output` | `enable audio` / `disable audio` |
| `[devices] audio_input`, `[audio] enable_microphone` | `enable mic` / `disable mic` |
| `[audio] enabled` | `enable audio` and `enable mic` set it to `true` |
| `[devices] bluetooth_passthrough`, `bluetooth_usb` | `enable bluetooth [--usb ID]` / `disable bluetooth` |
| `[devices] webcam_passthrough`, `webcam_usb` | `enable webcam [--usb ID]` / `disable webcam` |
| `[devices] usb_passthrough` | `attach ID` / `detach ID` |
| `[devices] auto_attach_ios` | `enable ios` / `disable ios` |
| `[devices] auto_attach_ios_recovery` | edit `wsm.toml` |
| `[devices] keep_on_host` | `detach ID --keep-on-host` adds; `attach ID` removes |

## Related pages

- [Advanced settings configuration](config.md)
- [Basic commands](basic-commands.md)
- [Troubleshooting](troubleshooting.md)
