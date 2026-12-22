#!/bin/zsh
# Install or update orchard-agent inside macOS.
#
# usage: install-agent.sh <orchard-agent.swift> [token-file] [bridge-port] [wsmhost.py] [binary-sha256]
#
# Compiles the agent with the Xcode Command Line Tools (`swiftc`) or verifies a release binary, installs it to
# ~/.orchard/orchard-agent, stores the host's agent token (if given) in
# ~/Library/Application Support/Orchard/agent-token (mode 600), and (re)starts the
# dev.orchard.agent LaunchAgent. `wsm agent install` runs this for you; for the very first
# install run it from macOS Terminal (see README "Installing orchard-agent").
set -eu

src="${1:?usage: install-agent.sh <orchard-agent.swift> [token-file]}"
token_file="${2:-}"
bridge_port="${3:-}"
wsmhost_src="${4:-}"
binary_sha="${5:-}"
dir="$HOME/.orchard"
support="$HOME/Library/Application Support/Orchard"
plist="$HOME/Library/LaunchAgents/dev.orchard.agent.plist"
label="dev.orchard.agent"

if [[ -z "$binary_sha" ]] && ! xcrun --find swiftc >/dev/null 2>&1; then
  echo "ERROR: swiftc not found. Install the Command Line Tools first: xcode-select --install" >&2
  exit 2
fi

mkdir -p "$dir" "$support" "$HOME/Library/LaunchAgents"
chmod 700 "$support"

if [[ -n "$binary_sha" ]]; then
  # Check the uploaded bytes before signing locally or changing any settings.
  cp "${src:h}/orchard-agent-macos-x86_64" "$dir/orchard-agent.new"
  if [[ "$(/usr/bin/shasum -a 256 "$dir/orchard-agent.new" | /usr/bin/awk '{print $1}')" != "$binary_sha" ]]; then
    rm -f "$dir/orchard-agent.new"
    echo "ERROR: orchard-agent SHA-256 mismatch" >&2
    exit 1
  fi
  chmod 755 "$dir/orchard-agent.new"
else
  echo "Compiling orchard-agent (this takes about a minute)..."
  build_log=$(mktemp /tmp/orchard-agent-build.XXXXXX)
  if ! xcrun swiftc -O -o "$dir/orchard-agent.new" "$src" >"$build_log" 2>&1; then
    cat "$build_log" >&2
    rm -f "$build_log" "$dir/orchard-agent.new"
    echo "ERROR: orchard-agent failed to compile" >&2
    exit 1
  fi
  rm -f "$build_log"
fi

if [[ -n "$token_file" ]]; then
  umask 077
  cp "$token_file" "$support/agent-token.new"
  chmod 600 "$support/agent-token.new"
  mv -f "$support/agent-token.new" "$support/agent-token"
  # From now on the agent never falls back to token-less bootstrap mode.
  printf '1\n' >"$support/agent-token-required"
  umask 022
fi

if [[ -n "$bridge_port" ]]; then
  [[ "$bridge_port" == <1-65535> ]] || { echo "ERROR: bad bridge port $bridge_port" >&2; exit 2; }
  printf '%s\n' "$bridge_port" >"$support/bridge-port"
fi

# Interop: `wsmhost <program>` runs a host program; zsh runs `*.exe` through it automatically.
if [[ -n "$wsmhost_src" && -f "$wsmhost_src" ]]; then
  mkdir -p "$dir/bin"
  cp "$wsmhost_src" "$dir/bin/wsmhost"
  chmod 755 "$dir/bin/wsmhost"
  # ~/.zshenv is read by every zsh (interactive shells and `wsm exec`), unlike ~/.zshrc.
  zshrc="$HOME/.zshenv"
  if ! grep -q '# >>> orchard interop >>>' "$zshrc" 2>/dev/null; then
    cat >>"$zshrc" <<'ZEOF'
# >>> orchard interop >>>
export PATH="$PATH:$HOME/.orchard/bin"
command_not_found_handler() {
  if [[ "$1" == *.exe || "$1" == *.EXE ]]; then
    wsmhost "$@"
    return $?
  fi
  print -u2 "zsh: command not found: $1"
  return 127
}
# <<< orchard interop <<<
ZEOF
  fi
fi

