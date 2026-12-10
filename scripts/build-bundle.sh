#!/usr/bin/env bash
# Build an all-in-one Linux bundle for Orchard (wsm-rs) containing:
#   - wsm (unified CLI + host daemon + Wayland/X11 compositor + Apple Recovery downloader)
#   - runtime/qemu/ (qemu-system-x86_64, qemu-img)
#   - runtime/firmware/ (OVMF_CODE.fd, OVMF_VARS.fd)
# Output: dist/orchard-wsm-linux-x86_64-full.tar.gz and dist/wsm-linux-x86_64

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

# SKIP_BUILD=1 uses binaries already in target/release (the release workflow builds them on
# an older distribution so they run on older glibc versions).
if [ "${SKIP_BUILD:-0}" != "1" ]; then
  echo "[1/4] Building wsm and wsmd (release)..."
  cargo build --bin wsm --bin wsmd --release
fi

DIST_DIR="$ROOT_DIR/dist"
BUNDLE_DIR="$DIST_DIR/orchard-wsm-linux-x86_64-full"
QEMU_OUT="$BUNDLE_DIR/runtime/qemu"
FW_OUT="$BUNDLE_DIR/runtime/firmware"

rm -rf "$BUNDLE_DIR"
mkdir -p "$QEMU_OUT" "$FW_OUT"

cp target/release/wsm "$BUNDLE_DIR/wsm"
cp target/release/wsm "$DIST_DIR/wsm-linux-x86_64"
if [ -f target/release/wsmd ]; then
  cp target/release/wsmd "$BUNDLE_DIR/wsmd"
  cp target/release/wsmd "$DIST_DIR/wsmd-linux-x86_64"
fi
cp README.md Dockerfile docker-compose.yml "$BUNDLE_DIR/"

echo "[2/4] Bundling QEMU x86_64..."
QEMU_BIN="$(command -v qemu-system-x86_64)"
cp "$QEMU_BIN" "$QEMU_OUT/qemu-system-x86_64"
if command -v qemu-img >/dev/null 2>&1; then
  cp "$(command -v qemu-img)" "$QEMU_OUT/qemu-img"
fi

echo "[3/4] Bundling OVMF UEFI firmware..."
for candidate in /usr/share/OVMF/OVMF_CODE_4M.fd /usr/share/OVMF/OVMF_CODE.fd /usr/share/edk2/ovmf/OVMF_CODE.fd; do
  if [ -f "$candidate" ]; then
    cp "$candidate" "$FW_OUT/OVMF_CODE.fd"
    break
  fi
done
for candidate in /usr/share/OVMF/OVMF_VARS_4M.fd /usr/share/OVMF/OVMF_VARS.fd /usr/share/edk2/ovmf/OVMF_VARS.fd; do
  if [ -f "$candidate" ]; then
    cp "$candidate" "$FW_OUT/OVMF_VARS.fd"
    break
  fi
done

# License texts for everything redistributed in the bundle (QEMU is GPL-2.0: ship its license
# and record the exact version so users can obtain the matching source).
LIC_OUT="$BUNDLE_DIR/runtime/licenses"
mkdir -p "$LIC_OUT"
cp LICENSE-MIT LICENSE-APACHE THIRD_PARTY_NOTICES.md "$BUNDLE_DIR/"
cp /usr/share/doc/qemu-system-x86/copyright "$LIC_OUT/QEMU-copyright"
cp /usr/share/doc/ovmf/copyright "$LIC_OUT/OVMF-copyright"
"$QEMU_BIN" --version | head -n 1 > "$LIC_OUT/QEMU-VERSION.txt"
dpkg-query -W -f='${Package} ${Version}\n' qemu-system-x86 ovmf > "$LIC_OUT/PACKAGE-VERSIONS.txt" 2>/dev/null || true

echo "[4/4] Creating single archive dist/orchard-wsm-linux-x86_64-full.tar.gz..."
tar -czf "$DIST_DIR/orchard-wsm-linux-x86_64-full.tar.gz" -C "$BUNDLE_DIR" .
ls -lh "$DIST_DIR/orchard-wsm-linux-x86_64-full.tar.gz"
