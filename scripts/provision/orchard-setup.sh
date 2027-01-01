#!/bin/sh
# Orchard unattended macOS setup: the steps `wsm install-os` and `wsm repair` run in macOS
# Recovery's Terminal (bash 3.2, root).
#
# The host attaches this file on a read-only USB stick (volume ORCHARD) and types only a
# short line per step, for example:
#   S=$(ls /Volumes/*/orchard-setup.sh | head -1) && . "$S" && orchard_prep_disk 80
# Each function's exit status is the step's result; the host reads it from the colour the
# typed line paints (0 green, 3 blue "not available", anything else red).
#
# Behaviour adapted from WSM (https://github.com/mxhm11cr/WSM), Copyright 2026 mxhm11cr and
# WSM contributors, Apache-2.0: `src/wsm-guest/provision/wsm-install-steps.sh` (PR #33),
# `wsm-offline-setup.sh` and the disk steps of `provisioner.cpp`. Rewritten and modified for
# Orchard (disk chosen by size, Orchard account and orchard-agent, no SSH).

orchard_log() { echo "orchard-setup: $*"; }

# Bytes of a disk or volume, from diskutil's structured output.
orchard_size_bytes() {
    s=$(diskutil info -plist "$1" 2>/dev/null | plutil -extract TotalSize raw -o - - 2>/dev/null)
    if [ -z "$s" ]; then
        s=$(diskutil info "$1" 2>/dev/null | sed -n 's/.*Disk Size:.*(\([0-9]*\) Bytes).*/\1/p' | head -1)
    fi
    echo "${s:-0}"
}

# The internal disk Orchard created: the one whose size is the requested size (in GiB, within
# 3 %). The OpenCore disk (64 MiB) and the recovery image (a few GiB) never match, and the
# setup stick is external.
orchard_find_target_disk() {
    want=$(( $1 * 1073741824 ))
    lo=$(( want - want / 33 ))
    hi=$(( want + want / 33 ))
    T=
    for d in $(diskutil list internal physical | grep '^/dev/disk' | cut -d' ' -f1); do
        b=$(orchard_size_bytes "$d")
        if [ "$b" -ge "$lo" ] && [ "$b" -le "$hi" ]; then
            [ -n "$T" ] && { orchard_log "two disks of ${1} GiB: $T and $d"; return 1; }
            T=$d
        fi
    done
    [ -n "$T" ] || { orchard_log "no internal disk of ${1} GiB"; diskutil list; return 1; }
    echo "$T"
}

# Erase the target disk as APFS "Macintosh HD", unless it already carries one (an earlier,
# interrupted run): an existing install is never erased. A second argument "erase" erases that too:
# the host gives it only when an installation broke off on a damaged installer, before anybody used
# this macOS.
orchard_prep_disk() {
    T=$(orchard_find_target_disk "${1:?disk size in GiB}") || return 1
    if [ "${2:-}" != erase ] && diskutil list "$T" | grep -q 'APFS' && [ -d '/Volumes/Macintosh HD' ]; then
        orchard_log "keeping the existing Macintosh HD on $T"
        return 0
    fi
    orchard_log "erasing $T as APFS 'Macintosh HD'"
    diskutil eraseDisk APFS 'Macintosh HD' GPT "$T"
}

# V = the target volume, only if diskutil says it is mounted there and writable.
orchard_pick_target() {
    V=
    for c in '/Volumes/Macintosh HD' /Volumes/MacintoshHD; do
        I=$(diskutil info -plist "$c" 2>/dev/null) || continue
        M=$(printf '%s' "$I" | plutil -extract MountPoint raw -o - - 2>/dev/null)
        W=$(printf '%s' "$I" | plutil -extract WritableVolume raw -o - - 2>/dev/null)
        [ "$M" = "$c" ] && [ "$W" = true ] && V=$c
    done
    [ -n "$V" ]
}

# Take the `restricted` flag off each path that exists. macOS 13's `installer` sets it on the
# volume it writes a package to, and new folders inherit it: System Integrity Protection then lets
# nobody write to the installed system's /Users, /Applications or /Volumes (after reims-util
# 03cc8f5d2). Where the flag is not set, this changes nothing.
orchard_clear_restricted() {
    for r in "$@"; do
        [ -e "$r" ] && chflags norestricted "$r" 2>/dev/null
    done
    orchard_log "cleared the restricted flag"
}

