#!/bin/zsh
# Runs inside macOS when an app was opened but no window came, and prints why as one line:
#
#   app_check.sh <app name, bundle ID or path>
#   -> CHECK <reason> <detail...>
#
# Reasons: running (menu-bar | window), crashed, arm64 (Apple silicon only), needs-macos (newer
# than this macOS), damaged, unknown.
#
# Adapted from WSM (mxhm11cr, https://github.com/mxhm11cr/WSM,
# src/wsm-guest/agent/wsm-app-check.sh, #155). Copyright 2026 mxhm11cr and WSM contributors,
# Apache-2.0. Modified by Orchard contributors: finds the app by name, and looks for its process
# by exact path.
setopt NULL_GLOB
app="$1"
if [[ ! -d "$app" ]]; then
    name=${app%.app}
    for dir in /Applications ~/Applications /System/Applications /System/Applications/Utilities /System/Volumes/Preboot/Cryptexes/App/System/Applications; do
        for found in $dir/*.app; do
            [[ ${${found:t:r}:l} == ${name:l} ]] && { app=$found; break 2; }
        done
    done
    [[ -d "$app" ]] || app=$(mdfind "kMDItemCFBundleIdentifier == '$1'" 2>/dev/null | head -1)
fi
[[ -d "$app" ]] || { echo "CHECK unknown"; exit 0; }
app=${app:A}
plist="$app/Contents/Info.plist"
exe_name=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$plist" 2>/dev/null)
exe="$app/Contents/MacOS/$exe_name"
[[ -n "$exe_name" && -f "$exe" ]] || { echo "CHECK damaged"; exit 0; }

# comm misses an app whose executable is a script (it names the shell), args one started by a
# relative path. Read before the test, which must not find itself.
procs=$(ps -axww -o comm=; ps -axww -o args=)
if [[ "$procs" == *"$app/Contents/MacOS/"* ]]; then
    agent=$(/usr/libexec/PlistBuddy -c 'Print :LSUIElement' "$plist" 2>/dev/null)
    [[ "$agent" == "true" || "$agent" == "1" ]] && { echo "CHECK running menu-bar"; exit 0; }
    echo "CHECK running window"; exit 0
fi

# file, not lipo: macOS 27 has only Xcode's stub of lipo, which opens an install dialog. 27 runs
# Apple silicon code through its translator; earlier versions cannot.
archs=$(file -b "$exe" 2>/dev/null | grep -oE 'x86_64|arm64e?' | sort -u | tr '\n' ' ')
have=$(sw_vers -productVersion)
if (( ${have%%.*} < 27 )) && [[ -n "$archs" && "$archs" != *x86_64* ]]; then echo "CHECK arm64"; exit 0; fi

need=$(/usr/libexec/PlistBuddy -c 'Print :LSMinimumSystemVersion' "$plist" 2>/dev/null)
if [[ -n "$need" ]]; then
    newer=$(printf '%s\n%s\n' "$need" "$have" | sort -t. -k1,1n -k2,2n -k3,3n | tail -1)
    if [[ "$newer" == "$need" && "$need" != "$have" ]]; then echo "CHECK needs-macos $need $have"; exit 0; fi
fi

# A crash report written in the last 3 minutes.
newest= newest_at=0
for report in ~/Library/Logs/DiagnosticReports/"$exe_name"*.ips /Library/Logs/DiagnosticReports/"$exe_name"*.ips; do
    at=$(stat -f %m "$report" 2>/dev/null) || continue
    (( at > newest_at )) && { newest=$report; newest_at=$at; }
done
if [[ -n "$newest" ]] && (( $(date +%s) - newest_at < 180 )); then
    body=$(mktemp /tmp/orchard-ips.XXXXXX)
    tail -n +2 "$newest" > "$body"
    kind=$(plutil -extract exception.type raw -o - "$body" 2>/dev/null) || kind=
    why=$(plutil -extract termination.indicator raw -o - "$body" 2>/dev/null) || why=
    rm -f "$body"
    echo "CHECK crashed ${kind:-crash} ${why}" | tr '\n' ' '; echo; exit 0
fi

# An app without any signature runs on this processor, so only a broken one counts.
if codesign -d "$app" >/dev/null 2>&1 && ! codesign --verify "$app" >/dev/null 2>&1; then echo "CHECK damaged"; exit 0; fi
echo "CHECK unknown"
