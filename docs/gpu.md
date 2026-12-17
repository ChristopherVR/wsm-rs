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
   - `guest/`: reims-vgpu's macOS kexts (Graft, ReimsGraphics and RgfxGate) and their `set.toml`, each kext checked against its SHA-256.

   It then sets `qemu_binary` and `reims_rom` in the `[vm]` section of `wsm.toml`, and rebuilds the OpenCore boot image with the three kexts, keeping the Mac's identity (model, serial number, MLB, UUID and ROM), so macOS sees the same Mac. The previous image is kept beside it as `OpenCore.pre-reims.img`. RgfxGate installs the Metal driver inside macOS at the next boot; nothing needs installing in macOS by hand.
3. On Windows, if the macOS disk is inside WSL (`\\wsl.localhost\...`), copy it to a Windows folder and point `disk_image` at the copy: reims-vgpu runs on Windows, and reading the disk through WSL is slow.
4. Check with `wsm gpu info`, then `wsm start`.

`--from <dir>` and `--qemu <dir>` name a reims-vgpu source folder and QEMU folder elsewhere. `wsm gpu install --remove` undoes the install: basic graphics, and the boot image without the kexts.

When `[vm] reims_rom` points to an existing file and the graphics choice below is `reims-vgpu`, Orchard starts QEMU with the `reims-graphics-pci` device at the resolution set by `wsm resources --resolution`, and macOS gets Metal acceleration on your host's Vulkan GPU with a 60 Hz display. With more than one GPU, reims-vgpu uses the first discrete GPU. On Windows, Orchard runs macOS on WHPX when `reims-vgpu`, a Vulkan loader and WHPX are all present. `wsm doctor` reports `reims-vgpu: installed (<path>)` when the ROM is in the data directory.

### Low-latency video encoding

With a running macOS guest, run **wsm gpu encoder**. The updated orchard-agent asks VideoToolbox to encode one generated black frame as low-latency hardware H.264. It checks for a nonempty H.264 sample and times out if none arrives. The command does not start the guest, capture its screen or call Skydive. Older probes may confirm just session preparation; the command says when frames were not verified.

[reims-vgpu #285](https://github.com/steelbrain/reims-vgpu/pull/285) added a narrow upstream path for x86-64 macOS Tahoe with compatible NVIDIA NVENC hardware. The contributor measured encoded frames on macOS 26.7.3 (25G342) with a Windows NVIDIA driver. This change is on upstream master, not in the 2026-12-14 upstream release. Its result is not evidence that another macOS build or a Skydive session works. Use the probe to distinguish these cases without changing system settings.

With reims-vgpu, ordinary hardware H.264 and HEVC encoding works: screen recording, video export and VideoToolbox sessions that do not ask for low latency. Sessions that set `kVTVideoEncoderSpecification_EnableLowLatencyRateControl` fail with `kVTCouldNotFindVideoEncoderErr` (-12908) and `-12903`, and the log shows `AVFQTXENC_CreateInstance fails with error -12915, unsupported usage 1`. ChatGPT Skydive asks for such a session, so on the setup measured below it ended with **Connection lost**. Video calls and screen streaming apps that require low latency are affected the same way.

The earlier failure was observed on macOS 26.7.4 with reims-vgpu on an NVIDIA RTX 5080 (2026-12-17), without a verified working upstream interactive path:

- macOS's real-time H.264 encoder (AppleGVA's `Flow_Encoder0` and `Branch_Encoder0`) exists only for Intel Quick Sync, in its `VDENC` and `VME`/`PAK` variants. Before it starts, it checks that the video driver lists an Intel encode unit (encode function sub-ID `0x400`, or `0x40` with `0x80`) and an Intel processing unit (sub-ID `0x800`). If they are missing, it refuses the session without asking the driver.
- reims-vgpu presents the host GPU as an AMD Radeon in an iMac20,1. macOS drives normal encoding there through its AMD path (`Branch_Encoder1_AMD2`), which reims-vgpu implements. A real iMac20,1 also has Intel UHD 630 graphics, and that is what encodes in real time. Apple silicon Macs use Apple's media engine instead.
- When the two Intel units are added to the driver's capability list, macOS accepts the real-time flow and starts creating driver contexts. The upstream interactive NVENC path translates supported per-frame requests into host encoder calls. Orchard alone cannot add that capability to an older QEMU and guest driver pair.

