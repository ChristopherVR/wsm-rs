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

`reims-vgpu` is not part of Orchard and is installed separately (see [Third-party notices](legal.md)). Orchard looks for it in its data directory:

| Host | Location |
|---|---|
| Windows | `%LOCALAPPDATA%\wsm-rs\wsm\data\runtime\reims-vgpu\` |
| Linux | `~/.local/share/wsm/runtime/reims-vgpu/` |

The folder holds `firmware/ReimsGraphics.rom` and the `reims-vgpu` build of QEMU in `qemu/bin/`. When the ROM is there, a newly generated configuration sets `reims_rom` in the `[vm]` section of `wsm.toml` to it, and Orchard prefers that QEMU build. You can also set `reims_rom` yourself to a ROM file elsewhere. `wsm doctor` reports `READY` when the ROM is in the data directory and the QEMU binary Orchard found is the `reims-vgpu` build.

Whenever `[vm] reims_rom` points to an existing file, Orchard starts QEMU with the `reims-graphics-pci` device at the resolution set by `wsm resources --resolution`, and macOS gets Metal acceleration on your host's Vulkan GPU with a 60 Hz display. The README lists GPU-accelerated Safari, Zed and VS Code in this mode. On Windows, Orchard prefers running macOS on WHPX when `reims-vgpu`, a Vulkan loader and WHPX are all present.

## Without reims-vgpu (the default)

Without `reims-vgpu`, QEMU gives macOS a `vmware-svga` display adapter with 256 MB of video memory. macOS has no Metal acceleration on it, so apps that need Metal may run slowly or refuse to start, and heavy UI animation costs CPU time. `wsm doctor` reports this as:

```text
  reims-vgpu Metal3:  FALLBACK (vmware-svga) (ReimsGraphics.rom not installed)
```

Some things help on a software-rendered display:

- `wsm trim` turns off background macOS services and Spotlight indexing.
- For the iOS Simulator, `wsm sim-tune` (also run automatically by `wsm ios boot`) removes the device bezel and reduces motion and transparency. See [Run the iOS Simulator](tutorials/ios-simulator.md).
- A lower display resolution (`wsm resources --resolution 1600x900`, then `wsm --shutdown`) means fewer pixels to draw and transfer.

On Windows, if `reims-vgpu` is not installed, Orchard runs QEMU inside WSL 2 with KVM (and `reims-vgpu` is never used in that mode). Stock QEMU on Windows Hypervisor Platform does not boot macOS, so WSL 2 is the way to run macOS without `reims-vgpu`. The environment variable `WSM_HYPERVISOR=wsl` or `WSM_HYPERVISOR=whpx` overrides the choice.

## Check your setup

![wsm gpu info](media/gpu-info.png)

```bash
wsm doctor     # hypervisor, Vulkan loader, reims-vgpu status, QEMU
wsm gpu info   # Vulkan loader only
```

`wsm gpu info` prints:

```text
=== WSM-RS Metal-to-Vulkan vGPU Probe ===
  Vulkan Loader:     vulkan-1.dll
  Loader Found:      true
  Instance API Ver:  1.4.341
  HW Accel Ready:    true
```

It loads the Vulkan loader (`vulkan-1.dll` on Windows, `libvulkan.so.1` on Linux) and asks for the instance API version. "HW Accel Ready" only means the loader loaded; it does not enumerate GPUs or check a driver. A missing loader usually means the GPU driver is not installed or (on Linux) the `libvulkan1` / `vulkan-loader` package is missing.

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
| Host drawing of Orchard windows | Direct3D 11 + DirectComposition (Windows), `wl_shm` / `softbuffer` (Linux) |
| `wsm-gpu` MSL to SPIR-V step | Reflection and module skeleton only; shader bodies are not translated |
| `wsm gpu info` | Checks the Vulkan loader, not a specific GPU |
| `wsm gpu bench` | Host-side micro-benchmark, no GPU work |
