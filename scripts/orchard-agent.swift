import AppKit
import ApplicationServices
import CoreGraphics
import CoreMedia
import CoreVideo
import CryptoKit
import Darwin
import Foundation
import IOKit.pwr_mgt
import Metal
import VideoToolbox

// `orchard-agent --pty-exec <program> <argv0> [args...]`: launcher for interactive shells.
// The agent spawns itself this way with POSIX_SPAWN_SETSID and the PTY on fd 0, so this
// process is a new session leader; it claims the PTY as its controlling terminal (which XNU
// does not do on open) and execs the shell. Must run before any other top-level code.
if CommandLine.arguments.count >= 4 && CommandLine.arguments[1] == "--pty-exec" {
    _ = ioctl(0, TIOCSCTTY, 0)
    let program = CommandLine.arguments[2]
    var cargs: [UnsafeMutablePointer<CChar>?] = CommandLine.arguments[3...].map { strdup($0) } + [nil]
    execv(program, &cargs)
    perror("orchard-agent: exec \(program)")
    exit(127)
}

// Orchard (wsm-rs) Native macOS Guest Agent, protocol v2.
// Compiled natively with Apple Swift (`swiftc -O orchard-agent.swift`).
// Listens on TCP 0.0.0.0:47901 (forwarded by QEMU to the host's 127.0.0.1:47901).
// `ORCHARD_AGENT_PORT` overrides the listen port (used for side-by-side testing) and
// `ORCHARD_AGENT_NO_PORT_MIRROR=1` disables host localhost port mirroring.

let agentVersion = "2.2.6"
let agentProtocol = 2
let defaultAgentPort: UInt16 = 47901
/// When this agent process started (Unix seconds). Reported by `ping` and `version` so the
/// host can tell a restarted agent (new macOS session) from the one it already set up.
let agentStartedAt = Int(Date().timeIntervalSince1970)

func resolveAgentPort() -> UInt16 {
    if let raw = ProcessInfo.processInfo.environment["ORCHARD_AGENT_PORT"],
       let v = Int(raw.trimmingCharacters(in: .whitespaces)), v > 0, v <= 65535
    {
        return UInt16(v)
    }
    return defaultAgentPort
}

let agentPort: UInt16 = resolveAgentPort()

/// A request-level error reported back to the client as `{"ok":false,"error":...}`.
struct RequestError: Error {
    let message: String
    init(_ message: String) { self.message = message }
}

/// Home directory, honouring `$HOME` first so a test instance can run with its own token file.
func agentHomeDir() -> String {
    if let h = ProcessInfo.processInfo.environment["HOME"], !h.isEmpty {
        return h
    }
    return NSHomeDirectory()
}

/// Percent-encode a single URL path component (RFC 3986 unreserved characters only).
func pctEncodeComponent(_ s: String) -> String? {
    var allowed = CharacterSet.alphanumerics.intersection(CharacterSet(charactersIn: Unicode.Scalar(0)...Unicode.Scalar(127)))
    allowed.insert(charactersIn: "-._~")
    return s.addingPercentEncoding(withAllowedCharacters: allowed)
}

struct WinInfo {
    let id: UInt32
    let ownerPID: pid_t
    let owner: String
    let title: String
    let x: Int
    let y: Int
    let w: Int
    let h: Int
    let layer: Int

    // The response is serialized once at the socket. Keep window polls out of
    // the encode-to-Data, decode-to-object round trip on translated runtimes.
    var payload: [String: Any] {
        ["id": id, "owner": owner, "title": title, "x": x, "y": y, "w": w, "h": h, "layer": layer]
    }
}

func listAppWindows() -> [WinInfo] {
    return listAllWindows().filter { $0.layer == 0 && $0.w >= 100 && $0.h >= 60 }
}

/// Double -> Int without trapping on NaN, infinity, or out-of-range values.
func safeInt(_ v: Double?) -> Int {
    guard let d = v, d.isFinite else { return 0 }
    return Int(max(-1_000_000, min(1_000_000, d)))
}

private let ignoredWindowOwners: Set<String> = [
    "Window Server", "Dock", "Control Center", "SystemUIServer",
    "Spotlight", "Notification Center", "NotificationCenter", "Wallpaper",
    "WindowManager", "loginwindow", "TextInputMenuAgent", "TextInputSwitcher",
    "universalAccessAuthWarn", "CursorUIViewService", "KeyboardSetupAssistant",
]

/// The same programs by the file that runs: `kCGWindowOwnerName` is translated on a macOS that is
/// not in English, where Notification Center's window over the whole screen passed as an app's.
private let ignoredSystemPrograms: Set<String> = [
    "WindowServer", "Dock", "ControlCenter", "SystemUIServer", "Spotlight", "NotificationCenter",
    "Wallpaper", "WallpaperAgent", "WindowManager", "loginwindow", "TextInputMenuAgent",
    "TextInputSwitcher", "universalAccessAuthWarn", "CursorUIViewService", "KeyboardSetupAssistant",
]

/// Whether `pid` runs one of `ignoredSystemPrograms` from macOS's own system folder.
func isSystemProgram(_ pid: Int32) -> Bool {
    guard pid > 0 else { return false }
    var buf = [CChar](repeating: 0, count: 4 * Int(MAXPATHLEN))
    guard proc_pidpath(pid, &buf, UInt32(buf.count)) > 0 else { return false }
    let path = String(cString: buf)
    return path.hasPrefix("/System/")
        && ignoredSystemPrograms.contains((path as NSString).lastPathComponent)
}

