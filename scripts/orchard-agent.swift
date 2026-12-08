import AppKit
import ApplicationServices
import CoreGraphics
import Darwin
import Foundation

// Orchard (wsm-rs) Native macOS Guest Agent
// Compiled natively with Apple Swift (`swiftc -O -framework AppKit -framework CoreGraphics`)
// Listens on TCP 0.0.0.0:47901 (forwarded by QEMU to Windows 127.0.0.1:47901).

struct WinInfo: Codable {
    let id: UInt32
    let owner: String
    let title: String
    let x: Int
    let y: Int
    let w: Int
    let h: Int
    let layer: Int
}

func listAppWindows() -> [WinInfo] {
    return listAllWindows().filter { $0.layer == 0 && $0.w >= 100 && $0.h >= 60 }
}

func listAllWindows() -> [WinInfo] {
    let opts: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
    guard let list = CGWindowListCopyWindowInfo(opts, kCGNullWindowID) as? [[String: Any]] else {
        return []
    }
    let ignoredOwners: Set<String> = [
        "Window Server", "Dock", "Control Center", "SystemUIServer",
        "Spotlight", "Notification Center", "NotificationCenter", "Wallpaper",
        "WindowManager", "loginwindow", "TextInputMenuAgent", "TextInputSwitcher",
        "universalAccessAuthWarn", "CursorUIViewService", "KeyboardSetupAssistant",
    ]
    var result: [WinInfo] = []
    for entry in list {
        let layer = (entry[kCGWindowLayer as String] as? Int) ?? -1
        // Normal app windows (0), panels/sheets (3..19), and NSMenu popups/dropdowns (101)
        if layer < 0 || layer >= 500 || layer == 20 || layer == 24 || layer == 25 { continue }
        if let alpha = entry[kCGWindowAlpha as String] as? Double, alpha <= 0.01 { continue }
        let owner = (entry[kCGWindowOwnerName as String] as? String) ?? ""
        if owner.isEmpty || ignoredOwners.contains(owner) { continue }
        guard let bounds = entry[kCGWindowBounds as String] as? [String: Any] else { continue }
        let x = Int((bounds["X"] as? Double) ?? 0)
        let y = Int((bounds["Y"] as? Double) ?? 0)
        let w = Int((bounds["Width"] as? Double) ?? 0)
        let h = Int((bounds["Height"] as? Double) ?? 0)
        if w < 24 || h < 16 { continue }
        if w > 3840 || h > 2160 { continue }
        let wid = UInt32((entry[kCGWindowNumber as String] as? Int) ?? 0)
        let title = (entry[kCGWindowName as String] as? String) ?? owner
        result.append(WinInfo(id: wid, owner: owner, title: title, x: x, y: y, w: w, h: h, layer: layer))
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

func listWindowsForApp(_ appName: String) -> [WinInfo] {
    let needles = canonicalOwnerNeedles(appName)
    let wins = listAppWindows()
    let exact = wins.filter { w in needles.contains(w.owner.lowercased()) }
    if !exact.isEmpty {
        return exact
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
    let p = Process()
    p.executableURL = URL(fileURLWithPath: path)
    p.arguments = args
    let pipe = Pipe()
    p.standardOutput = pipe
    p.standardError = pipe
    let done = DispatchSemaphore(value: 0)
    p.terminationHandler = { _ in done.signal() }
    do {
        try p.run()
        if done.wait(timeout: .now() + timeout) == .timedOut {
            p.terminate()
            _ = done.wait(timeout: .now() + 0.3)
            if p.isRunning { kill(p.processIdentifier, SIGKILL) }
            return (-2, "timeout")
        }
        let data = pipe.fileHandleForReading.readDataToEndOfFile()
        return (p.terminationStatus, String(data: data, encoding: .utf8) ?? "")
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
    guard let ctx = CGContext(
        data: &bgra,
        width: width,
        height: height,
        bitsPerComponent: 8,
        bytesPerRow: width * 4,
        space: colorSpace,
        bitmapInfo: bitmapInfo
    ) else { return nil }

    let rect = CGRect(x: 0, y: 0, width: width, height: height)
    var nsRect = NSRect(x: 0, y: 0, width: width, height: height)
    if let cgImg = icon.cgImage(forProposedRect: &nsRect, context: nil, hints: nil) {
        ctx.interpolationQuality = .high
        ctx.draw(cgImg, in: rect)
    } else {
        return nil
    }
    return Data(bgra).base64EncodedString()
}

func activateAppInProcess(_ app: String) {
    let needles = canonicalOwnerNeedles(app)
    var targetPid: pid_t? = nil
    for running in NSWorkspace.shared.runningApplications {
        let name = (running.localizedName ?? "").lowercased()
        let bid = (running.bundleIdentifier ?? "").lowercased()
        if needles.contains(where: { name == $0 || bid == $0 || name.contains($0) }) {
            targetPid = running.processIdentifier
            running.unhide()
            running.activate(options: .activateAllWindows)
            break
        }
    }
    // Hide other regular macOS apps so no background window (Finder, Terminal, etc.)
    // can ever steal the screen or bleed over the active seamless app!
    if let keepPid = targetPid {
        for other in NSWorkspace.shared.runningApplications {
            if other.processIdentifier != keepPid && other.activationPolicy == .regular && !other.isHidden {
                other.hide()
            }
        }
    }
}

func resizeViaAX(_ app: String, x: Int, y: Int, w: Int, h: Int) -> Bool {
    guard AXIsProcessTrusted() else { return false }
    let needle = app.lowercased().replacingOccurrences(of: ".app", with: "")
    guard let running = NSWorkspace.shared.runningApplications.first(where: {
        let n = ($0.localizedName ?? "").lowercased()
        return n == needle || n.contains(needle)
    }) else { return false }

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
    var args: [String] = []
    if target.hasSuffix(".app") {
        args.append(target)
    } else {
        args.append(contentsOf: ["-a", target])
    }
    if let u = url, !u.isEmpty {
        args.append(u)
    }
    let (rc, out) = runProc("/usr/bin/open", args)
    if rc != 0 {
        let detail = out.trimmingCharacters(in: .whitespacesAndNewlines)
        return (nil, detail.isEmpty ? "macOS application '\(app)' not found" : detail)
    }
    activateAppInProcess(app)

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
        guard let encoded = uploadName.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) else { continue }
        let (rc, out) = runProc("/usr/bin/curl", ["-sf", "-X", "PUT", "--data-binary", "@\(uploadPath)", "http://10.0.2.2:47905/from-macos/\(encoded)"])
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
    let needles = canonicalOwnerNeedles(app)
    for running in NSWorkspace.shared.runningApplications {
        let name = (running.localizedName ?? "").lowercased()
        let bid = (running.bundleIdentifier ?? "").lowercased()
        if needles.contains(where: { name == $0 || bid == $0 || name.contains($0) }) {
            running.terminate()
            break
        }
    }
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
        guard let encoded = safe.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) else { continue }
        let dst = dropDir.appendingPathComponent(safe)
        let (rc, _) = runProc("/usr/bin/curl", ["-sf", "http://10.0.2.2:47905/to-macos/\(encoded)", "-o", dst.path])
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
        guard let encoded = safe.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed) else { continue }
        let (rc, out) = runProc("/usr/bin/curl", ["-sf", "-X", "PUT", "--data-binary", "@\(fileUrl.path)", "http://10.0.2.2:47905/from-macos/\(encoded)"])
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

func connectToHostPort(_ port: UInt16) -> Int32 {
    let fd = socket(AF_INET, SOCK_STREAM, 0)
    guard fd >= 0 else { return -1 }
    setNoDelay(fd)
    var dst = sockaddr_in()
    dst.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
    dst.sin_family = sa_family_t(AF_INET)
    dst.sin_port = port.bigEndian
    dst.sin_addr = in_addr(s_addr: inet_addr("10.0.2.2"))
    let rc = withUnsafePointer(to: &dst) {
        $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
            connect(fd, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
        }
    }
    if rc != 0 {
        close(fd)
        return -1
    }
    return fd
}

func spliceSocketHalf(_ src: Int32, _ dst: Int32) {
    var buf = [UInt8](repeating: 0, count: 32768)
    while true {
        let n = read(src, &buf, buf.count)
        if n <= 0 { break }
        var off = 0
        while off < n {
            let w = buf.withUnsafeBytes { ptr in
                write(dst, ptr.baseAddress!.advanced(by: off), n - off)
            }
            if w <= 0 { return }
            off += w
        }
    }
    shutdown(dst, SHUT_WR)
}

func handleForwardedClient(_ clientFd: Int32, port: UInt16) {
    setNoDelay(clientFd)
    let upFd = connectToHostPort(port)
    if upFd < 0 {
        close(clientFd)
        return
    }
    let grp = DispatchGroup()
    grp.enter()
    DispatchQueue.global(qos: .userInteractive).async {
        spliceSocketHalf(clientFd, upFd)
        grp.leave()
    }
    spliceSocketHalf(upFd, clientFd)
    grp.wait()
    close(upFd)
    close(clientFd)
}

func bindLoopbackV4(_ port: UInt16) -> Int32 {
    let fd = socket(AF_INET, SOCK_STREAM, 0)
    guard fd >= 0 else { return -1 }
    var one: Int32 = 1
    setsockopt(fd, SOL_SOCKET, SO_REUSEADDR, &one, socklen_t(MemoryLayout<Int32>.size))
    var sa = sockaddr_in()
    sa.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
    sa.sin_family = sa_family_t(AF_INET)
    sa.sin_port = port.bigEndian
    sa.sin_addr = in_addr(s_addr: inet_addr("127.0.0.1"))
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
                handleForwardedClient(cfd, port: port)
            }
        }
    }
}

