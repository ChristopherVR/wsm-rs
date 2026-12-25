---
title: Contributing and open source
nav_order: 23
---

# Contributing and open source

Orchard is open source and developed on GitHub at [ChristopherVR/wsm-rs](https://github.com/ChristopherVR/wsm-rs). Bug reports, fixes, documentation improvements and testing on hardware the maintainers do not have are all welcome.

## Report a problem

1. Run `wsm doctor` and check whether it reports a missing requirement (hypervisor, QEMU, OVMF, Vulkan, the Apple SMC key). See [Troubleshooting](troubleshooting.md).
2. Run `wsm diagnostics`. It writes a report to your Desktop (or Orchard's `logs` folder) with your host capabilities, `wsm.toml` and the tail of the QEMU and serial logs. Your user name, home folder path, Apple Account and network addresses are replaced; read the rest before sharing it.
3. Open an issue at <https://github.com/ChristopherVR/wsm-rs/issues>. Include your Orchard version (`wsm --version`), host OS, macOS version, the commands you ran, what you expected and what happened, and the diagnostics report.

Never paste your Apple SMC key into an issue, a log or a pull request.

## Repository layout

| Path | Contents |
|---|---|
| `crates/wsm-cli` | The `wsm` command line (its clap definitions in `src/main.rs` are the reference for every command and flag) and the WSL-style argument translation (`src/wsl.rs`) |
| `crates/wsm-daemon` | `wsmd`, the background host daemon |
| `crates/wsm-core` | Shared types, including `wsm.toml` (`src/config.rs`) and the SMC key loader |
| `crates/wsm-hypervisor` | QEMU, WHPX/KVM and QMP control |
| `crates/wsm-compositor` | Seamless windows on Win32, Wayland and X11 |
| `crates/wsm-gpu` | Vulkan probing, shader and dirty-tile pipelines |
| `crates/wsm-integration` | Shortcuts, clipboard, audio, file system and package handling |
| `crates/wsm-proto` | The host-guest wire protocol |
| `crates/wsm-guest-agent` | The Rust guest-side agent (`wsm-agent`) and the in-process simulator backend used by tests and benchmarks |
| `scripts/orchard-agent.swift`, `scripts/install-agent.sh`, `scripts/wsmhost.py` | The in-guest agent sources that `wsm` embeds and installs into macOS |
| `scripts/install.ps1`, `scripts/install.sh` | The one-line installers |
| `examples/` | `hello-swiftui` and `mcp-safari` |
| `docs/` | This site |

## Build from source

You need the Rust toolchain, version 1.88 or newer (the workspace uses the 2024 edition). Install it with [rustup](https://rustup.rs/).

**Windows:** use the MSVC Rust toolchain, which needs the Microsoft C++ build tools (Visual Studio or the Build Tools for Visual Studio, with the C++ workload).

**Linux:** install the headers the Linux viewer needs. On Debian or Ubuntu (the same list CI uses):

```bash
sudo apt-get install -y pkg-config libxkbcommon-dev libwayland-dev libx11-dev libxcursor-dev \
  libxrandr-dev libxi-dev libx11-xcb-dev libxcb1-dev
```

Then build:

```bash
git clone https://github.com/ChristopherVR/wsm-rs.git
cd wsm-rs
cargo build --workspace --release
```

The binaries are `target/release/wsm` and `target/release/wsmd` (`.exe` on Windows). To put them on your `PATH` instead, run `cargo install --path crates/wsm-cli` and `cargo install --path crates/wsm-daemon`.

To run Orchard you still need QEMU and UEFI firmware: see [Manual installation](install/manual.md) and [Linux hosts](install/linux-hosts.md).

### Building the Linux binaries in Docker

The repository's `Dockerfile` has a `builder` stage based on `rust:1.88-bookworm` that installs the same viewer headers and runs `cargo build --locked --bin wsm --bin wsmd --release`. This is a convenient way to check a Linux build from a Windows machine:

```bash
docker build --target builder -t orchard-builder .
```

The full image and `docker compose up --build` are described in [Docker and CI](tutorials/docker-ci.md).

## Test your change

Before opening a pull request, run:

```bash
cargo test --workspace
cargo build --workspace --release
```

Both must pass with **zero warnings**: CI builds with `RUSTFLAGS="-D warnings"`. CI also runs:

```bash
cargo clippy --workspace --all-targets -- -D clippy::correctness
```

CI runs on `windows-latest` and `ubuntu-latest` for every push and pull request. After the release build it runs `wsm doctor` and `wsm gpu bench` as a smoke test.

For graphics and compositing changes, compare `wsm gpu bench` before and after, and try real `.dmg` or `.app` packages (`wsm bench-apps` inspects real packages; its launch and frame numbers come from the in-process simulator, not real macOS).

## Style rules

The project's rules are in [`AGENTS.md`](https://github.com/ChristopherVR/wsm-rs/blob/main/AGENTS.md). The main ones:

- **No em-dash characters** anywhere: code, comments, help text, error messages or documentation. Use a hyphen, colon, comma or parentheses instead. A CI job fails the build if one appears in a `.md`, `.rs`, `.toml` or `.yml` file.
- Keep documentation direct and technical, and state only behavior you have verified.
- Orchard is a subsystem, not a desktop VM viewer: macOS apps should appear as native host windows, with the macOS desktop kept out of the way.
- Do not block the async Tokio runtime in `wsmd` with CPU-bound work; use the dedicated `rayon` worker pools. Keep hot paths lock-free or sharded.

## Licenses

Orchard's source code is dual-licensed under the [MIT license](https://github.com/ChristopherVR/wsm-rs/blob/main/LICENSE-MIT) or the [Apache License 2.0](https://github.com/ChristopherVR/wsm-rs/blob/main/LICENSE-APACHE), at your option.

Some release downloads also contain third-party software (QEMU and OVMF/EDK2 in the Windows bundle) under their own licenses. [THIRD_PARTY_NOTICES.md](https://github.com/ChristopherVR/wsm-rs/blob/main/THIRD_PARTY_NOTICES.md) lists them, where their license texts ship, and where to get their source. Rust crate dependencies and their licenses are listed in `Cargo.lock` and can be audited with `cargo about` or `cargo deny check licenses`. See also [Legal and licensing](legal.md).

## Releases

Add user-facing changes under `## [Unreleased]` in `CHANGELOG.md`. After CI passes on a qualifying push to `main`, the automatic release workflow bumps the version, dates the notes and pushes a `v*` tag. The tag triggers builds of the downloads and the Docker image. The release job generates a CycloneDX inventory, checksums and [GitHub artifact attestations](https://docs.github.com/en/actions/how-tos/secure-your-work/use-artifact-attestations/use-artifact-attestations). Test inventory generation locally with `python3 scripts/test_release_sbom.py` (Python 3.11 or later). See [Release notes](release-notes.md).

## Credits

Orchard is inspired by WSL and WSLg and by [mxhm11cr/WSM](https://github.com/mxhm11cr/WSM) (Apache-2.0), a macOS subsystem for Windows. Orchard is an independent Rust implementation. Where it reimplements behavior documented by WSM (guest trim and simulator tuning profiles, window rounding, Finder metadata handling on host shares), credit goes to the WSM authors.
