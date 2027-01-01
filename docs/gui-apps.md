---
title: Run macOS GUI apps
nav_order: 10
---

# Run macOS GUI apps

Orchard shows macOS apps as ordinary windows on your Windows or Linux desktop. You do not get a VM window with a macOS desktop inside it: each app window becomes its own host window, with its own taskbar or dock entry, and the macOS desktop stays hidden in the background. This page covers launching apps, what their windows can do, installing new apps, and moving files and text between the host and macOS.

[![Start Menu shortcuts and macOS app windows](media/start-menu-shortcuts.gif)](media/start-menu-shortcuts.mp4)

Several apps at once: VS Code for macOS on a folder from drive D:, a SwiftUI app built in macOS, Safari showing a page from a Windows dev server, and Calculator, each as its own Windows window.

[![VS Code, a SwiftUI app, Safari and Calculator as Windows windows](media/showcase-apps.gif)](media/showcase-apps.mp4)

## Before you start

- macOS must be set up and `orchard-agent` installed (see [Install Orchard](install/install.md)). The agent reports where each macOS window is, so seamless windows need it.
- You do not have to start the VM first. `wsm run` starts a stopped VM, resumes a paused one, and waits until macOS has booted and signed in.

## Launch an app from the command line

```bash
wsm run Safari
wsm run Notes
wsm run com.apple.TextEdit          # a bundle identifier also works
wsm run Safari http://localhost:3000
wsm run "Visual Studio Code" D:\src\my-app   # a host folder, opened in the macOS app
```

`wsm run <target> [args...]` opens the app in what the CLI calls Seamless App-Only Mode: one host window per macOS window, cropped to that window, with no macOS desktop around it. The first argument after the target is passed to the app; if it is a `localhost` URL, Orchard forwards that host port into macOS first, so Safari can reach a dev server running on the host. If it is a file or folder on the host, the app gets its macOS path under `/Volumes/Host` (see [Working across file systems](filesystems.md)).

Options (from `wsm run --help`):

