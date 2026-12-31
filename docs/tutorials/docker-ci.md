---
title: Docker and CI
parent: Tutorials
nav_order: 5
---

# Docker and CI

Orchard ships a `Dockerfile` and a `docker-compose.yml` that package its runtime for Linux hosts and CI runners. This page explains what the container is for, what it cannot do, and how to use it.

## What the container is, and what it is not

macOS needs a Darwin kernel, and a container shares the Linux kernel of its host. So a container **cannot** run macOS apps by itself, and Docker does not replace hardware virtualization. What the image does is package everything on the host side of Orchard:

- `wsm` and `wsmd` (the CLI and the background daemon),
- QEMU x86_64 and `qemu-img`,
- OVMF (EDK2) UEFI firmware,
- the Vulkan loader and Mesa Vulkan drivers,
- the Wayland, X11 and PipeWire client libraries the seamless app windows need.

The macOS VM still runs under KVM. The container needs the host's `/dev/kvm` passed in, and the host's display socket if you want macOS windows on your desktop.

| Use | Fits? |
|---|---|
| A reproducible Orchard runtime on a Linux host, without installing QEMU and OVMF system-wide | Yes |
| Linux CI runners with `/dev/kvm` (smoke tests, Safari WebDriver tests) | Yes |
| Seamless macOS windows from a container on a Linux desktop | Possible: pass in `/dev/kvm`, `/dev/dri` and the X11 or Wayland socket |
| Headless CI on Windows through Docker Desktop and WSL 2 | Only where WSL 2 exposes nested KVM (`/dev/kvm`); not verified by the project |
| Everyday use on a Windows desktop | No: run `wsm.exe` and `wsmd.exe` natively for native Win32 windows and the lowest latency |
| Running macOS without hardware virtualization | No |

## The image

The `Dockerfile` in the repository root is a two-stage build:

1. **Builder** (`rust:1.88-bookworm`): installs the X11, Wayland and xkbcommon development headers and runs `cargo build --locked --bin wsm --bin wsmd --release`. The `scripts/` folder is copied in because `wsm` embeds the in-guest agent sources.
2. **Runtime** (`debian:bookworm-slim`): installs `qemu-system-x86`, `qemu-utils`, `ovmf`, `libvulkan1`, `mesa-vulkan-drivers`, the Wayland/X11/xkbcommon client libraries and `pipewire`, and copies `wsm` and `wsmd` to `/usr/local/bin`.

The entry point is `wsm daemon` with `--headless` as the default argument. The image declares ports 47900 (control plane), 47901 (guest agent) and 4444 (Safari WebDriver); QMP is a socket inside the container, and volumes `/var/lib/wsm` and `/host-share`.

Each tagged release also builds this image and pushes it to the GitHub Container Registry as `ghcr.io/christophervr/orchard-wsm:<tag>` and `:latest`.

## Smoke test with Docker Compose

```bash
git clone https://github.com/ChristopherVR/wsm-rs.git
cd wsm-rs
docker compose up --build
```

The default service, `orchard-wsm`, runs `wsm daemon --simulator --headless`. The simulator is an in-process stand-in for macOS used for testing: it exercises the daemon and control plane but does not boot macOS, so it needs no devices and no macOS disk image. Use it to check that the image builds and the daemon starts. From a second terminal:

```bash
docker compose exec orchard-wsm wsm status
docker compose exec orchard-wsm wsm doctor
```

## Running a real macOS guest in the container

To boot real macOS you need, on a Linux host:

1. **KVM and the GPU**: uncomment the `devices` block in `docker-compose.yml`:

   ```yaml
   devices:
     - /dev/kvm:/dev/kvm   # hardware virtualization (KVM)
     - /dev/dri:/dev/dri   # GPU passthrough for Vulkan
   ```

   If you install `reims-vgpu` in the container, also pass `/dev/udmabuf` (the third, commented line of that block). Run `sudo modprobe udmabuf` on the host first: `docker compose up` fails when a listed device does not exist, which is why the line is optional.

2. **Remove `--simulator`** from `command`, leaving `["--headless"]`. `docker compose stop` then gives macOS up to 60 seconds to shut down (`stop_grace_period`). Without the compose file, use `docker stop -t 60`.
3. **The Apple SMC key**: the compose file passes `WSM_APPLE_SMC_KEY` from your shell environment into the container. Set it in your shell or in an `.env` file next to the compose file that you never commit. See [The Apple SMC key](../apple-smc-key.md).
4. **A provisioned macOS disk**: bring a disk image with macOS already installed, for example one you installed on a desktop with `wsm install-os`. The macOS installer is interactive, so installing from scratch inside a headless container is not practical.

### iPhone and iPad in the container

