---
title: Build apps with Swift and Xcode
parent: Tutorials
nav_order: 2
---

# Build apps with Swift and Xcode

macOS apps can only be compiled on macOS. With Orchard you keep your source code on the Windows or Linux host, compile it in the background macOS, and run the result as a native window on your desktop. This tutorial builds the SwiftUI example that ships with Orchard, then covers Swift packages and full Xcode.

[![Build a SwiftUI app from a host folder](../media/build-swiftui-app.gif)](../media/build-swiftui-app.mp4)

## Command Line Tools or full Xcode?

| | Command Line Tools | Full Xcode |
|---|---|---|
| What you get | `swift`, `swiftc`, `clang`, `git`, the macOS SDK, `codesign` | All of that, plus the Xcode app, `xcodebuild` with project and scheme support, the iOS SDKs and the iOS Simulator |
| Size | A few GB | Tens of GB once installed (plus about 8 GB per iOS Simulator runtime) |
| How to get it | `xcode-select --install` inside macOS | Download the `.xip` from Apple with your Apple ID, then `wsm install` it |
| Status in Orchard | Working. Needed anyway for `orchard-agent` | Installs and runs its first-launch setup; not yet verified end to end |

For SwiftUI and AppKit apps built with `swiftc` or Swift Package Manager, the Command Line Tools are enough. You need full Xcode for `.xcodeproj` / `.xcworkspace` builds with `xcodebuild`, for iOS work, and for the Xcode IDE itself.

## Install the Command Line Tools

You installed these already if `orchard-agent` is running, because the agent is compiled inside macOS with them. To check:

```bash
wsm xcode-select -p
wsm swift --version
```

If they are missing, run `xcode-select --install` in macOS. It shows an installer dialog; open the macOS desktop with `wsm view` to accept it.

## Build the example app from a host folder

The example is in [`examples/hello-swiftui`](https://github.com/ChristopherVR/wsm-rs/tree/main/examples/hello-swiftui) in the Orchard repository: one Swift file (`HelloOrchard.swift`) and a build script (`build.sh`). It uses only the Command Line Tools.

1. Get the source onto the host, for example by cloning the repository:

   ```bash
   git clone https://github.com/ChristopherVR/wsm-rs.git
   cd wsm-rs
   ```

2. Build it in macOS, starting in the host folder:

   ```bash
   wsm --cd examples/hello-swiftui zsh build.sh
   ```

   `--cd` takes a host path (relative paths are resolved against your current folder) and translates it to the same folder under `/Volumes/Host`, where macOS sees your host drives. For example `D:\src\wsm-rs\examples\hello-swiftui` becomes `/Volumes/Host/D/src/wsm-rs/examples/hello-swiftui`. See [Working across file systems](../filesystems.md).

3. Run the app as a window on your desktop:

   ```bash
   wsm run HelloOrchard
   ```

What `build.sh` does:

- creates the app bundle (`HelloOrchard.app` with its `Info.plist`) in a temporary folder in macOS;
- compiles with `xcrun swiftc -parse-as-library -O -target x86_64-apple-macos14.0`;
- ad-hoc signs the bundle (`codesign -s -`);
- copies it to `~/Applications/HelloOrchard.app` in macOS.

The README measures about 3 seconds per build of this example from a host folder. Edits you save on the host are visible to macOS right away, so the loop is: edit on the host, run the build command again, `wsm run HelloOrchard`.

To give the app a Start Menu entry or Linux launcher with its icon, run `wsm shortcut HelloOrchard` (see [Run macOS GUI apps](../gui-apps.md)).

## Compile on the share or locally?

Reading sources from `/Volumes/Host` is fine. Writing many build products there is slow, because `/Volumes/Host` is a network file system served by `wsmd`. That is why `build.sh` builds in `/tmp` inside macOS and only reads the source from the host. Do the same for your own projects.

For a Swift package, keep the build directory in macOS with `--scratch-path`. Run these from the package folder on the host; `wsm <program>` starts in the macOS path of your current host folder:

```bash
cd MyTool
wsm swift build -c release --scratch-path /tmp/MyTool-build
wsm /tmp/MyTool-build/release/MyTool --help
```

For a single file:

```bash
wsm swiftc -O -o /tmp/hello hello.swift
wsm /tmp/hello
```

`wsm <program> [args]` runs a macOS program with its output and exit code passed through, so these commands work in host scripts and build tools.

## Install full Xcode

Apple distributes Xcode as a `.xip` archive that you download with an Apple ID; Orchard cannot download it for you.

1. Sign in at [developer.apple.com/download/all](https://developer.apple.com/download/all/) on the host and download `Xcode_<version>.xip`. Pick a version that supports your macOS version (recent Xcode releases require recent macOS; see [Supported macOS versions](../install/macos-versions.md)).
2. Make sure the VM has room: the archive expands to well over its own size. See [Manage disk space](../disk-space.md).
3. Install it:

   ```bash
   wsm install ./Xcode_16.4.xip
   ```

   `wsm install` copies the archive into macOS, expands it with `xip --expand`, copies `Xcode.app` to `/Applications`, and then runs Xcode's first-launch steps: `xcode-select -s` to make it the active developer directory, `xcodebuild -license accept`, `xcodebuild -runFirstLaunch`, `DevToolsSecurity -enable`, and adding your user to the `_developer` group.

These first-launch steps use `sudo -n`. If your macOS account needs a password for `sudo`, they are skipped silently. In that case open a macOS shell with `wsm shell` and run them yourself (`sudo` asks for your macOS password):

```bash
sudo xcode-select -s /Applications/Xcode.app/Contents/Developer
sudo xcodebuild -license accept
sudo xcodebuild -runFirstLaunch
```

Then build projects from the host with `xcodebuild`, from the project folder:

```bash
wsm xcodebuild -scheme MyApp -configuration Debug -derivedDataPath /tmp/MyApp-dd build
```

and open the Xcode IDE as a window with `wsm run Xcode`.

**Status:** the README lists full Xcode as installed and set up by `wsm install`, but not verified end to end, because Xcode needs an Apple ID download. Expect rough edges, especially in the Xcode IDE on a VM without Metal acceleration (see [GPU acceleration](../gpu.md)).

## Apps built for Apple silicon only

Orchard's macOS is an Intel (x86_64) Mac. Build for `x86_64` (the example uses `$(uname -m)`, which is `x86_64` in the VM). `wsm install` reports an error for `.app` bundles that contain only `arm64` code, because they cannot run.

## Next steps

- [Run the iOS Simulator](ios-simulator.md) (needs full Xcode)
- [Basic commands](../basic-commands.md)
