#!/bin/sh
# Called through the signed-in user's orchard-agent. Only an explicit browser
# selection requests a macOS default-app change. macOS owns the confirmation.
set -eu
umask 077
choice=$1
source=$2
support="$HOME/Library/Application Support/Orchard"
app="$HOME/Applications/Orchard Sign-In.app"
bundle=dev.orchard.sign-in

default_browser() {
    /usr/bin/osascript -l JavaScript -e '
        ObjC.import("AppKit");
        const ws = $.NSWorkspace.sharedWorkspace;
        $.NSBundle.bundleWithURL(ws.URLForApplicationToOpenURL($.NSURL.URLWithString("https://example.org"))).bundleIdentifier.js'
}

compile_browser() {
    if [ -e "$app" ] || [ -L "$app" ]; then
        test ! -L "$app"
        test "$(/usr/bin/plutil -extract CFBundleIdentifier raw -o - "$app/Contents/Info.plist")" = "$bundle"
    fi
    /usr/bin/osacompile -l AppleScript -o "$app" -e "$source"
    info="$app/Contents/Info.plist"
    /usr/bin/plutil -replace CFBundleIdentifier -string "$bundle" "$info"
    /usr/bin/plutil -replace CFBundleName -string 'Orchard Sign-In' "$info"
    /usr/bin/plutil -replace LSUIElement -bool YES "$info"
    /usr/bin/plutil -replace CFBundleURLTypes -json '[{"CFBundleTypeRole":"Viewer","CFBundleURLName":"Web","CFBundleURLSchemes":["https","http"]}]' "$info"
    /usr/bin/codesign --force --sign - --timestamp=none "$app"
    /usr/bin/codesign --verify --strict "$app"
}

old=$(default_browser)
case "$choice" in
    windows)
        test -n "$old"
        /bin/mkdir -p "$support" "$HOME/Applications"
        if [ "$old" != "$bundle" ]; then
            printf '%s' "$old" > "$support/previous-browser"
        fi
        compile_browser
        target=$app
        ;;
    macos|copy)
        if [ "$old" != "$bundle" ]; then exit 0; fi
        target=$(/bin/cat "$support/previous-browser" 2>/dev/null || true)
        if [ -z "$target" ] || [ "$target" = "$bundle" ]; then target=com.apple.Safari; fi
        ;;
    *) exit 1 ;;
esac

/usr/bin/osascript -l JavaScript - "$target" "$choice" "$bundle" <<'JXA'
ObjC.import("AppKit");
function run(args) {
    const ws = $.NSWorkspace.sharedWorkspace;
    const enabling = args[1] === "windows";
    let app = enabling ? $.NSURL.fileURLWithPath(args[0]) :
        ws.URLForApplicationWithBundleIdentifier(args[0]);
    if (!enabling && !app.js) app = ws.URLForApplicationWithBundleIdentifier("com.apple.Safari");
    const id = $.NSBundle.bundleWithURL(app).bundleIdentifier.js;
    if (!id || (enabling && id !== args[2])) throw Error("browser unavailable");
    function current(scheme) {
        const url = $.NSURL.URLWithString(scheme + "://example.org");
        return $.NSBundle.bundleWithURL(ws.URLForApplicationToOpenURL(url)).bundleIdentifier.js;
    }
    for (const scheme of ["https", "http"]) {
        // Sign-in uses HTTPS. If macOS associates both schemes, restore both
        // later, leaving any independently selected HTTP handler unchanged.
        if (enabling && scheme !== "https") continue;
        const before = current(scheme);
        if (before === id || (!enabling && before !== args[2])) continue;
        let finished = false;
        ws.setDefaultApplicationAtURLToOpenURLsWithSchemeCompletionHandler(app, scheme, function () {
            finished = true;
        });
        const deadline = Date.now() + 60000;
        while (!finished && Date.now() < deadline) {
            $.NSRunLoop.currentRunLoop.runUntilDate($.NSDate.dateWithTimeIntervalSinceNow(0.2));
        }
        if (current(scheme) !== id) throw Error("browser unchanged");
    }
}
JXA
