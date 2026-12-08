# Multi-stage Dockerfile for Orchard (wsm-rs) macOS Subsystem on Linux / CI (KVM + Vulkan + Wayland/X11)
FROM rust:1.86-bookworm AS builder

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates

RUN cargo build --bin wsm --release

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
    pipewire \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /src/target/release/wsm /usr/local/bin/wsm

# Control plane (47900), guest agent (47901), QMP (47902), safaridriver WebDriver (4444)
EXPOSE 47900 47901 47902 4444

VOLUME ["/var/lib/wsm", "/host-share"]

ENTRYPOINT ["wsm", "daemon"]
CMD ["--headless"]