func listAllWindows() -> [WinInfo] {
    let opts: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
    guard let list = CGWindowListCopyWindowInfo(opts, kCGNullWindowID) as? [[String: Any]] else {
        return []
    }
    var result: [WinInfo] = []
    var systemPrograms: [Int32: Bool] = [:]
    for entry in list {
        let layer = (entry[kCGWindowLayer as String] as? Int) ?? -1
        // Normal app windows (0), panels/sheets (3..19), and NSMenu popups/dropdowns (101)
        if layer < 0 || layer >= 500 || layer == 20 || layer == 24 || layer == 25 { continue }
        if let alpha = entry[kCGWindowAlpha as String] as? Double,
            // A closing menu fades out: its last frames would stay on the host as a ghost.
            alpha <= 0.01 || (layer >= 20 && alpha < 0.95) { continue }
        let owner = (entry[kCGWindowOwnerName as String] as? String) ?? ""
        if owner.isEmpty || ignoredWindowOwners.contains(owner) { continue }
        guard let bounds = entry[kCGWindowBounds as String] as? [String: Any] else { continue }
        let x = safeInt(bounds["X"] as? Double)
        let y = safeInt(bounds["Y"] as? Double)
        let w = safeInt(bounds["Width"] as? Double)
        let h = safeInt(bounds["Height"] as? Double)
        if w < 24 || h < 16 { continue }
        if w > 3840 || h > 2160 { continue }
        let wid = UInt32(clamping: (entry[kCGWindowNumber as String] as? Int) ?? 0)
        let title = (entry[kCGWindowName as String] as? String) ?? owner
        let ownerPID = (entry[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value ?? 0
        let isSystem = systemPrograms[ownerPID] ?? isSystemProgram(ownerPID)
        systemPrograms[ownerPID] = isSystem
        if isSystem { continue }
        result.append(WinInfo(id: wid, ownerPID: ownerPID, owner: owner, title: title, x: x, y: y, w: w, h: h, layer: layer))
    }
    return result
}

func findWindowById(_ wid: UInt32) -> WinInfo? {
    return listAppWindows().first(where: { $0.id == wid })
}

func canonicalOwnerNeedles(_ appName: String) -> [String] {
    let raw = appName.lowercased()
        .replacingOccurrences(of: ".app", with: "")
        .replacingOccurrences(of: "com.apple.", with: "")
        .trimmingCharacters(in: .whitespacesAndNewlines)
    switch raw {
    case "vscode", "vs code", "code", "visual studio code", "com.microsoft.vscode":
        return ["code", "visual studio code", "electron"]
    case "appstore", "app store":
        return ["app store"]
    case "zed", "dev.zed.zed":
        return ["zed"]
    case "xcode", "com.apple.dt.xcode":
        return ["xcode"]
    default:
        return [raw]
    }
}

/// Only send AppleEvents (`osascript`) to apps whose scripting dictionary supports window bounds
/// and is explicitly used for Safari/Finder orchestration. Avoiding AppleEvents for all other apps
/// (App Store, VS Code, Zed, Xcodes, Notes, etc.) eliminates macOS Automation TCC permission popups!
func allowsAppleEvents(_ appName: String) -> Bool {
    let raw = appName.lowercased()
        .replacingOccurrences(of: ".app", with: "")
        .replacingOccurrences(of: "com.apple.", with: "")
        .trimmingCharacters(in: .whitespacesAndNewlines)
    return raw == "safari" || raw == "finder"
}

/// What an app is called in every language: its bundle's file name ("Notes") and its bundle ID, with
/// and without Apple's prefix. `localizedName` and `kCGWindowOwnerName` are translated on a macOS
/// that is not in English ("Notizen"), but the host asks for the app by its file name.
func untranslatedNames(_ running: NSRunningApplication) -> [String] {
    let bid = (running.bundleIdentifier ?? "").lowercased()
    let file = running.bundleURL?.deletingPathExtension().lastPathComponent.lowercased() ?? ""
    return [file, bid, bid.replacingOccurrences(of: "com.apple.", with: "")].filter { !$0.isEmpty }
}

func listWindowsForApp(_ appName: String) -> [WinInfo] {
    let needles = canonicalOwnerNeedles(appName)
    let wins = listAppWindows()
    let exact = wins.filter { w in needles.contains(w.owner.lowercased()) }
    if !exact.isEmpty {
        return exact
    }
    var asked: [Int32: Bool] = [:]
    let byFile = wins.filter { w in
        if let known = asked[w.ownerPID] { return known }
        let names = NSRunningApplication(processIdentifier: w.ownerPID).map(untranslatedNames) ?? []
        let same = names.contains(where: { needles.contains($0) })
        asked[w.ownerPID] = same
        return same
    }
    if !byFile.isEmpty {
        return byFile
    }
    return wins.filter { w in
        let o = w.owner.lowercased()
        let t = w.title.lowercased()
        return needles.contains(where: { o.contains($0) || t.contains($0) })
    }
}

func isAuxChildTitle(_ title: String) -> Bool {
    let t = title.lowercased()
    return t.contains("web inspector")
        || t.contains("inspector")
        || t.contains("settings")
        || t.contains("preferences")
        || t.contains("downloads")
}

func findWindow(matching appName: String) -> WinInfo? {
    let matches = listWindowsForApp(appName)
    // Prefer primary app windows over detached auxiliary windows (like Safari's Web Inspector)
    // so `wsm run safari` NEVER opens only an orphaned Web Inspector window!
    let primary = matches.filter { !isAuxChildTitle($0.title) }
    if !primary.isEmpty {
        return primary.max(by: { ($0.w * $0.h) < ($1.w * $1.h) })
    }
    return nil
}

@discardableResult
func runProc(_ path: String, _ args: [String], timeout: TimeInterval = 5.0) -> (Int32, String) {
    do {
        let r = try spawnCapture(
            path: path, argv: [path] + args, env: nil, cwd: nil,
            timeout: timeout, maxBytes: 16 << 20
        )
        if r.timedOut { return (-2, "timeout") }
        let out = String(decoding: r.stdout, as: UTF8.self)
        if r.exitCode == 0 { return (0, out) }
        return (r.exitCode, out + String(decoding: r.stderr, as: UTF8.self))
    } catch let e as RequestError {
        return (-1, e.message)
    } catch {
        return (-1, "\(error)")
    }
}

func resolveAppTarget(_ app: String) -> String {
    let fm = FileManager.default
    let home = fm.homeDirectoryForCurrentUser.path
    let lower = app.lowercased().replacingOccurrences(of: ".app", with: "").trimmingCharacters(in: .whitespacesAndNewlines)
    if lower == "vscode" || lower == "vs code" || lower == "code" || lower == "visual studio code" {
        if fm.fileExists(atPath: "/Applications/Visual Studio Code.app") {
            return "/Applications/Visual Studio Code.app"
        }
    }
    if lower == "appstore" || lower == "app store" {
        if fm.fileExists(atPath: "/System/Applications/App Store.app") {
            return "/System/Applications/App Store.app"
        }
    }
    let cap = app.prefix(1).uppercased() + app.dropFirst()
    let candidates = [
        app,
        "\(home)/\(app)/\(app).app",
        "\(home)/\(cap)/\(cap).app",
        "/Applications/\(app).app",
        "/Applications/\(cap).app",
        "/System/Applications/\(app).app",
        "/System/Applications/\(cap).app",
        "/System/Applications/Utilities/\(app).app",
        "/System/Applications/Utilities/\(cap).app",
        "/System/Volumes/Preboot/Cryptexes/App/System/Applications/\(cap).app",
    ]
    for c in candidates {
        if c.hasSuffix(".app") && fm.fileExists(atPath: c) {
            return c
        }
    }
    // Support versioned bundles installed by Xcodes.app (e.g. /Applications/Xcode-16.4.0.app)
    let needle = app.lowercased().replacingOccurrences(of: ".app", with: "")
    if let items = try? fm.contentsOfDirectory(atPath: "/Applications") {
        let prefix = needle + "-"
        if let match = items
            .filter({ $0.lowercased().hasPrefix(prefix) && $0.hasSuffix(".app") })
            .sorted(by: >)
            .first
        {
            return "/Applications/\(match)"
        }
    }
    if let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: app) {
        return url.path
    }
    return app
}

func listInstalledMacApps() -> [[String: Any]] {
    let fm = FileManager.default
    let home = fm.homeDirectoryForCurrentUser.path
    let dirs = [
        "/Applications",
        "\(home)/Applications",
        "/System/Applications",
        "/System/Applications/Utilities",
    ]
    var seen = Set<String>()
    var results: [[String: Any]] = []
    for dir in dirs {
        guard let entries = try? fm.contentsOfDirectory(atPath: dir) else { continue }
        for entry in entries.sorted() {
            guard entry.hasSuffix(".app") else { continue }
            let full = "\(dir)/\(entry)"
            let baseName = String(entry.dropLast(4))
            let key = baseName.lowercased()
            if seen.contains(key) { continue }
            seen.insert(key)

            let plistPath = "\(full)/Contents/Info.plist"
            var bundleId = "unknown"
            var version = "1.0"
            var displayName = baseName
            if let dict = NSDictionary(contentsOfFile: plistPath) {
                if let bid = dict["CFBundleIdentifier"] as? String, !bid.isEmpty {
                    bundleId = bid
                }
                if let v = dict["CFBundleShortVersionString"] as? String, !v.isEmpty {
                    version = v
                } else if let v = dict["CFBundleVersion"] as? String, !v.isEmpty {
                    version = v
                }
                if let dn = dict["CFBundleDisplayName"] as? String, !dn.isEmpty {
                    displayName = dn
                } else if let bn = dict["CFBundleName"] as? String, !bn.isEmpty {
                    displayName = bn
                }
            }
            results.append([
                "name": baseName,
                "display_name": displayName,
                "bundle_id": bundleId,
                "version": version,
                "path": full,
            ])
        }
    }
    return results
}

func extractAppIconBgra(_ app: String, size: Int = 64) -> String? {
    let path = resolveAppTarget(app)
    let icon: NSImage
    if path.hasSuffix(".app") && FileManager.default.fileExists(atPath: path) {
        icon = NSWorkspace.shared.icon(forFile: path)
    } else if let running = NSWorkspace.shared.runningApplications.first(where: {
        ($0.localizedName?.lowercased() ?? "") == app.lowercased()
    }), let img = running.icon {
        icon = img
    } else {
        return nil
    }

    let width = size
    let height = size
    var bgra = [UInt8](repeating: 0, count: width * height * 4)
    let colorSpace = CGColorSpaceCreateDeviceRGB()
    let bitmapInfo = CGBitmapInfo.byteOrder32Little.rawValue | CGImageAlphaInfo.premultipliedFirst.rawValue
    var nsRect = NSRect(x: 0, y: 0, width: width, height: height)
    guard let cgImg = icon.cgImage(forProposedRect: &nsRect, context: nil, hints: nil) else { return nil }
    // Keep the pixel buffer pinned for the whole lifetime of the bitmap context.
    let drawn: Bool = bgra.withUnsafeMutableBytes { raw in
        guard let ctx = CGContext(
            data: raw.baseAddress,
            width: width,
            height: height,
            bitsPerComponent: 8,
            bytesPerRow: width * 4,
            space: colorSpace,
            bitmapInfo: bitmapInfo
        ) else { return false }
        ctx.interpolationQuality = .high
        ctx.draw(cgImg, in: CGRect(x: 0, y: 0, width: width, height: height))
        return true
    }
    if !drawn { return nil }
    return Data(bgra).base64EncodedString()
}

/// Apps that have a seamless window on the host, by their name needles. Activating one app
/// hides the other macOS apps (so their windows never show through), but never these: a
/// hidden app has no window on screen, and its host window would take that as the app having
/// closed. Names, not pids: a just-launched app may not be listed as running yet.
var seamlessAppNeedles = Set<String>()
let seamlessLock = NSLock()

func appMatches(_ running: NSRunningApplication, _ needles: [String]) -> Bool {
    let name = (running.localizedName ?? "").lowercased()
    let others = untranslatedNames(running)
    return needles.contains(where: { name.contains($0) || others.contains($0) })
}

/// The running app called `needles`. One with exactly that name goes before one that contains it.
func runningApp(_ needles: [String]) -> NSRunningApplication? {
    let apps = NSWorkspace.shared.runningApplications
    return apps.first(where: { app in
        needles.contains((app.localizedName ?? "").lowercased())
            || untranslatedNames(app).contains(where: { needles.contains($0) })
    }) ?? apps.first(where: { appMatches($0, needles) })
}

func activateAppInProcess(_ app: String) {
    let needles = canonicalOwnerNeedles(app)
    seamlessLock.lock()
    seamlessAppNeedles.formUnion(needles)
    let keep = Array(seamlessAppNeedles)
    seamlessLock.unlock()
    var found = false
    if let running = runningApp(needles) {
        running.unhide()
        running.activate(options: .activateAllWindows)
        // Since macOS 14 activation is cooperative: a background agent's activate() is ignored
        // while another visible app is frontmost. LaunchServices always brings the app forward.
        if NSWorkspace.shared.frontmostApplication?.processIdentifier != running.processIdentifier,
           let url = running.bundleURL {
            runProc("/usr/bin/open", ["-a", url.path])
        }
        found = true
    }
    // Hide other regular macOS apps so no background window (Finder, Terminal, etc.)
    // can ever steal the screen or bleed over the active seamless app!
    if found {
        for other in NSWorkspace.shared.runningApplications {
            if other.activationPolicy == .regular && !other.isHidden && !appMatches(other, keep) {
                other.hide()
            }
        }
    }
}

/// The host closed the seamless window of `app`: it may be hidden again.
func forgetSeamlessApp(_ app: String) {
    seamlessLock.lock()
    seamlessAppNeedles.subtract(canonicalOwnerNeedles(app))
    seamlessLock.unlock()
}

func resizeViaAX(_ app: String, x: Int, y: Int, w: Int, h: Int) -> Bool {
    guard AXIsProcessTrusted() else { return false }
    let needle = app.lowercased().replacingOccurrences(of: ".app", with: "")
    guard let running = runningApp([needle]) else { return false }

    let appEl = AXUIElementCreateApplication(running.processIdentifier)
    var winsRef: CFTypeRef?
    guard AXUIElementCopyAttributeValue(appEl, kAXWindowsAttribute as CFString, &winsRef) == .success,
          let axWins = winsRef as? [AXUIElement],
          let winEl = axWins.first
    else { return false }

    var pt = CGPoint(x: x, y: y)
    var sz = CGSize(width: w, height: h)
    if let posVal = AXValueCreate(.cgPoint, &pt) {
        AXUIElementSetAttributeValue(winEl, kAXPositionAttribute as CFString, posVal)
    }
    if let szVal = AXValueCreate(.cgSize, &sz) {
        AXUIElementSetAttributeValue(winEl, kAXSizeAttribute as CFString, szVal)
    }
    return true
}

@discardableResult
func runAppleScriptInProcess(_ source: String) -> Bool {
    // Run via /usr/bin/osascript subprocess with a strict 2.5s timeout so a modal sheet
    // can never wedge orchard-agent or cause host RPC timeouts.
    let (rc, _) = runProc("/usr/bin/osascript", ["-e", source], timeout: 2.5)
    return rc == 0
}

func screenWidth() -> Int {
    return max(640, Int(CGDisplayPixelsWide(CGMainDisplayID())))
}

func screenHeight() -> Int {
    return max(480, Int(CGDisplayPixelsHigh(CGMainDisplayID())))
}

func clampWindowOnScreenIfNeeded(_ app: String, _ win: WinInfo) -> WinInfo {
    guard allowsAppleEvents(app) else { return win }
    let sw = screenWidth()
    let sh = screenHeight()
    // Only self-heal when a window genuinely overflows the guest display
    if win.x < 0 || win.y < 25 || win.x + win.w > sw || win.y + win.h > sh {
        let clampedW = max(320, min(win.w, sw))
        let clampedH = max(200, min(win.h, sh - 25))
        let x = max(0, min(win.x, sw - clampedW))
        let y = max(25, min(win.y, sh - clampedH))
        let displayApp = app.prefix(1).uppercased() + app.dropFirst()
        let script = "try\ntell application \"\(displayApp)\" to set bounds of front window to {\(x), \(y), \(x + clampedW), \(y + clampedH)}\nend try"
        runAppleScriptInProcess(script)
        return findWindow(matching: app) ?? win
    }
    return win
}

func launchApp(_ app: String, url: String?) -> (WinInfo?, String?) {
    let target = resolveAppTarget(app)
    // `open -a <app> <file>` hands the file to that app. `open <path>.app <file>` would open
    // the file with its default handler instead (Finder for a folder).
    let hasURL = !(url ?? "").isEmpty
    var args: [String] = []
    if target.hasSuffix(".app") && !hasURL {
        args.append(target)
    } else {
        args.append(contentsOf: ["-a", target])
    }
    // Windows the app already has: opening a file or folder in a running app adds a window,
    // and that new window (not the app's biggest old one) is the one to show.
    var before: Set<UInt32>? = nil
    if let u = url, !u.isEmpty {
        args.append(u)
        before = Set(listWindowsForApp(app).map { $0.id })
    }
    let (rc, out) = runProc("/usr/bin/open", args)
    if rc != 0 {
        let detail = out.trimmingCharacters(in: .whitespacesAndNewlines)
        return (nil, detail.isEmpty ? "macOS application '\(app)' not found" : detail)
    }
    activateAppInProcess(app)

    if let known = before, !known.isEmpty {
        for _ in 0..<60 {
            let fresh = listWindowsForApp(app).filter { !known.contains($0.id) && !isAuxChildTitle($0.title) }
            if let w = fresh.max(by: { ($0.w * $0.h) < ($1.w * $1.h) }) {
                return (clampWindowOnScreenIfNeeded(app, w), nil)
            }
            Thread.sleep(forTimeInterval: 0.08)
        }
        // The app brought an existing window forward (the file or folder was already open, or
        // it opened in a tab): window lists run front to back, so take the app's frontmost.
        if let w = listWindowsForApp(app).first(where: { !isAuxChildTitle($0.title) }) {
            return (clampWindowOnScreenIfNeeded(app, w), nil)
        }
    }

    // Fast poll first (600ms) so we avoid spawning osascript when `/usr/bin/open` already created a window
    for _ in 0..<8 {
        if let w = findWindow(matching: app) {
            return (clampWindowOnScreenIfNeeded(app, w), nil)
        }
        Thread.sleep(forTimeInterval: 0.075)
    }

    // Ensure scriptable apps (Safari/Finder) reopen a window if all windows were previously closed;
    // never send AppleEvents to arbitrary apps (App Store, VS Code, Zed, etc.) to avoid TCC prompts!
    let displayApp = app.prefix(1).uppercased() + app.dropFirst()
    if allowsAppleEvents(app) && findWindow(matching: app) == nil {
        let reopenScript = """
        try
          tell application "\(displayApp)"
            reopen
            activate
          end tell
        end try
        """
        runAppleScriptInProcess(reopenScript)
    }

    for _ in 0..<75 {
        if let w = findWindow(matching: app) {
            return (clampWindowOnScreenIfNeeded(app, w), nil)
        }
        Thread.sleep(forTimeInterval: 0.08)
    }
    if let w = findWindow(matching: app) {
        return (clampWindowOnScreenIfNeeded(app, w), nil)
    }
    return (nil, nil)
}

func resizeAppWindow(_ app: String, w: Int, h: Int) -> WinInfo? {
    let sw = screenWidth()
    let sh = screenHeight()
    let displayApp = app.prefix(1).uppercased() + app.dropFirst()
    let clampedW = max(320, min(w, sw))
    let clampedH = max(200, min(h, sh - 25))
    let cur = findWindow(matching: app)
    let x = max(0, min(cur?.x ?? 0, sw - clampedW))
    let y = max(25, min(cur?.y ?? 25, sh - clampedH))
    activateAppInProcess(app)

    if resizeViaAX(app, x: x, y: y, w: clampedW, h: clampedH) {
        return findWindow(matching: app)
    }

    if allowsAppleEvents(app) {
        let script = """
        try
          tell application "\(displayApp)"
            set bounds of front window to {\(x), \(y), \(x + clampedW), \(y + clampedH)}
          end tell
        end try
        """
        runAppleScriptInProcess(script)
    }
    return findWindow(matching: app)
}

var lastTiledKey: String = ""

func windowsOverlap(_ a: WinInfo, _ b: WinInfo) -> Bool {
    return a.x < b.x + b.w
        && a.x + a.w > b.x
        && a.y < b.y + b.h
        && a.y + a.h > b.y
}

func scriptableWindowIds(for displayApp: String) -> Set<UInt32> {
    guard allowsAppleEvents(displayApp) else { return [] }
    let script = "try\ntell application \"\(displayApp)\" to get id of every window\nend try"
    let (rc, out) = runProc("/usr/bin/osascript", ["-e", script], timeout: 2.0)
    guard rc == 0 else { return [] }
    var ids: Set<UInt32> = []
    for part in out.split(whereSeparator: { $0 == "," || $0.isWhitespace }) {
        if let v = UInt32(part) {
            ids.insert(v)
        }
    }
    return ids
}

func isAttachedModalDialog(_ child: WinInfo, parent: WinInfo) -> Bool {
    if child.id == parent.id || isAuxChildTitle(child.title) {
        return false
    }
    if child.w < 320 || child.h < 240 {
        return true
    }
    // A wide list hanging from the parent's toolbar (Safari's address bar suggestions).
    // A window with a title of its own is a document.
    if (child.title.isEmpty || child.title == child.owner)
        && child.x >= parent.x - 2 && child.y >= parent.y && child.y - parent.y <= 140
        && child.x + child.w <= parent.x + parent.w + 2 && child.y + child.h <= parent.y + parent.h + 2
        && child.w * child.h * 2 < parent.w * parent.h {
        return true
    }
    if child.w <= 760 && child.h <= 640 {
        let smaller = child.w + 40 <= parent.w && child.h + 40 <= parent.h
            && (child.w * child.h * 100) < (parent.w * parent.h * 70)
        let nearlyInside = child.x >= parent.x - 20
            && child.y >= parent.y - 20
            && (child.x + child.w) <= (parent.x + parent.w + 20)
            && (child.y + child.h) <= (parent.y + parent.h + 20)
        if smaller && nearlyInside {
            return true
        }
    }
    return false
}

/// Keep primary and ALL detached child windows (e.g. Safari + multiple Web Inspectors from
/// different tabs) strictly non-overlapping inside macOS so windows never bleed onto each other.
/// Attached modal dialogs/sheets are skipped so they stay centered over their parent window.
@discardableResult
func tileAppWindowsNonOverlapping(_ app: String, wins: [WinInfo]) -> [[String: Any]] {
    let sw = screenWidth()
    let sh = screenHeight()
    let topY = 25
    let usableH = max(240, sh - topY)
    let gap = 6

    let candidates = wins.filter { $0.layer == 0 && $0.w >= 320 && $0.h >= 240 }
    let primaryRef = candidates.max(by: { ($0.w * $0.h) < ($1.w * $1.h) })
    let realWins = candidates.filter { w in
        guard let p = primaryRef, w.id != p.id else { return true }
        return !isAttachedModalDialog(w, parent: p)
    }
    if realWins.count < 2 {
        lastTiledKey = ""
        return []
    }

    // Check pairwise overlap across ALL real windows (including Inspector #1 vs Inspector #2!)
    var anyOverlap = false
    for i in 0..<realWins.count {
        for j in (i + 1)..<realWins.count {
            if windowsOverlap(realWins[i], realWins[j]) {
                anyOverlap = true
                break
            }
        }
        if anyOverlap { break }
    }
    if !anyOverlap {
        lastTiledKey = ""
        return []
    }

    let displayApp = app.prefix(1).uppercased() + app.dropFirst()
    let scriptableIds = scriptableWindowIds(for: displayApp)

    var docWins: [WinInfo] = []
    var auxWins: [WinInfo] = []
    if !scriptableIds.isEmpty {
        for w in realWins {
            if scriptableIds.contains(w.id) {
                docWins.append(w)
            } else {
                auxWins.append(w)
            }
        }
    } else {
        // Fallback for non-scriptable apps: widest window is primary, rest are aux
        let sortedByWidth = realWins.sorted { $0.w > $1.w }
        if let first = sortedByWidth.first {
            docWins.append(first)
            auxWins.append(contentsOf: sortedByWidth.dropFirst())
        }
    }

    // Helper: assign vertical stack rects inside a column (x, topY, w, usableH)
    func verticalSlots(count: Int, x: Int, w: Int) -> [(Int, Int, Int, Int)] {
        guard count > 0 else { return [] }
        let totalGap = gap * (count - 1)
        let eachH = max(240, (usableH - totalGap) / count)
        var out: [(Int, Int, Int, Int)] = []
        for idx in 0..<count {
            let sy = topY + idx * (eachH + gap)
            let shSlot = (idx == count - 1) ? max(240, sh - sy) : eachH
            out.append((x, sy, w, shSlot))
        }
        return out
    }

    // Helper: assign 2D grid slots inside a region (rx, topY, rw, usableH)
    func gridSlots(count: Int, rx: Int, rw: Int) -> [(Int, Int, Int, Int)] {
        guard count > 0 else { return [] }
        if count <= 2 {
            return verticalSlots(count: count, x: rx, w: rw)
        }
        let cols = 2
        let rows = (count + cols - 1) / cols
        let colW = max(360, (rw - gap * (cols - 1)) / cols)
        let rowH = max(240, (usableH - gap * (rows - 1)) / rows)
        var out: [(Int, Int, Int, Int)] = []
        for idx in 0..<count {
            let r = idx / cols
            let c = idx % cols
            let sx = rx + c * (colW + gap)
            let sy = topY + r * (rowH + gap)
            let swSlot = (c == cols - 1) ? max(360, (rx + rw) - sx) : colW
            let shSlot = (r == rows - 1) ? max(240, sh - sy) : rowH
            out.append((sx, sy, swSlot, shSlot))
        }
        return out
    }

    var docTargets: [(WinInfo, (Int, Int, Int, Int))] = []
    var auxSlots: [(Int, Int, Int, Int)] = []

    if auxWins.isEmpty {
        // Only scriptable windows (e.g. 2+ Safari browser windows): tile side-by-side or grid
        let cols = docWins.count <= 2 ? docWins.count : 2
        let rows = (docWins.count + cols - 1) / cols
        let colW = max(480, (sw - gap * (cols - 1)) / cols)
        let rowH = max(260, (usableH - gap * (rows - 1)) / rows)
        for (idx, w) in docWins.enumerated() {
            let r = idx / cols
            let c = idx % cols
            let sx = c * (colW + gap)
            let sy = topY + r * (rowH + gap)
            let swSlot = (c == cols - 1) ? max(480, sw - sx) : colW
            let shSlot = (r == rows - 1) ? max(260, sh - sy) : rowH
            docTargets.append((w, (sx, sy, swSlot, shSlot)))
        }
    } else if docWins.isEmpty {
        auxSlots = gridSlots(count: auxWins.count, rx: 0, rw: sw)
    } else if auxWins.count == 1 {
        let aux = auxWins[0]
        let auxCenterX = aux.x + aux.w / 2
        let maxAuxW = max(480, sw - 640 - gap)
        if auxCenterX >= sw / 2 {
            let auxW = min(aux.w, maxAuxW)
            let auxX = max(640 + gap, min(aux.x, sw - auxW))
            let leftW = max(640, auxX - gap)
            let leftSlots = verticalSlots(count: docWins.count, x: 0, w: leftW)
            for (w, slot) in zip(docWins, leftSlots) {
                let keepH = (docWins.count == 1) ? max(240, min(w.h, usableH)) : slot.3
                let keepY = (docWins.count == 1) ? max(topY, min(w.y, sh - keepH)) : slot.1
                docTargets.append((w, (slot.0, keepY, slot.2, keepH)))
            }
            auxSlots = [(auxX, max(topY, min(aux.y, sh - 240)), auxW, min(aux.h, usableH))]
        } else {
            let auxW = min(aux.w, maxAuxW)
            let rightX = min(sw - 640, aux.x + auxW + gap)
            let rightW = max(640, sw - rightX)
            let rightSlots = verticalSlots(count: docWins.count, x: rightX, w: rightW)
            for (w, slot) in zip(docWins, rightSlots) {
                let keepH = (docWins.count == 1) ? max(240, min(w.h, usableH)) : slot.3
                let keepY = (docWins.count == 1) ? max(topY, min(w.y, sh - keepH)) : slot.1
                docTargets.append((w, (slot.0, keepY, slot.2, keepH)))
            }
            auxSlots = [(max(0, aux.x), max(topY, min(aux.y, sh - 240)), auxW, min(aux.h, usableH))]
        }
    } else {
        // 2+ auxiliary windows (e.g. Safari + 2 or more detached Web Inspectors):
        // Give primary document window(s) a clean left column and split the right area into
        // strictly non-overlapping bands (2 vertical halves for 2, or 2-column grid for 3+).
        let rightW = (auxWins.count == 2) ? min(800, sw - 640 - gap) : min(1160, sw - 640 - gap)
        let leftW = max(640, sw - rightW - gap)
        let rightX = leftW + gap
        let leftSlots = verticalSlots(count: docWins.count, x: 0, w: leftW)
        for (w, slot) in zip(docWins, leftSlots) {
            let keepH = (docWins.count == 1) ? max(240, min(w.h, usableH)) : slot.3
            let keepY = (docWins.count == 1) ? max(topY, min(w.y, sh - keepH)) : slot.1
            docTargets.append((w, (slot.0, keepY, slot.2, keepH)))
        }
        auxSlots = gridSlots(count: auxWins.count, rx: rightX, rw: rightW)
    }

    // Apply all scriptable document window bounds in a single fast AppleScript call
    var scriptLines: [String] = []
    for (w, t) in docTargets {
        if scriptableIds.contains(w.id)
            && (abs(w.x - t.0) > 6 || abs(w.y - t.1) > 6 || abs(w.w - t.2) > 6 || abs(w.h - t.3) > 6)
        {
            scriptLines.append(
                "try\n  set bounds of window id \(w.id) to {\(t.0), \(t.1), \(t.0 + t.2), \(t.1 + t.3)}\nend try"
            )
        }
    }
    if !scriptLines.isEmpty {
        let body = scriptLines.joined(separator: "\n")
        let fullScript = "try\ntell application \"\(displayApp)\"\n\(body)\nend tell\nend try"
        runAppleScriptInProcess(fullScript)
    }

    // Match auxWins (already in front-to-back z-order!) to non-overlapping auxSlots.
    // First keep any auxWin already sitting cleanly inside a slot; then assign remaining
    // front-most windows to the farthest free slot first so the top stacked window moves
    // OUT of the shared stack first, cleanly uncovering the window(s) underneath!
    var usedSlots = Set<Int>()
    var assigned: [(WinInfo, (Int, Int, Int, Int))] = []
    var unassignedAux: [WinInfo] = []

    for w in auxWins {
        var matchedIdx: Int? = nil
        for (si, s) in auxSlots.enumerated() where !usedSlots.contains(si) {
            if abs(w.x - s.0) <= 28 && abs(w.y - s.1) <= 28
                && abs(w.w - s.2) <= 28 && abs(w.h - s.3) <= 28
            {
                matchedIdx = si
                break
            }
        }
        if let si = matchedIdx {
            usedSlots.insert(si)
            assigned.append((w, auxSlots[si]))
        } else {
            unassignedAux.append(w)
        }
    }

    var freeSlots = auxSlots.enumerated().filter { !usedSlots.contains($0.offset) }.map { $0.element }
    for w in unassignedAux {
        guard !freeSlots.isEmpty else { break }
        // Pick the free slot farthest from (w.x, w.y) first so the top-most window vacates
        // any shared stacked origin (e.g. moves down to bottom-right), leaving the lower
        // window cleanly uncovered in the top-right slot!
        var bestIdx = 0
        var bestDist = -1
        for (idx, s) in freeSlots.enumerated() {
            let d = abs(s.0 - w.x) + abs(s.1 - w.y)
            if d > bestDist {
                bestDist = d
                bestIdx = idx
            }
        }
        let chosen = freeSlots.remove(at: bestIdx)
        assigned.append((w, chosen))
    }

    var hidMoves: [[String: Any]] = []
    for (w, t) in assigned {
        if abs(w.x - t.0) > 16 || abs(w.y - t.1) > 16 || abs(w.w - t.2) > 16 || abs(w.h - t.3) > 16 {
            hidMoves.append([
                "id": Int(w.id),
                "fx": w.x,
                "fy": w.y,
                "fw": w.w,
                "fh": w.h,
                "tx": t.0,
                "ty": t.1,
                "tw": t.2,
                "th": t.3,
            ])
        }
    }
    return hidMoves
}

var lastExportedDragCount: Int = -1

func handleExportDragFiles(force: Bool = false) -> [String] {
    // Read macOS's system-wide drag pasteboard (zero TCC required!) and upload dragged files
    // to Windows host drop staging so native Win32 OLE DoDragDrop can drop them into Windows!
    // Only triggers when NSPasteboard(name: .drag).changeCount advanced (a fresh macOS drag started),
    // so dragging text selection outside a window never spuriously starts a file drag.
    let pb = NSPasteboard(name: .drag)
    let count = pb.changeCount
    if !force && count == lastExportedDragCount {
        return []
    }
    guard let urls = pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL],
          !urls.isEmpty
    else {
        return []
    }
    lastExportedDragCount = count
    let fm = FileManager.default
    var exportedWinPaths: [String] = []
    for fileUrl in urls {
        guard fileUrl.isFileURL else { continue }
        var isDir: ObjCBool = false
        guard fm.fileExists(atPath: fileUrl.path, isDirectory: &isDir) else { continue }
        var uploadPath = fileUrl.path
        var uploadName = fileUrl.lastPathComponent
        var tempZip: String? = nil
        if isDir.boolValue {
            let zipName = "\(uploadName).zip"
            let zipTmp = "/tmp/orchard-drag-\(UUID().uuidString)-\(zipName)"
            let (zrc, _) = runProc("/usr/bin/ditto", ["-c", "-k", "--keepParent", fileUrl.path, zipTmp])
            if zrc == 0 {
                uploadPath = zipTmp
                uploadName = zipName
                tempZip = zipTmp
            } else {
                continue
            }
        }
        guard let encoded = pctEncodeComponent(uploadName) else { continue }
        let (rc, out) = runCurl(["-sf", "-X", "PUT", "--data-binary", "@\(uploadPath)"], url: "\(bridgeBaseURL(port: bridgeDropsPort()))/from-macos/\(encoded)", timeout: 120)
        if let tz = tempZip {
            try? fm.removeItem(atPath: tz)
        }
        let wp = out.trimmingCharacters(in: .whitespacesAndNewlines)
        if rc == 0 && !wp.isEmpty {
            exportedWinPaths.append(wp)
        }
    }
    return exportedWinPaths
}

