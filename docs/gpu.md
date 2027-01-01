---
title: GPU acceleration
nav_order: 11
---

# GPU acceleration

This page explains what graphics acceleration macOS gets under Orchard, what depends on optional third-party software, and what `wsm gpu` measures. In short: Metal acceleration inside macOS exists only when the separately installed `reims-vgpu` QEMU device is present. Without it, macOS runs on a basic emulated display adapter with no Metal acceleration.

## Two separate things

Orchard involves the GPU in two different places, and it helps to keep them apart:

1. **Inside macOS (the guest).** macOS apps use Metal. For Metal to run on your real GPU, QEMU needs a virtual GPU device that macOS has a driver for and that forwards the work to the host. Orchard does not ship one. It uses `reims-vgpu`, a third-party QEMU device, when you have installed it.
2. **On the host.** Orchard's own windows (the seamless app windows and `wsm view`) receive macOS's screen from QEMU over a loopback VNC connection and draw it on the host: Direct3D 11 and DirectComposition on Windows, `wl_shm` or `softbuffer` on Linux. This works the same with or without `reims-vgpu`.

## With reims-vgpu

`reims-vgpu` is not part of Orchard and is installed separately (see [Third-party notices](legal.md)). It runs macOS's Metal on any host GPU with a Vulkan 1.3 driver (NVIDIA, AMD or Intel), on Windows through the Windows Hypervisor Platform (WHPX) and on Linux through KVM, for macOS 26.4 and later. Its macOS drivers also give VideoToolbox a hardware H.264 and HEVC decoder and encoder on the host GPU (NVENC and NVDEC on NVIDIA, VA-API elsewhere), which apps that stream or record the screen need.

### Install

The short way, on Windows or Linux (x86_64): stop macOS with `wsm shutdown`, then run

```sh
wsm gpu install --download
```

