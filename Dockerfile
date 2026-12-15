# Multi-stage Dockerfile for Orchard (wsm-rs) macOS Subsystem on Linux / CI (KVM + Vulkan + Wayland/X11)
FROM rust:1.88-bookworm AS builder

# Headers for the Linux viewer (winit / softbuffer / arboard on Wayland + X11)
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev libxrandr-dev \
    libxi-dev libx11-xcb-dev libxcb1-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# `wsm` embeds the in-guest agent sources (orchard-agent.swift, install-agent.sh, wsmhost.py)
COPY scripts ./scripts
# `wsm-hypervisor` embeds the Linux USB udev rule (packaging/linux/99-orchard-usb.rules)
COPY packaging ./packaging

RUN cargo build --locked --bin wsm --bin wsmd --release

FROM debian:bookworm-slim AS runtime

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    qemu-system-x86 \
    qemu-utils \
    ovmf \
    libvulkan1 \
    mesa-vulkan-drivers \
    libwayland-client0 \
    libx11-6 \
    libx11-xcb1 \
    libxkbcommon0 \
    libxkbcommon-x11-0 \
    libxcursor1 \
    libxrandr2 \
    libxi6 \
    pipewire \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /src/target/release/wsm /usr/local/bin/wsm
COPY --from=builder /src/target/release/wsmd /usr/local/bin/wsmd

# Control plane (47900), guest agent (47901), safaridriver WebDriver (4444). QMP is a private
# AF_UNIX socket in the data dir, not a port.
EXPOSE 47900 47901 4444

VOLUME ["/var/lib/wsm", "/host-share"]

ENTRYPOINT ["wsm", "daemon"]
CMD ["--headless"]
