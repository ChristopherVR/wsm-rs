#!/usr/bin/env bash
# Orchard (wsm-rs) Linux Installer
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash
#   curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash -s -- --version=v0.1.2
#
# Installs wsm and wsmd. QEMU and the OVMF UEFI firmware come from your distribution's packages.

set -euo pipefail

REPO="${WSM_REPO:-ChristopherVR/wsm-rs}"
VERSION="${WSM_VERSION:-latest}"
INSTALL_DIR="${WSM_INSTALL_DIR:-$HOME/.local/bin}"

for arg in "$@"; do
  case "$arg" in
    --full) ;; # kept for older instructions; QEMU now comes from the distribution
    --version=*) VERSION="${arg#*=}" ;;
    --dir=*) INSTALL_DIR="${arg#*=}" ;;
  esac
done

if [ -n "${WSM_BASE_URL:-}" ]; then
  BASE_URL="$WSM_BASE_URL"
elif [ "$VERSION" = "latest" ]; then
  BASE_URL="https://github.com/$REPO/releases/latest/download"
else
  BASE_URL="https://github.com/$REPO/releases/download/$VERSION"
fi

if command -v sha256sum >/dev/null 2>&1; then
  SHA256="sha256sum"
elif command -v shasum >/dev/null 2>&1; then
  SHA256="shasum -a 256"
else
  echo "ERROR: sha256sum (or shasum) is required to verify the download." >&2
  exit 1
fi

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

# Fetch the published checksums first: this also tells us whether a release exists at all.
if ! curl -fsSL "$BASE_URL/SHA256SUMS.txt" -o "$TMP_DIR/SHA256SUMS.txt"; then
  echo "No Orchard release '$VERSION' is published for $REPO yet." >&2
  echo "Build from source instead: cargo install --path crates/wsm-cli" >&2
  exit 1
fi

# fetch_verified <asset-name>: download into $TMP_DIR and verify against SHA256SUMS.txt.
fetch_verified() {
  local name="$1" expected actual
  expected="$(awk -v n="$name" '{ f=$2; sub(/^\*/, "", f); if (f == n) print $1 }' "$TMP_DIR/SHA256SUMS.txt")"
  if [ -z "$expected" ]; then
    echo "ERROR: SHA256SUMS.txt has no entry for $name" >&2
    return 1
  fi
  echo "Downloading $name..."
  curl -fsSL "$BASE_URL/$name" -o "$TMP_DIR/$name"
  actual="$($SHA256 "$TMP_DIR/$name" | awk '{ print $1 }')"
  if [ "$actual" != "$expected" ]; then
    echo "ERROR: checksum mismatch for $name (expected $expected, got $actual). Aborting." >&2
    return 1
  fi
}

has_asset() {
  awk '{ f=$2; sub(/^\*/, "", f); print f }' "$TMP_DIR/SHA256SUMS.txt" | grep -qx "$1"
}

mkdir -p "$INSTALL_DIR"
echo "Installing Orchard (wsm-rs) to $INSTALL_DIR..."

if has_asset "orchard-linux-x64.tar.gz"; then
  fetch_verified "orchard-linux-x64.tar.gz"
  tar -xzf "$TMP_DIR/orchard-linux-x64.tar.gz" -C "$TMP_DIR"
  install -m 0755 "$TMP_DIR/orchard-linux-x64/wsm" "$INSTALL_DIR/wsm"
  install -m 0755 "$TMP_DIR/orchard-linux-x64/wsmd" "$INSTALL_DIR/wsmd"
else
  # Releases up to v0.1.1 published the binaries on their own.
  fetch_verified "wsm-linux-x86_64"
  install -m 0755 "$TMP_DIR/wsm-linux-x86_64" "$INSTALL_DIR/wsm"
  if has_asset "wsmd-linux-x86_64"; then
    fetch_verified "wsmd-linux-x86_64"
    install -m 0755 "$TMP_DIR/wsmd-linux-x86_64" "$INSTALL_DIR/wsmd"
  fi
fi

# Ensure INSTALL_DIR is on PATH
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *)
    LINE="export PATH=\"$INSTALL_DIR:\$PATH\""
    SHELL_RC=""
    if [ -n "${ZSH_VERSION:-}" ] || [ "${SHELL:-}" = "/bin/zsh" ] || [ "${SHELL:-}" = "/usr/bin/zsh" ]; then
      SHELL_RC="$HOME/.zshrc"
    elif [ -f "$HOME/.bashrc" ]; then
      SHELL_RC="$HOME/.bashrc"
    elif [ -f "$HOME/.profile" ]; then
      SHELL_RC="$HOME/.profile"
    fi
    if [ -n "$SHELL_RC" ] && ! grep -Fq "$INSTALL_DIR" "$SHELL_RC" 2>/dev/null; then
      printf '\n# Orchard (wsm-rs)\n%s\n' "$LINE" >> "$SHELL_RC"
      echo "Added $INSTALL_DIR to PATH in $SHELL_RC"
    else
      echo "Add this to your shell profile: $LINE"
    fi
    export PATH="$INSTALL_DIR:$PATH"
    ;;
esac

echo ""
echo "Orchard (wsm-rs) installed successfully!"
"$INSTALL_DIR/wsm" --version

# QEMU and OVMF come from the distribution: say exactly what to install if they are missing.
have_ovmf=0
for f in /usr/share/OVMF/OVMF_CODE_4M.fd /usr/share/OVMF/OVMF_CODE.fd /usr/share/edk2/ovmf/OVMF_CODE.fd \
         /usr/share/edk2/x64/OVMF_CODE.4m.fd /usr/share/edk2-ovmf/x64/OVMF_CODE.fd; do
  [ -f "$f" ] && have_ovmf=1
done
if ! command -v qemu-system-x86_64 >/dev/null 2>&1 || [ "$have_ovmf" -eq 0 ]; then
  echo ""
  echo "Orchard needs QEMU and the OVMF UEFI firmware from your distribution. Install them with:"
  if command -v apt-get >/dev/null 2>&1; then
    echo "  sudo apt install qemu-system-x86 qemu-utils ovmf libxkbcommon-x11-0"
  elif command -v dnf >/dev/null 2>&1; then
    echo "  sudo dnf install qemu-system-x86 qemu-img edk2-ovmf libxkbcommon-x11"
  elif command -v pacman >/dev/null 2>&1; then
    echo "  sudo pacman -S qemu-desktop edk2-ovmf libxkbcommon-x11"
  elif command -v zypper >/dev/null 2>&1; then
    echo "  sudo zypper install qemu-x86 qemu-tools qemu-ovmf-x86_64"
  else
    echo "  your distribution's QEMU (qemu-system-x86_64, qemu-img) and OVMF packages"
  fi
elif [ -n "${DISPLAY:-}" ] && [ -z "${WAYLAND_DISPLAY:-}${WAYLAND_SOCKET:-}" ] &&
    command -v ldconfig >/dev/null 2>&1 && ! ldconfig -p | grep -F 'libxkbcommon-x11.so.0' >/dev/null; then
  echo ""
  echo "For X11 windows, install libxkbcommon-x11-0 (Debian/Ubuntu) or libxkbcommon-x11 (Fedora/Arch)."
fi

echo ""
echo "Next steps:"
echo "  1. Open a new shell (or run: export PATH=\"$INSTALL_DIR:\$PATH\")"
echo "  2. Check host readiness:  wsm doctor"
echo "  3. Install macOS:         wsm install-os   (downloads it from Apple)"
echo "  4. Launch an app:         wsm run safari"