func closeAppWindow(_ app: String) {
    let displayApp = app.prefix(1).uppercased() + app.dropFirst()
    // Use AppleScript close only for Safari/Finder; for all other apps use NSRunningApplication.terminate()
    // so closing App Store, VS Code, Zed, Xcodes, etc. NEVER triggers a macOS Automation TCC prompt!
    if allowsAppleEvents(app) {
        let script = "try\ntell application \"\(displayApp)\" to close every window\nend try"
        if runAppleScriptInProcess(script) {
            return
        }
    }
    runningApp(canonicalOwnerNeedles(app))?.terminate()
}

var lastExportedSet: Set<String> = []

func activeFinderFolderPath() -> String? {
    let script = """
    try
      tell application "Finder"
        if (count of Finder windows) > 0 then
          return POSIX path of (target of front Finder window as alias)
        end if
      end tell
    end try
    """
    let (rc, out) = runProc("/usr/bin/osascript", ["-e", script])
    let trimmed = out.trimmingCharacters(in: .whitespacesAndNewlines)
    if rc == 0 && !trimmed.isEmpty && FileManager.default.fileExists(atPath: trimmed) {
        return trimmed
    }
    return nil
}

func handleDropFiles(app: String?, names: [String]) -> [String] {
    let fm = FileManager.default
    // Use ~/Orchard/Drops (non-TCC home directory) so drag-and-drop never triggers macOS
    // "orchard-agent would like to access files in your Desktop folder" prompts.
    let dropDir: URL
    if app == nil, let finderDir = activeFinderFolderPath() {
        dropDir = URL(fileURLWithPath: finderDir, isDirectory: true)
    } else {
        dropDir = fm.homeDirectoryForCurrentUser.appendingPathComponent("Orchard/Drops")
    }
    try? fm.createDirectory(at: dropDir, withIntermediateDirectories: true)
    var saved: [String] = []
    for name in names {
        let safe = (name as NSString).lastPathComponent
        if safe.isEmpty || safe == "." || safe == ".." || safe == "/" { continue }
        guard let encoded = pctEncodeComponent(safe) else { continue }
        let dst = dropDir.appendingPathComponent(safe)
        let (rc, _) = runCurl(["-sf", "-o", dst.path], url: "\(bridgeBaseURL(port: bridgeDropsPort()))/to-macos/\(encoded)", timeout: 120)
        if rc == 0 {
            saved.append(dst.path)
            if let appName = app, !appName.isEmpty {
                if appName.lowercased().contains("safari") {
                    // Open dropped file as a tab in the existing Safari window instead of spawning an overlapping window
                    let fileUrl = dst.absoluteString.replacingOccurrences(of: "\"", with: "\\\"")
                    let tabScript = """
                    try
                      tell application "Safari"
                        if (count of windows) > 0 then
                          tell front window
                            set current tab to (make new tab with properties {URL:"\(fileUrl)"})
                          end tell
                        else
                          open POSIX file "\(dst.path)"
                        end if
                        activate
                      end tell
                    end try
                    """
                    runAppleScriptInProcess(tabScript)
                } else {
                    runProc("/usr/bin/open", ["-a", resolveAppTarget(appName), dst.path])
                }
            }
        }
    }
    return saved
}

func handleClipboardExport() -> [String] {
    let fm = FileManager.default
    // Use ~/Orchard/Export instead of ~/Desktop/Export so background clipboard sync never
    // triggers macOS Desktop TCC prompts.
    let exportDir = fm.homeDirectoryForCurrentUser.appendingPathComponent("Orchard/Export")
    try? fm.createDirectory(at: exportDir, withIntermediateDirectories: true)

    var candidates: [URL] = []
    if let urls = NSPasteboard.general.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] {
        candidates.append(contentsOf: urls)
    }
    if let items = try? fm.contentsOfDirectory(at: exportDir, includingPropertiesForKeys: nil) {
        candidates.append(contentsOf: items)
    }

    var exportedWinPaths: [String] = []
    for fileUrl in candidates {
        guard fileUrl.isFileURL else { continue }
        let key = fileUrl.path
        if lastExportedSet.contains(key) { continue }
        let safe = fileUrl.lastPathComponent
        guard let encoded = pctEncodeComponent(safe) else { continue }
        let (rc, out) = runCurl(["-sf", "-X", "PUT", "--data-binary", "@\(fileUrl.path)"], url: "\(bridgeBaseURL(port: bridgeDropsPort()))/from-macos/\(encoded)", timeout: 120)
        let wp = out.trimmingCharacters(in: .whitespacesAndNewlines)
        if rc == 0 && !wp.isEmpty {
            lastExportedSet.insert(key)
            exportedWinPaths.append(wp)
        }
    }
    return exportedWinPaths
}

// Seamless Host <-> macOS Localhost TCP Port Mirroring:
// Allows Safari and macOS dev tools to open http://127.0.0.1:<port> and http://localhost:<port>
// directly (preserving Secure Contexts, WebSockets, HMR, and cookies) by transparently proxying
// macOS loopback (127.0.0.1 + ::1) to the host gateway (10.0.2.2:<port>).
let forwardLock = NSLock()
var forwardedListeners: [UInt16: (v4: Int32, v6: Int32)] = [:]
var pinnedForwardPorts: Set<UInt16> = []

