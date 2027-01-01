---
title: How Orchard works
nav_order: 20.5
---

# How Orchard works

`wsm` sends commands to `wsmd` on the host. Inside macOS, `orchard-agent` launches apps, reports their windows and mounts host drives. The host compositor presents each app alongside your other windows.

```mermaid
flowchart TB
    subgraph Host["Windows or Linux"]
        CLI["wsm"] -->|JSON-line RPC| Daemon["wsmd"]
        Daemon --> Runtime["QEMU with KVM or WHPX"]
        Daemon --> Windows["Win32, Wayland or X11"]
        Daemon --> Bridge["Files, clipboard and shortcuts"]
    end
    subgraph Guest["macOS"]
        Agent["orchard-agent"] <--> Apps["Safari, Terminal and other apps"]
        Driver["safaridriver"] --> Apps
    end
    Daemon <-->|WSM1| Agent
    CLI -.->|WebDriver on port 4444| Driver
    classDef host fill:#241d57,stroke:#afa2ff,color:#fff9ed
    classDef guest fill:#541c48,stroke:#ff91a1,color:#fff9ed
    class CLI,Daemon,Runtime,Windows,Bridge host
    class Agent,Apps,Driver guest
```

The display pipeline uses 64 × 64 tiles, CRC32 change detection and LZ4 compression. Optional `reims-vgpu` provides Metal 3 acceleration through Vulkan. See [GPU architecture](gpu.md) for details.

For what each part does in everyday use, see [What is Orchard?](about.md#how-it-works). The source folders are listed in [Contributing](contributing.md#repository-layout).
