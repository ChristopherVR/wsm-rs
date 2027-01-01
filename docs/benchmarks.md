---
title: Benchmarks
nav_order: 21
---

# Benchmarks

Measured with `cargo build --release` on Windows 11 Pro N (AMD Ryzen 7 9800X3D, 16 logical CPUs, WHPX Ready, NVIDIA GeForce RTX 5080, Vulkan 1.4.341).

> **Note:** These are **host-side micro-benchmarks** of Orchard's own code paths using synthetic frames and the simulator backend. They are not end-to-end macOS app performance numbers. The MSL -> SPIR-V row measures the shader reflection and SPIR-V module scaffolding stage only; Metal shader execution in the guest is handled by `reims-vgpu`.

## Packages and frames: `wsm bench-apps`

Real `.dmg` files are inspected on the host; app launches and frames run on the in-process simulator, so the launch and FPS rows measure Orchard's own pipeline, not real macOS apps.

| Metric | Result |
|---|---|
| **Real macOS Packages Verified** | `Alacritty-v0.17.0.dmg` (5.85 MiB), `Rectangle2.0.5.dmg` (4.71 MiB), `Stats.dmg` (8.42 MiB) - all UDIF `koly` trailers VALID |
| **Total Package Inspection Time** | **0.50 ms** |
| **Install Dispatch Time** | **0.20 ms** |
| **Multi-App Launch (Safari + 3 Apps, simulated guest)** | **118.94 ms** (4 simulated windows) |
| **Multi-Window Frame Throughput** | **480 frames (1280x800) in 200.27 ms -> 2,397 aggregate FPS** |
| **Wire Bandwidth Reduction** | **1,875.00 MiB raw -> 3.36 MiB LZ4 + dirty-tile (558.7x reduction)** |

## Shaders and tiles: `wsm gpu bench`

| Workload | Threads | Cold / Full | Warm / Dirty Update | Bandwidth Saved |
|---|---|---|---|---|
| **MSL -> SPIR-V 1.5 (512 shaders)** | 8 (`rayon`) | **0.72 ms** (~713k shaders/sec) | **0.05 ms** (SHA-256 cache) | - |
| **1080p Surface (510 tiles, 7.91 MiB)** | 16 (`rayon`) | **1.14 ms** | **0.13 ms diff + 0.22 ms LZ4** | **96.4%** (2,461 B wire) |
| **4K Surface (2040 tiles, 31.64 MiB)** | 16 (`rayon`) | **3.21 ms** | **0.47 ms diff + 0.28 ms LZ4** | **99.1%** (2,461 B wire) |

What `wsm gpu bench` does and does not measure is explained in [GPU acceleration](gpu.md#benchmark-wsm-gpu-bench).