# Apple's full installer, downloaded once on the host by `wsm install-os` and attached as a raw
# disk of exactly $1 bytes (rounded up to a sector): copy it to Macintosh HD and expand it there,
# so the installation needs no download. `installer` checks the package's Apple signature and
# writes the app. The package's only script then hard-links the package itself into the app as
# Contents/SharedSupport/SharedSupport.dmg (the package doubles as that disk image); it fails
# in Recovery, so that step is done here.
# Exit 3: no such disk (Recovery's own installer downloads macOS instead).
orchard_stage_installer() {
    orchard_pick_target || { orchard_log "Macintosh HD is not mounted and writable"; return 1; }
    N=$1
    S=
    for d in $(diskutil list | grep '^/dev/disk' | cut -d' ' -f1); do
        b=$(orchard_size_bytes "$d")
        [ "$b" -ge "$N" ] && [ "$b" -lt $(( N + 512 )) ] && S=$d
    done
    [ -n "$S" ] || { orchard_log "the installer disk ($N bytes) is not attached"; return 3; }
    for a in "$V"/Applications/Install\ macOS*.app; do
        [ -f "$a/Contents/SharedSupport/SharedSupport.dmg" ] || continue
        orchard_clear_restricted "$V" "$V/Applications" "$V/Library"
        orchard_log "already expanded: $a"
        return 0
    done
    P="$V/OrchardInstallAssistant.pkg"
    orchard_log "copying $N bytes from $S"
    # Whole 8 MiB blocks go straight to the file; a pipe would cut them into 64 KiB pieces.
    F=$(( N / 8388608 ))
    dd if="/dev/r${S#/dev/}" of="$P" bs=8m count="$F" 2>/dev/null
    if [ $(( N % 8388608 )) -gt 0 ]; then
        dd if="/dev/r${S#/dev/}" bs=8m skip="$F" count=1 2>/dev/null | head -c $(( N % 8388608 )) >> "$P"
    fi
    G=$(stat -f %z "$P" 2>/dev/null)
    [ "$G" = "$N" ] || { orchard_log "copied ${G:-0} of $N bytes"; rm -f "$P"; return 1; }
    orchard_log "expanding the installer"
    installer -pkg "$P" -target "$V" || orchard_log "installer reported an error (its script cannot run in Recovery)"
    A=
    for a in "$V"/Applications/Install\ macOS*.app; do
        [ -x "$a/Contents/Resources/startosinstall" ] && A=$a
    done
    [ -n "$A" ] || { orchard_log "installer did not write the app"; rm -f "$P"; return 1; }
    D="$A/Contents/SharedSupport"
    mkdir -p "$D" && chmod 755 "$D"
    [ -s "$D/SharedSupport.dmg" ] || ln -f "$P" "$D/SharedSupport.dmg" || return 1
    chmod 644 "$D/SharedSupport.dmg"
    rm -f "$P"
    [ "$(stat -f %z "$D/SharedSupport.dmg")" = "$N" ] || { orchard_log "SharedSupport.dmg has the wrong size"; return 1; }
    orchard_clear_restricted "$V" "$V/Applications" "$V/Library"
    orchard_log "ready: $A"
}

# A = the installer app with the command-line installer. The full installer expanded on
# Macintosh HD (orchard_stage_installer) comes last in the list, so it wins over Recovery's.
orchard_find_installer() {
    A=
    for a in /Install\ macOS*.app /Applications/Install\ macOS*.app /Volumes/*/Install\ macOS*.app /Volumes/*/Applications/Install\ macOS*.app; do
        [ -x "$a/Contents/Resources/startosinstall" ] && A=$a
    done
    [ -n "$A" ]
}

# Start the installation. The user accepted Apple's licence in `wsm install-os` (recorded in
# license-acceptance.json) before this runs. Exit 3: no command-line installer here.
orchard_start_install() {
    orchard_pick_target || { orchard_log "Macintosh HD is not mounted and writable"; return 1; }
    orchard_find_installer || { orchard_log "no startosinstall in this Recovery"; ls -d /Install* /Applications/Install* 2>/dev/null; return 3; }
    orchard_log "running $A/Contents/Resources/startosinstall for $V"
    "$A/Contents/Resources/startosinstall" --agreetolicense --volume "$V"
}