Two other routes were ruled out:

- **A VideoToolbox encoder plug-in** in `/Library/Video/Plug-Ins` that accepts low-latency sessions and hands frames to the working hardware encoder. CoreMedia checks the code signature of every plug-in outside the sealed system volume. It requires Apple's anchor, or Apple's generic anchor with a `com.apple.` bundle identifier and an Apple certificate extension. The `figregistry_ignore_codesign` setting that skips the check is honoured only on Apple-internal builds, so no third-party encoder plug-in loads.
- **Patching the check in AppleGVA.** It runs inside `VTEncoderXPCService`, a platform binary under SIP, and the code lives in the signed dyld shared cache, so it cannot be patched in place.

To see AppleGVA's own reasons for a refused encoder session, run `defaults write com.apple.GVAEncoder gvaEncoderInfo YES` in macOS. It logs errors it otherwise keeps silent, such as `fail to create encoder data path`. Remove it with `defaults delete com.apple.GVAEncoder gvaEncoderInfo`.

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

**The GPU check.** `reims-vgpu` needs a GPU with Vulkan 1.3 and the `shaderInt64` feature (Intel Iris Xe, for example, lacks it; a GeForce GT 730 only has Vulkan 1.2). `wsmd` creates a Vulkan instance, lists every physical GPU (also on hybrid laptops whose driver answers with `VK_INCOMPLETE`), and passes when at least one real GPU meets both; a CPU renderer such as llvmpipe never does.

With `reims-vgpu` installed and basic graphics chosen, QEMU still runs `reims-vgpu`'s build and machine layout (it is the one that boots macOS on WHPX), only with a `vmware-svga` display adapter in place of `reims-graphics-pci`.

## Automatic fallback to basic graphics

Two `reims-vgpu` failures leave macOS without a picture, and neither fixes itself:

- **Device lost.** The GPU driver reset its Vulkan device. Every macOS window stays black until QEMU restarts. This happens mostly on AMD integrated graphics with 512 MB of memory of their own, and some Radeon cards.
- **Below the floor.** The GPU lacks what `reims-vgpu` needs, and QEMU exits right at start.

`wsmd` reads the QEMU log every 15 seconds while macOS runs with `reims-vgpu`. After the first device loss it restarts macOS, still on the GPU. After a second loss within 24 hours, or right away for a GPU below the floor, it switches to basic graphics and restarts macOS. The switch is recorded in `gpu-fallback.json` in the data folder and stays until you clear it:

```bash
wsm gpu info    # shows "basic (vmware-svga) ... automatic fallback after device-lost"
wsm gpu reset   # forget the fallback; the next start uses the GPU again
```

On AMD integrated graphics, more GPU memory usually stops the device losses: in the BIOS/UEFI set **UMA Frame Buffer Size** to 2 GB or 4 GB (often under AMD CBS > NBIO Common Options > GFX Configuration, or Advanced > Graphics). On Intel, raise **DVMT Pre-Allocated** or **iGPU Memory** if the BIOS offers it. Then run `wsm gpu reset`.

The log markers and the "restart once, then switch" rule come from [WSM](https://github.com/mxhm11cr/WSM) (Apache-2.0).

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

Worker thread counts come from `[gpu]` in `wsm.toml` (`shader_worker_threads`, `tile_worker_threads`). CI runs `wsm gpu bench` on every push. The README's [Benchmarks](https://github.com/ChristopherVR/wsm-rs#benchmarks) section has reference numbers; treat them as measurements of these code paths, not of macOS app performance.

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