To give an iPhone or iPad to macOS from the container, pass the whole USB device tree and allow the container to open USB device nodes (character major 189). A single `--device /dev/bus/usb/001/005` is not enough: the phone gets a new node every time it re-enumerates (pairing, unlock), so the container must be allowed to open new ones.

```yaml
volumes:
  - /dev/bus/usb:/dev/bus/usb
device_cgroup_rules:
  - "c 189:* rmw"   # USB device nodes, including ones created after the container started
```

On the host, stop `usbmuxd` while macOS uses the phone (`sudo systemctl stop usbmuxd && sudo systemctl mask --runtime usbmuxd`), otherwise it holds the phone and QEMU cannot claim it. The container runs as `root`, so it needs no udev rule. See [iPhone and iPad](../devices.md#iphone-and-ipad).

### Where the container keeps its data

The compose file mounts a named volume `wsm-data` at `/var/lib/wsm` and your home folder at `/host-share`. Orchard does not use either path by default. Inside the container it runs as `root`, so:

| Item | Default path in the container |
|---|---|
| Configuration (`wsm.toml`) | `/root/.config/wsm/wsm.toml` |
| Data (disk image, firmware copies, logs) | `/root/.local/share/wsm/` |
| QEMU log | `/root/.local/share/wsm/logs/qemu.log` |

To keep the macOS disk across container rebuilds, either mount the volume at the default data path instead (for example `wsm-data:/root/.local/share/wsm`) or set the disk and firmware paths in `wsm.toml` to locations under `/var/lib/wsm`. `/host-share` is not special to Orchard either: the host bridge serves the container's file system, so that mount is reachable from macOS like any other path in the container.

### Showing macOS windows on your Linux desktop

The compose file mounts the X11 socket (`/tmp/.X11-unix`) and sets `DISPLAY`, `WAYLAND_DISPLAY` and `XDG_RUNTIME_DIR=/tmp/runtime-dir`. For X11, allow the container to connect (for example `xhost +local:` on the host) and run GUI commands in the container:

```bash
docker compose exec orchard-wsm wsm run Safari
```

The compose file does not mount a Wayland socket. To use Wayland, add a volume that puts your compositor's socket where the container expects it, for example:

```yaml
volumes:
  - ${XDG_RUNTIME_DIR}/${WAYLAND_DISPLAY}:/tmp/runtime-dir/${WAYLAND_DISPLAY}
```

### Ports

`docker-compose.yml` publishes `127.0.0.1:47900` and `127.0.0.1:4444` on the host. Be aware that inside the container `wsmd` listens on `127.0.0.1:47900`, and QEMU forwards WebDriver on `127.0.0.1:4444`, both loopback addresses of the container. Docker's port publishing does not reach services bound to the container's loopback interface, so with the default configuration those published ports are not reachable from the host. Run `wsm` commands, and WebDriver tests, inside the container with `docker compose exec`, or in another container that shares its network namespace.

## Orchard's own CI

The project's [CI workflow](https://github.com/ChristopherVR/wsm-rs/blob/main/.github/workflows/ci.yml) runs on every push and pull request, on `windows-latest` and `ubuntu-latest`. It runs style checks, `cargo test --workspace`, `cargo clippy`, release builds, `wsm doctor` and `wsm gpu bench`. These hosted runners do not boot macOS.

Both hosts run the release CLI against a simulated guest in all 12 languages. The tests check that help stays local, status leaves a paused guest alone, and startup resumes it before contacting the agent. They also cover older agents and app restoration errors. Linux opens a detached app window on a private X11 display and checks that its menu follows the window even when no new pixels arrive.

After building the workspace in release mode, run `python scripts/test-cli.py target/release/wsm.exe` on Windows or `python3 scripts/test-cli.py target/release/wsm` on Linux. The Linux test needs the viewer libraries, Xvfb, xauth and xdotool.

## Using Orchard in your CI

What a pipeline can do depends on the runner:

- **Any runner:** build and run `wsm doctor`, `wsm gpu bench`, and `wsm install <package> --inspect-only` (inspects `.dmg`/`.pkg`/`.app` files on the host without macOS).
- **A runner with hardware virtualization** (a self-hosted Linux machine with `/dev/kvm`, or a Windows machine with KVM in WSL 2 or `reims-vgpu`): boot a provisioned macOS disk and run real Safari tests against `http://127.0.0.1:4444`, as described in [Safari and WebDriver testing](safari-webdriver.md#running-tests-in-ci).

For real macOS in CI, provision the disk once and keep it on the runner (or in a cache you control). Downloading and installing macOS on every run takes far too long. Store the SMC key as a CI secret and expose it as `WSM_APPLE_SMC_KEY`; never commit it.

## Related

- [Install Orchard on Linux hosts](../install/linux-hosts.md)
- [GPU acceleration](../gpu.md)
- [Troubleshooting](../troubleshooting.md)