func setNoDelay(_ fd: Int32) {
    var one: Int32 = 1
    setsockopt(fd, IPPROTO_TCP, TCP_NODELAY, &one, socklen_t(MemoryLayout<Int32>.size))
}

// macOS 15+ Local Network privacy refuses connections from this (unsigned, background) agent
// to LAN addresses such as the host gateway 10.0.2.2 ("No route to host"). Apple's own tools
// are exempt, so every connection to the host goes through /usr/bin/nc or /usr/bin/curl.

/// Relay an accepted macOS-loopback client to host port `port` by handing the socket to
/// `/usr/bin/nc` as its stdin/stdout. The agent does not copy any bytes itself.
func relayClientViaNetcat(_ clientFd: Int32, port: UInt16, destination: String = "10.0.2.2") {
    var fa: posix_spawn_file_actions_t? = nil
    posix_spawn_file_actions_init(&fa)
    defer { posix_spawn_file_actions_destroy(&fa) }
    posix_spawn_file_actions_adddup2(&fa, clientFd, 0)
    posix_spawn_file_actions_adddup2(&fa, clientFd, 1)
    posix_spawn_file_actions_addopen(&fa, 2, "/dev/null", O_WRONLY, 0)
    var attr: posix_spawnattr_t? = nil
    posix_spawnattr_init(&attr)
    defer { posix_spawnattr_destroy(&attr) }
    posix_spawnattr_setflags(&attr, Int16(POSIX_SPAWN_CLOEXEC_DEFAULT | POSIX_SPAWN_SETSIGDEF))
    var sigDefault: sigset_t = sigset_t(1) << sigset_t(SIGPIPE - 1)
    posix_spawnattr_setsigdefault(&attr, &sigDefault)
    let argv = ["/usr/bin/nc", destination, String(port)]
    var cargs: [UnsafeMutablePointer<CChar>?] = argv.map { strdup($0) } + [nil]
    defer { for p in cargs { free(p) } }
    var pid: pid_t = 0
    let rc = posix_spawn(&pid, "/usr/bin/nc", &fa, &attr, &cargs, environ)
    close(clientFd)
    if rc == 0 {
        DispatchQueue.global(qos: .utility).async {
            var st: Int32 = 0
            _ = waitpid(pid, &st, 0)
        }
    }
}

func handleForwardedClient(_ clientFd: Int32, port: UInt16) {
    setNoDelay(clientFd)
    relayClientViaNetcat(clientFd, port: port)
}

func bindIPv4(_ port: UInt16, address: String) -> Int32 {
    let fd = socket(AF_INET, SOCK_STREAM, 0)
    guard fd >= 0 else { return -1 }
    var one: Int32 = 1
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, socklen_t(MemoryLayout<Int32>.size))
    var sa = sockaddr_in()
    sa.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
    sa.sin_family = sa_family_t(AF_INET)
    sa.sin_port = port.bigEndian
    sa.sin_addr = in_addr(s_addr: inet_addr(address))
    let rc = withUnsafePointer(to: &sa) {
        $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
            bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
        }
    }
    if rc != 0 || listen(fd, 64) != 0 {
        close(fd)
        return -1
    }
    return fd
}

func bindLoopbackV6(_ port: UInt16) -> Int32 {
    let fd = socket(AF_INET6, SOCK_STREAM, 0)
    guard fd >= 0 else { return -1 }
    var one: Int32 = 1
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, socklen_t(MemoryLayout<Int32>.size))
    setsockopt(fd, IPPROTO_IPV6, IPV6_V6ONLY, &one, socklen_t(MemoryLayout<Int32>.size))
    var sa = sockaddr_in6()
    sa.sin6_len = UInt8(MemoryLayout<sockaddr_in6>.size)
    sa.sin6_family = sa_family_t(AF_INET6)
    sa.sin6_port = port.bigEndian
    sa.sin6_addr = in6addr_loopback
    let rc = withUnsafePointer(to: &sa) {
        $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
            bind(fd, $0, socklen_t(MemoryLayout<sockaddr_in6>.size))
        }
    }
    if rc != 0 || listen(fd, 64) != 0 {
        close(fd)
        return -1
    }
    return fd
}

func spawnAcceptLoop(_ listenFd: Int32, port: UInt16) {
    DispatchQueue.global(qos: .userInitiated).async {
        while true {
            var ss = sockaddr_storage()
            var len = socklen_t(MemoryLayout<sockaddr_storage>.size)
            let cfd = withUnsafeMutablePointer(to: &ss) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    accept(listenFd, $0, &len)
                }
            }
            if cfd < 0 {
                if errno == EINTR { continue }
                break
            }
            DispatchQueue.global(qos: .userInteractive).async {
                autoreleasepool {
                    handleForwardedClient(cfd, port: port)
                }
            }
        }
    }
}

@discardableResult
func ensureLocalhostForward(port: UInt16, pinned: Bool = false) -> Bool {
    if port == 0 || port == defaultAgentPort || port == agentPort { return false }
    forwardLock.lock()
    if pinned {
        pinnedForwardPorts.insert(port)
    }
    if forwardedListeners[port] != nil {
        forwardLock.unlock()
        return true
    }
    forwardLock.unlock()

    let fd4 = bindIPv4(port, address: "127.0.0.1")
    let fd6 = bindLoopbackV6(port)
    if fd4 < 0 && fd6 < 0 {
        return false
    }

    forwardLock.lock()
    if forwardedListeners[port] != nil {
        forwardLock.unlock()
        if fd4 >= 0 { close(fd4) }
        if fd6 >= 0 { close(fd6) }
        return true
    }
    forwardedListeners[port] = (v4: fd4, v6: fd6)
    forwardLock.unlock()

    if fd4 >= 0 { spawnAcceptLoop(fd4, port: port) }
    if fd6 >= 0 { spawnAcceptLoop(fd6, port: port) }
    return true
}

func stopLocalhostForward(port: UInt16) {
    forwardLock.lock()
    let pair = forwardedListeners.removeValue(forKey: port)
    pinnedForwardPorts.remove(port)
    forwardLock.unlock()
    if let p = pair {
        if p.v4 >= 0 { close(p.v4) }
        if p.v6 >= 0 { close(p.v6) }
    }
}

func listForwardedPorts() -> [Int] {
    forwardLock.lock()
    let ports = forwardedListeners.keys.map { Int($0) }.sorted()
    forwardLock.unlock()
    return ports
}

/// The host's listening ports. With `known` (the ports of the last answer), wsmd holds the
/// request until they change, for up to `hostPortsWait` seconds.
let hostPortsWait = 25

func fetchHostListeningPorts(known: [UInt16]?) -> [UInt16]? {
    var url = "\(bridgeBaseURL(port: bridgeDropsPort()))/host-ports"
    var limit = 3
    if let known = known {
        url += "?wait=\(hostPortsWait)&known=" + known.map { String($0) }.joined(separator: ",")
        limit = hostPortsWait + 5
    }
    let (rc, body) = runCurl(["-sf", "-m", String(limit)], url: url, timeout: TimeInterval(limit + 2))
    guard rc == 0,
          let bdata = body.data(using: .utf8),
          let obj = try? JSONSerialization.jsonObject(with: bdata) as? [String: Any],
          let arr = obj["ports"] as? [Int]
    else { return nil }
    return arr.compactMap { ($0 > 0 && $0 <= 65535) ? UInt16($0) : nil }
}

func startHostPortMirrorLoop() {
    DispatchQueue.global(qos: .utility).async {
        var known: [UInt16]? = nil
        while true {
            let asked = ProcessInfo.processInfo.systemUptime
            // This work item never returns, so drain the Foundation objects each pass creates
            // (curl's Process pipes, JSON parsing, strings) instead of letting them pile up.
            autoreleasepool {
                let answer = fetchHostListeningPorts(known: known)
                // After a failure, ask without waiting: wsmd may have been replaced.
                known = answer
                if let hostPorts = answer {
                    let desired = Set(hostPorts)
                    for p in desired {
                        _ = ensureLocalhostForward(port: p, pinned: false)
                    }
                    forwardLock.lock()
                    let stale = forwardedListeners.keys.filter { !desired.contains($0) && !pinnedForwardPorts.contains($0) }
                    forwardLock.unlock()
                    for p in stale {
                        stopLocalhostForward(port: p)
                    }
                }
            }
            // An older wsmd answers at once: keep the pace this loop always had.
            let took = ProcessInfo.processInfo.systemUptime - asked
            if took < 1.5 { Thread.sleep(forTimeInterval: 1.5 - took) }
        }
    }
}

// MARK: - Display sleep

/// Held for the agent's whole life. macOS sees no real input while its apps stream to the host,
/// so its idle timer would turn the display off after a while and every seamless window would
/// go black. An assertion needs no administrator rights, unlike `pmset displaysleep 0`.
var displaySleepAssertion: IOPMAssertionID = 0

func preventIdleDisplaySleep() {
    let rc = IOPMAssertionCreateWithName(
        "PreventUserIdleDisplaySleep" as CFString,
        IOPMAssertionLevel(kIOPMAssertionLevelOn),
        "Orchard streams macOS app windows to the host" as CFString,
        &displaySleepAssertion
    )
    if rc != 0 {
        fputs("orchard-agent: could not keep the display awake (IOKit error \(rc))\n", stderr)
    }
}

// MARK: - iOS Simulator tuning
// The tuning steps are adapted from WSM's wsm-sim-tune.sh (https://github.com/mxhm11cr/WSM),
// Copyright 2026 mxhm11cr and WSM contributors, Apache-2.0; modified for Orchard (run by the
// agent for devices booted any way, with its own marker).

/// Written into a simulated device once it is tuned (`wsm sim-tune` writes the same file).
let simTunedMarker = "data/Library/Preferences/.orchard-tuned"

/// Services inside a simulated device that only cost CPU here (no GPU, no search inside it).
let simServicesToDisable = [
    "searchd", "mediaanalysisd", "mediaanalysisd.service", "photoanalysisd", "suggestd",
    "siriknowledged", "spotlightknowledged", "spotlightknowledged.updater", "biomesyncd",
    "knowledgeconstructiond", "intelligenceplatformd", "intelligencetasksd", "intelligenceflowd",
    "intelligencecontextd", "callintelligenced",
]

/// PIDs of running simulated devices: each booted device runs one `launchd_sim`. This is the
/// cheap check; `simctl` runs only when the set changes.
func runningSimulatorPids() -> String {
    let (rc, out) = runProc("/usr/bin/pgrep", ["-x", "launchd_sim"], timeout: 3)
    return rc == 0 ? out.trimmingCharacters(in: .whitespacesAndNewlines) : ""
}

/// Reduce Motion and Transparency, and background indexing and analysis off, inside one booted
/// device (the same steps as `wsm sim-tune`).
func tuneSimulatorDevice(_ udid: String) {
    func spawnInDevice(_ args: [String]) {
        _ = runProc("/usr/bin/xcrun", ["simctl", "spawn", udid] + args, timeout: 20)
    }
    spawnInDevice(["defaults", "write", "com.apple.Accessibility", "ReduceMotionEnabled", "-bool", "true"])
    spawnInDevice(["defaults", "write", "com.apple.Accessibility", "ReduceTransparencyEnabled", "-bool", "true"])
    spawnInDevice(["defaults", "write", "com.apple.Accessibility", "EnhancedBackgroundContrastEnabled", "-bool", "true"])
    for s in simServicesToDisable {
        spawnInDevice(["launchctl", "disable", "system/com.apple.\(s)"])
        spawnInDevice(["launchctl", "bootout", "system/com.apple.\(s)"])
    }
}

/// Tune every booted device that is not tuned yet, however it was booted (Xcode's Run button,
/// Simulator's menu, `simctl`, `wsm ios boot`). Returns true while a device is still booting,
/// so the caller tries again shortly.
func tuneBootedSimulators() -> Bool {
    let (rc, out) = runProc("/usr/bin/xcrun", ["simctl", "list", "devices", "-j"], timeout: 30)
    guard rc == 0,
          let data = out.data(using: .utf8),
          let obj = (try? JSONSerialization.jsonObject(with: data)) as? [String: Any],
          let byRuntime = obj["devices"] as? [String: Any]
    else { return false }
    let fm = FileManager.default
    let devicesDir = agentHomeDir() + "/Library/Developer/CoreSimulator/Devices"
    var booting = false
    var chromeOff = false
    for (_, value) in byRuntime {
        guard let devices = value as? [[String: Any]] else { continue }
        for dev in devices {
            guard let udid = dev["udid"] as? String, let state = dev["state"] as? String else { continue }
            if state == "Booting" {
                booting = true
                continue
            }
            if state != "Booted" { continue }
            // UDIDs are hex digits and dashes; never build a path from anything else.
            if udid.isEmpty || udid.count > 64 || !udid.allSatisfy({ $0.isHexDigit || $0 == "-" }) { continue }
            let marker = devicesDir + "/" + udid + "/" + simTunedMarker
            if fm.fileExists(atPath: marker) { continue }
            if !chromeOff {
                // Simulator windows without the device bezel: fewer pixels to draw and stream.
                _ = runProc("/usr/bin/defaults", ["write", "com.apple.iphonesimulator", "ShowChrome", "-bool", "false"])
                chromeOff = true
            }
            tuneSimulatorDevice(udid)
            _ = fm.createFile(atPath: marker, contents: nil)
            fputs("orchard-agent: tuned simulator device \(udid)\n", stderr)
        }
    }
    return booting
}

/// Watch for simulated devices every 20 s. When the set of running devices changes, tune the
/// new ones, retrying for up to 15 minutes while one is still booting.
func startSimulatorTuneLoop() {
    Thread.detachNewThread {
        var lastPids = ""
        var retriesLeft = 0
        while true {
            autoreleasepool {
                let pids = runningSimulatorPids()
                if pids.isEmpty {
                    lastPids = ""
                    retriesLeft = 0
                } else if pids != lastPids || retriesLeft > 0 {
                    if pids != lastPids {
                        lastPids = pids
                        retriesLeft = 45
                    }
                    if tuneBootedSimulators() {
                        retriesLeft -= 1
                    } else {
                        retriesLeft = 0
                    }
                }
            }
            Thread.sleep(forTimeInterval: 20)
        }
    }
}

// MARK: - Agent token (protocol v2 auth)

/// Guest copy of the host's agent token. When the file exists and is non-empty every request
/// must carry the same value in `"token"`. Before a token was ever installed the agent runs in
/// bootstrap mode (see `authorize`).
func agentTokenPath() -> String {
    return agentHomeDir() + "/Library/Application Support/Orchard/agent-token"
}

/// Written the first time a token is seen. From then on a missing or empty token file locks
/// the agent instead of reopening bootstrap mode, so deleting the token cannot drop the
/// authentication.
func tokenRequiredMarkerPath() -> String {
    return agentHomeDir() + "/Library/Application Support/Orchard/agent-token-required"
}

