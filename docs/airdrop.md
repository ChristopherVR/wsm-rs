---
title: AirDrop and Apple Account
nav_order: 18.5
---

# AirDrop and Apple Account

## Sign in to your Apple Account

iCloud, Messages, FaceTime and the App Store need macOS to be signed in to an Apple Account. Each VM has its own real-format serial number, board serial (MLB), ROM and system UUID, and its network card is built-in, which is what Apple's activation checks for (see [Machine identity](install/install.md#machine-identity-imessage-and-facetime)).

Set the account once, in `wsm.toml` or in the environment:

```toml
[apple_id]
account = "you@example.com"
```

or `WSM_APPLE_ID=you@example.com`. Then run:

```sh
wsm apple-id sign-in
```

It starts macOS if needed, opens **System Settings > Sign in with your Apple Account**, opens the macOS window (`wsm view --desktop`) and types the account. Type your password in that window, then the verification code Apple sends to your other devices. Orchard never stores the password. To have it typed as well, set `WSM_APPLE_ID_PASSWORD` for that one command (it is read from the environment only, never from `wsm.toml`).

If sign-in says **An unknown error occurred** right after the password, the VM is from Orchard 0.1.8 or earlier: macOS refuses Apple Account sign-in on a machine that reports a hypervisor. Shut macOS down, run `wsm setup --rebuild-opencore` once and start it again. The new OpenCore image makes `kern.hv_vmm_present` read 0 (check with `wsm exec sysctl kern.hv_vmm_present`); the machine keeps its serial number and other identifiers.

If macOS asks for this Mac's own password, it is in `runtime/macos-account.json` in Orchard's data folder.

`wsm apple-id status` shows the account macOS is signed in to. Messages and FaceTime sign in with the same account the first time you open them.

## AirDrop

macOS in the VM has no Wi-Fi radio, so it cannot do AirDrop by itself. Orchard does the radio part on the host with [Owly](https://github.com/t4t5/owly) (MIT), an open implementation of Apple's AWDL link and AirDrop for Linux:

- **Receiving:** an iPhone, iPad or Mac in range sees your computer in its share sheet. macOS asks **Accept** or **Decline**; accepted files are saved to `~/Downloads` in macOS, shown in Finder and announced with a notification, as on a Mac.
- **Sending from macOS:** select files in Finder and choose **Quick Actions > Send with AirDrop (via PC)** (or **Services**), or run `orchard-airdrop [--to NAME] FILE...` in Terminal. `orchard-airdrop --list` shows the devices in range.
- **Sending from the host:** `wsm airdrop send [--to NAME] FILE...`. `wsm airdrop devices` lists devices in range.

### What you need

- **A Wi-Fi card Owly supports.** Owly needs a card that can capture and send raw Wi-Fi frames; see [its hardware list](https://github.com/t4t5/owly#supported-hardware). Built-in Qualcomm WCN6855 and WCN7850 (FastConnect 7800) cards do not work yet ([owly#40](https://github.com/t4t5/owly/issues/40), [owly#45](https://github.com/t4t5/owly/issues/45)). A USB adapter, such as one with a MediaTek MT7612U or Realtek RTL8812BU chip, works as a second card next to your normal Wi-Fi.
- **An Owly built from source, at commit `b611c3024` or newer.** Orchard reads Owly's `--json` output, which no release up to v0.5.0 has ([owly#189](https://github.com/t4t5/owly/issues/189)), so do not install the `.deb`, `.rpm` or AUR 0.5.0 packages. An older Owly fails with "this Owly is too old". See [Build Owly](#build-owly).
- **Windows hosts:** Owly runs inside WSL2. Build and install it in your WSL distribution, install [usbipd-win](https://github.com/dorssel/usbipd-win), and share the USB Wi-Fi adapter once from an administrator terminal (`usbipd bind --busid <BUSID>`; `usbipd list` shows the bus ID). The WSL kernel must have a driver for the adapter; Microsoft's kernel ships only a few Wi-Fi drivers, so you may need to build the module for it. The PC's own Wi-Fi card cannot be used, because Windows keeps it.
- **On the iPhone or iPad:** set AirDrop to **Everyone for 10 minutes**. Owly cannot hold the Apple-issued identity that **Contacts Only** needs.
- Sending to a sleeping iPhone needs the host's Bluetooth to wake it. Without Bluetooth in WSL, open the iPhone's AirDrop sheet first so it is listening.

### Build Owly

With Rust 1.88 or newer, on the Linux host or inside the WSL distribution, these are the steps from Owly's [README](https://github.com/t4t5/owly#install):

```sh
git clone https://github.com/t4t5/owly
cd owly
cargo build --release --locked -p owlyd -p owly-cli
sudo packaging/install.sh owly
sudo systemctl daemon-reload && sudo nmcli general reload conf
```

The last two steps expect systemd and NetworkManager.

### Turn it on

```toml
[airdrop]
enabled = true
# Windows: the USB Wi-Fi adapter usbipd-win forwards into WSL (vid:pid, see `wsm devices list`)
adapter_usb = "0e8d:7612"
# The name iPhones see (default: the host name)
name = "Orchard"
# "ask" (default) shows Accept and Decline in macOS; "always" accepts every transfer
accept = "ask"
# How to run Owly (default: `owly` on Linux, `wsl.exe -- owly` on Windows)
# command = ["wsl.exe", "-d", "Ubuntu", "--", "owly"]
```

Then run `wsm --shutdown` (so wsmd reads the new settings) and `wsm airdrop setup`. It installs `orchard-airdrop` and the Finder Quick Action in macOS and runs `owly doctor` to check the Wi-Fi card.

### Commands

| Command | What it does |
| --- | --- |
| `wsm airdrop status` | Whether the AirDrop radio is up, and received files still waiting for macOS. |
| `wsm airdrop setup` | Installs the macOS side and checks the Wi-Fi card. |
| `wsm airdrop devices [--seconds N]` | Devices in range that accept AirDrop. |
| `wsm airdrop send [--to NAME] FILE...` | Sends host files. Without `--to`, the first device found gets them. |
| `wsm airdrop doctor` | `owly doctor`: what the Wi-Fi card can do and what stands in the way. |

### How it works

wsmd keeps `owly radio up` and `owly receive --json` running while it runs and restarts them after a failure. For each incoming request it shows the Accept and Decline dialog in macOS through orchard-agent and writes the answer to Owly. Received files are copied into macOS through the host bridge, then removed from the host; if macOS is not running, they wait in `airdrop/pending` in Orchard's data folder and are delivered when it runs again. Files sent from macOS are uploaded to the host bridge and sent with `owly send`.

### Limits

- Experimental: Owly is young and AirDrop is reverse-engineered, so an iOS update can break it.
- Everyone mode only; no Contacts Only.
- Transfers are slower than between two Apple devices.
