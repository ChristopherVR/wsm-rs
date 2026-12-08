#!/usr/bin/env bash
# Orchard (wsm-rs) Linux Installer
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash
#   curl -fsSL https://raw.githubusercontent.com/ChristopherVR/wsm-rs/main/scripts/install.sh | bash -s -- --full

set -euo pipefail

REPO="${WSM_REPO:-ChristopherVR/wsm-rs}"
VERSION="${WSM_VERSION:-latest}"
INSTALL_DIR="${WSM_INSTALL_DIR:-$HOME/.local/bin}"
FULL=0

for arg in "$@"; do
  case "$arg" in
    --full) FULL=1 ;;
    --version=*) VERSION="${arg#*=}" ;;
    --dir=*) INSTALL_DIR="${arg#*=}" ;;
  esac
done

mkdir -p "$INSTALL_DIR"

if [ "$VERSION" = "latest" ]; then
  BASE_URL="https://github.com/$REPO/releases/latest/download"
else
  BASE_URL="https://github.com/$REPO/releases/download/$VERSION"
fi

echo "Installing Orchard (wsm-rs) to $INSTALL_DIR..."

if [ "$FULL" -eq 1 ]; then
  TMP_TAR="$(mktemp /tmp/orchard-wsm-XXXXXX.tar.gz)"
  echo "Downloading all-in-one bundle (wsm + QEMU + OVMF) from $BASE_URL/orchard-wsm-linux-x86_64-full.tar.gz..."
  curl -fsSL "$BASE_URL/orchard-wsm-linux-x86_64-full.tar.gz" -o "$TMP_TAR"
  tar -xzf "$TMP_TAR" -C "$INSTALL_DIR"
  rm -f "$TMP_TAR"
  chmod +x "$INSTALL_DIR/wsm"
  [ -f "$INSTALL_DIR/wsmd" ] && chmod +x "$INSTALL_DIR/wsmd"
else
  echo "Downloading wsm from $BASE_URL/wsm-linux-x86_64..."
  curl -fsSL "$BASE_URL/wsm-linux-x86_64" -o "$INSTALL_DIR/wsm"
  chmod +x "$INSTALL_DIR/wsm"
  if curl -fsSL "$BASE_URL/wsmd-linux-x86_64" -o "$INSTALL_DIR/wsmd" 2>/dev/null; then
    chmod +x "$INSTALL_DIR/wsmd"
  else
    rm -f "$INSTALL_DIR/wsmd"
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
echo ""
echo "Next steps:"
echo "  1. Open a new shell (or run: export PATH=\"$INSTALL_DIR:\$PATH\")"
echo "  2. Check host readiness:  wsm doctor"
echo "  3. Set up macOS:          wsm setup --macos sequoia --download"
echo "  4. Start and run an app:  wsm start && wsm run safari"