/// The only peer bootstrap mode answers: QEMU's user-mode gateway, which is how connections
/// forwarded from the host's 127.0.0.1 arrive. Other macOS users (loopback) and, in bridged
/// networking, machines on the LAN never get unauthenticated access.
let bootstrapPeer = "10.0.2.2"

enum TokenState: Equatable {
    case absent
    case value(String)
    case unreadable
}

struct TokenStamp: Equatable {
    let dev: Int64
    let ino: UInt64
    let size: Int64
    let mtimeSec: Int
    let mtimeNsec: Int
}

let tokenLock = NSLock()
var cachedTokenState: TokenState = .absent
var cachedTokenStamp: TokenStamp? = nil
/// A token has been installed on this Mac (in this run or, via the marker file, before).
var tokenEverInstalled = FileManager.default.fileExists(atPath: tokenRequiredMarkerPath())

/// Remember that a token exists (called with `tokenLock` held).
func latchTokenInstalled() {
    if tokenEverInstalled { return }
    tokenEverInstalled = true
    let marker = tokenRequiredMarkerPath()
    if !FileManager.default.fileExists(atPath: marker) {
        _ = FileManager.default.createFile(
            atPath: marker, contents: Data("1\n".utf8), attributes: [.posixPermissions: 0o600])
    }
}

/// Current token state. The file is re-read whenever its inode, size, or mtime changes, so
/// `wsm agent install` can rotate the token without restarting the agent.
func currentTokenState() -> TokenState {
    let path = agentTokenPath()
    var st = stat()
    tokenLock.lock()
    defer { tokenLock.unlock() }
    if stat(path, &st) != 0 {
        cachedTokenState = .absent
        cachedTokenStamp = nil
        return .absent
    }
    let stamp = TokenStamp(
        dev: Int64(st.st_dev), ino: UInt64(st.st_ino), size: Int64(st.st_size),
        mtimeSec: Int(st.st_mtimespec.tv_sec), mtimeNsec: Int(st.st_mtimespec.tv_nsec)
    )
    if stamp != cachedTokenStamp {
        if let data = FileManager.default.contents(atPath: path) {
            let text = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            cachedTokenState = text.isEmpty ? .absent : .value(text)
            if !text.isEmpty { latchTokenInstalled() }
        } else {
            cachedTokenState = .unreadable
        }
        cachedTokenStamp = stamp
    }
    return cachedTokenState
}

func currentAgentToken() -> String? {
    if case .value(let t) = currentTokenState() { return t }
    return nil
}

func constantTimeEquals(_ a: String, _ b: String) -> Bool {
    let x = Array(a.utf8)
    let y = Array(b.utf8)
    var diff: UInt8 = x.count == y.count ? 0 : 1
    let n = max(x.count, y.count)
    for i in 0..<n {
        let p: UInt8 = i < x.count ? x[i] : 0
        let q: UInt8 = i < y.count ? y[i] : 0
        diff |= p ^ q
    }
    return diff == 0
}

/// Whether bootstrap mode (no token at all) is still open: no token was ever installed.
func bootstrapAllowed() -> Bool {
    tokenLock.lock()
    defer { tokenLock.unlock() }
    return !tokenEverInstalled && !FileManager.default.fileExists(atPath: tokenRequiredMarkerPath())
}

/// nil when the request is authorized, otherwise the error to send back. `peer` is the
/// client's IPv4 address.
///
/// Bootstrap mode (no token file yet, so `wsm agent install` can push the first token) is
/// limited to the host (`bootstrapPeer`) and ends for good once a token has been installed.
func authorize(_ json: [String: Any], peer: String) -> String? {
    switch currentTokenState() {
    case .absent:
        if peer == bootstrapPeer && bootstrapAllowed() {
            return nil
        }
        return "unauthorized"
    case .unreadable:
        return "unauthorized"
    case .value(let expected):
        guard let given = json["token"] as? String, constantTimeEquals(given, expected) else {
            return "unauthorized"
        }
        return nil
    }
}

/// `/<token>` path prefix for host bridge URLs (empty in bootstrap mode).
func bridgePathPrefix() -> String {
    if let t = currentAgentToken(), let enc = pctEncodeComponent(t) {
        return "/\(enc)"
    }
    return ""
}

/// Host bridge drops port (wsmd writes it via `wsm agent install` for non-default instances);
/// the WebDAV server is on the next port.
func bridgeDropsPort() -> Int {
    let path = NSHomeDirectory() + "/Library/Application Support/Orchard/bridge-port"
    if let s = try? String(contentsOfFile: path, encoding: .utf8),
       let p = Int(s.trimmingCharacters(in: .whitespacesAndNewlines)), p > 0, p < 65535 {
        return p
    }
    return 47905
}

/// Run /usr/bin/curl with `url` read from a private (0600) config file instead of argv:
/// bridge URLs carry the host token, and `ps` shows every process's arguments to all users.
func runCurl(_ args: [String], url: String, timeout: TimeInterval) -> (Int32, String) {
    let cfg = (NSTemporaryDirectory() as NSString).appendingPathComponent("orchard-curl-\(UUID().uuidString).cfg")
    let quoted = url.replacingOccurrences(of: "\\", with: "\\\\").replacingOccurrences(of: "\"", with: "\\\"")
    guard FileManager.default.createFile(
        atPath: cfg, contents: Data("url = \"\(quoted)\"\n".utf8),
        attributes: [.posixPermissions: 0o600]
    ) else {
        return (-1, "could not write a curl config file")
    }
    defer { try? FileManager.default.removeItem(atPath: cfg) }
    return runProc("/usr/bin/curl", args + ["-K", cfg], timeout: timeout)
}

/// The WebDAV share's path secret: sha256("orchard-webdav:" + token) in lowercase hex.
/// Mount sources are visible to every macOS user, so the share never carries the bridge
/// token itself (the token also authorizes host interop). wsmd derives the same value.
func webdavSecret(_ token: String) -> String {
    SHA256.hash(data: Data("orchard-webdav:\(token)".utf8)).map { String(format: "%02x", $0) }.joined()
}

func webdavBaseURL() -> String {
    let port = bridgeDropsPort() + 1
    guard let t = currentAgentToken() else { return "http://10.0.2.2:\(port)" }
    return "http://10.0.2.2:\(port)/\(webdavSecret(t))"
}

func bridgeBaseURL(port: Int) -> String {
    return "http://10.0.2.2:\(port)\(bridgePathPrefix())"
}

// MARK: - Request field validation

func optInt(_ json: [String: Any], _ key: String, _ def: Int, _ lo: Int, _ hi: Int) throws -> Int {
    guard let raw = json[key], !(raw is NSNull) else { return def }
    guard let num = raw as? NSNumber, CFGetTypeID(num) != CFBooleanGetTypeID() else {
        throw RequestError("invalid \(key): expected an integer")
    }
    let d = num.doubleValue
    guard d.isFinite, d == d.rounded(), d >= Double(lo), d <= Double(hi) else {
        throw RequestError("invalid \(key): must be an integer in \(lo)...\(hi)")
    }
    return Int(d)
}

func optBool(_ json: [String: Any], _ key: String) throws -> Bool? {
    guard let raw = json[key], !(raw is NSNull) else { return nil }
    guard let num = raw as? NSNumber, CFGetTypeID(num) == CFBooleanGetTypeID() else {
        throw RequestError("invalid \(key): expected a boolean")
    }
    return num.boolValue
}

func optString(_ json: [String: Any], _ key: String) throws -> String? {
    guard let raw = json[key], !(raw is NSNull) else { return nil }
    guard let s = raw as? String else {
        throw RequestError("invalid \(key): expected a string")
    }
    return s
}

// MARK: - Process spawning (concurrent pipe draining, timeout, process-group kill)

struct SpawnResult {
    var exitCode: Int32
    var stdout: Data
    var stderr: Data
    var timedOut: Bool
    var truncated: Bool
}

func errnoString(_ code: Int32 = errno) -> String {
    return String(cString: strerror(code))
}

/// Spawn `path` with `argv` in its own process group, stdin from /dev/null, and stdout/stderr
/// drained concurrently with poll() so large outputs never deadlock on a full pipe buffer.
/// On timeout the whole process group is SIGKILLed and `timedOut` is set (exit code 124).
func spawnCapture(
    path: String, argv: [String], env: [String: String]?, cwd: String?,
    timeout: TimeInterval, maxBytes: Int
) throws -> SpawnResult {
    var outFds: [Int32] = [-1, -1]
    var errFds: [Int32] = [-1, -1]
    guard pipe(&outFds) == 0 else { throw RequestError("pipe failed: \(errnoString())") }
    guard pipe(&errFds) == 0 else {
        let e = errno
        close(outFds[0])
        close(outFds[1])
        throw RequestError("pipe failed: \(errnoString(e))")
    }
    for fd in outFds + errFds {
        _ = fcntl(fd, F_SETFD, FD_CLOEXEC)
    }

    var fa: posix_spawn_file_actions_t? = nil
    posix_spawn_file_actions_init(&fa)
    defer { posix_spawn_file_actions_destroy(&fa) }
    posix_spawn_file_actions_addopen(&fa, 0, "/dev/null", O_RDONLY, 0)
    posix_spawn_file_actions_adddup2(&fa, outFds[1], 1)
    posix_spawn_file_actions_adddup2(&fa, errFds[1], 2)
    if let dir = cwd {
        posix_spawn_file_actions_addchdir_np(&fa, dir)
    }

    var attr: posix_spawnattr_t? = nil
    posix_spawnattr_init(&attr)
    defer { posix_spawnattr_destroy(&attr) }
    let flags = POSIX_SPAWN_SETPGROUP | POSIX_SPAWN_CLOEXEC_DEFAULT | POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETSIGMASK
    posix_spawnattr_setflags(&attr, Int16(flags))
    posix_spawnattr_setpgroup(&attr, 0)
    // The agent ignores SIGPIPE; children must get the default disposition back.
    var sigDefault: sigset_t = sigset_t(1) << sigset_t(SIGPIPE - 1)
    posix_spawnattr_setsigdefault(&attr, &sigDefault)
    var sigMask: sigset_t = 0
    posix_spawnattr_setsigmask(&attr, &sigMask)

    let mergedEnv = env ?? ProcessInfo.processInfo.environment
    let cArgv: [UnsafeMutablePointer<CChar>?] = argv.map { strdup($0) } + [nil]
    let cEnv: [UnsafeMutablePointer<CChar>?] = mergedEnv.map { strdup("\($0.key)=\($0.value)") } + [nil]
    defer {
        for p in cArgv { free(p) }
        for p in cEnv { free(p) }
    }

    var pid: pid_t = 0
    let rc = posix_spawn(&pid, path, &fa, &attr, cArgv, cEnv)
    close(outFds[1])
    close(errFds[1])
    if rc != 0 {
        close(outFds[0])
        close(errFds[0])
        throw RequestError("failed to start \(path): \(errnoString(rc))")
    }

    let fds = [outFds[0], errFds[0]]
    defer {
        close(fds[0])
        close(fds[1])
    }
    for fd in fds {
        let fl = fcntl(fd, F_GETFL)
        _ = fcntl(fd, F_SETFL, fl | O_NONBLOCK)
    }

    var datas = [Data(), Data()]
    var isOpen = [true, true]
    var truncated = false
    var exited = false
    var status: Int32 = 0
    var timedOut = false
    let start = Date()
    var exitedAt = Date.distantFuture
    var killedAt = Date.distantFuture
    var buf = [UInt8](repeating: 0, count: 65536)

    while true {
        if !exited {
            let r = waitpid(pid, &status, WNOHANG)
            if r == pid || (r < 0 && errno != EINTR) {
                exited = true
                exitedAt = Date()
            }
        }
        let now = Date()
        if exited {
            if !isOpen[0] && !isOpen[1] { break }
            // A background descendant may still hold the pipes open: stop waiting for it.
            if now.timeIntervalSince(exitedAt) > 2.0 { break }
        } else if !timedOut && now.timeIntervalSince(start) >= timeout {
            timedOut = true
            killedAt = now
            kill(-pid, SIGKILL)
            kill(pid, SIGKILL)
        } else if timedOut && now.timeIntervalSince(killedAt) > 5.0 {
            // Should never happen after SIGKILL; reap in the background so no zombie remains.
            DispatchQueue.global(qos: .utility).async {
                var st: Int32 = 0
                _ = waitpid(pid, &st, 0)
            }
            break
        }

        var pfds: [pollfd] = []
        var which: [Int] = []
        for i in 0..<2 where isOpen[i] {
            pfds.append(pollfd(fd: fds[i], events: Int16(POLLIN), revents: 0))
            which.append(i)
        }
        if pfds.isEmpty {
            usleep(10_000)
            continue
        }
        let pr = poll(&pfds, nfds_t(pfds.count), 50)
        if pr <= 0 { continue }
        for (k, p) in pfds.enumerated() where p.revents != 0 {
            let i = which[k]
            // Bounded inner loop so an endless producer cannot starve the timeout check.
            for _ in 0..<16 {
                let n = read(fds[i], &buf, buf.count)
                if n > 0 {
                    let room = maxBytes - datas[i].count
                    if room > 0 {
                        datas[i].append(buf, count: min(n, room))
                    }
                    if n > room { truncated = true }
                } else if n == 0 {
                    isOpen[i] = false
                    break
                } else {
                    if errno == EINTR { continue }
                    if errno != EAGAIN { isOpen[i] = false }
                    break
                }
            }
        }
    }

    let code: Int32
    if timedOut {
        code = 124
    } else if (status & 0x7f) == 0 {
        code = (status >> 8) & 0xff
    } else {
        code = 128 + (status & 0x7f)
    }
    return SpawnResult(exitCode: code, stdout: datas[0], stderr: datas[1], timedOut: timedOut, truncated: truncated)
}

/// Resolve a program name through PATH (plus the usual Homebrew locations).
func resolveExecutable(_ name: String, pathVar: String?) -> String? {
    let fm = FileManager.default
    func usable(_ p: String) -> Bool {
        var isDir: ObjCBool = false
        return fm.fileExists(atPath: p, isDirectory: &isDir) && !isDir.boolValue && access(p, X_OK) == 0
    }
    if name.contains("/") {
        let p = (name as NSString).expandingTildeInPath
        return usable(p) ? p : nil
    }
    var dirs = (pathVar ?? "/usr/bin:/bin:/usr/sbin:/sbin").split(separator: ":").map(String.init)
    for extra in ["/opt/homebrew/bin", "/opt/homebrew/sbin", "/usr/local/bin"] where !dirs.contains(extra) {
        dirs.append(extra)
    }
    for d in dirs where !d.isEmpty {
        let p = d + "/" + name
        if usable(p) { return p }
    }
    return nil
}

// MARK: - Activity counters

let activityLock = NSLock()
var runningExecCount = 0
var shellSessionCount = 0

func adjustCounter(_ shell: Bool, _ delta: Int) {
    activityLock.lock()
    if shell {
        shellSessionCount = max(0, shellSessionCount + delta)
    } else {
        runningExecCount = max(0, runningExecCount + delta)
    }
    activityLock.unlock()
}

func readCounters() -> (execs: Int, shells: Int) {
    activityLock.lock()
    defer { activityLock.unlock() }
    return (runningExecCount, shellSessionCount)
}

