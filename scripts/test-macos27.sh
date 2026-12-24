#!/usr/bin/env bash
# Exercise the guest helpers without starting a VM or running any setup steps.
set -eu
cd "$(dirname "$0")/macos27"
for script in *.sh; do bash -n "$script"; done
source <(sed -n '/^old() {$/,/^}$/p' orchard27-first-login.sh)
for t in "" invalid 03:59 00:03:59; do
    if old "$t"; then echo "unexpected timeout at $t"; exit 1; fi
done
for t in 04:00 04:12 09:59 10:00 00:04:00 01:00:00 1-00:00:01; do
    old "$t" || { echo "missed timeout at $t"; exit 1; }
done

# A build that began with the older kit keeps it.
source <(sed -n '/^kit_beta() {$/,/^}$/p' orchard27-build.sh)
W=$(mktemp -d)
[ "$(kit_beta)" = 12 ]
mkdir "$W/dl"; : > "$W/dl/nullmoth-v3-kit-3.0.0-beta.8.tar.gz"
[ "$(kit_beta)" = 8 ]
rm "$W/dl/nullmoth-v3-kit-3.0.0-beta.8.tar.gz"; rmdir "$W/dl" "$W"

source <(sed -n '/^background() {$/,/^}$/p' orchard27-build.sh)
S=$(mktemp -d)
trap 'rm -f "$S"/probe.*; rmdir "$S"' EXIT
# Exercise the session policy as the guest user without changing host defaults.
defaults() {
    [ "$2" = com.apple.loginwindow ] || exit 1
    case "$1" in
        read) [ "$3" = "${existing:-}" ] ;;
        write)
            [ "$4" = -bool ] || exit 1
            printf '%s=%s\n' "$3" "$5" >> "$S/probe.settings" ;;
        *) exit 1 ;;
    esac
}
for existing in TALLogoutSavesState LoginwindowLaunchesRelaunchApps; do
    ( source ./orchard27-session.sh default ) > /dev/null
    [ ! -f "$S/probe.settings" ]
done
unset existing
for mode in default off on; do
    : > "$S/probe.settings"
    ( source ./orchard27-session.sh "$mode" ) > /dev/null
    expected=false
    if [ "$mode" = on ]; then expected=true; fi
    [ "$(cat "$S/probe.settings")" = "TALLogoutSavesState=$expected
LoginwindowLaunchesRelaunchApps=$expected" ]
done
if ( source ./orchard27-session.sh invalid ) 2>/dev/null; then exit 1; fi
STEP=probe
say() { echo "$*"; }
fail_step() { set -e; exit 4; }
# Match the build driver's shell options. Only individual steps set errexit.
( set +e; background fail_step )
for i in {1..100}; do
    [ ! -s "$S/probe.exit" ] || break
    sleep 0.05
done
[ "$(cat "$S/probe.exit")" = 4 ]
echo "macOS 27 helper checks passed"