| Option | Effect |
|---|---|
| `--win-frame` | Wrap the app in a standard Windows 11 title bar instead of the app's own macOS title bar |
| `--gui` | Force a graphical window. Needed for Terminal: `wsm run Terminal` opens an inline shell in your current terminal, `wsm run Terminal --gui` opens Terminal.app as a window |
| `--window-id <ID>` | Attach to one specific macOS window. Orchard uses this itself when an app opens a second window (for example Safari's Web Inspector), so each macOS window gets its own host window |

`wsm run` also accepts a `.dmg`, `.pkg` or `.app` path on the host: it installs the package first (as `wsm install` does) and then opens the app.

## Start Menu shortcuts (Windows)

```powershell
wsm apps                     # list the apps installed in macOS
wsm apps --sync-shortcuts    # create a Start Menu shortcut for each of them
```

`wsm apps --sync-shortcuts` creates one `.lnk` per macOS app in the Start Menu folder **Orchard macOS Apps** (`%APPDATA%\Microsoft\Windows\Start Menu\Programs\Orchard macOS Apps`). Each shortcut:

- is named `<App> (macOS)`, so it never collides with a Windows app of the same name (Calculator, Maps, Notes);
- carries the app's real icon, converted from macOS into a Windows `.ico`;
- runs `wsm run "<App>"`, so the app opens as its own window with no console window left behind;
- carries the app's taskbar identity (AppUserModelID `Orchard.macOS.App.<Name>`), the same one the app's running windows use.

That shared identity makes the shortcut and the app's windows one taskbar button. Pinning a running macOS window (right-click its taskbar button, **Pin to taskbar**) pins that app, with its own name and icon, and the pinned button runs `wsm run "<App>"`. Without it, Windows would pin `wsm.exe`. The window sets this itself, so pinning works for apps without a Start Menu shortcut too; the icon comes from the `.ico` Orchard caches in `<data>\icons` the first time the app opens.

Running the sync again removes shortcuts for apps you have since uninstalled from macOS (on Linux, the `.desktop` entries an earlier sync of the same instance wrote; delete those from Orchard 0.1.33 or earlier by hand in `~/.local/share/applications`). An [imported instance](instances.md) gets launchers of its own, named `<App> (<instance>)`, which open the app in that instance. Apps built only for Apple silicon get no launcher, because x86_64 macOS cannot run them; `wsm apps` marks them. Versions before 0.1.3 wrote icon-less `.cmd` files into a folder called "WSM macOS Apps"; the sync deletes that folder.

To make a shortcut for a single app:

```powershell
wsm shortcut Safari
```

`wsm shortcut <app>` writes `<App> (macOS).lnk` to the same Start Menu folder, and with `--desktop` also to your Windows Desktop. Shortcuts are written directly through the Windows shell (`IShellLinkW`), without PowerShell.

Both commands wake a paused VM first, because the icons come from macOS.

## Application launchers (Linux)

On Linux the same commands write freedesktop.org launchers instead:

- `wsm apps --sync-shortcuts` creates a `.desktop` entry per app in `$XDG_DATA_HOME/applications` (default `~/.local/share/applications`), with PNG icons pulled from macOS into the `hicolor` icon theme. Each entry's `StartupWMClass` matches the window class Orchard sets on the app's window, so your dock or panel groups the running window with its launcher.
- `wsm shortcut <app>` creates the launcher and also copies it to your Desktop folder (`$XDG_DESKTOP_DIR` or `~/Desktop`).

## What an app window does

On **Windows** each macOS window is a top-level Win32 window drawn with Direct3D 11 and DirectComposition:

- It moves, resizes, snaps, stacks and minimizes like any other window, and appears in Alt+Tab and on the taskbar. On Windows, drag any edge or corner to resize it. Drag the macOS title bar to move it; the macOS close, minimize and zoom buttons map to the Windows equivalents.
- Closing the host window closes the window in macOS too.
- Corners are rounded to match macOS.
- The macOS menu bar is hidden until you point at the top edge of the window; a menu bar strip then appears above it. Menus, dropdowns and context menus open as their own popups, so they can extend past the edge of the app window.
- Keyboard: Ctrl + letter shortcuts are sent to macOS as Cmd + letter (Ctrl+C, Ctrl+V, Ctrl+S, Ctrl+Shift+Z and so on). F5 sends Cmd+R; F12 and Ctrl+Shift+I send Cmd+Option+I (Safari's Web Inspector). Esc leaves a maximized window.
- Typing: Orchard sends characters for the US keyboard layout, so keep **U.S.** (or ABC) as the input source in macOS. Letters, digits and punctuation then arrive as your own keyboard layout types them, including AltGr characters such as `@` on a German keyboard. Characters outside ASCII, such as umlauts and accented letters, are not typed; copy and paste them instead. This has not been tried in macOS with a non-US keyboard yet.

- Scrolling: the mouse wheel and touchpad scroll the same way as in Windows apps. Sideways scrolling reaches macOS as Shift + wheel, because the virtual mouse has no sideways wheel. Orchard turns off macOS "natural" scrolling once; set `natural_scrolling = true` under `[input]` in [`wsm.toml`](config.md#input) to keep it.
- Windows do not go black or locked when you leave them alone: Orchard turns off the macOS screensaver and keeps the macOS display awake. Screens Setup Assistant shows after a macOS update are skipped. See [macOS settings Orchard applies](config.md#macos-settings-orchard-applies).
- macOS uses the host's time zone, so times and file dates in macOS apps match the host. See [`[guest]`](config.md#guest).

On **Linux** the windows use winit on both Wayland and X11. They follow moves and resizes in macOS, the menu bar appears as a strip at the top of the window when the pointer rests on the top edge, and Ctrl and Cmd are swapped (configurable as `compositor.keyboard_remap`; Terminal and iTerm2 are exempt by default). Typing and scrolling work as described above, but a dead key such as `^` is typed at once instead of waiting for the next key. See [Linux differences](#linux-differences) for what depends on your compositor.

### Several monitors (Windows)

A Mac app opens on the monitor with the mouse pointer. `open_on` under [`[compositor]`](config.md#compositor) changes that to the main monitor, or to the one where the app's window was last. macOS itself still has one screen, so a Mac window can be at most as large as that.

### Mac keyboard

With `keyboard_remap = "native"` under [`[compositor]`](config.md#compositor), the Windows key is Command, Alt is Option and Ctrl stays Control, as VoiceOver and many Mac shortcuts need. Open the app again after changing it.

On Windows, Orchard then takes the Windows key, and Tab and Esc together with Alt or the Windows key, while a Mac window is in front. Tap the **right Ctrl** key alone to give them back to Windows, and tap it again to take them. Ctrl+Alt+Del always stays with Windows, and F5, F11, F12 and Alt+Enter keep their meaning from the list above.

## Several apps side by side

Each `wsm run` opens its own host window, so you can run Safari, Notes and your own app at the same time and arrange them like native apps. Opening a second app does not close or hide the first one (this was fixed in 0.1.3). If another macOS app's window covers part of yours inside the hidden macOS desktop, Orchard masks that area with the last clean pixels of your window instead of showing the other app.

To see which macOS windows exist right now:

```bash
wsm windows
```

It prints each window's macOS window id, owning app, size, position and title, as reported by `orchard-agent`. The id is what `wsm run <app> --window-id <id>` takes.

## Mac apps that use your Windows apps

Mac apps that operate the screen, such as ChatGPT Skydive, can work on your Windows desktop (Windows hosts). Open ChatGPT from its shortcut and start Skydive: Orchard shares your main display while Skydive runs, and Skydive's control bar floats on your Windows desktop. See [ChatGPT Skydive on Windows](tutorials/chatgpt-skydive.md) for setup, limits and how to add other apps.

## The full macOS desktop

Sometimes you need the whole desktop: a system dialog, System Settings, or a permission prompt that no app window shows. Two commands open it in one window:

```bash
wsm view          # attach to an already running VM
wsm start --gui   # start the VM (if needed) and open the desktop window
```

Both accept `--win-frame` for a standard Windows 11 title bar. `wsm view --addr <host:port>` connects to a different VNC address than the one in `wsm.toml`.

Seamless mode keeps the Dock hidden and the desktop icons off (see [macOS settings Orchard applies](config.md#macos-settings-orchard-applies)), so `wsm view` shows the wallpaper and the menu bar only. To see the complete macOS desktop, Dock and desktop icons included:

```bash
wsm view --desktop
```

`--desktop` saves the current Dock and desktop-icon settings in macOS (`~/Library/Application Support/Orchard/desktop-mode.saved`), shows both, and puts the saved settings back when you close the window. If the window does not close normally (for example the VM stops), the next `wsm view` restores them, and the next start of macOS hides both again.

## Install apps

```bash
wsm install ./Rectangle.dmg
wsm install ./SomeTool.pkg
wsm install ./Archive.zip
wsm install ./Xcode_16.xip
wsm install ./MyApp.app
wsm install ./MyApp.dmg --inspect-only   # check the package on the host, do not install
```

[![Install a dmg from the host](media/install-dmg.gif)](media/install-dmg.mp4)

`wsm install` first inspects the package on the host (UDIF trailer for `.dmg`, XAR header for `.pkg`), then copies it into macOS through the host bridge and installs it there:

| Package | What happens in macOS |
|---|---|
| `.dmg` | Mounted read-only; every `.app` inside is copied to `/Applications`, or, if there is no app, the `.pkg` inside is installed |
| `.pkg` / `.mpkg` | Installed with `installer -target /` |
| `.zip`, `.xip`, `.tar*` | Extracted, then handled like the contents of a `.dmg` |
| `.app` (a folder on the host) | Packed with `tar`, transferred, copied to `/Applications` |

After copying, Orchard removes the quarantine attribute, ad-hoc signs third-party apps that fail signature verification, and registers the app with Launch Services. If an app contains only Apple silicon (arm64) code, it reports an error and skips these steps: Orchard's macOS is an Intel (x86_64) Mac, so the app cannot run. For Xcode, run `wsm run Xcode` to review the license and finish setup, or explicitly pass `--accept-xcode-license` at install time (see [Build apps with Swift and Xcode](tutorials/xcode-and-swift.md)).

`.pkg` installers, and the Xcode first-launch steps, run through `sudo -n`. They only succeed if your macOS account can use `sudo` without a password prompt; otherwise the install stops with `ERROR: package installer failed`. In that case, install the package from the macOS desktop (`wsm view`) instead.

### Double-click packages in Explorer (Windows)

```powershell
wsm register-shell
```

This registers per-user (HKCU) file associations so double-clicking a `.dmg`, `.pkg` or `.app` in Explorer runs `wsm install "<file>"`. It needs no administrator rights. On Linux the command only prints a note; use the launchers from `wsm apps --sync-shortcuts` instead.

## Drag and drop

[![Drag and drop between the host and macOS](media/drag-and-drop.gif)](media/drag-and-drop.mp4)

- **Host to macOS:** drop files from Explorer (or your Linux file manager) onto a macOS app window. The files are copied into macOS, into `~/Orchard/Drops`, and opened in that app. Files dropped on Safari open as a new tab. When you drop onto the full desktop viewer, the files go to the folder open in the front Finder window instead.
- **macOS to host:** drag a file out of Finder (or another app) and drop it in Explorer or on the Windows desktop; it is copied to the host. On Windows, to give up the drag, move back over the window it came from and release the button, or press Esc.

Dropped files are copies, not links: editing the copy in macOS does not change the original on the host. To work on host files in place, open them from `/Volumes/Host` (see [Working across file systems](filesystems.md)).

## Clipboard

While at least one Orchard window (an app window or `wsm view`) is open, text you copy on either side can be pasted on the other. On Windows, Orchard checks for changes about every 350 ms and also syncs immediately when you press Ctrl+C, Ctrl+X or Ctrl+V in a macOS window. Text you copy in a Windows app is read once the clipboard has been left alone for a second, or as soon as a macOS window is in front, so that pasting between Windows apps is not disturbed. Text that a password manager marks as private only goes to macOS when you press Ctrl+V in a macOS window. Files copied in Finder are offered to the host clipboard as well. Orchard remembers the last text it synced in each direction, so the two clipboards do not bounce the same text back and forth.

On Linux the clipboard goes through Wayland data-control or X11. `compositor.clipboard_sync = false` in `wsm.toml` turns the sync off on both systems.

## Linux differences

Seamless windows work on both Wayland and X11. These details depend on your compositor (from the README's Project Status):

- **Rounded corners:** always on Wayland; on X11 only when a compositing manager is running.
- **Menus and context menus** are their own surfaces and can extend past the app window: X11 popup windows, and on Wayland subsurfaces at integer scales (buffer scale) or fractional scales (`wp_viewporter`). Compositors without those protocols clip the menus to the window.
- **Drag and drop** works in both directions on Wayland and X11. X11 drag-out offers `text/uri-list` over XDND. Neither shows a drag preview image.
- The Ctrl/Cmd swap, launchers and icons work the same as on Windows. `--win-frame` adds a Windows 11 title bar and only applies on Windows.

## Related

- [Basic commands](basic-commands.md)
- [GPU acceleration](gpu.md)
- [Troubleshooting](troubleshooting.md): windows not appearing, permission prompts