@discardableResult
func ensureLocalhostForward(port: UInt16, pinned: Bool = false) -> Bool {
    if port == 0 || port == 47901 { return false }
    forwardLock.lock()
    if pinned {
        pinnedForwardPorts.insert(port)
    }
    if forwardedListeners[port] != nil {
        forwardLock.unlock()
        return true
    }
    forwardLock.unlock()

    let fd4 = bindLoopbackV4(port)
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

func fetchHostListeningPorts() -> [UInt16]? {
    let fd = connectToHostPort(47905)
    guard fd >= 0 else { return nil }
    defer { close(fd) }
    var tv = timeval(tv_sec: 1, tv_usec: 500_000)
    setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &tv, socklen_t(MemoryLayout<timeval>.size))
    let req = Array("GET /host-ports HTTP/1.0\r\nHost: 10.0.2.2\r\nConnection: close\r\n\r\n".utf8)
    _ = req.withUnsafeBytes { write(fd, $0.baseAddress, req.count) }
    var raw = Data()
    var buf = [UInt8](repeating: 0, count: 4096)
    while true {
        let n = read(fd, &buf, buf.count)
        if n <= 0 { break }
        raw.append(buf, count: n)
        if raw.count > 65536 { break }
    }
    guard let text = String(data: raw, encoding: .utf8),
          let sepRange = text.range(of: "\r\n\r\n")
    else { return nil }
    let body = String(text[sepRange.upperBound...])
    guard let bdata = body.data(using: .utf8),
          let obj = try? JSONSerialization.jsonObject(with: bdata) as? [String: Any],
          let arr = obj["ports"] as? [Int]
    else { return nil }
    return arr.compactMap { ($0 > 0 && $0 <= 65535) ? UInt16($0) : nil }
}