# Fallback: open Recovery's installer window for the user (the disk is already prepared).
orchard_open_installer() {
    for a in /Install\ macOS*.app /Applications/Install\ macOS*.app; do
        [ -d "$a" ] || continue
        e=$(defaults read "$a/Contents/Info" CFBundleExecutable 2>/dev/null)
        [ -n "$e" ] && [ -x "$a/Contents/MacOS/$e" ] || continue
        nohup "$a/Contents/MacOS/$e" >/dev/null 2>&1 &
        orchard_log "opened $a"
        return 0
    done
    return 1
}

# The installed system's Data volume.
orchard_find_data_volume() {
    D=
    for v in /Volumes/*; do
        [ -f "$v/orchard-setup.sh" ] && continue
        if diskutil info "$v" 2>/dev/null | grep -q 'APFS Volume Role: *Data'; then D=$v; fi
    done
    if [ -z "$D" ]; then
        for dev in $(diskutil apfs list 2>/dev/null | awk '/APFS Volume Disk \(Role\):/ && /Data/ {print $6}'); do
            diskutil mount "$dev" >/dev/null 2>&1 || true
            m=$(diskutil info "$dev" | sed -n 's/^ *Mount Point: *//p')
            [ -n "$m" ] && D=$m
        done
    fi
    [ -n "$D" ] && [ -d "$D/private/var/db" ]
}

# defaults write against a plist path (without .plist), ignoring a missing domain.
orchard_dw() { defaults write "$@" >/dev/null 2>&1; }