let maxExecOutputBytes = 32 << 20

func handleExec(_ json: [String: Any]) throws -> [String: Any] {
    guard let command = try optString(json, "command"), !command.isEmpty else {
        throw RequestError("exec: missing command")
    }
    var args: [String] = []
    if let raw = json["args"], !(raw is NSNull) {
        guard let arr = raw as? [String] else { throw RequestError("invalid args: expected an array of strings") }
        args = arr
    }
    // Legacy clients send no `shell` field: a bare command (no args) is a zsh script.
    let useShell = try optBool(json, "shell") ?? args.isEmpty
    let timeout = try optInt(json, "timeout_secs", 30, 1, 7200)

    var cwd: String? = nil
    if let c = try optString(json, "cwd"), !c.isEmpty {
        let expanded = (c as NSString).expandingTildeInPath
        var isDir: ObjCBool = false
        guard FileManager.default.fileExists(atPath: expanded, isDirectory: &isDir), isDir.boolValue else {
            throw RequestError("cwd does not exist or is not a directory: \(c)")
        }
        cwd = expanded
    }

    var env = ProcessInfo.processInfo.environment
    if let raw = json["env"], !(raw is NSNull) {
        guard let dict = raw as? [String: Any] else { throw RequestError("invalid env: expected an object") }
        for (k, v) in dict {
            guard let sv = v as? String else { throw RequestError("invalid env value for \(k): expected a string") }
            if k.isEmpty || k.contains("=") || k.contains("\0") || sv.contains("\0") {
                throw RequestError("invalid env entry: \(k)")
            }
            env[k] = sv
        }
    }

    let path: String
    let argv: [String]
    if useShell {
        // Extra args become $1.. of the script.
        path = "/bin/zsh"
        argv = ["/bin/zsh", "-lc", command, "zsh"] + args
    } else {
        guard let resolved = resolveExecutable(command, pathVar: env["PATH"]) else {
            return [
                "ok": true, "exit_code": 127, "stdout": "",
                "stderr": "orchard-agent: command not found: \(command)\n", "timed_out": false,
            ]
        }
        path = resolved
        argv = [command] + args
    }

    adjustCounter(false, 1)
    defer { adjustCounter(false, -1) }
    let r = try spawnCapture(
        path: path, argv: argv, env: env, cwd: cwd,
        timeout: TimeInterval(timeout), maxBytes: maxExecOutputBytes
    )
    var resp: [String: Any] = [
        "ok": true,
        "exit_code": Int(r.exitCode),
        "stdout": String(decoding: r.stdout, as: UTF8.self),
        "stderr": String(decoding: r.stderr, as: UTF8.self),
        "timed_out": r.timedOut,
    ]
    if r.truncated { resp["truncated"] = true }
    return resp
}

// MARK: - Activity, listening ports

/// Number of established TCP connections to safaridriver's port (4444). safaridriver has no
/// session listing endpoint, so live client connections are the cheap proxy for active
/// WebDriver sessions (Selenium/WebdriverIO keep their HTTP connection open for a session).
func countWebDriverConnections() -> Int {
    let (_, out) = runProc("/usr/sbin/lsof", ["-nP", "-iTCP:4444", "-sTCP:ESTABLISHED", "-F", "n"], timeout: 3.0)
    var seen = Set<String>()
    for line in out.split(separator: "\n") where line.hasPrefix("n") {
        let name = String(line.dropFirst())
        let parts = name.components(separatedBy: "->")
        if parts.count == 2 && parts[0].hasSuffix(":4444") {
            seen.insert(name)
        }
    }
    return seen.count
}

func countUserAppWindows() -> Int {
    return listAppWindows().filter { $0.owner != "Finder" }.count
}

func handleActivity() -> [String: Any] {
    let c = readCounters()
    return [
        "ok": true,
        "app_windows": countUserAppWindows(),
        "shell_sessions": c.shells,
        "running_execs": c.execs,
        "webdriver_sessions": countWebDriverConnections(),
    ]
}

// MARK: - Optional Windows browser sign-in

// QEMU forwards guest TCP ports to the virtual NIC. The app normally binds
// only to loopback. Only its own signed process may request a callback port.
private let signInLock = NSLock()
private var signInListeners: [UInt16: Int32] = [:]

private func signInOwner(_ port: UInt16) -> Int32? {
    let (rc, out) = runProc("/usr/sbin/lsof", ["-nP", "-iTCP:\(port)", "-sTCP:LISTEN", "-Fpn"], timeout: 2)
    guard rc == 0 else { return nil }
    var pid: Int32?
    for line in out.split(separator: "\n") {
        if line.first == "p" { pid = Int32(line.dropFirst()) }
        if line == "n127.0.0.1:\(port)" { return pid }
    }
    return nil
}

private func isSignInApp(_ pid: Int32) -> Bool {
    let (rc, output) = runProc("/bin/ps", ["-p", String(pid), "-o", "comm="], timeout: 2)
    let exe = output.trimmingCharacters(in: .whitespacesAndNewlines)
    guard rc == 0, exe.hasPrefix("/"), ["ChatGPT", "Codex", "codex"].contains(URL(fileURLWithPath: exe).lastPathComponent)
    else { return false }
    let requirement = #"=anchor apple generic and certificate leaf[subject.OU] = "2DC432GLL2" and (identifier "com.openai.codex" or identifier "codex")"#
    return runProc("/usr/bin/codesign", ["--verify", "-R", requirement, exe], timeout: 3).0 == 0
}

private func prepareSignIn(_ port: UInt16) -> Bool {
    guard currentAgentToken() != nil, let pid = signInOwner(port), isSignInApp(pid) else { return false }
    signInLock.lock()
    defer { signInLock.unlock() }
    if let existing = signInListeners[port] { return existing == pid }
    let fd = bindIPv4(port, address: "10.0.2.15")
    guard fd >= 0 else { return false }
    signInListeners[port] = pid
    DispatchQueue.global(qos: .utility).async {
        defer {
            signInLock.lock()
            close(fd)
            signInListeners.removeValue(forKey: port)
            signInLock.unlock()
        }
        // Pass the byte stream directly to the existing app listener. Never
        // inspect, log or rewrite browser responses. Stop on owner change.
        let deadline = ProcessInfo.processInfo.systemUptime + 300
        while ProcessInfo.processInfo.systemUptime < deadline {
            var event = pollfd(fd: fd, events: Int16(POLLIN), revents: 0)
            let ready = poll(&event, 1, 5000)
            guard ready >= 0, signInOwner(port) == pid else { break }
            if ready == 0 { continue }
            guard event.revents & Int16(POLLIN) != 0 else { break }
            var client = sockaddr_in()
            var length = socklen_t(MemoryLayout<sockaddr_in>.size)
            let incoming = withUnsafeMutablePointer(to: &client) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { accept(fd, $0, &length) }
            }
            guard incoming >= 0 else { break }
            guard client.sin_addr.s_addr == inet_addr(bootstrapPeer) else {
                close(incoming)
                continue
            }
            relayClientViaNetcat(incoming, port: port, destination: "127.0.0.1")
        }
    }
    return true
}

func handleListeningPorts() -> [String: Any] {
    let (_, out) = runProc("/usr/sbin/lsof", ["-nP", "-iTCP", "-sTCP:LISTEN", "-F", "pcn"], timeout: 5.0)
    let me = getpid()
    var curPid: Int32 = -1
    var curCmd = ""
    var ports: [Int: String] = [:]
    for line in out.split(separator: "\n") {
        guard let tag = line.first else { continue }
        let value = String(line.dropFirst())
        switch tag {
        case "p":
            curPid = Int32(value) ?? -1
            curCmd = ""
        case "c":
            curCmd = value
        case "n":
            // The agent's own listeners (control port and host port mirrors) are not guest services.
            if curPid == me { continue }
            guard let colon = value.lastIndex(of: ":"),
                  let port = Int(value[value.index(after: colon)...]),
                  port > 0, port <= 65535
            else { continue }
            if port == Int(defaultAgentPort) || port == Int(agentPort) { continue }
            if ports[port] == nil { ports[port] = curCmd }
        default:
            continue
        }
    }
    let list: [[String: Any]] = ports.keys.sorted().map { ["port": $0, "process": ports[$0] ?? ""] }
    return ["ok": true, "ports": list]
}

// MARK: - Host drives (WebDAV mounted with `mount volume` at /Volumes/Host)

let hostMountPath = "/Volumes/Host"

func cTupleString<T>(_ tuple: inout T) -> String {
    return withUnsafeBytes(of: &tuple) { raw in
        let bytes = raw.bindMemory(to: UInt8.self)
        let end = bytes.firstIndex(of: 0) ?? bytes.count
        return String(decoding: bytes[0..<end], as: UTF8.self)
    }
}

/// (mounted-at-/Volumes/Host, filesystem type, mount source)
func hostMountInfo() -> (Bool, String, String) {
    var sfs = statfs()
    guard statfs(hostMountPath, &sfs) == 0 else { return (false, "", "") }
    let on = cTupleString(&sfs.f_mntonname)
    let type = cTupleString(&sfs.f_fstypename)
    let from = cTupleString(&sfs.f_mntfromname)
    return (on == hostMountPath, type, from)
}

/// nil when a TCP connection to host:port succeeds within the timeout, else the reason.
/// Uses /usr/bin/nc because Local Network privacy blocks the agent's own sockets (see above).
func tcpReachable(host: String, port: Int, timeoutMs: Int32) -> String? {
    let secs = max(1, Int(timeoutMs + 999) / 1000)
    let (rc, out) = runProc(
        "/usr/bin/nc", ["-z", "-G", String(secs), host, String(port)],
        timeout: TimeInterval(secs + 2))
    if rc == 0 { return nil }
    let msg = out.trimmingCharacters(in: .whitespacesAndNewlines)
    return msg.isEmpty ? "connection to \(host):\(port) failed" : msg
}

/// Whether a mount's recorded source is `url`. macOS truncates the source to 90 bytes
/// (MNAMELEN), so the recorded value is a prefix of the full URL; it still includes the
/// host token, which tells our share apart from an old token's.
func isSameShare(_ from: String, _ url: URL) -> Bool {
    let full = url.absoluteString
    return !from.isEmpty && (from == full || (from.count >= 60 && full.hasPrefix(from)))
}

/// Mount points of WebDAV mounts of `url`. Finder names a second mount of the same share
/// `/Volumes/Host-1`, so this finds those too.
func webdavMountPoints(of url: URL) -> [String] {
    var buf: UnsafeMutablePointer<statfs>?
    let n = getmntinfo(&buf, MNT_NOWAIT)
    guard n > 0, let mounts = buf else { return [] }
    var out: [String] = []
    for i in 0..<Int(n) {
        var m = mounts[i]
        let type = cTupleString(&m.f_fstypename)
        let from = cTupleString(&m.f_mntfromname)
        if type == "webdav" && isSameShare(from, url) {
            out.append(cTupleString(&m.f_mntonname))
        }
    }
    return out
}

/// One mount attempt at a time: a slow mount (macOS busy right after boot) must not be raced
/// by a retry, which would leave a second copy of the share at /Volumes/Host-1.
let setupHostLock = NSLock()

func handleSetupHost(_ json: [String: Any]) throws -> [String: Any] {
    setupHostLock.lock()
    defer { setupHostLock.unlock() }
    let urlStr = try optString(json, "bridge_url") ?? "\(webdavBaseURL())/Host"
    guard let url = URL(string: urlStr),
          let scheme = url.scheme?.lowercased(), scheme == "http" || scheme == "https",
          url.host != nil
    else {
        throw RequestError("invalid bridge_url: \(urlStr)")
    }
    var base: [String: Any] = [
        "mount_path": hostMountPath,
        "host_gateway": "10.0.2.2",
        "host_dns": "host.orchard.internal",
    ]

    // Drop duplicate mounts of this share (left by an earlier race) and reuse the canonical one.
    let existing = webdavMountPoints(of: url)
    for extra in existing where extra != hostMountPath {
        unmount(extra, MNT_FORCE)
    }

    let (mounted, fsType, from) = hostMountInfo()
    if mounted {
        // Reuse an existing WebDAV mount unless it points at a different bridge path
        // (for example an old token after `wsm agent install` rotated it).
        let samePath = !from.lowercased().hasPrefix("http") || isSameShare(from, url)
        if fsType == "webdav" && samePath {
            base["ok"] = true
            base["already_mounted"] = true
            return base
        }
        if unmount(hostMountPath, 0) != 0 {
            base["ok"] = false
            base["error"] = "\(hostMountPath) is already mounted (\(fsType) from \(from)) and could not be unmounted: \(errnoString())"
            return base
        }
    }

    // Mounting waits up to a minute for an unreachable server; fail fast instead.
    let port = url.port ?? (scheme == "https" ? 443 : 80)
    if let reachErr = tcpReachable(host: url.host ?? "", port: port, timeoutMs: 3000) {
        base["ok"] = false
        base["error"] = "host bridge \(url.host ?? ""):\(port) is not reachable: \(reachErr)"
        return base
    }

    // Mount through Apple's osascript (`mount volume`): NetFS called from this unsigned agent
    // fails under macOS 15+ Local Network privacy (-6600), while Apple binaries are exempt.
    // The URL is passed as an argument, never spliced into the script source.
    let script = "on run argv\nmount volume (item 1 of argv)\nend run"
    let (rc, out) = runProc("/usr/bin/osascript", ["-e", script, url.absoluteString], timeout: 45)
    // A timed-out `mount volume` can still finish in the background: accept it if it did.
    if rc != 0 && hostMountInfo().0 {
        base["ok"] = true
        return base
    }
    if rc != 0 {
        base["ok"] = false
        base["error"] = "mounting the host WebDAV share failed: \(out.trimmingCharacters(in: .whitespacesAndNewlines)) (\(rc))"
        return base
    }
    let points: [String] = hostMountInfo().0 ? [hostMountPath] : []
    let actual = points.first ?? ""
    if actual != hostMountPath {
        if !actual.isEmpty { unmount(actual, MNT_FORCE) }
        base["ok"] = false
        base["error"] = "share mounted at '\(actual)' instead of \(hostMountPath) (is a stale \(hostMountPath) folder present?)"
        return base
    }
    base["ok"] = true
    return base
}

// MARK: - Request dispatch

/// Result shared by the VideoToolbox output handler and its waiting request thread.
final class VideoProbeResult: @unchecked Sendable {
    private let completed = DispatchSemaphore(value: 0)
    private let lock = NSLock()
    private var result: [String: Any]?

    func finish(_ reply: [String: Any]) {
        lock.lock()
        result = reply
        lock.unlock()
        completed.signal()
    }

    func wait(seconds: DispatchTimeInterval) -> [String: Any]? {
        guard completed.wait(timeout: .now() + seconds) == .success else { return nil }
        lock.lock()
        defer { lock.unlock() }
        return result
    }
}

let videoProbeSlot = DispatchSemaphore(value: 1)

