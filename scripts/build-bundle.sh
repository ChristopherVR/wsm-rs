#!/usr/bin/env bash
# Build the Linux release archive for Orchard (wsm-rs):
#   dist/orchard-linux-x64.tar.gz -> orchard-linux-x64/{wsm, wsmd, README.md, licenses}
#
# QEMU and OVMF are not bundled on Linux: a QEMU binary copied from the build machine does not
# run on other distributions (it needs dozens of matching shared libraries). wsm uses the
# distribution's packages instead (qemu-system-x86, qemu-utils, ovmf / edk2-ovmf).

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

# SKIP_BUILD=1 uses binaries already in target/release (the release workflow builds them on
# an older distribution so they run on older glibc versions).
if [ "${SKIP_BUILD:-0}" != "1" ]; then
  echo "[1/2] Building wsm and wsmd (release)..."
  cargo build --bin wsm --bin wsmd --release
fi

NAME="orchard-linux-x64"
DIST_DIR="$ROOT_DIR/dist"
STAGE="$DIST_DIR/$NAME"
rm -rf "$STAGE"
mkdir -p "$STAGE"

install -m 0755 target/release/wsm "$STAGE/wsm"
install -m 0755 target/release/wsmd "$STAGE/wsmd"
cp README.md LICENSE-MIT LICENSE-APACHE THIRD_PARTY_NOTICES.md "$STAGE/"
# udev rule that lets QEMU open iPhones and iPads (also printed by `wsm devices udev-rule`)
install -m 0644 packaging/linux/99-orchard-usb.rules "$STAGE/99-orchard-usb.rules"
cat > "$STAGE/INSTALL.txt" <<'TXT'
Orchard - macOS Subsystem for Windows and Linux

Install:  ./wsm self install
  Copies wsm and wsmd to ~/.local/bin and tells you which QEMU/OVMF packages your
  distribution needs.

Then:
  wsm doctor
  wsm install-os
  wsm run safari

Guide: https://christophervr.github.io/wsm-rs/install/install/
Uninstall: wsm self uninstall
TXT

echo "[2/2] Creating dist/$NAME.tar.gz..."
tar -czf "$DIST_DIR/$NAME.tar.gz" -C "$DIST_DIR" "$NAME"
ls -lh "$DIST_DIR/$NAME.tar.gz"
