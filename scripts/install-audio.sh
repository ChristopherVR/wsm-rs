#!/bin/zsh
# Install or update the Orchard Audio plug-in (host microphone and speakers) inside macOS.
#
# usage: install-audio.sh <staging-dir> <token-file> [agent-port] [binary-sha256]
#
# <staging-dir> holds OrchardAudio.c and Info.plist, plus orchard-audio-macos-x86_64 when a
# prebuilt binary is used (its SHA-256 must match [binary-sha256]). Without a prebuilt binary
# the plug-in is compiled with the Command Line Tools. Needs passwordless sudo, which
# `wsm install-os` sets up. The plug-in reads the agent token from its bundle on every
# connection, so a token change needs no Core Audio restart.
set -eu

stage="${1:?usage: install-audio.sh <staging-dir> <token-file> [agent-port] [binary-sha256]}"
token_file="${2:?usage: install-audio.sh <staging-dir> <token-file> [agent-port] [binary-sha256]}"
agent_port="${3:-47901}"
binary_sha="${4:-}"
dest="/Library/Audio/Plug-Ins/HAL/OrchardAudio.driver"

[[ "$agent_port" == <1-65535> ]] || { echo "ERROR: bad agent port $agent_port" >&2; exit 2; }
sudo -n true 2>/dev/null || { echo "ERROR: installing Orchard Audio needs passwordless sudo in macOS" >&2; exit 3; }

work=$(mktemp -d /tmp/orchard-audio.XXXXXX)
trap 'rm -rf "$work"' EXIT
bundle="$work/OrchardAudio.driver"
mkdir -p "$bundle/Contents/MacOS" "$bundle/Contents/Resources"
cp "$stage/Info.plist" "$bundle/Contents/Info.plist"

if [[ -n "$binary_sha" ]]; then
  cp "$stage/orchard-audio-macos-x86_64" "$bundle/Contents/MacOS/OrchardAudio"
  if [[ "$(/usr/bin/shasum -a 256 "$bundle/Contents/MacOS/OrchardAudio" | /usr/bin/awk '{print $1}')" != "$binary_sha" ]]; then
    echo "ERROR: Orchard Audio SHA-256 mismatch" >&2
    exit 1
  fi
elif xcrun --find clang >/dev/null 2>&1; then
  if ! xcrun clang -bundle -arch x86_64 -O2 -Wall -mmacosx-version-min=12.0 \
      -framework CoreAudio -framework CoreFoundation \
      -o "$bundle/Contents/MacOS/OrchardAudio" "$stage/OrchardAudio.c" >"$work/build.log" 2>&1; then
    cat "$work/build.log" >&2
    echo "ERROR: Orchard Audio failed to compile" >&2
    exit 1
  fi
else
  echo "ERROR: no prebuilt Orchard Audio binary and no compiler (xcode-select --install)" >&2
  exit 2
fi

printf '%s\n' "$agent_port" >"$bundle/Contents/Resources/agent-port"
codesign -f -s - "$bundle" >/dev/null 2>&1 || true

# Restart Core Audio only when the plug-in itself changed: a restart briefly drops audio in
# every app.
changed=1
if [[ -d "$dest" ]] && cmp -s "$bundle/Contents/MacOS/OrchardAudio" "$dest/Contents/MacOS/OrchardAudio" \
    && cmp -s "$bundle/Contents/Info.plist" "$dest/Contents/Info.plist"; then
  changed=0
fi

if (( changed )); then
  sudo -n rm -rf "$dest"
  sudo -n ditto "$bundle" "$dest"
else
  sudo -n cp "$bundle/Contents/Resources/agent-port" "$dest/Contents/Resources/agent-port"
fi
# coreaudiod runs the plug-in as _coreaudiod: only it (and root) may read the token copy.
sudo -n install -m 0640 -o root -g _coreaudiod "$token_file" "$dest/Contents/Resources/agent-token"
sudo -n chown -R root:wheel "$dest"
sudo -n chgrp _coreaudiod "$dest/Contents/Resources/agent-token"

if (( changed )); then
  sudo -n killall coreaudiod 2>/dev/null || true
  echo "Orchard Audio installed; Core Audio restarted."
else
  echo "Orchard Audio is up to date."
fi