func startHostPortMirrorLoop() {
    DispatchQueue.global(qos: .utility).async {
        while true {
            if let hostPorts = fetchHostListeningPorts() {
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
            Thread.sleep(forTimeInterval: 1.5)
        }
    }
}

func handleSetupHost() -> [String: Any] {
    let fm = FileManager.default
    let hostMount = fm.homeDirectoryForCurrentUser.appendingPathComponent("HostDrives")
    try? fm.createDirectory(at: hostMount, withIntermediateDirectories: true)

    // Mount Windows Host Drives WebDAV share (http://10.0.2.2:47906/) into ~/HostDrives
    let (rc, out) = runProc("/sbin/mount_webdav", ["-v", "HostDrives", "http://10.0.2.2:47906/", hostMount.path])
    return [
        "ok": true,
        "mount_path": hostMount.path,
        "mount_rc": Int(rc),
        "mount_out": out.trimmingCharacters(in: .whitespacesAndNewlines),
        "host_gateway": "10.0.2.2",
        "host_dns": "host.orchard.internal",
    ]
}

func handleRequestLine(_ line: String) -> String {
    guard let data = line.data(using: .utf8),
          let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
          let cmd = json["cmd"] as? String
    else {
        return "{\"ok\":false,\"error\":\"invalid json\"}\n"
    }

    var resp: [String: Any] = ["ok": true]
    switch cmd {
    case "ping":
        resp["agent"] = "orchard-agent-swift"
        resp["macos"] = ProcessInfo.processInfo.operatingSystemVersionString
    case "list_windows":
        let wins = listAppWindows()
        let enc = JSONEncoder()
        if let d = try? enc.encode(wins),
           let arr = try? JSONSerialization.jsonObject(with: d) {
            resp["windows"] = arr
        }
    case "list_all_windows":
        let wins = listAllWindows()
        let enc = JSONEncoder()
        if let d = try? enc.encode(wins),
           let arr = try? JSONSerialization.jsonObject(with: d) {
            resp["windows"] = arr
        }
    case "list_installed_apps":
        resp["apps"] = listInstalledMacApps()
    case "launch":
        let app = (json["app"] as? String) ?? "Safari"
        let url = json["url"] as? String
        let (win, errMsg) = launchApp(app, url: url)
        if let err = errMsg {
            resp = ["ok": false, "error": err]
        } else if let w = win,
           let d = try? JSONEncoder().encode(w),
           let obj = try? JSONSerialization.jsonObject(with: d) {
            resp["window"] = obj
        }
    case "get_window":
        let app = (json["app"] as? String) ?? ""
        if let rawWin = findWindow(matching: app) {
            let w = clampWindowOnScreenIfNeeded(app, rawWin)
            if let d = try? JSONEncoder().encode(w),
               let obj = try? JSONSerialization.jsonObject(with: d) {
                resp["window"] = obj
            }
        }
    case "get_window_by_id":
        let wid = UInt32((json["id"] as? Int) ?? 0)
        if let w = findWindowById(wid),
           let d = try? JSONEncoder().encode(w),
           let obj = try? JSONSerialization.jsonObject(with: d) {
            resp["window"] = obj
        }
    case "list_app_windows":
        let app = (json["app"] as? String) ?? ""
        var wins = listWindowsForApp(app)
        tileAppWindowsNonOverlapping(app, wins: wins)
        wins = listWindowsForApp(app)
        let enc = JSONEncoder()
        if let d = try? enc.encode(wins),
           let arr = try? JSONSerialization.jsonObject(with: d) {
            resp["windows"] = arr
        }
    case "resize":
        let app = (json["app"] as? String) ?? ""
        let w = (json["w"] as? Int) ?? 800
        let h = (json["h"] as? Int) ?? 600
        if let win = resizeAppWindow(app, w: w, h: h),
           let d = try? JSONEncoder().encode(win),
           let obj = try? JSONSerialization.jsonObject(with: d) {
            resp["window"] = obj
        }
    case "close":
        let app = (json["app"] as? String) ?? ""
        closeAppWindow(app)
    case "focus":
        let app = (json["app"] as? String) ?? ""
        activateAppInProcess(app)
    case "drop_files":
        let app = json["app"] as? String
        let paths = (json["paths"] as? [String]) ?? []
        resp["saved"] = handleDropFiles(app: app, names: paths)
    case "clipboard_files":
        resp["files"] = handleClipboardExport()
    case "clipboard_get":
        let pb = NSPasteboard.general
        let text = pb.string(forType: .string) ?? ""
        resp = ["ok": true, "change_count": pb.changeCount, "text": text]
    case "clipboard_set":
        let text = (json["text"] as? String) ?? ""
        let pb = NSPasteboard.general
        pb.clearContents()
        let ok = pb.setString(text, forType: .string)
        resp = ["ok": ok, "change_count": pb.changeCount]
    case "export_drag_files":
        let force = (json["force"] as? Bool) ?? false
        resp["files"] = handleExportDragFiles(force: force)
    case "tile_app":
        let app = (json["app"] as? String) ?? ""
        if !app.isEmpty {
            let wins = listWindowsForApp(app)
            let moves = tileAppWindowsNonOverlapping(app, wins: wins)
            resp["hid_moves"] = moves
        }
    case "clamp_window":
        let app = (json["app"] as? String) ?? ""
        if !app.isEmpty, let w = findWindow(matching: app) {
            let fixed = clampWindowOnScreenIfNeeded(app, w)
            if let d = try? JSONEncoder().encode(fixed),
               let obj = try? JSONSerialization.jsonObject(with: d) {
                resp["window"] = obj
            }
        }
    case "setup_host":
        resp = handleSetupHost()
    case "forward_port":
        let port = (json["port"] as? Int) ?? 0
        if port > 0 && port <= 65535 {
            let ok = ensureLocalhostForward(port: UInt16(port), pinned: true)
            resp = ["ok": ok, "port": port, "forwarded": listForwardedPorts()]
        } else {
            resp = ["ok": false, "error": "invalid port"]
        }
    case "forwarded_ports":
        resp = ["ok": true, "ports": listForwardedPorts()]
    case "app_icon":
        let app = (json["app"] as? String) ?? "Safari"
        let size = (json["size"] as? Int) ?? 64
        if let b64 = extractAppIconBgra(app, size: size) {
            resp = ["ok": true, "size": size, "bgra_b64": b64]
        } else {
            resp = ["ok": false, "error": "icon not found for \(app)"]
        }
    case "exec":
        let command = (json["command"] as? String) ?? ""
        let args = (json["args"] as? [String]) ?? []
        let full = ([command] + args).joined(separator: " ")
        let p = Process()
        p.executableURL = URL(fileURLWithPath: "/bin/zsh")
        p.arguments = ["-lc", full]
        let outPipe = Pipe()
        let errPipe = Pipe()
        p.standardOutput = outPipe
        p.standardError = errPipe
        do {
            try p.run()
            p.waitUntilExit()
            let stdoutStr = String(data: outPipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
            let stderrStr = String(data: errPipe.fileHandleForReading.readDataToEndOfFile(), encoding: .utf8) ?? ""
            resp = [
                "ok": true,
                "exit_code": Int(p.terminationStatus),
                "stdout": stdoutStr,
                "stderr": stderrStr,
            ]
        } catch {
            resp = ["ok": false, "error": "\(error)"]
        }
    default:
        resp = ["ok": false, "error": "unknown cmd: \(cmd)"]
    }

    if let outData = try? JSONSerialization.data(withJSONObject: resp),
       let s = String(data: outData, encoding: .utf8) {
        return s + "\n"
    }
    return "{\"ok\":false}\n"
}

// Ignore SIGPIPE so abrupt TCP disconnects never terminate orchard-agent
signal(SIGPIPE, SIG_IGN)
startHostPortMirrorLoop()

// POSIX TCP Server on 0.0.0.0:47901
let sock = socket(AF_INET, SOCK_STREAM, 0)
var yes: Int32 = 1
setsockopt(sock, SOL_SOCKET, SO_REUSEADDR, &yes, socklen_t(MemoryLayout<Int32>.size))

var addr = sockaddr_in()
addr.sin_len = UInt8(MemoryLayout<sockaddr_in>.size)
addr.sin_family = sa_family_t(AF_INET)
addr.sin_port = UInt16(47901).bigEndian
addr.sin_addr = in_addr(s_addr: INADDR_ANY)

let bindRes = withUnsafePointer(to: &addr) {
    $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
        bind(sock, $0, socklen_t(MemoryLayout<sockaddr_in>.size))
    }
}
if bindRes != 0 {
    fputs("orchard-agent: bind failed on port 47901\n", stderr)
    exit(1)
}
listen(sock, 32)
fputs("orchard-agent: listening on 0.0.0.0:47901\n", stderr)

func runInteractivePtyShell(clientFd: Int32, cols: UInt16, rows: UInt16) {
    // Allocate a real BSD PTY (openpty) so Ctrl+C sends genuine SIGINT to foreground jobs,
    // Ctrl+D cleanly terminates zsh, and terminal window size (TIOCSWINSZ) matches the host!
    var masterFd: Int32 = -1
    var slaveFd: Int32 = -1
    var ws = winsize(ws_row: rows, ws_col: cols, ws_xpixel: 0, ws_ypixel: 0)
    guard openpty(&masterFd, &slaveFd, nil, nil, &ws) == 0, masterFd >= 0, slaveFd >= 0 else {
        let msg = Array("orchard-agent: openpty failed\r\n".utf8)
        _ = msg.withUnsafeBytes { write(clientFd, $0.baseAddress, msg.count) }
        return
    }

    let slaveHandle = FileHandle(fileDescriptor: slaveFd, closeOnDealloc: false)
    let p = Process()
    p.executableURL = URL(fileURLWithPath: "/bin/zsh")
    p.arguments = ["-l", "-i"]
    p.currentDirectoryURL = FileManager.default.homeDirectoryForCurrentUser
    var env = ProcessInfo.processInfo.environment
    env["TERM"] = "xterm-256color"
    env["COLORTERM"] = "truecolor"
    env["LANG"] = "en_US.UTF-8"
    env["COLUMNS"] = "\(cols)"
    env["LINES"] = "\(rows)"
    p.environment = env
    p.standardInput = slaveHandle
    p.standardOutput = slaveHandle
    p.standardError = slaveHandle

    do {
        try p.run()
    } catch {
        close(masterFd)
        close(slaveFd)
        let msg = Array("orchard-agent: failed to launch zsh PTY: \(error)\r\n".utf8)
        _ = msg.withUnsafeBytes { write(clientFd, $0.baseAddress, msg.count) }
        return
    }
    close(slaveFd)

    // Bridge masterFd -> clientFd on background thread
    let doneSem = DispatchSemaphore(value: 0)
    DispatchQueue.global(qos: .userInteractive).async {
        var buf = [UInt8](repeating: 0, count: 8192)
        while true {
            let n = read(masterFd, &buf, buf.count)
            if n <= 0 { break }
            var off = 0
            while off < n {
                let w = buf.withUnsafeBytes { ptr in
                    write(clientFd, ptr.baseAddress!.advanced(by: off), n - off)
                }
                if w <= 0 { break }
                off += w
            }
        }
        shutdown(clientFd, SHUT_RDWR)
        doneSem.signal()
    }

    // Bridge clientFd -> masterFd on current thread
    var inBuf = [UInt8](repeating: 0, count: 4096)
    while true {
        let n = read(clientFd, &inBuf, inBuf.count)
        if n <= 0 { break }
        _ = inBuf.withUnsafeBytes { write(masterFd, $0.baseAddress, n) }
    }

    close(masterFd)
    if p.isRunning {
        kill(p.processIdentifier, SIGHUP)
        let deadline = Date().addingTimeInterval(1.5)
        while p.isRunning && Date() < deadline {
            Thread.sleep(forTimeInterval: 0.05)
        }
        if p.isRunning { p.terminate() }
    }
    _ = doneSem.wait(timeout: .now() + 1.0)
}

while true {
    var clientAddr = sockaddr_in()
    var len = socklen_t(MemoryLayout<sockaddr_in>.size)
    let client = withUnsafeMutablePointer(to: &clientAddr) {
        $0.withMemoryRebound(to: sockaddr.self, capacity: 1) {
            accept(sock, $0, &len)
        }
    }
    if client < 0 { continue }
    DispatchQueue.global(qos: .userInteractive).async {
        // Read first newline-terminated header line
        var lineBytes = [UInt8]()
        var ch: UInt8 = 0
        while read(client, &ch, 1) == 1 {
            if ch == 10 { break }
            lineBytes.append(ch)
            if lineBytes.count > 65536 { break }
        }
        if !lineBytes.isEmpty {
            let line = String(bytes: lineBytes, encoding: .utf8) ?? ""
            if let data = line.data(using: .utf8),
               let json = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
               (json["cmd"] as? String) == "shell"
            {
                let cols = UInt16((json["cols"] as? Int) ?? 120)
                let rows = UInt16((json["rows"] as? Int) ?? 30)
                runInteractivePtyShell(clientFd: client, cols: cols, rows: rows)
            } else {
                let reply = handleRequestLine(line)
                let bytes = Array(reply.utf8)
                _ = bytes.withUnsafeBytes { write(client, $0.baseAddress, bytes.count) }
            }
        }
        close(client)
    }
}