It downloads a ready-built release from [reims-vgpu's release page](https://github.com/steelbrain/reims-vgpu/releases) (about 420 MB; 4 GB of free space needed while it installs), checks it against the SHA-256 GitHub lists, and installs it as described in step 2 below. It takes the newest weekly release, or the newest nightly build when the weekly one has no [low-latency encoder](#low-latency-video-encoding). Add `--nightly` for the newest nightly build, which has newer fixes and less testing. Run the command again to update. On Windows, the [Windows Hypervisor Platform](https://learn.microsoft.com/virtualization/api/) feature must be on; the command says how to turn it on. The Linux build needs glibc 2.39 or later (Ubuntu 24.04, Debian 13); releases before 2026-12-28 need 2.41.

To build reims-vgpu yourself instead:

1. Install reims-vgpu with its own installer ([reims-vgpu.com/docs](https://reims-vgpu.com/docs/)). It clones its source into `reims-vgpu` in your home folder and builds its QEMU into `~/.local/share/reims-ctl/qemu/` (on Windows, in your user folder's `.local\share`). On Windows it also turns on the Windows Hypervisor Platform, which needs a restart.
2. Stop macOS (`wsm shutdown`), then run:

   ```sh
   wsm gpu install
   ```

   It copies what Orchard needs from that install into Orchard's data directory, so updating reims-vgpu never changes a VM that is running:

   | Host | Location |
   |---|---|
   | Windows | `%LOCALAPPDATA%\wsm-rs\wsm\data\runtime\reims-vgpu\` |
   | Linux | `~/.local/share/wsm/runtime/reims-vgpu/` |

   - `qemu/`: reims-vgpu's QEMU, checked for the `reims-graphics-pci` device.
   - `firmware/ReimsGraphics.rom`: the device's option ROM.
   - `guest/`: reims-vgpu's macOS kexts (Graft, ReimsGraphics and RgfxGate) and their `set.toml`, each kext checked against its SHA-256. The drivers for reims-vgpu's virtual Wi-Fi card are left out, because Orchard's Mac has no such card.

   It then sets `qemu_binary` and `reims_rom` in the `[vm]` section of `wsm.toml`, and rebuilds the OpenCore boot image with the three kexts, keeping the Mac's identity (model, serial number, MLB, UUID and ROM), so macOS sees the same Mac. The previous image is kept beside it as `OpenCore.pre-reims.img`. RgfxGate installs the Metal driver inside macOS at the next boot; nothing needs installing in macOS by hand.
3. On Windows, if the macOS disk is inside WSL (`\\wsl.localhost\...`), copy it to a Windows folder and point `disk_image` at the copy: reims-vgpu runs on Windows, and reading the disk through WSL is slow.
4. Check with `wsm gpu info`, then `wsm start`.

On Linux, reims-vgpu needs kernel 7.2 or newer: its QEMU refuses older ones, where large guest memory pages reach the GPU malformed. There the GPU check fails, so `auto` starts macOS with basic graphics; `backend = "reims"` still forces the GPU. It also needs `/dev/udmabuf` open for your user: see [Install on Linux hosts](install/linux-hosts.md#for-gpu-acceleration-reims-vgpu).

`--from <dir>` and `--qemu <dir>` name a reims-vgpu source folder and QEMU folder elsewhere. `--from` also takes an unpacked release, whose QEMU is used unless `--qemu` names another. Run the command again after each update of reims-vgpu: the QEMU and the macOS drivers must come from the same version. `wsm gpu install --remove` undoes the install: basic graphics, and the boot image without the kexts.

When `[vm] reims_rom` points to an existing file and the graphics choice below is `reims-vgpu`, Orchard starts QEMU with the `reims-graphics-pci` device at the resolution set by `wsm resources --resolution`, and macOS gets Metal acceleration on your host's Vulkan GPU with a 60 Hz display. With more than one GPU, reims-vgpu uses the first discrete GPU. On Windows, Orchard runs macOS on WHPX when `reims-vgpu`, a Vulkan loader and WHPX are all present. `wsm doctor` reports `reims-vgpu: installed (<path>)` when the ROM is in the data directory.

### Low-latency video encoding

Apps that stream the screen live, such as ChatGPT Skydive and video calls, open a low-latency H.264 session in VideoToolbox (`kVTVideoEncoderSpecification_EnableLowLatencyRateControl`). macOS gets a hardware encoder for it when all of these are true:

| Needed | Why |
|---|---|
| A host GPU that can encode it | **NVIDIA:** through NVENC. **AMD and Intel on Windows:** through the GPU driver's own encoder, if it passes a trial that reims-vgpu runs when macOS starts. reims-vgpu measured this on an Intel UHD 630; no AMD GPU was tried on Windows. **AMD and Intel on Linux:** through VA-API, unless the driver was built without H.264. AMD and Intel need reims-vgpu from 2026-12-28 or later. |
| reims-vgpu from 2026-12-17 or later | [reims-vgpu #285](https://github.com/steelbrain/reims-vgpu/pull/285) added the encoder, and a follow-up opened it to every macOS 26 build. The 2026-12-14 weekly release does not have it. `wsm gpu install --download` picks a release that does. |
| macOS 12 or later in the VM | reims-vgpu from 2026-12-28 offers it from macOS 12 on, older ones only to macOS 26. macOS 11 refuses such a session. |

`wsm gpu info` shows a `Low-latency video` line that says what is known about the first two. To test the encoder itself, start macOS and run:

```sh
wsm gpu encoder
```

orchard-agent asks VideoToolbox to encode one generated black frame as low-latency hardware H.264, and checks for a nonempty sample. It does not capture the screen or call Skydive. On Windows with an AMD or Intel GPU, the trial can finish after macOS has read the list of encoders: if the test fails after the first start, restart macOS once and test again.

**What has been tested.** The reims-vgpu contributor measured 1,800 of 1,800 frames encoded at 1024x576 (the size Skydive uses) on macOS 26.7.3 with a Windows NVIDIA driver. In Orchard, on macOS 26.7.5 with a GeForce RTX 5080 on Windows, a test program opened the session Skydive opens (1024x576, hardware, low latency). It encoded 300 of 300 generated frames, and 279 frames of a 20-second live screen capture, and every frame decoded again without errors. A signed-in Skydive session also ran on that setup. Orchard shares the Windows desktop with it as described in [ChatGPT Skydive on Windows](tutorials/chatgpt-skydive.md).

#### Set up ChatGPT Skydive

Follow [ChatGPT Skydive on Windows](tutorials/chatgpt-skydive.md). It covers the encoder, permissions, sharing your Windows desktop and its limits.

#### If it still fails

Without the encoder, `VTCompressionSessionCreate` returns `-12903` or `-12908`, and Skydive ends with **Connection lost** or keeps retrying. Skydive falls back to ordinary hardware encoding only on `-12908`, and macOS 26 returns `-12903`, so it does not recover by itself ([reims-vgpu #289](https://github.com/steelbrain/reims-vgpu/issues/289)).

To see AppleGVA's own reasons for a refused session, run `defaults write com.apple.GVAEncoder gvaEncoderInfo YES` in macOS. It logs errors it otherwise keeps silent, such as `fail to create encoder data path`. Remove it with `defaults delete com.apple.GVAEncoder gvaEncoderInfo`.

Orchard cannot supply this encoder without reims-vgpu. CoreMedia loads VideoToolbox plug-ins from `/Library/Video/Plug-Ins` only with Apple's signature, and AppleGVA's own check runs in a platform binary under SIP.

### Offline check of a proposed Reims lab

The repository script `python scripts/check-reims-lab.py --help` checks a pre-staged **Windows x64** release without downloading, unpacking, running or installing it. Give it the exact release tag, full commit, original ZIP and an archive SHA-256 obtained independently from the upstream release. It checks every staged file against the pinned ZIP, including QEMU, the ROM and the paired x86-64 guest drivers. A checksum copied from inside the bundle is not an independent pin.

Supply a dedicated lab root, an explicit lab configuration, and **each** active config and shared state root on that machine. The check rejects path and daemon port collisions against those inputs. It rejects a boot-image path that would fall back to the global OpenCore image. The main and work disks must pass a strict standalone QCOW2 v3 header check: no backing filename, external data file or unrecognized features/extensions. This inspects header references only, not image integrity, unlisted state or all future VM writes. It does not prove the list of active configs is complete, protect from changes after the check, or make `wsm gpu install` isolated. Use it only as a read-only preflight on a stationary lab plan, not as permission to install or start a guest.

## Which graphics macOS gets

`[gpu] backend` in `wsm.toml` decides, every time the VM starts:

| `backend` | macOS gets |
|---|---|
| `auto` (default) | `reims-vgpu` when it is installed, a host GPU passes the check below, and no [automatic fallback](#automatic-fallback-to-basic-graphics) is recorded. Basic graphics otherwise. |
| `reims` | `reims-vgpu` whenever it is installed, even when the check fails or a fallback is recorded. |
| `basic` | Basic graphics (VMware SVGA), never the host GPU. |

**The GPU check.** `reims-vgpu` needs a GPU with Vulkan 1.3 and the `shaderInt64` feature (Intel Iris Xe, for example, lacks it; a GeForce GT 730 only has Vulkan 1.2). `wsmd` creates a Vulkan instance, lists every physical GPU (also on hybrid laptops whose driver answers with `VK_INCOMPLETE`), and passes when at least one real GPU meets both; a CPU renderer such as llvmpipe never does. On Linux it also fails on a kernel older than 7.2.

On Linux, your user must also be able to open the GPU's render node (`/dev/dri/renderD128`). Sitting at the PC, most distributions allow it. Over SSH, or on others, the driver finds no GPU, or only the CPU renderer, and `wsm doctor` and `wsm gpu info` name the group to join, usually `render`:

```sh
sudo usermod -aG render $USER
```

Then sign out and in again.

With `reims-vgpu` installed and basic graphics chosen, QEMU still runs `reims-vgpu`'s build and machine layout (it is the one that boots macOS on WHPX), only with a `vmware-svga` display adapter in place of `reims-graphics-pci`.

### Check that the GPU works correctly

A GPU driver that computes or decodes wrongly shows no error, only a wrong picture. `wsm diagnostics` therefore runs the check in reims-vgpu's QEMU (from 2026-12-28 on), some thirty small tests with known answers, including H.264 and HEVC decoding, and puts the result in its report. It needs no VM, can run beside one, and takes some seconds. A slow driver that has not cached its shaders yet can need more, and the check is stopped after 90 seconds. The first line of the result names the tests that had no time left.

## Automatic fallback to basic graphics

Two `reims-vgpu` failures leave macOS without a picture, and neither fixes itself:

- **Device lost.** The GPU driver reset its Vulkan device. Every macOS window stays black until QEMU restarts. This happens mostly on AMD integrated graphics with 512 MB of memory of their own, and some Radeon cards.
- **Below the floor.** The GPU lacks what `reims-vgpu` needs, and QEMU exits right at start.

`wsmd` reads the QEMU log every 15 seconds while macOS runs with `reims-vgpu`. After the first device loss it restarts macOS, still on the GPU. After a second loss within 24 hours, or right away for a GPU below the floor, it switches to basic graphics and restarts macOS. The switch is recorded in `gpu-fallback.json` in the data folder and stays until you clear it:

```bash
wsm gpu info    # shows "basic (vmware-svga) ... automatic fallback after device-lost"
wsm gpu reset   # forget the fallback; the next start uses the GPU again
```

On AMD integrated graphics, more GPU memory usually stops the device losses: in the BIOS/UEFI set **UMA Frame Buffer Size** to 2 GB or 4 GB (often under AMD CBS > NBIO Common Options > GFX Configuration, or Advanced > Graphics). Newer reims-vgpu builds also fix some of these losses: with macOS stopped, run `wsm gpu install --download` to get the latest one. On Intel, raise **DVMT Pre-Allocated** or **iGPU Memory** if the BIOS offers it. Then run `wsm gpu reset`.

The log markers and the "restart once, then switch" rule come from [WSM](https://github.com/mxhm11cr/WSM) (Apache-2.0).

## After a graphics driver update

QEMU keeps the graphics driver it started with. If you update the driver of your PC while macOS runs or is paused, heavy GPU work in Mac apps can fail until macOS starts again. `reims-vgpu` releases of 2026-12-28 and later notice this when it first fails. `wsm status` and `wsm gpu info` then say so. Run `wsm stop`, then `wsm start`.

## Without reims-vgpu (the default)

Without `reims-vgpu` (or with basic graphics chosen), QEMU gives macOS a `vmware-svga` display adapter with 256 MB of video memory. macOS has no Metal acceleration on it, so apps that need Metal may run slowly or refuse to start, and heavy UI animation costs CPU time. `wsm doctor` reports this as:

```text
  reims-vgpu:         not installed (ReimsGraphics.rom missing)
  Graphics:           basic (vmware-svga) ([gpu] backend = "auto": reims-vgpu is not installed (or the VM runs in WSL2))
```

Some things help on a software-rendered display:

- `wsm trim` turns off background macOS services and Spotlight indexing.
- For the iOS Simulator, `wsm sim-tune` (also run automatically by `wsm ios boot`) removes the device bezel and reduces motion and transparency. See [Run the iOS Simulator](tutorials/ios-simulator.md).
- A lower display resolution (`wsm resources --resolution 1600x900`, then `wsm --shutdown`) means fewer pixels to draw and transfer.

On Windows, if `reims-vgpu` is not installed, Orchard runs QEMU inside WSL 2 with KVM (and `reims-vgpu` is never used in that mode). Stock QEMU on Windows Hypervisor Platform does not boot macOS, so WSL 2 is the way to run macOS without `reims-vgpu`. The environment variable `WSM_HYPERVISOR=wsl` or `WSM_HYPERVISOR=whpx` overrides the choice.

Without reims-vgpu, macOS in Orchard draws without a GPU, so apps that sample the screen under the pointer (Digital Color Meter, Magnifier) crash macOS's window server, which signs you out. orchard-agent quits them as soon as they start on a Mac without a GPU. With an older agent, hold Shift while you sign in if you are signed out repeatedly: macOS then skips reopening the apps from your last session.

## Check your setup

![wsm gpu info](media/gpu-info.png)

```bash
wsm doctor     # hypervisor, GPU check, reims-vgpu, graphics choice, QEMU
wsm gpu info   # every GPU Vulkan reports, the GPU check, and the graphics choice
```

`wsm gpu info` prints:

```text
=== Orchard host GPU check ===
  Vulkan loader:     vulkan-1.dll [found]
  Instance API:      1.4.341
  GPU 0*:            NVIDIA GeForce RTX 5080 (NVIDIA, discrete, id 10de:2c02)
                     Vulkan 1.4.351, driver 617.14.0.0, shaderInt64 yes, reims-vgpu floor OK
  GPU 1 :            AMD Radeon(TM) Graphics (AMD, integrated, id 1002:13c0)
                     Vulkan 1.3.302, driver 2.0.331, shaderInt64 yes, reims-vgpu floor OK
  GPU check:         PASS (Vulkan 1.3 + shaderInt64)
  Graphics:           reims-vgpu (GPU acceleration) ([gpu] backend = "auto": GPU check passed)
```

It loads the Vulkan loader (`vulkan-1.dll` on Windows, `libvulkan.so.1` on Linux) without linking against it, creates an instance, and reads each physical GPU's name, vendor, type, Vulkan version, driver version and `shaderInt64`. The `*` marks the GPU `reims-vgpu` most likely uses (the first discrete GPU). A failed check names the reason, for example `FAIL: Intel(R) Iris(R) Xe Graphics (Intel): no shaderInt64`. A missing loader usually means the GPU driver is not installed or (on Linux) the `libvulkan1` / `vulkan-loader` package is missing.

## Benchmark: `wsm gpu bench`

```bash
wsm gpu bench
wsm gpu bench --shaders 512 --width 3840 --height 2160
```

| Option | Default |
|---|---|
| `--shaders <N>` | 256 |
| `--width <W>` | 1920 |
| `--height <H>` | 1080 |

`wsm gpu bench` is a host-side micro-benchmark of Orchard's own code in the `wsm-gpu` crate. It does not touch macOS or `reims-vgpu`, and it does not use the GPU. It measures:

- **MSL to SPIR-V on a `rayon` worker pool, with a SHA-256 cache.** Be aware of what this step does: it reads the bindings and entry point of Metal Shading Language source and writes a valid SPIR-V 1.5 module with that entry point and those bindings, but the shader body is **not translated**. The resulting function is empty. It is scaffolding for pipeline layout, not a working Metal-to-Vulkan compiler. Metal shaders that macOS apps run are executed by `reims-vgpu`, not by this code.
- **64x64 dirty-tile diffing plus LZ4 framing** of a synthetic frame at the chosen size, with a simulated 5% change. This is the same tile engine Orchard uses to cut host and guest bandwidth.

Worker thread counts come from `[gpu]` in `wsm.toml` (`shader_worker_threads`, `tile_worker_threads`). CI runs `wsm gpu bench` on every push. [Benchmarks](benchmarks.md) has reference numbers; treat them as measurements of these code paths, not of macOS app performance.

For package inspection and Orchard's frame pipeline there is also `wsm bench-apps [dir] [--frames N]`. It inspects real `.dmg`/`.pkg`/`.app` files on the host, but app launches and frames run on an in-process simulator, not in real macOS.

## Summary

| | Status |
|---|---|
| Metal acceleration in macOS | Only with the third-party `reims-vgpu` device installed |
| Default display adapter | `vmware-svga`, no Metal acceleration |
| Graphics choice | `[gpu] backend`: `auto` (GPU check + automatic fallback), `reims`, `basic` |
| Host drawing of Orchard windows | Direct3D 11 + DirectComposition (Windows), `wl_shm` / `softbuffer` (Linux) |
| `wsm-gpu` MSL to SPIR-V step | Reflection and module skeleton only; shader bodies are not translated |
| `wsm gpu info` | Checks the Vulkan loader, not a specific GPU |
| `wsm gpu bench` | Host-side micro-benchmark, no GPU work |