/// Probe public VideoToolbox without capturing the display, starting apps or changing settings.
func probeVideoEncoder(verifyFrame: Bool) -> [String: Any] {
    guard videoProbeSlot.wait(timeout: .now()) == .success else {
        return ["ok": true, "stage": "busy"]
    }
    let result = VideoProbeResult()
    DispatchQueue.global(qos: .userInitiated).async {
        defer { videoProbeSlot.signal() }
        result.finish(runVideoEncoderProbe(verifyFrame: verifyFrame))
    }
    return result.wait(seconds: .seconds(4)) ?? ["ok": true, "stage": "timeout"]
}

func runVideoEncoderProbe(verifyFrame: Bool) -> [String: Any] {
    let width: Int32 = 1024
    let height: Int32 = 576
    let specification: [String: Bool] = [
        kVTVideoEncoderSpecification_EnableLowLatencyRateControl as String: true,
        kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder as String: true
    ]
    var session: VTCompressionSession?
    let create = VTCompressionSessionCreate(
        allocator: nil,
        width: width,
        height: height,
        codecType: kCMVideoCodecType_H264,
        encoderSpecification: specification as CFDictionary,
        imageBufferAttributes: nil,
        compressedDataAllocator: nil,
        outputCallback: nil,
        refcon: nil,
        compressionSessionOut: &session
    )
    guard create == noErr else {
        return ["ok": true, "stage": "create", "status": Int(create)]
    }
    guard let session else {
        return ["ok": false, "error": "VideoToolbox did not return a compression session"]
    }
    defer { VTCompressionSessionInvalidate(session) }
    if verifyFrame {
        for (key, value) in [
            (kVTCompressionPropertyKey_RealTime, NSNumber(value: true)),
            (kVTCompressionPropertyKey_ExpectedFrameRate, NSNumber(value: 30)),
            (kVTCompressionPropertyKey_AverageBitRate, NSNumber(value: 3_000_000))
        ] {
            let status = VTSessionSetProperty(session, key: key, value: value)
            guard status == noErr else {
                return ["ok": true, "stage": "configure", "status": Int(status)]
            }
        }
    }

    let prepare = VTCompressionSessionPrepareToEncodeFrames(session)
    guard prepare == noErr && verifyFrame else {
        return ["ok": true, "stage": "prepare", "status": Int(prepare)]
    }

    let attributes: [String: Any] = [kCVPixelBufferIOSurfacePropertiesKey as String: [:] as [String: Int]]
    var pixel: CVPixelBuffer?
    let createPixel = CVPixelBufferCreate(
        kCFAllocatorDefault, Int(width), Int(height), kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
        attributes as CFDictionary, &pixel
    )
    guard createPixel == kCVReturnSuccess, let pixel else {
        return ["ok": true, "stage": "buffer", "status": Int(createPixel == kCVReturnSuccess ? kCVReturnError : createPixel)]
    }
    let lockStatus = CVPixelBufferLockBaseAddress(pixel, [])
    guard lockStatus == kCVReturnSuccess else {
        return ["ok": true, "stage": "buffer", "status": Int(lockStatus)]
    }
    // Neutral black in video-range NV12. Fill padding too so all source bytes are deterministic.
    for (plane, value) in [Int32(16), 128].enumerated() {
        guard let base = CVPixelBufferGetBaseAddressOfPlane(pixel, plane) else {
            CVPixelBufferUnlockBaseAddress(pixel, [])
            return ["ok": true, "stage": "buffer", "status": Int(kCVReturnError)]
        }
        memset(base, value, CVPixelBufferGetBytesPerRowOfPlane(pixel, plane)
            * CVPixelBufferGetHeightOfPlane(pixel, plane))
    }
    CVPixelBufferUnlockBaseAddress(pixel, [])

    let callback = VideoProbeResult()
    let submit = VTCompressionSessionEncodeFrame(
        session, imageBuffer: pixel, presentationTimeStamp: .zero, duration: CMTime(value: 1, timescale: 30),
        frameProperties: nil, infoFlagsOut: nil
    ) { status, flags, sample in
        if status != noErr {
            callback.finish(["ok": true, "stage": "callback", "status": Int(status)])
        } else if !flags.contains(.frameDropped), let sample, CMSampleBufferDataIsReady(sample),
                  let format = CMSampleBufferGetFormatDescription(sample),
                  CMFormatDescriptionGetMediaSubType(format) == kCMVideoCodecType_H264,
                  let data = CMSampleBufferGetDataBuffer(sample), CMBlockBufferGetDataLength(data) > 0 {
            callback.finish(["ok": true, "stage": "frame", "status": 0, "bytes": CMBlockBufferGetDataLength(data)])
        } else {
            callback.finish(["ok": true, "stage": "invalid_frame"])
        }
    }
    guard submit == noErr else {
        return ["ok": true, "stage": "submit", "status": Int(submit)]
    }
    return callback.wait(seconds: .seconds(2)) ?? ["ok": true, "stage": "timeout"]
}

func handleRequest(_ json: [String: Any], cmd: String) throws -> [String: Any] {
    var resp: [String: Any] = ["ok": true]
    switch cmd {
    case "ping":
        resp["agent"] = "orchard-agent-swift"
        resp["sign_in_browser"] = true
        resp["audio_relay"] = true
        resp["audio_device_connected"] = AudioRelay.shared.deviceConnected
        resp["version"] = agentVersion
        resp["protocol"] = agentProtocol
        resp["started"] = agentStartedAt
        resp["macos"] = ProcessInfo.processInfo.operatingSystemVersionString
        // Only window launches need Core Graphics. An active display is awake and drawable.
        if json["check_display"] as? Bool == true {
            let display = CGMainDisplayID()
            resp["display_awake"] = display != 0 && CGDisplayIsActive(display) != 0
        }
    case "probe_video_encoder":
        resp = probeVideoEncoder(verifyFrame: json["verify_frame"] as? Bool == true)
    case "version":
        resp["version"] = agentVersion
        resp["protocol"] = agentProtocol
        resp["started"] = agentStartedAt
    case "list_windows":
        resp["windows"] = listAppWindows().map { $0.payload }
    case "list_all_windows":
        let windows = listAllWindows()
        resp["windows"] = windows.map { $0.payload }
        // A windowless app can own the global menu bar. An empty list means
        // no visible window owns it, distinct from agents without this field.
        let front = NSWorkspace.shared.frontmostApplication?.processIdentifier
        resp["frontmost_windows"] = windows.compactMap { $0.ownerPID > 0 && $0.ownerPID == front ? $0.id : nil }
    case "list_installed_apps":
        resp["apps"] = listInstalledMacApps()
    case "launch":
        let app = try optString(json, "app") ?? "Safari"
        let url = try optString(json, "url")
        let (win, errMsg) = launchApp(app, url: url)
        if let err = errMsg {
            resp = ["ok": false, "error": err]
        } else if let w = win {
            resp["window"] = w.payload
        }
    case "get_window":
        let app = try optString(json, "app") ?? ""
        if let rawWin = findWindow(matching: app) {
            resp["window"] = clampWindowOnScreenIfNeeded(app, rawWin).payload
        }
    case "get_window_by_id":
        let wid = try optInt(json, "id", 0, 0, Int(UInt32.max))
        if let w = findWindowById(UInt32(wid)) {
            resp["window"] = w.payload
        }
    case "list_app_windows":
        let app = try optString(json, "app") ?? ""
        tileAppWindowsNonOverlapping(app, wins: listWindowsForApp(app))
        resp["windows"] = listWindowsForApp(app).map { $0.payload }
    case "resize":
        let app = try optString(json, "app") ?? ""
        let w = try optInt(json, "w", 800, 1, 16384)
        let h = try optInt(json, "h", 600, 1, 16384)
        if let win = resizeAppWindow(app, w: w, h: h) {
            resp["window"] = win.payload
        }
    case "close":
        let app = try optString(json, "app") ?? ""
        closeAppWindow(app)
        forgetSeamlessApp(app)
    case "focus":
        activateAppInProcess(try optString(json, "app") ?? "")
    case "drop_files":
        let app = try optString(json, "app")
        var paths: [String] = []
        if let raw = json["paths"], !(raw is NSNull) {
            guard let arr = raw as? [String] else { throw RequestError("invalid paths: expected an array of strings") }
            paths = arr
        }
        resp["saved"] = handleDropFiles(app: app, names: paths)
    case "clipboard_files":
        resp["files"] = handleClipboardExport()
    case "clipboard_get":
        let pb = NSPasteboard.general
        let text = pb.string(forType: .string) ?? ""
        resp = ["ok": true, "change_count": pb.changeCount, "text": text]
    case "clipboard_set":
        let text = try optString(json, "text") ?? ""
        let pb = NSPasteboard.general
        pb.clearContents()
        let ok = pb.setString(text, forType: .string)
        resp = ["ok": ok, "change_count": pb.changeCount]
    case "export_drag_files":
        let force = try optBool(json, "force") ?? false
        resp["files"] = handleExportDragFiles(force: force)
    case "tile_app":
        let app = try optString(json, "app") ?? ""
        if !app.isEmpty {
            resp["hid_moves"] = tileAppWindowsNonOverlapping(app, wins: listWindowsForApp(app))
        }
    case "clamp_window":
        let app = try optString(json, "app") ?? ""
        if !app.isEmpty, let w = findWindow(matching: app) {
            resp["window"] = clampWindowOnScreenIfNeeded(app, w).payload
        }
    case "setup_host":
        resp = try handleSetupHost(json)
    case "invalidate_host_cache":
        // WEBDAVIOC_INVALIDATECACHES (_IO('w', 1)): webdavfs otherwise trusts cached
        // attributes and file contents for about a minute, hiding edits made on the host.
        let (mounted, _, _) = hostMountInfo()
        if mounted {
            let rc = fsctl(hostMountPath, 0x2000_7701, nil, 0)
            resp["invalidated"] = rc == 0
            if rc != 0 { resp["error"] = String(cString: strerror(errno)) }
        } else {
            resp["invalidated"] = false
        }
    case "forward_port":
        let port = try optInt(json, "port", 0, 1, 65535)
        let ok = ensureLocalhostForward(port: UInt16(port), pinned: true)
        resp = ["ok": ok, "port": port, "forwarded": listForwardedPorts()]
    case "forwarded_ports":
        resp = ["ok": true, "ports": listForwardedPorts()]
    case "app_icon":
        let app = try optString(json, "app") ?? "Safari"
        let size = try optInt(json, "size", 64, 8, 1024)
        if let b64 = extractAppIconBgra(app, size: size) {
            resp = ["ok": true, "size": size, "bgra_b64": b64]
        } else {
            resp = ["ok": false, "error": "icon not found for \(app)"]
        }
    case "exec":
        resp = try handleExec(json)
    case "activity":
        resp = handleActivity()
    case "prepare_sign_in":
        let port = try optInt(json, "port", 0, 1024, 65535)
        resp["ready"] = port >= 1024 && prepareSignIn(UInt16(port))
    case "listening_ports":
        resp = handleListeningPorts()
    default:
        resp = ["ok": false, "error": "unknown cmd: \(cmd)"]
    }
    return resp
}

func serializeResponse(_ resp: [String: Any]) -> String {
    if JSONSerialization.isValidJSONObject(resp),
       let outData = try? JSONSerialization.data(withJSONObject: resp),
       let s = String(data: outData, encoding: .utf8)
    {
        return s + "\n"
    }
    return "{\"ok\":false,\"error\":\"response encoding failed\"}\n"
}

func errorLine(_ message: String) -> String {
    return serializeResponse(["ok": false, "error": message])
}

// MARK: - Interactive PTY shell

func writeAll(_ fd: Int32, _ bytes: [UInt8]) -> Bool {
    var off = 0
    while off < bytes.count {
        let w = bytes.withUnsafeBytes { ptr in
            write(fd, ptr.baseAddress!.advanced(by: off), bytes.count - off)
        }
        if w < 0 && errno == EINTR { continue }
        if w <= 0 { return false }
        off += w
    }
    return true
}

/// Pulls in-band terminal resize messages (`ESC ] 7714 ; <cols> ; <rows> BEL`, sent by the
/// host when its terminal changes size) out of the shell input stream. A message split across
/// reads is held back until it is complete.
struct ResizeFilter {
    var pending: [UInt8] = []
    static let prefix: [UInt8] = Array("\u{1b}]7714;".utf8)

    mutating func feed(_ input: [UInt8]) -> ([UInt8], [(UInt16, UInt16)]) {
        var buf = pending + input
        pending = []
        var out: [UInt8] = []
        var sizes: [(UInt16, UInt16)] = []
        var i = 0
        let p = ResizeFilter.prefix
        while i < buf.count {
            if buf[i] != 0x1b {
                out.append(buf[i]); i += 1; continue
            }
            let rest = buf.count - i
            // Incomplete prefix at the end of this read: wait for more bytes.
            if rest < p.count {
                if Array(buf[i...]) == Array(p[0..<rest]) { pending = Array(buf[i...]); break }
                out.append(buf[i]); i += 1; continue
            }
            if Array(buf[i..<(i + p.count)]) != p {
                out.append(buf[i]); i += 1; continue
            }
            guard let bel = buf[(i + p.count)...].firstIndex(of: 0x07) else {
                if rest <= 32 { pending = Array(buf[i...]) } else { out.append(contentsOf: buf[i...]) }
                break
            }
            let body = String(decoding: buf[(i + p.count)..<bel], as: UTF8.self).split(separator: ";")
            if body.count == 2, let c = UInt16(body[0]), let r = UInt16(body[1]), c > 0, r > 0 {
                sizes.append((c, r))
            }
            i = bel + 1
        }
        buf.removeAll()
        return (out, sizes)
    }
}

