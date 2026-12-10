#!/bin/zsh
# Build HelloOrchard.app with the Xcode Command Line Tools (no full Xcode needed).
#
#   From Windows/Linux:  wsm --cd examples/hello-swiftui zsh build.sh   then   wsm run HelloOrchard
#   Inside macOS:        zsh build.sh && open ~/Applications/HelloOrchard.app
#
# The sources may live on the host (/Volumes/Host/...); the build itself runs in a local
# temporary folder because compiling directly on the network share is slow.
set -eu
here=${0:A:h}
work=$(mktemp -d /tmp/hello-orchard.XXXXXX)
trap 'rm -rf "$work"' EXIT
app="$work/HelloOrchard.app"
mkdir -p "$app/Contents/MacOS"
cat >"$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>HelloOrchard</string>
  <key>CFBundleIdentifier</key><string>dev.orchard.example.hello</string>
  <key>CFBundleExecutable</key><string>HelloOrchard</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>1.0</string>
  <key>LSMinimumSystemVersion</key><string>14.0</string>
  <key>NSPrincipalClass</key><string>NSApplication</string>
</dict></plist>
PLIST
echo "Compiling HelloOrchard.swift ($(xcrun swiftc --version 2>&1 | head -1))..."
xcrun swiftc -parse-as-library -O -target "$(uname -m)-apple-macos14.0" \
  -o "$app/Contents/MacOS/HelloOrchard" "$here/HelloOrchard.swift"
codesign -s - --force "$app" >/dev/null 2>&1 || true
dest="$HOME/Applications"
mkdir -p "$dest"
rm -rf "$dest/HelloOrchard.app"
ditto "$app" "$dest/HelloOrchard.app"
echo "Built $dest/HelloOrchard.app"
