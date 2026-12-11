# AGENTS.md - Engineering & Style Guidelines for Orchard (`wsm-rs`)

## 1. Writing Style Rules (Strict)

- **NEVER use em-dashes.** Do not use the Unicode em-dash character in documentation, READMEs, code comments, CLI help text, UI titles, error messages, or responses. Use a regular hyphen (` - `), colon (`:`), comma, or parentheses instead.
- Keep documentation direct, technical, and grounded in verified behavior and benchmarks.

## 2. Core Product Identity: This Is a Subsystem

- **Orchard (`wsm-rs`) is a macOS Subsystem for Windows and Linux**, modeled on WSL / WSLg and inspired by `mxhm11cr/WSM`.
- **Never treat it as a clunky desktop VM viewer.** The macOS desktop shell stays hidden in the background. Individual macOS applications (Safari, Xcode, Terminal, Notes, third-party `.app` bundles) stream directly onto the host Windows (Win32/DWM) or Linux (Wayland/X11) desktop as first-class native windows.
- **Seamless integration is mandatory**:
  - Host drives appear inside macOS (`/Volumes/Host/...`) with `wslpath`-style translation (`wsm path`).
  - `.dmg`, `.pkg`, and `.app` files are first-class citizens from the host CLI and file manager.
  - Native Start Menu launchers (Windows) and XDG `.desktop` entries (Linux) are synced automatically with extracted `.icns` icons.
  - The background macOS runtime must auto-pause and reclaim memory via VirtIO ballooning when idle, and wake instantly when an app is launched.
  - **Safari / WebKit testing** (`wsm safari <url> [--webdriver]`) is a flagship workflow for Windows and Linux web developers.

## 3. Performance & Multi-Threading Standards

- Keep hot paths lock-free or sharded (`AtomicU64`, `DashMap`, `crossbeam-channel`, cache-line-aligned `ShmSurfaceRing`).
- Never block the async Tokio runtime (`wsmd`) with CPU-bound graphics or compression work. Offload Metal-to-Vulkan shader translation and 64x64 dirty-tile framebuffer diffing to dedicated `rayon` worker pools (`wsm-shader-*`, `wsm-tile-*`).
- Minimize host-guest bandwidth using CRC32 dirty-tile diffing combined with automatic LZ4 frame compression (`WSM1` wire protocol).
- All crates must compile cleanly with zero warnings (`cargo test --workspace` and `cargo build --workspace --release`).

## 4. Docker & Container Architecture

Docker plays a specific, well-defined role in a hardware-virtualized macOS subsystem:

- **What Docker IS used for**:
  - Packaging the host runtime (`wsmd`, `wsm`, QEMU x86_64, OVMF/EDK2 firmware, OpenCore bootloader, Vulkan ICDs) into a reproducible, zero-host-pollution container image.
  - **Linux hosts & CI runners**: Mount `/dev/kvm`, `/dev/vhost-vsock`, `/dev/dri` (for Vulkan GPU passthrough), and Wayland/X11 sockets (`$XDG_RUNTIME_DIR/$WAYLAND_DISPLAY` or `/tmp/.X11-unix`) into the container so seamless macOS windows and `safaridriver` (port `4444`) work out of the box with `docker compose up`.
  - **Windows hosts (via Docker Desktop + WSL2)**: Run headless CI / `safaridriver` WebDriver testing inside WSL2 nested virtualization (when nested KVM is enabled), while native Windows desktop users run `wsmd.exe` directly against WHPX for lowest latency and native Win32/DWM windowing.
- **What Docker is NOT**:
  - macOS apps cannot run natively on the Linux kernel without a Darwin kernel. Docker encapsulates the *subsystem control plane, QEMU/KVM runtime, and vGPU stack* rather than replacing hardware virtualization.

## 5. Testing & Verification

- Always verify changes with `cargo test --workspace` and `cargo build --workspace --release`.
- Benchmark graphics and compositing changes using `wsm gpu bench` and real macOS `.dmg`/`.app` packages.

## 6. Commits and Pull Requests

- Never include Claude Code session links (`claude.ai/code/session_...`) or `Claude-Session:` trailers in commit messages, tags, pull request titles or descriptions, or release notes. CI rejects pull requests that contain them.
- Commit with the GitHub noreply address, never a personal email.

## 7. Releases

- Every push to `main` that changes something users download or run is released automatically once CI passes (`.github/workflows/auto-release.yml`): the patch version is bumped, the `## [Unreleased]` section of `CHANGELOG.md` is dated, and `vX.Y.Z` is tagged and published.
- Docs (GitHub Pages), README, CHANGELOG, examples, workflows and maintainer-only scripts never start a release. The list of paths that do is `RELEASE_PATHS` in `scripts/prepare-release.py`; `python3 scripts/prepare-release.py check` shows what the current `HEAD` would do.
- Write user-facing notes under `## [Unreleased]` in the same pull request. Put `[skip release]`, `[release minor]` or `[release major]` in the last commit message to skip the release or bump a larger part of the version.