func runInteractivePtyShell(clientFd: Int32, cols: UInt16, rows: UInt16, initialInput: [UInt8]) {
    // Allocate a real BSD PTY (openpty) so Ctrl+C sends genuine SIGINT to foreground jobs,
    // Ctrl+D cleanly terminates zsh, and terminal window size (TIOCSWINSZ) matches the host!
    var masterFd: Int32 = -1
    var slaveFd: Int32 = -1
    var ws = winsize(ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0)
    guard openpty(&masterFd, &slaveFd, nil, nil, &ws) == 0, masterFd >= 0, slaveFd >= 0 else {
        _ = writeAll(clientFd, Array("orchard-agent: openpty failed\r\n".utf8))
        return
    }

    // zsh must be a session leader whose controlling terminal is this PTY: only then does
    // Ctrl+C reach foreground jobs as SIGINT and a resize (TIOCSWINSZ) deliver SIGWINCH.
    // POSIX_SPAWN_SETSID makes a new session with the PTY as fd 0, and the `--pty-exec`
    // launcher (top of this file) claims it with TIOCSCTTY before exec'ing zsh.
    guard let slaveName = ptsname(masterFd).map({ String(cString: $0) }) else {
        close(masterFd)
        close(slaveFd)
        _ = writeAll(clientFd, Array("orchard-agent: ptsname failed\r\n".utf8))
        return
    }
    var env = ProcessInfo.processInfo.environment
    env["TERM"] = "xterm-256color"
    env["COLORTERM"] = "truecolor"
    env["LANG"] = env["LANG"] ?? "en_US.UTF-8"
    env.removeValue(forKey: "COLUMNS")
    env.removeValue(forKey: "LINES")
    var fa: posix_spawn_file_actions_t? = nil
    posix_spawn_file_actions_init(&fa)
    defer { posix_spawn_file_actions_destroy(&fa) }
    posix_spawn_file_actions_addopen(&fa, 0, slaveName, O_RDWR, 0)
    posix_spawn_file_actions_adddup2(&fa, 0, 1)
    posix_spawn_file_actions_adddup2(&fa, 0, 2)
    posix_spawn_file_actions_addchdir_np(&fa, agentHomeDir())
    var attr: posix_spawnattr_t? = nil
    posix_spawnattr_init(&attr)
    defer { posix_spawnattr_destroy(&attr) }
    posix_spawnattr_setflags(
        &attr, Int16(POSIX_SPAWN_SETSID | POSIX_SPAWN_CLOEXEC_DEFAULT | POSIX_SPAWN_SETSIGDEF | POSIX_SPAWN_SETSIGMASK))
    var sigDefault: sigset_t = sigset_t(1) << sigset_t(SIGPIPE - 1)
    posix_spawnattr_setsigdefault(&attr, &sigDefault)
    var sigMask: sigset_t = 0
    posix_spawnattr_setsigmask(&attr, &sigMask)
    let selfPath = Bundle.main.executablePath ?? CommandLine.arguments[0]
    let argv = [selfPath, "--pty-exec", "/bin/zsh", "-zsh", "-l", "-i"]
    var cargs: [UnsafeMutablePointer<CChar>?] = argv.map { strdup($0) } + [nil]
    var cenv: [UnsafeMutablePointer<CChar>?] = env.map { strdup("\($0.key)=\($0.value)") } + [nil]
    defer {
        for p in cargs { free(p) }
        for p in cenv { free(p) }
    }
    var shellPid: pid_t = 0
    let spawnRc = posix_spawn(&shellPid, selfPath, &fa, &attr, &cargs, &cenv)
    if spawnRc != 0 {
        close(masterFd)
        close(slaveFd)
        _ = writeAll(clientFd, Array("orchard-agent: failed to launch zsh PTY: \(errnoString(spawnRc))\r\n".utf8))
        return
    }
    close(slaveFd)
    adjustCounter(true, 1)
    defer { adjustCounter(true, -1) }

    // Bridge masterFd -> clientFd on a background thread
    let doneSem = DispatchSemaphore(value: 0)
    Thread.detachNewThread {
        var buf = [UInt8](repeating: 0, count: 8192)
        while true {
            let n = read(masterFd, &buf, buf.count)
            if n < 0 && errno == EINTR { continue }
            if n <= 0 { break }
            if !writeAll(clientFd, Array(buf[0..<n])) { break }
        }
        shutdown(clientFd, SHUT_RDWR)
        doneSem.signal()
    }

    // Bytes that arrived in the same packet as the header line belong to the terminal.
    if !initialInput.isEmpty {
        _ = writeAll(masterFd, initialInput)
    }

    // Detect vanished clients (host crash, dropped VPN) so their shells do not linger.
    var on: Int32 = 1
    setsockopt(clientFd, SOL_SOCKET, SO_KEEPALIVE, &on, socklen_t(MemoryLayout<Int32>.size))
    var idle: Int32 = 60
    setsockopt(clientFd, IPPROTO_TCP, TCP_KEEPALIVE, &idle, socklen_t(MemoryLayout<Int32>.size))

    // Bridge clientFd -> masterFd on current thread, applying in-band resize messages.
    var inBuf = [UInt8](repeating: 0, count: 4096)
    var filter = ResizeFilter()
    while true {
        let n = read(clientFd, &inBuf, inBuf.count)
        if n < 0 && errno == EINTR { continue }
        if n <= 0 { break }
        let (data, sizes) = filter.feed(Array(inBuf[0..<n]))
        for (c, r) in sizes {
            var w = winsize(ws_row: r, ws_col: c, ws_xpixel: 0, ws_ypixel: 0)
            _ = ioctl(masterFd, TIOCSWINSZ, &w)
        }
        if !data.isEmpty && !writeAll(masterFd, data) { break }
    }

    close(masterFd)
    // Hang up the whole session (zsh and its jobs), then make sure zsh is gone and reaped.
    kill(-shellPid, SIGHUP)
    var status: Int32 = 0
    let deadline = Date().addingTimeInterval(1.5)
    while waitpid(shellPid, &status, WNOHANG) == 0 && Date() < deadline {
        Thread.sleep(forTimeInterval: 0.05)
    }
    if waitpid(shellPid, &status, WNOHANG) == 0 {
        kill(-shellPid, SIGKILL)
        _ = waitpid(shellPid, &status, 0)
    }
    _ = doneSem.wait(timeout: .now() + 1.0)
}

// MARK: - Audio relay

/// Pairs the Orchard Audio plug-in (`audio_device`, inside coreaudiod) with wsmd on the host
/// (`audio_host`) and forwards whole frames between them: an 8-byte header {type, 0, 0, 0,
/// u32 LE length} and the payload. Frames reaching a side that is not connected are dropped.
/// A new connection for a role replaces the old one.
final class AudioRelay {
    static let shared = AudioRelay()
    static let maxFrame = 1 << 20
    private let lock = NSLock()
    private var device: Int32 = -1
    private var host: Int32 = -1
    private let deviceWrite = NSLock()
    private let hostWrite = NSLock()

    var deviceConnected: Bool { lock.lock(); defer { lock.unlock() }; return device >= 0 }
    var hostConnected: Bool { lock.lock(); defer { lock.unlock() }; return host >= 0 }

    func serve(_ fd: Int32, isDevice: Bool, leftover: [UInt8]) {
        setNoDelay(fd)
        setSocketTimeout(fd, SO_SNDTIMEO, seconds: 2)
        guard writeAll(fd, Array("{\"ok\":true}\n".utf8)) else { return }
        lock.lock()
        let old = isDevice ? device : host
        if isDevice { device = fd } else { host = fd }
        lock.unlock()
        if old >= 0 { shutdown(old, SHUT_RDWR) }
        defer {
            lock.lock()
            if isDevice, device == fd { device = -1 }
            if !isDevice, host == fd { host = -1 }
            lock.unlock()
        }

        var buf = leftover
        var chunk = [UInt8](repeating: 0, count: 65536)
        while true {
            var off = 0
            while buf.count - off >= 8 {
                let len = Int(buf[off + 4]) | Int(buf[off + 5]) << 8 | Int(buf[off + 6]) << 16 | Int(buf[off + 7]) << 24
                if len > AudioRelay.maxFrame { return }
                if buf.count - off < 8 + len { break }
                forward(Array(buf[off..<(off + 8 + len)]), toDevice: !isDevice)
                off += 8 + len
            }
            if off > 0 { buf.removeFirst(off) }
            let n = read(fd, &chunk, chunk.count)
            if n < 0 && errno == EINTR { continue }
            if n <= 0 { return }
            buf.append(contentsOf: chunk[0..<n])
        }
    }

    private func forward(_ frame: [UInt8], toDevice: Bool) {
        lock.lock()
        let target = toDevice ? device : host
        lock.unlock()
        guard target >= 0 else { return }
        let writer = toDevice ? deviceWrite : hostWrite
        writer.lock()
        defer { writer.unlock() }
        if !writeAll(target, frame) { shutdown(target, SHUT_RDWR) }
    }
}

// MARK: - Screen sampler guard

/// Without a Metal GPU, macOS's window server aborts (CaptureSurfaceSW::Populate) as soon as an
/// app samples the screen under the pointer, which signs the user out. macOS then reopens the app
/// at the next sign-in, so the user is stuck in a sign-in loop. On such Macs these apps are quit
/// as soon as they start, with a notification saying why.
final class ScreenSamplerGuard: NSObject {
    static let shared = ScreenSamplerGuard()
    static let blocked: [String: String] = [
        "com.apple.DigitalColorMeter": "Digital Color Meter",
        "com.apple.Magnifier": "Magnifier",
    ]

    func start() {
        guard MTLCreateSystemDefaultDevice() == nil else { return }
        let nc = NSWorkspace.shared.notificationCenter
        for name in [NSWorkspace.willLaunchApplicationNotification, NSWorkspace.didLaunchApplicationNotification] {
            nc.addObserver(self, selector: #selector(launched(_:)), name: name, object: nil)
        }
        // Apps macOS restored at sign-in, before this agent started.
        NSWorkspace.shared.runningApplications.forEach(stop)
    }

    @objc private func launched(_ note: Notification) {
        if let app = note.userInfo?[NSWorkspace.applicationUserInfoKey] as? NSRunningApplication {
            stop(app)
        }
    }

    private func stop(_ app: NSRunningApplication) {
        guard let id = app.bundleIdentifier, let name = Self.blocked[id] else { return }
        app.forceTerminate()
        fputs("orchard-agent: quit \(name): it crashes the window server on Macs without a GPU\n", stderr)
        let text = "\(name) was closed: on a Mac without a GPU it crashes the window server and signs you out."
        DispatchQueue.global().async {
            _ = runProc("/usr/bin/osascript", ["-e", "display notification \"\(text)\" with title \"Orchard\""], timeout: 5)
        }
    }
}

// MARK: - Connection handling

let maxRequestLineBytes = 16 << 20

func setSocketTimeout(_ fd: Int32, _ option: Int32, seconds: Int) {
    var tv = timeval(tv_sec: seconds, tv_usec: 0)
    setsockopt(fd, SOL_SOCKET, option, &tv, socklen_t(MemoryLayout<timeval>.size))
}

/// Serve one client connection: a single JSON request line, answered with a single JSON
/// line, or a `shell` header line followed by a raw PTY byte stream. Each connection runs on
/// its own thread, so a long `exec` never blocks `ping` or other requests.
func serveConnection(_ client: Int32, peer: String) {
    defer { close(client) }
    var nosigpipe: Int32 = 1
    setsockopt(client, SOL_SOCKET, SO_NOSIGPIPE, &nosigpipe, socklen_t(MemoryLayout<Int32>.size))
    setSocketTimeout(client, SO_RCVTIMEO, seconds: 30)

    var buffer: [UInt8] = []
    var chunk = [UInt8](repeating: 0, count: 65536)
    var lineEnd: Int? = nil
    while lineEnd == nil {
        let n = read(client, &chunk, chunk.count)
        if n < 0 && errno == EINTR { continue }
        if n <= 0 { break }
        let start = buffer.count
        buffer.append(contentsOf: chunk[0..<n])
        if let idx = buffer[start...].firstIndex(of: 10) {
            lineEnd = idx
        } else if buffer.count > maxRequestLineBytes {
            _ = writeAll(client, Array(errorLine("request too large").utf8))
            return
        }
    }
    if buffer.isEmpty { return }
    let end = lineEnd ?? buffer.count
    var lineBytes = Array(buffer[0..<end])
    if lineBytes.last == 13 { lineBytes.removeLast() }
    let leftover: [UInt8] = lineEnd != nil ? Array(buffer[(end + 1)...]) : []
    buffer = []

    guard let json = (try? JSONSerialization.jsonObject(with: Data(lineBytes))) as? [String: Any],
          let cmd = json["cmd"] as? String
    else {
        _ = writeAll(client, Array("{\"ok\":false,\"error\":\"invalid json\"}\n".utf8))
        return
    }
    if let authErr = authorize(json, peer: peer) {
        _ = writeAll(client, Array(errorLine(authErr).utf8))
        return
    }

    if cmd == "shell" {
        let cols: Int
        let rows: Int
        do {
            cols = try optInt(json, "cols", 120, 1, 4096)
            rows = try optInt(json, "rows", 30, 1, 4096)
        } catch let e as RequestError {
            _ = writeAll(client, Array(errorLine(e.message).utf8))
            return
        } catch {
            return
        }
        setSocketTimeout(client, SO_RCVTIMEO, seconds: 0)
        runInteractivePtyShell(clientFd: client, cols: UInt16(cols), rows: UInt16(rows), initialInput: leftover)
        return
    }

    if cmd == "audio_device" || cmd == "audio_host" {
        setSocketTimeout(client, SO_RCVTIMEO, seconds: 0)
        AudioRelay.shared.serve(client, isDevice: cmd == "audio_device", leftover: leftover)
        return
    }

    let reply: String
    do {
        reply = serializeResponse(try handleRequest(json, cmd: cmd))
    } catch let e as RequestError {
        reply = errorLine(e.message)
    } catch {
        reply = errorLine("\(error)")
    }
    setSocketTimeout(client, SO_SNDTIMEO, seconds: 120)
    _ = writeAll(client, Array(reply.utf8))
}

// MARK: - Main

// Ignore SIGPIPE so abrupt TCP disconnects never terminate orchard-agent
signal(SIGPIPE, SIG_IGN)
if ProcessInfo.processInfo.environment["ORCHARD_AGENT_NO_PORT_MIRROR"] != "1" {
    startHostPortMirrorLoop()
}
preventIdleDisplaySleep()
if ProcessInfo.processInfo.environment["ORCHARD_AGENT_NO_SIM_TUNE"] != "1" {
    startSimulatorTuneLoop()
}

// POSIX TCP Server on 0.0.0.0:<agentPort>
let sock = socket(AF_INET, SOCK_STREAM, 0)
if sock < 0 {
    fputs("orchard-agent: socket failed: \(errnoString())\n", stderr)
    exit(1)
}
_ = fcntl(sock, F_SETFD, FD_CLOEXEC)
var yes: Int32 = 1
setsockopt(sock, SOL_SOCKET, SO_REUSEADDR, &yes, socklen_t(MemoryLayout<Int32>.size))

var addr = sockaddr_in()
addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
addr.sin_family = sa_family_t(AF_INET)
addr.sin_port = agentPort.bigEndian
addr.sin_addr = in_addr(s_addr: INADDR_ANY)

let bindRes = withUnsafePointer(to: &addr) {
    $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
        bind(sock, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
    }
}
if bindRes != 0 {
    fputs("orchard-agent: bind failed on port \(agentPort): \(errnoString())\n", stderr)
    exit(1)
}
listen(sock, 64)
fputs("orchard-agent \(agentVersion): listening on 0.0.0.0:\(agentPort)\n", stderr)

Thread.detachNewThread {
    while true {
        autoreleasepool { () -> Void in
            var clientAddr = sockaddr_in()
            var len = socklen_t(MemoryLayout<sockaddr_in>.size)
            let client = withUnsafeMutablePointer(to: &clientAddr) {
                $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
                    accept(sock, $0, &len)
                }
            }
            if client < 0 {
                if errno != EINTR { usleep(10_000) }
                return
            }
            _ = fcntl(client, F_SETFD, FD_CLOEXEC)
            let peer = String(cString: inet_ntoa(clientAddr.sin_addr))
            // One thread per connection: blocking work (exec, osascript, mounts) never starves
            // the shared GCD pool or delays other requests. The pool releases what the
            // request created (window lists, JSON, AppKit objects) as soon as it is answered.
            Thread.detachNewThread {
                autoreleasepool {
                    serveConnection(client, peer: peer)
                }
            }
        }
    }
}

ScreenSamplerGuard.shared.start()

// Keep the main run loop alive so AppKit/NSWorkspace state (running apps, pasteboard) stays fresh.
_ = Timer.scheduledTimer(withTimeInterval: 86_400, repeats: true) { _ in }
while true {
    RunLoop.main.run()
}