# Sign with a stable, machine-local identity. An ad-hoc signature changes with every build, so
# macOS would forget the agent's privacy permissions (network volumes, Downloads, ...) and its
# Background Items approval on each update and ask again. A self-signed certificate kept in a
# dedicated keychain gives the same designated requirement for every build. The certificate
# never leaves this Mac and is not trusted for anything else.
sign_agent() {
  local sdir="$dir/signing" cn="Orchard Agent Local Signing"
  local kc="$sdir/orchard-signing.keychain-db" pwf="$sdir/keychain-password"
  if [[ ! -f "$kc" || ! -f "$pwf" ]]; then
    rm -rf "$sdir"; mkdir -p "$sdir"; chmod 700 "$sdir"
    local pw tmp
    pw=$(/usr/bin/openssl rand -hex 24) || return 1
    print -r -- "$pw" >"$pwf"; chmod 600 "$pwf"
    tmp=$(mktemp -d /tmp/orchard-sign.XXXXXX)
    cat >"$tmp/cert.cnf" <<CEOF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $cn
[ext]
basicConstraints = critical,CA:false
keyUsage = critical,digitalSignature
extendedKeyUsage = critical,codeSigning
CEOF
    /usr/bin/openssl req -x509 -newkey rsa:2048 -nodes -days 7300 -config "$tmp/cert.cnf" \
      -keyout "$tmp/key.pem" -out "$tmp/cert.pem" >/dev/null 2>&1 &&
    /usr/bin/openssl pkcs12 -export -inkey "$tmp/key.pem" -in "$tmp/cert.pem" \
      -out "$tmp/id.p12" -passout "pass:$pw" >/dev/null 2>&1 &&
    security create-keychain -p "$pw" "$kc" &&
    security set-keychain-settings "$kc" &&
    security import "$tmp/id.p12" -k "$kc" -P "$pw" -T /usr/bin/codesign >/dev/null &&
    security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$pw" "$kc" >/dev/null
    local rc=$?
    rm -rf "$tmp"
    (( rc == 0 )) || { rm -rf "$sdir"; return 1; }
  fi
  security unlock-keychain -p "$(cat "$pwf")" "$kc" || return 1
  local hash
  hash=$(security find-certificate -c "$cn" -Z "$kc" 2>/dev/null | awk '/SHA-1/ {print $NF; exit}')
  [[ -n "$hash" ]] || return 1
  # codesign only finds identities in the keychain search list, so add the signing keychain
  # for the duration of the signature and then restore the user's list exactly.
  local -a orig
  orig=(${(f)"$(security list-keychains -d user | sed -e 's/^[[:space:]]*"//' -e 's/"$//')"})
  security list-keychains -d user -s "${orig[@]}" "$kc" || return 1
  codesign -f -s "$hash" -i "$label" "$dir/orchard-agent.new" >/dev/null 2>&1
  local rc=$?
  security list-keychains -d user -s "${orig[@]}"
  return $rc
}
if ! sign_agent; then
  echo "WARNING: could not sign orchard-agent with a stable identity; macOS may ask for permissions again after updates." >&2
fi

cp "$src" "$dir/orchard-agent.swift"
mv -f "$dir/orchard-agent.new" "$dir/orchard-agent"

plist_new=$(mktemp /tmp/orchard-agent-plist.XXXXXX)
cat >"$plist_new" <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>$label</string>
  <key>ProgramArguments</key>
  <array>
    <string>$dir/orchard-agent</string>
  </array>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>StandardOutPath</key>
  <string>/tmp/orchard-agent.log</string>
  <key>StandardErrorPath</key>
  <string>/tmp/orchard-agent.log</string>
</dict>
</plist>
EOF

# Remove the mount left by agent versions before 2.0 (they used ~/HostDrives).
if mount | grep -q " on $HOME/HostDrives "; then
  umount "$HOME/HostDrives" 2>/dev/null || diskutil unmount force "$HOME/HostDrives" >/dev/null 2>&1 || true
fi
rmdir "$HOME/HostDrives" 2>/dev/null || true

uid=$(id -u)
# macOS 15+ Background Task Management refuses to restart a loaded LaunchAgent whose binary or
# plist changed underneath it ("Unable to get updated LWCR"), so the job is always re-registered
# (bootout + bootstrap) instead of kickstarted. The plist is only rewritten when it changes:
# every rewrite shows a "Background Items Added" banner. The restart runs detached because this
# script may itself be running under the agent being replaced.
if cmp -s "$plist_new" "$plist"; then
  rm -f "$plist_new"
else
  mv -f "$plist_new" "$plist"
fi
# bootout returns before the old job is gone (it waits for commands still running under the agent),
# and bootstrap fails until then, so it is retried. Without this macOS is left with no agent.
cd /
nohup /bin/sh -c "sleep 1; launchctl bootout gui/$uid/$label; n=0; until launchctl bootstrap gui/$uid '$plist' || [ \$n -ge 45 ]; do n=\$((n+1)); sleep 1; done" >/tmp/orchard-agent-restart.log 2>&1 </dev/null &
echo "orchard-agent installed; it restarts in about a second."
