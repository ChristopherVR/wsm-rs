#!/bin/sh
# Orchard (wsm-rs): first-login watchdog for the experimental macOS 27 build (started at boot by
# the dev.orchard.firstlogin27 LaunchDaemon as root). Under Liberator's ARM-to-x86 translator the
# first-login work is very slow: end an IndexSettings or UserAccountUpdater that has been stuck
# for over 4 minutes, so loginwindow goes on to Finder and Dock.
#
# Adapted from WSM (https://github.com/mxhm11cr/WSM) src/wsm-guest/macos27/first-login-watchdog.sh,
# commit 458e134, Copyright 2026 mxhm11cr and WSM contributors, licensed under Apache-2.0.
# Modified by Orchard contributors: the user comes from /Library/Orchard/macos27-user.
U=$(cat /Library/Orchard/macos27-user 2>/dev/null)
i=0
# ps reports [[days-]hours:]minutes:seconds, including leading zeroes.
old() {
    printf '%s\n' "$1" | awk -F '[:-]' '
        /^([0-9]+-)?([0-9]+:)?[0-9]+:[0-9][0-9]$/ {
            elapsed = $NF + 60 * $(NF-1)
            if (NF >= 3) elapsed += 3600 * $(NF-2)
            if (NF == 4) elapsed += 86400 * $1
        }
        END { exit !(elapsed >= 240) }
    '
}
while [ $i -lt 360 ]; do
    if pgrep -x Finder >/dev/null 2>&1 && pgrep -x Dock >/dev/null 2>&1 && [ "$(stat -f %Su /dev/console)" = "$U" ]; then break; fi
    for pid in $(pgrep -f SettingsUAUPlugin.bundle/Contents/Resources/IndexSettings) $(pgrep -x UserAccountUpdater); do
        et=$(ps -o etime= -p "$pid" | tr -d ' ')
        old "$et" && { echo "$(date) killing $pid ($et)"; kill "$pid"; }
    done
    i=$((i + 1)); sleep 5
done
# On the Metal path the panel can stay off after boot (reims-vgpu shows black while the display is
# powered down, and the GPU wrangler's wake does not relight it): cycle display sleep once.
sleep 20; pmset displaysleepnow; sleep 5; caffeinate -u -t 3
echo "$(date) desktop up or gave up (i=$i); display cycled"
