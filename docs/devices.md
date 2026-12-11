---
title: Connect USB and other devices
nav_order: 18
---

# Connect USB and other devices

`wsm devices` configures which host hardware macOS can use: audio output, the microphone, a USB Bluetooth adapter, a USB webcam, and any other USB device by vendor and product ID. Where WSL uses `usbipd-win` to attach USB devices to its VM, Orchard passes devices to QEMU directly.

> **Status:** device passthrough is not listed among the verified features in the README's Project Status. > The commands below write the settings and Orchard adds the matching QEMU devices, but whether a given device works inside macOS depends on QEMU's access to it on your host and on macOS having a driver for it.

## How it works

- `wsm devices` only edits `wsm.toml` (the `[devices]` and `[audio]` sections). Nothing is attached to a running VM: there is no hot-plug.
- The settings take effect after `wsm --shutdown`, which stops the VM and `wsmd`; the next command starts both with the new settings. `wsm devices` prints this reminder. See [Applying changes](config.md#applying-changes).
- USB devices are given to QEMU as `usb-host` devices on the VM's xHCI (USB 3) controller, matched by vendor and product ID.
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

- **Windows**: audio endpoints, Bluetooth adapters and cameras (with their `vid:pid` USB IDs), read through PowerShell's `Get-PnpDevice`, and whether `usbipd-win` is installed.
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

`enable mic` turns on `[audio] enable_microphone` and `[devices] audio_input`. `disable audio` turns off audio output only; the audio device is removed entirely when both output and input are off, or when `[audio] enabled = false`.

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
wsm devices attach 05ac:12a8
wsm devices detach 05ac:12a8
```

`attach` adds the ID to `[devices] usb_passthrough` and `detach` removes it. IDs are four hex digits, a colon and four hex digits (a `0x` prefix is accepted). `attach` does not check the format: an ID that is not in that form is saved but silently left out of the QEMU command line.

## Host requirements and limits

- **QEMU must be able to open the device.** Orchard does not install drivers or change permissions. On Linux, the user running QEMU needs access to the device under `/dev/bus/usb` (typically through a udev rule). On Windows, QEMU's USB passthrough needs a QEMU build with USB host support and a device driver it can use; the Windows release does not set this up.
- **Running inside WSL2.** If Orchard runs inside a WSL2 distribution with nested KVM, the USB device must first be attached to WSL with `usbipd-win`. `wsm devices attach` prints the command on Windows:

  ```powershell
  usbipd attach --wsl --hardware-id 05ac:12a8
  ```

  `wsm devices list` on Windows also reports whether `usbipd-win` is installed (`winget install dorssel.usbipd-win`).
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

## Related pages

- [Advanced settings configuration](config.md)
- [Basic commands](basic-commands.md)
- [Troubleshooting](troubleshooting.md)