# Account, Setup Assistant skip, automatic login and orchard-agent, written offline to the
# installed system's Data volume (the sealed system volume is never touched).
#   orchard_offline_setup <payload dir>
orchard_offline_setup() {
    P=${1:?payload dir}
    [ -f "$P/user" ] && [ -f "$P/password" ] && [ -f "$P/kcpassword" ] || { orchard_log "payload incomplete"; return 1; }
    orchard_find_data_volume || {
        orchard_log "no Data volume"; ls -1 /Volumes; diskutil apfs list 2>/dev/null | grep -E 'Name:|Role|Mount Point'; return 2; }
    orchard_log "data volume: $D"
    SYS="${D% - Data}"
    VER=$(defaults read "$SYS/System/Library/CoreServices/SystemVersion" ProductVersion 2>/dev/null)
    BLD=$(defaults read "$SYS/System/Library/CoreServices/SystemVersion" ProductBuildVersion 2>/dev/null)
    U=$(cat "$P/user")
    PW=$(cat "$P/password")
    case "$U" in ''|*[!a-z0-9_]*) orchard_log "bad user name"; return 1 ;; esac
    # A macOS 13 installed before orchard_stage_installer cleared the flag. All that is in the
    # home folder inherited it too.
    case "$VER" in 13.*)
        orchard_clear_restricted "$D" "$D/Applications" "$D/Library" "$D/Users" "$D/Volumes" "$D/private" \
            "$D/cores" "$D/home" "$D/mnt" "$D/opt" "$D/sw"
        [ -d "$D/Users/$U" ] && chflags -R norestricted "$D/Users/$U" 2>/dev/null ;;
    esac
    DS="$D/private/var/db/dslocal/nodes/Default"
    [ -d "$DS" ] || { orchard_log "no local directory at $DS"; return 1; }

    # 1. Account (offline directory node). Reuse an existing one; the first free UID >= 501.
    if dscl -f "$DS" localonly -read "/Local/Target/Users/$U" >/dev/null 2>&1; then
        UID_=$(dscl -f "$DS" localonly -read "/Local/Target/Users/$U" UniqueID | awk '{print $2}')
        orchard_log "account $U exists (uid $UID_)"
        OLD_PW=$PW
    else
        OLD_PW=
        UID_=501
        used=$(dscl -f "$DS" localonly -list /Local/Target/Users UniqueID 2>/dev/null | awk '{print $2}')
        while printf '%s\n' "$used" | grep -qx "$UID_"; do UID_=$((UID_ + 1)); done
        dscl -f "$DS" localonly -create "/Local/Target/Users/$U" || return 1
        dscl -f "$DS" localonly -create "/Local/Target/Users/$U" UserShell /bin/zsh
        dscl -f "$DS" localonly -create "/Local/Target/Users/$U" RealName "Orchard"
        dscl -f "$DS" localonly -create "/Local/Target/Users/$U" UniqueID "$UID_"
        dscl -f "$DS" localonly -create "/Local/Target/Users/$U" PrimaryGroupID 20
        dscl -f "$DS" localonly -create "/Local/Target/Users/$U" NFSHomeDirectory "/Users/$U"
        dscl -f "$DS" localonly -append "/Local/Target/Groups/admin" GroupMembership "$U"
        orchard_log "account $U created (uid $UID_)"
    fi
    case "$UID_" in ''|*[!0-9]*) orchard_log "no uid for $U"; return 1 ;; esac
    # The host keeps this password; set it every run so it always matches kcpassword. An
    # account that has signed in holds a SecureToken, and dscl then asks for its old password
    # on the terminal (a repair hung there): pass it, the host's copy, so dscl never prompts.
    if [ -n "$OLD_PW" ]; then
        dscl -f "$DS" localonly -passwd "/Local/Target/Users/$U" "$OLD_PW" "$PW" </dev/null || {
            orchard_log "cannot set the password of $U: it was changed in macOS"; return 1; }
    else
        dscl -f "$DS" localonly -passwd "/Local/Target/Users/$U" "$PW" </dev/null || return 1
    fi
    H="$D/Users/$U"
    mkdir -p "$H/Library/Preferences" "$H/Library/LaunchAgents" "$H/Library/Application Support/Orchard" || return 1
    mkdir -p "$D/private/etc/sudoers.d"
    printf '%s ALL=(ALL) NOPASSWD: ALL\n' "$U" > "$D/private/etc/sudoers.d/orchard"
    chown 0:0 "$D/private/etc/sudoers.d/orchard"; chmod 440 "$D/private/etc/sudoers.d/orchard"

    # 2. Setup Assistant: system done markers, every per-user screen seen (versions set to the
    #    installed system exactly: a different version brings the screens back).
    touch "$D/private/var/db/.AppleSetupDone" "$D/private/var/db/.AppleDiagnosticsSetupDone"
    rm -f "$D/private/var/db/.AppleSetupTermsOfService" "$D/private/var/db/.AppleSetupResume"
    SA="$H/Library/Preferences/com.apple.SetupAssistant"
    for k in $(cat "$P/didsee-keys" 2>/dev/null); do orchard_dw "$SA" "$k" -bool true; done
    for k in LastSeenCloudProductVersion LastSeenSyncProductVersion LastSeenDiagnosticsProductVersion \
             LastSeenSiriProductVersion DidSeeNewFeaturesProductVersion; do
        [ -n "$VER" ] && orchard_dw "$SA" "$k" -string "$VER"
    done
    [ -n "$BLD" ] && orchard_dw "$SA" LastSeenBuddyBuildVersion -string "$BLD"
    orchard_dw "$SA" GestureMovieSeen none
    orchard_dw "$SA" MiniBuddyLaunchReason -int 0
    orchard_dw "$SA" MiniBuddyLaunchedPostMigration -bool true
    orchard_dw "$SA" MiniBuddyShouldLaunchToResumeSetup -bool false
    orchard_dw "$SA" SkipFirstLoginOptimization -bool true
    GSA="$D/Library/Preferences/com.apple.SetupAssistant"
    orchard_dw "$GSA" DidRunFLO -bool true
    orchard_dw "$GSA" DidSeeCloudSetup -bool true
    orchard_dw "$GSA" MiniBuddyLaunchReason -int 0
    orchard_dw "$GSA" MiniBuddyShouldLaunchToResumeSetup -bool false
    orchard_dw "$GSA" PostMacBuddyCleanupCompleted -bool true
    [ -n "$VER" ] && orchard_dw "$GSA" LastPreLoginTasksPerformedVersion -string "$VER"
    [ -n "$BLD" ] && orchard_dw "$GSA" LastPreLoginTasksPerformedBuild -string "$BLD"
    # Managed-preference skip list (what a device-management server sets) and no enrollment.
    CP="$D/private/var/db/ConfigurationProfiles/Settings"
    mkdir -p "$CP"
    touch "$CP/.cloudConfigProfileInstalled" "$CP/.cloudConfigRecordNotFound"
    rm -f "$CP/.cloudConfigHasActivationRecord" "$CP/.cloudConfigRecordFound"
    MP="$D/Library/Managed Preferences"
    mkdir -p "$MP/$U"
    cp "$P/setup-skip.plist" "$MP/com.apple.SetupAssistant.managed.plist" 2>/dev/null &&
        cp "$P/setup-skip.plist" "$MP/$U/com.apple.SetupAssistant.managed.plist"
    chmod 644 "$MP/com.apple.SetupAssistant.managed.plist" "$MP/$U/com.apple.SetupAssistant.managed.plist" 2>/dev/null
    touch "$H/.skipbuddy"
    # Analytics off, so no prompt to share them.
    DG="$D/Library/Application Support/CrashReporter"
    mkdir -p "$DG"
    orchard_dw "$DG/DiagnosticMessagesHistory" AutoSubmit -bool false
    orchard_dw "$DG/DiagnosticMessagesHistory" ThirdPartyDataSubmit -bool false
    # QEMU's USB keyboard is unknown to macOS: declare it ANSI so no keyboard wizard opens.
    orchard_dw "$D/Library/Preferences/com.apple.keyboardtype" keyboardtype -dict-add "1-1575-0" -int 40
    # First login: record the installed version so loginwindow does not stall in its updater.
    if [ -n "$VER" ] && [ -n "$BLD" ]; then
        orchard_dw "$H/Library/Preferences/com.apple.loginwindow" lastUpdatedBuildVersion -string "$BLD"
        orchard_dw "$H/Library/Preferences/com.apple.loginwindow" lastUpdatedSystemVersion -string "$VER"
    fi
    orchard_dw "$H/Library/Preferences/com.apple.screensaver" idleTime -int 0
    # macOS protects this one from the running system (the guest profile can only try).
    orchard_dw "$H/Library/Preferences/com.apple.universalaccess" reduceTransparency -bool true
    orchard_log "setup assistant skipped${VER:+ (macOS $VER $BLD)}"

    # 3. Automatic login.
    cp "$P/kcpassword" "$D/private/etc/kcpassword" || return 1
    chown 0:0 "$D/private/etc/kcpassword"; chmod 600 "$D/private/etc/kcpassword"
    orchard_dw "$D/Library/Preferences/com.apple.loginwindow" autoLoginUser "$U"
    orchard_dw "$D/Library/Preferences/com.apple.loginwindow" DisableScreenLock -bool true
    # loginwindow cannot use preferences only root can read (after WSM PR #344).
    chmod 644 "$D/Library/Preferences/com.apple.loginwindow.plist" 2>/dev/null
    orchard_log "automatic login on"

    # 4. orchard-agent: binary, host token (and the marker that keeps it required), bridge port,
    #    interop shim and its LaunchAgent. Without a prebuilt binary only the token is placed.
    S="$H/Library/Application Support/Orchard"
    if [ -f "$P/agent-token" ]; then
        cp "$P/agent-token" "$S/agent-token" && chmod 600 "$S/agent-token"
        printf '1\n' > "$S/agent-token-required"; chmod 600 "$S/agent-token-required"
    fi
    [ -f "$P/bridge-port" ] && cp "$P/bridge-port" "$S/bridge-port"
    chmod 700 "$S"
    if [ -f "$P/orchard-agent" ]; then
        mkdir -p "$H/.orchard/bin"
        cp "$P/orchard-agent" "$H/.orchard/orchard-agent" && chmod 755 "$H/.orchard/orchard-agent" || return 1
        cp "$P/agent.plist" "$H/Library/LaunchAgents/dev.orchard.agent.plist" || return 1
        chmod 644 "$H/Library/LaunchAgents/dev.orchard.agent.plist"
        if [ -f "$P/wsmhost" ]; then
            cp "$P/wsmhost" "$H/.orchard/bin/wsmhost"; chmod 755 "$H/.orchard/bin/wsmhost"
            if ! grep -q '# >>> orchard interop >>>' "$H/.zshenv" 2>/dev/null; then
                cat "$P/zshenv" >> "$H/.zshenv" 2>/dev/null
            fi
        fi
        orchard_log "orchard-agent installed"
    else
        orchard_log "no prebuilt orchard-agent in the payload"
    fi

    chown -R "$UID_:20" "$H"
    # `defaults` in Recovery writes 0600 files; loginwindow skips automatic login when it cannot
    # read its preferences.
    chmod 644 "$D/Library/Preferences/"*.plist 2>/dev/null
    echo "orchard $U $UID_ ${VER:-?}" > "$D/private/var/db/.orchard-setup-done"
    sync; sync
    orchard_log "done"
}
