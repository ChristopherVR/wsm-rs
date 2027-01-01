---
title: Troubleshooting
nav_order: 19
---

# Troubleshooting

Start with the two built-in checks, then find your symptom below. Orchard is in early development; if something here does not help, a diagnostics report makes a bug report much easier to act on.

## First steps

### `wsm doctor`

![wsm doctor output on a working Windows host](media/doctor.png)

```bash
wsm doctor
```

Checks the host without touching the VM. It reports:

| Line | What to look for |
|---|---|
| Hypervisor | `READY`. `NOT AVAILABLE` means neither WHPX nor KVM in WSL 2 (Windows), or KVM (Linux), is available; see [macOS does not start](#macos-does-not-start) |
| `warning: Linux keeps time by ...` (Linux only) | Shown when Linux uses a slow timer such as `hpet` instead of the CPU's clock (TSC); see [macOS restarts again and again on Linux](#macos-restarts-again-and-again-on-linux) |
| Apple SMC key | Whether the key is present and valid. macOS does not boot without it; see [The Apple SMC key](apple-smc-key.md) |
| Vulkan Loader | `READY`, or `MISSING` if no Vulkan loader is installed |
| GPU, GPU check | The GPU `reims-vgpu` would use, and `PASS` when a GPU has Vulkan 1.3 and `shaderInt64`, or `FAIL: <reason>` |
| reims-vgpu | `installed (<ROM path>)` or `not installed` |
| Graphics | What macOS starts with: `reims-vgpu (GPU acceleration)` or `basic (vmware-svga)`, and why; see [GPU acceleration](gpu.md#which-graphics-macos-gets) |
| QEMU Binary | A path. `Not found in PATH` means QEMU is missing |
| Display Server, Audio Backend | What the windows and sound will use |
| Logical CPUs, System Memory | With the recommended VM vCPUs and RAM |

### `wsm status`

```bash
wsm status
```

Shows whether the VM is running, paused or stopped, the hypervisor backend in use, CPUs, memory, uptime, the `orchard-agent` version, and the control, VNC and WebDriver addresses. When the VM stopped unexpectedly it also prints a `Last exit:` line with the reason. If `wsmd` is not running at all it says so; any `wsm` command that needs it starts it automatically.

### `wsm diagnostics`

```bash
wsm diagnostics
```

Writes a report named `Orchard-diagnostics-<timestamp>.txt` to your Desktop (or to the logs folder if there is no Desktop folder) and prints its path. It contains host details (OS, CPUs, memory, hypervisor and, on Linux, KVM's interrupt settings, `reims-vgpu`, Vulkan, QEMU, display and audio), your `wsm.toml`, the end of the QEMU logs, the text of macOS's last kernel panic if the VM's firmware still has it, the result of a [GPU check](gpu.md#check-that-the-gpu-works-correctly) when macOS runs on `reims-vgpu`, and whether `orchard-agent` answers. Your user name, home folder path, Apple Account (from `wsm.toml` or `WSM_APPLE_ID`), and hardware and IP addresses are replaced before the file is written. The same address gets the same number, such as `<ip 1>`, throughout the report. A public IP address directly after a word such as `version` or `driver` is kept, because it looks the same as a version number. Read it before you share it: `wsm.toml` can contain paths and settings you consider private.

## Where things are

| What | Windows | Linux |
|---|---|---|
| Configuration (`wsm.toml`) | `%APPDATA%\wsm-rs\wsm\config\wsm.toml` | `~/.config/wsm/wsm.toml` |
| Apple SMC key file | `apple-smc-key.txt` next to `wsm.toml` | same |
| Additional instances | `...\config\instances\<name>\wsm.toml` | `~/.config/wsm/instances/<name>/wsm.toml` |
| Data (disks, runtime, icons, drops) | `%LOCALAPPDATA%\wsm-rs\wsm\data\` | `~/.local/share/wsm/` |
| QEMU output | `%LOCALAPPDATA%\wsm-rs\wsm\data\logs\qemu.log` | `~/.local/share/wsm/logs/qemu.log` |
| Agent log (inside macOS) | `/tmp/orchard-agent.log` | same |
| `safaridriver` log (inside macOS) | `/tmp/safaridriver.log` | same |

`qemu.log` is rewritten each time a VM starts, and all instances share the file, so it shows the most recently started VM. The log of the run before it is kept as `qemu-previous.log`. To read a macOS log from the host, run for example `wsm tail -n 50 /tmp/orchard-agent.log`.

`wsmd`, when started automatically, does not write a log file. To watch its output, start it yourself in a terminal before running other commands, while no `wsmd` is running yet:

```bash
RUST_LOG=info wsm daemon             # Linux
$env:RUST_LOG = "info"; wsm daemon   # Windows PowerShell
```

## macOS does not start

### No hardware virtualization

`wsm doctor` shows `Hypervisor: ... [NOT AVAILABLE]`, or `wsm status` shows a `QemuTcg` backend. Without a hypervisor, QEMU falls back to software emulation, which is far too slow to boot macOS usefully.

**Windows:** enable virtualization (Intel VT-x or AMD-V) in the firmware settings. Then set up one of the two runtimes that boot macOS (see [Install Orchard](install/install.md#windows)):

- **QEMU in WSL 2 with KVM:** run `wsl --install`, then `sudo apt install qemu-system-x86` inside WSL, and check that `/dev/kvm` exists there. Orchard turns on `kvm.ignore_msrs` and `/dev/kvm` access itself.
- **`reims-vgpu`:** turn on the **Windows Hypervisor Platform** feature, restart, and install `reims-vgpu`.

Orchard uses `reims-vgpu` on WHPX when it is installed, otherwise QEMU in WSL 2. Set `WSM_HYPERVISOR=whpx` or `WSM_HYPERVISOR=wsl` to override.

### `wsm install-os` stops at the preflight

Before it downloads anything, `wsm install-os` checks the host and prints one line per check:

```text
Preflight:
  [OK  ] Disk space  C:\: 312.4 GiB free, macOS needs 84.0 GiB
  [OK  ] Memory      macOS gets 8192 MiB; host has 32768 MiB, 21000 MiB free, 40000 MiB committable
  [FAIL] Hypervisor  neither Windows Hypervisor Platform nor WSL2 KVM is available
                     Turn on Intel VT-x or AMD-V (SVM) in the BIOS/UEFI; ...
  [OK  ] qemu-img    C:\Program Files\qemu\qemu-img.exe
```

| Check | Fails when | Fix |
|---|---|---|
| Disk space | The drive holding `[vm] disk_image` has less free space than the disk size (`--disk-gb`, 80 GiB by default, minus what an existing disk image already holds) plus about 4 GiB for the recovery image. A warning means less than 10 GiB would be left. | Free space, use a smaller `--disk-gb` (64 minimum), or put the disk elsewhere with `wsm setup --disk-image <path>`. |
| Memory | The host cannot give macOS `[vm] memory_mb` plus 512 MiB for QEMU and keep 2 GiB, or that much memory cannot be committed right now (free RAM plus free page file or swap). A warning means less RAM is free than macOS will use. | Close programs, enlarge the page file or swap, or lower the memory with `wsm resources --memory <MiB>`. |
| Hypervisor | No WHPX or WSL 2 KVM (Windows), or no usable `/dev/kvm` (Linux). A warning on Windows means WHPX is on but `reims-vgpu` is not installed: stock QEMU does not boot macOS on WHPX. | See [No hardware virtualization](#no-hardware-virtualization). On Linux, add yourself to the `kvm` group if `/dev/kvm` exists but cannot be opened. |
| qemu-img | QEMU's `qemu-img` is missing. | Install QEMU (`winget install SoftwareFreedomConservancy.QEMU` or your distribution's `qemu-utils`). |

`wsm install-os --force` continues after a failed check.

### macOS hangs right after the boot loader (Windows)

Stock QEMU on Windows Hypervisor Platform does not boot macOS: it stops right after OpenCore hands over to the macOS kernel. Orchard falls back to WHPX when `reims-vgpu` is missing and WSL 2 has no `/dev/kvm`, or when `WSM_HYPERVISOR=whpx` is set. `wsm status` then shows a `Whpx` backend. Set up QEMU in WSL 2 (and remove `WSM_HYPERVISOR=whpx` if you set it), or install `reims-vgpu`.

**Linux:** `/dev/kvm` must exist and be usable by your user. Enable virtualization in the firmware, make sure the `kvm_intel` or `kvm_amd` module is loaded, and add yourself to the group that owns `/dev/kvm` (usually `kvm`), then log out and back in:

```bash
ls -l /dev/kvm
sudo usermod -aG kvm "$USER"
```

### macOS restarts again and again on Linux

macOS reads the CPU's own clock (TSC). When Linux finds that clock unreliable, it keeps time by a slower timer, and KVM can no longer keep the clocks of the virtual CPUs together. macOS may then panic with `Non-monotonic time` and restart within seconds. `wsm doctor` warns about this. To check it yourself:

```bash
cat /sys/devices/system/clocksource/clocksource0/current_clocksource
```

`tsc` is right; `hpet` or `acpi_pm` is not. Update the PC's BIOS/UEFI, and remove `clocksource=` or `tsc=unstable` if you added one to the kernel command line. The developers of `reims-vgpu` found this problem and added a workaround to its macOS drivers on 2026-12-26. Its releases from 2026-12-28 on have it: run `wsm gpu install --download` again if yours is older. Orchard has not been tested on such a PC.

### macOS is suddenly gone on Linux

When your programs need more memory than the PC has, Linux ends one of them, and QEMU is often the largest. macOS then stops as if its power were cut, and what you had not saved in it is lost. `Last exit:` in `wsm status` says `Linux ended QEMU, most likely because this computer ran short of memory`. Close other programs before you start macOS again, or give it less memory with `wsm resources --memory <MiB>`. Orchard cannot tell this case from others when `systemd-oomd` ended QEMU instead of the kernel (`journalctl -u systemd-oomd` shows that), or on Windows with QEMU in WSL 2.

### The Apple SMC key is missing or wrong

The VM refuses to start and the error explains what is wrong with the key. `wsm doctor` shows the key status. See [The Apple SMC key](apple-smc-key.md).

### QEMU is missing

```text
QEMU binary '...' not found. Install QEMU (Windows: winget install SoftwareFreedomConservancy.QEMU; Linux: your distribution's qemu-system-x86 package) and run `wsm doctor`.
```

Orchard downloads do not include QEMU. On Windows, install the official QEMU for Windows build with `winget install SoftwareFreedomConservancy.QEMU` (or run the installer again without `-NoQemu`). Without `reims-vgpu`, also install QEMU inside WSL: `sudo apt install qemu-system-x86`. On Linux, install QEMU from your distribution; see the next section for the package names.

### `wsm install-os` fails with "Block node is read-only"

Fixed in v0.1.3. Older versions attached the recovery image read-only, which QEMU refuses for an IDE disk. Update Orchard and run `wsm install-os` again; the downloaded image is reused.


### UEFI firmware not found

On Windows, `wsm` uses the firmware that comes with QEMU for Windows: `C:\Program Files\qemu\share\edk2-x86_64-code.fd` and `edk2-i386-vars.fd` (or the same files next to a `qemu-system-x86_64.exe` on your `PATH`). Install QEMU to its default folder, or set `ovmf_code` and `ovmf_vars` in `wsm.toml`.

Linux releases use your distribution's QEMU and OVMF packages:

| Distribution | Command |
|---|---|
| Ubuntu, Debian | `sudo apt install qemu-system-x86 qemu-utils ovmf libxkbcommon-x11-0` |
| Fedora | `sudo dnf install qemu-system-x86 qemu-img edk2-ovmf libxkbcommon-x11` |
| Arch | `sudo pacman -S qemu-desktop edk2-ovmf libxkbcommon-x11` |
| openSUSE | `sudo zypper install qemu-x86 qemu-tools qemu-ovmf-x86_64` |

Orchard looks for a matching firmware code and variable store pair in these locations, in order:

- `/usr/share/OVMF/OVMF_CODE_4M.fd` and `OVMF_VARS_4M.fd`
- `/usr/share/OVMF/OVMF_CODE.fd` and `OVMF_VARS.fd`
- `/usr/share/edk2/ovmf/OVMF_CODE.fd` and `OVMF_VARS.fd`
- `/usr/share/edk2/x64/OVMF_CODE.4m.fd` and `OVMF_VARS.4m.fd`
- `/usr/share/edk2-ovmf/x64/OVMF_CODE.fd` and `OVMF_VARS.fd`
- `/usr/share/qemu/ovmf-x86_64-4m-code.bin` and `ovmf-x86_64-4m-vars.bin` (openSUSE)
- `/usr/share/qemu/ovmf-x86_64-code.bin` and `ovmf-x86_64-vars.bin` (openSUSE)

It keeps a private, writable copy of the variable store. If your distribution installs OVMF somewhere else, set `ovmf_code` and `ovmf_vars` in the `[vm]` section of `wsm.toml` to the firmware files (the variable store path must be writable). An error starting with `cannot create the UEFI variable store` means that path could not be created.

### The UEFI variable store was incomplete

The UEFI firmware rewrites its variable store from time to time. If QEMU is killed or the PC loses power in that moment, the store is left incomplete, and macOS may not start again. Orchard checks the store before each start and finishes what the firmware began. If the variables are lost, it creates an empty store: the macOS disk is not changed, but the startup disk chosen in macOS and its boot arguments have to be set again. The old file stays beside the new one as `OVMF_VARS.fd.broken`. The first line of `qemu.log` (see [Where things are](#where-things-are)) says what was done.

### Something else

Check `Last exit:` in `wsm status`, which shows QEMU's own last lines when it failed, and the end of `qemu.log` (see [Where things are](#where-things-are)). Then run `wsm vm-cmd` to print the exact QEMU command line Orchard uses.

## macOS is paused or slow to respond

When nothing uses macOS (no app windows, shells, running commands or WebDriver sessions), `wsmd` pauses the VM so it stops using host CPU. Commands that need macOS wake it automatically and print:

```text
Resuming paused macOS subsystem...
```

That is expected. A stopped VM prints `Starting macOS subsystem...` instead, followed by `Waiting for macOS to finish booting and sign in...` for up to three minutes. To free all of the VM's RAM, stop it with `wsm stop` or `wsm --shutdown`. The idle timings are `idle_pause_secs` and `idle_shutdown_secs` in `[vm]`; see [Advanced settings configuration](config.md).

You can also pause and resume by hand with `wsm pause` and `wsm resume`.

### macOS stands still because the drive is full

On Linux, and with QEMU in WSL 2, QEMU stops macOS when the drive that holds the macOS disk image has no space left. `wsm status` says so. Free some space on that drive: Orchard lets macOS go on where it was within about a minute, and macOS does not notice the failed write. A message on your desktop says so too when it happens (on Linux through `notify-send`). If you stop macOS instead, unsaved work is lost.

### macOS stands still because the hypervisor could not go on

KVM (Linux, WSL 2) or the Windows Hypervisor Platform can fail to run macOS any further. macOS then stands still for good, and `wsm status` says so. Run `wsm stop`, which closes QEMU at once because macOS can no longer shut down, then `wsm start`. Unsaved work is lost. If it happens again, run `wsm diagnostics`: the end of `qemu.log` in it says what the hypervisor reported.

### A Mac window stands still while an app is copied or starts

macOS can wait for its own writes to reach the disk. With reims-vgpu's nightly build of 2027-01-01 or later, `qemu.log` (see [Where things are](#where-things-are)) tells you whether that is the cause: each read, write or flush that took 100 ms or longer is noted there, at most three lines a minute, with the longest time. Look for lines like this one:

```text
disk 'MacHDD' was slow: 9 flushes took 100 ms or more, the longest 1520 ms
```

`MacHDD` is the macOS disk. If such lines appear while windows stand still, put the disk image on an internal SSD. Without them, the disk is not the cause. Other QEMU builds, including reims-vgpu's weekly release 2026-12-28, do not write these lines, so nothing in the log proves nothing there. This comes from reims-vgpu's source and documentation; Orchard has not been tried with that build yet.

### Shutting the PC down while macOS runs

When you shut down or restart the PC, or sign out, Orchard first asks macOS to shut down and gives it about 30 seconds. An unsaved document can hold macOS up, and is lost when the time is over, so save your work in Mac apps first. `wsm --shutdown` beforehand waits longer.

- **Windows** shows `Shutting macOS down safely` meanwhile. **Shut down anyway** cuts macOS's power.
- **Linux**: started from a desktop with systemd, `wsmd` asks systemd for 50 seconds. Started from a text console or over SSH, it gets the distribution's own limit: mostly 45 seconds or more, but only 10 on CachyOS, where macOS can still lose its power. Run `wsm --shutdown` first there.
- **Docker** waits 10 seconds by default. The `docker-compose.yml` in the repository sets 60 (`stop_grace_period`); with `docker stop`, use `docker stop -t 60`.

A `wsmd` that you started by hand with `wsm daemon` does the same when you press Ctrl+C. Do not close its window on Windows instead: Windows then ends `wsmd` after 5 seconds, and macOS only shuts down if orchard-agent answers in that time. When nothing can ask macOS to shut down, for example during its installation, its power is cut.

### `wsm stop` says that macOS did not shut down

`wsm stop` asks macOS to shut down and waits up to 90 seconds. These are its exit codes:

| Exit code | Meaning |
|---|---|
| 0 | macOS shut down, was already stopped, or you used `--force`. |
| 3 | macOS did not shut down, so QEMU was closed. Unsaved work may be lost. An unsaved document, a locked screen, Setup Assistant, the macOS installer or Recovery can hold a shutdown up. |
| 1 | The stop failed. If it says that QEMU's control socket did not answer, nothing could ask macOS to shut down, and it keeps running. Shut it down from its Apple menu, or cut its power with `wsm stop --force`. |

## orchard-agent is not responding

Most commands need `orchard-agent`, the helper inside macOS. Symptoms: `wsm status` shows `orchard-agent: not answering yet (macOS booting or signed out)`, or a command fails with `orchard-agent is not reachable at ...` or `macOS is not ready`.

1. **macOS is still booting or at the login screen.** Wait for startup, then run `wsm login`. The agent can answer while the screen is locked. Orchard uses the saved password only for the matching active account on a registered instance with a private keyboard connection. A custom configuration, `--qmp-addr` or a TCP monitor requires you to supply the password. If the screen cannot be verified or sign-in times out, check `wsm view`. Orchard never retries a password automatically.

   If you changed the account's password inside macOS, automatic login and Orchard's saved password still have the old one, and macOS stops at the login screen. Sign in with `wsm login --password <new>`. When macOS confirms the password, Orchard saves it and gives it to automatic login too. This works for the account Orchard created. If you signed in through `wsm view` instead, or use another account, run `wsm autologin --user <name> --password <new>`: that updates automatic login, and the saved password stays the old one until `wsm login` signs in with the new one.

   **Automatic login stopped working without a password change.** Once per macOS session, `wsmd` checks the automatic login of the account Orchard created. It writes back a missing password file, and the user name if macOS replaced the whole preferences file. It changes nothing if FileVault is on, or if automatic login looks turned off: with both parts gone, or only the user name, Orchard cannot tell a loss from your choice. Run `wsm autologin` to turn it on again. macOS is never restarted for this, so sign in once with `wsm login`.
2. **The agent was never installed.** Run `wsm agent bootstrap` and paste the printed command into Terminal in macOS (open the desktop with `wsm view`). The Command Line Tools must be installed first (`xcode-select --install`).
3. **The agent is out of date or stopped.** Run `wsm agent install` (same as `wsm update`). It compiles the agent that matches your `wsm` version inside macOS and restarts it. If the agent does not come back within 60 seconds, read `/tmp/orchard-agent.log` in macOS.
4. **Token mismatch.** The host and the agent share a token. If they disagree, commands fail with:

   ```text
   orchard-agent rejected this request: agent token mismatch. Run `wsm agent install` to re-sync it.
   ```

   Run `wsm agent install`.

`wsm agent status` shows the agent's version and what is keeping macOS busy.

## macOS permission prompts

macOS asks before an app may use certain folders or devices. In seamless mode these prompts can be hidden, because they are not part of the app window you are looking at. A command that waits on a hidden prompt looks like it hangs.

- **Host drives and your Desktop, Documents and Downloads folders.** After `wsm agent install`, macOS asks whether `orchard-agent` may use them. `wsm agent install` checks this and, if access is still pending, opens the macOS desktop for you with the message `Opening the macOS desktop: click Allow on each prompt`. Click **Allow** on each one. The agent is signed with a certificate created on your Mac, so macOS remembers these answers across agent updates. If something is still blocked, open `wsm view` and allow it, or go to **System Settings > Privacy & Security > Files and Folders** in macOS.
- **"Background Items Added".** macOS shows this notification when the agent's launch item is installed or changed. It is informational.
- **Local Network.** macOS 15 and later ask before a non-Apple program may connect to devices on the local network, which includes the host at `10.0.2.2`. Click **Allow** when macOS asks for `orchard-agent`. The agent routes its host connections through Apple's tools, but on macOS 26 those are refused too once you click **Don't Allow**, and connections to the host fail with `Couldn't connect to server`. To undo that, turn `orchard-agent` on in **System Settings > Privacy & Security > Local Network**. A program of your own that talks to the host may trigger the same prompt.
- **Safari automation.** WebDriver and `wsm mcp` need **Safari > Settings > Developer > Allow remote automation**.

When anything seems stuck, `wsm view` shows the whole macOS desktop, including any dialog waiting for you.

## App windows do not appear

1. **Is the agent online?** Run `wsm status`; see [above](#orchard-agent-is-not-responding).
2. **Does macOS see the window?** `wsm windows` lists every window the agent reports. If your app is not in the list, it has no window yet (still launching, or it opened a dialog elsewhere). Look with `wsm view`.
3. **Is the app installed, and under which name?** `wsm apps` lists installed apps with their bundle identifiers. `wsm run` accepts the name or the bundle identifier.
4. **Was the app built for Apple silicon only?** Orchard's macOS is an Intel Mac, and `wsm install` reports arm64-only apps with `... is Apple Silicon only ... and cannot run on x86_64 macOS`.
5. **Linux: menus are cut off at the window edge.** Your compositor lacks the protocol needed for menus as separate surfaces; see [Linux differences](gui-apps.md#linux-differences).

### A sign-in or setup window is missing

Reopen ChatGPT with the updated `wsm run ChatGPT --gui`. Orchard follows the browser, an app's own setup window or System Settings when a click opens a new window. If the window was already open before you updated, find its ID with `wsm windows` and attach to it using `wsm run --gui --window-id <ID> ChatGPT`. For a Mac privacy prompt, use `wsm view` and review the request in macOS.

For [Windows sign-in](interop.md#chatgpt-and-codex-sign-in), check `wsm browser` and `wsm agent status`. If the Mac browser opens instead, make sure localhost forwarding and host interop are enabled. An occupied return port or an unsupported link prevents handoff. Use `wsm browser macos` to return to the Mac browser.

## macOS windows stay black or the display freezes (reims-vgpu)

With `reims-vgpu`, a GPU driver that resets its Vulkan device ("device lost") leaves every macOS window black until QEMU restarts. This happens mostly on AMD (and some Intel) integrated graphics with little memory of their own. `wsmd` watches the QEMU log: after the first loss it restarts macOS on the GPU, and after a second loss within a day it switches to basic graphics (VMware SVGA) and records that in `gpu-fallback.json` in the data folder. A GPU below `reims-vgpu`'s floor (QEMU refuses to start) switches at once.

- `wsm gpu info` shows the switch and its reason.
- A newer reims-vgpu build can fix the cause. With macOS stopped, run `wsm gpu install --download`, then `wsm gpu reset`.
- To get GPU acceleration back, raise the integrated GPU's memory in the BIOS/UEFI ("UMA Frame Buffer Size" 2 GB or 4 GB on AMD, "DVMT Pre-Allocated" or "iGPU Memory" on Intel), then run `wsm gpu reset` and restart macOS (`wsm stop`, then any command).
- `[gpu] backend = "reims"` keeps the GPU regardless; `[gpu] backend = "basic"` never uses it. See [GPU acceleration](gpu.md#automatic-fallback-to-basic-graphics).

## Installing a package fails

- **`ERROR: package installer failed`** for a `.pkg`: package installs use `sudo -n`, which fails if your macOS account needs a password for `sudo`. Install it from the macOS desktop (`wsm view`) instead.
- **`ERROR: no .app or .pkg found inside archive`**: the `.dmg`, `.zip` or `.xip` does not contain an app or installer package at its top level (or one folder below).
- **`ERROR: failed to download ... from the host bridge (is wsmd running?)`**: macOS could not reach `wsmd`. Check `wsm status`.

## Port conflicts

Orchard uses these loopback ports on the host for the default instance:

| Port | Used for |
|---|---|
| 47900 | `wsmd` control plane |
| 47901 | `orchard-agent` (forwarded into macOS) |
| 47902 | Reserved (QEMU QMP is now a private socket, not a port) |
| 47905, 47906 | Host bridge: file transfers and the WebDAV share mounted as `/Volumes/Host` |
| 5900 | QEMU VNC display (read by Orchard's windows) |
| 4444 | Safari WebDriver |

Each additional instance gets its own block (47910-47916 for the second, and so on; VNC 5901, WebDriver 44441).

You usually do not need to do anything: before `wsmd` or the VM starts, `wsm` checks these ports, including the ranges Windows reserves for Hyper-V, WSL 2 and WinNAT, and moves a taken one to a free port 100 (or a multiple of 100) higher. It prints each move (`wsm: WebDriver (safaridriver) port 4444 is in use by another program; using 4544 (daemon.webdriver_port)`) and saves it in that instance's `wsm.toml`. See [Port preflight](networking.md#port-preflight). Port 4444 often clashes with a local Selenium Grid; after a move, WebDriver clients must use the new port (`wsm safari --webdriver` prints the URL).

To choose ports yourself, change them in the `[daemon]` section of that instance's `wsm.toml` (`control_addr`, `guest_agent_addr`, `qmp_addr`, `vnc_addr`, `webdriver_port`, `bridge_drops_port`, `bridge_webdav_port`) and run `wsm --shutdown` so the next command starts with the new ports. If `wsm` reports that no free port was found, this is the way out. To see the reserved ranges on Windows, run `netsh int ipv4 show excludedportrange protocol=tcp`.

Localhost forwarding of macOS servers to the host skips ports that are already in use on the host, so a server on such a port is not reachable from the host until you free the port.

## Report a problem

Open an issue at [github.com/ChristopherVR/wsm-rs/issues](https://github.com/ChristopherVR/wsm-rs/issues) with the output of `wsm --version`, `wsm doctor` and `wsm status`, plus the report from `wsm diagnostics` after reviewing it. Never include your Apple SMC key.
