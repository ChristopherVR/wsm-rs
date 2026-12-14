---
title: Run the iOS Simulator
parent: Tutorials
nav_order: 3
---

# Run the iOS Simulator

Apple's iOS Simulator runs iPhone and iPad apps, and Mobile Safari, on a Mac. Orchard runs it inside the background macOS and shows the Simulator as a window on your Windows or Linux desktop, so you can check a mobile layout or try a simulator build without a Mac. Everything is driven by `wsm ios`, which runs `xcrun simctl` in macOS for you.

**Status:** the `wsm ios` commands are built in, but the README lists the iOS Simulator as not yet verified end to end, because it depends on full Xcode, which needs an Apple ID download.

## Requirements

- **Full Xcode** in macOS. The Simulator ships with Xcode, not with the Command Line Tools. Install it with `wsm install Xcode_<version>.xip` (see [Build apps with Swift and Xcode](xcode-and-swift.md#install-full-xcode)).
- **An iOS Simulator runtime** (about 8 GB). `wsm ios setup` downloads it.
- Enough disk space and memory in the VM for both. See [Manage disk space](../disk-space.md) and [Advanced settings configuration](../config.md).

Without Xcode every `wsm ios` command stops with instructions:

```text
The iOS Simulator needs full Xcode. The active developer tools cannot find simctl.
  1. Download Xcode (.xip) from https://developer.apple.com/download/all/ with your Apple ID.
  2. wsm install Xcode_<version>.xip      (installs Xcode)
  3. wsm run Xcode                        (review the license and finish setup)
  4. wsm ios setup                        (downloads the iOS Simulator runtime)
```

## Commands

| Command | What it does |
|---|---|
| `wsm ios setup` | Checks that Xcode is installed and downloads the iOS runtime if none is installed (`xcodebuild -downloadPlatform iOS`) |
| `wsm ios list` | Lists available devices with iOS version, name, UDID and state |
| `wsm ios boot [DEVICE]` | Boots a device, waits until it has finished booting, and shows Simulator.app as a native window. Without `DEVICE` it uses a device that is already booted, otherwise the first iPhone on the newest iOS runtime. `DEVICE` is a name or UDID from `wsm ios list`; partial names work |
| `wsm ios boot --headless` | Boots the device without opening the Simulator window |
| `wsm ios open <URL>` | Opens a URL in Mobile Safari on the booted device |
| `wsm ios install <APP>` | Installs a simulator build (`.app`) from a host path |
| `wsm ios launch <BUNDLE_ID>` | Launches an installed app by bundle identifier |
| `wsm ios screenshot [FILE]` | Saves a PNG screenshot of the booted device to a host file (default `simulator.png`) |
| `wsm ios shutdown` | Shuts down every simulator and quits Simulator.app |
| `wsm sim-tune` | Tunes booted devices for a virtual GPU (see below) |

## Walkthrough

```bash
wsm ios setup                        # once: check Xcode, download the iOS runtime
wsm ios list
wsm ios boot                         # an iPhone on the newest iOS, as a window
wsm ios open http://localhost:3000   # your host dev server in Mobile Safari
wsm ios screenshot home.png          # saved in the current host folder
wsm ios shutdown
```

To use an iPad instead:

```bash
wsm ios boot "iPad"
```

### Test a local site

`wsm ios open` forwards `localhost` ports the same way `wsm safari` does: if the URL is `http://localhost:<port>`, Orchard makes that host port reachable inside macOS first. The Simulator shares macOS's network, so Mobile Safari reaches your dev server on the host.

### Install and run your own build

Build your app for the simulator (an `.app` from a simulator build, not an `.ipa`), then:

```bash
wsm ios install build/MyApp.app
wsm ios launch com.example.MyApp
```

`wsm ios install` takes a host path. macOS reads it through `/Volumes/Host`, so the build output can stay on the host.

## Keep the Simulator responsive: `wsm sim-tune`

The Simulator is heavy on graphics, and without `reims-vgpu` macOS has no Metal acceleration (see [GPU acceleration](../gpu.md)). `wsm ios boot` therefore runs `wsm sim-tune` automatically after booting. You can run it yourself after booting devices another way:

```bash
wsm sim-tune
```

It:

- hides the device bezel in Simulator.app;
- turns on Reduce Motion, Reduce Transparency and increased contrast in each booted device;
- disables background indexing and intelligence services inside each booted device (Spotlight search, media and photo analysis, Siri suggestions and similar).

These settings apply to the devices that are booted when it runs.

## Troubleshooting

- **`Xcode is installed, but no iOS Simulator runtime is`**: run `wsm ios setup`.
- **`downloading the iOS runtime did not finish`**: the download takes a while and needs disk space in macOS. Check free space with `wsm df -h /` and run `wsm ios setup` again.
- **The Simulator window is slow**: expected without `reims-vgpu`. Close other macOS apps, run `wsm sim-tune`, and consider a smaller device.
- **`simctl failed (exit N)`**: the message includes `simctl`'s error output. `wsm ios list` shows which devices exist and their state.

More in [Troubleshooting](../troubleshooting.md).
