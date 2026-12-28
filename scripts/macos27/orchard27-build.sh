#!/bin/bash
# Orchard (wsm-rs): experimental macOS 27 build, run as root inside a working macOS 26 runtime.
#
# Adapted from WSM (https://github.com/mxhm11cr/WSM) src/wsm-guest/macos27/wsm27-build.sh,
# commit 458e134, Copyright 2026 mxhm11cr and WSM contributors, licensed under Apache-2.0.
# Modified by Orchard contributors: Orchard names and paths, the guest user comes from the
# caller, the Kernel Debug Kit is supplied by the user (step "kdk") and the kit gets no network
# access while it builds the kernel collections, Orchard's own sign-in setup in step "data".
#
# This script wraps Liberator by nullmoth (https://github.com/nullmoth/liberator), which is
# licensed under PolyForm Noncommercial 1.0.0. Liberator is downloaded here, on the user's
# machine, from its official release and checked against the SHA-256 values below. Orchard does
# not include or redistribute it. Nothing from Apple is included either: the Kernel Debug Kit is
# the file the user downloaded, and the macOS 27 IPSW is downloaded by Liberator.
#
# The host (`wsm macos27 build`) runs the steps in order, restarts macOS where needed and reads
# the "ORCHARD27-BUILD:" lines. Every step can be run again: a finished step reports OK.
#
#   sudo env ORCHARD27_USER=<user> ORCHARD27_HOME=<home> bash orchard27-build.sh <step>
#     prepare      format the empty work disk (OrchardWork), mount OpenCore's partition
#     sip          relax SIP in 26's OpenCore config (Liberator needs it), says REBOOT if changed
#     fetch        download and check Liberator and its kit                        (background)
#     kdk          fetch the user's Kernel Debug Kit from the host bridge, check it  (background)
#     collections  build macOS 27's kernel collections from that KDK                (background)
#     stage        stage 27's OpenCore config next to 26's (EFI/OC-27-staged)
#     laydown      put macOS 27 on its own volume group (downloads the IPSW)        (background)
#     install      install the kit's system part into 27                           (background)
#     fixconfig    the changes reims-vgpu needs in the staged config
#     data         user, auto-login, orchard-agent, Metal path and start-up helpers in 27
#     activate     make 27's OpenCore config the active one (26's is kept as EFI/OC-26)
#     status STEP  RUNNING / OK / FAIL for a background step, with the last log lines
#     log STEP     the step's whole log
set -u
STEP=${1:-}; ARG=${2:-}
W=/Volumes/OrchardWork
S=$W/orchard27            # state: <step>.log, <step>.exit, <step>.pid
KIT=$W/kit/v3-kit
GG=$W/gg/nullmoth-golden-gate.sh
KC=$W/kc
KCWORK=$W/kcwork
LAY=$W/laydown
KDKX=$W/kdk27
KDK=$KDKX/KDK.pkg/Payload/System/Library/Extensions
ESP=/Volumes/OPENCORE
SYS27="/Volumes/macOS 27"
DATA27="/Volumes/macOS 27 - Data"
HERE=$(cd "$(dirname "$0")" && pwd)
U=${ORCHARD27_USER:-}
UH=${ORCHARD27_HOME:-}

# Liberator v3.0.0-beta.12. Beta 9 closed three ways for a local account to become root on macOS 27.
# A build that began with beta 8 (the pin of WSM 0.2.7 and of earlier Orchard versions) ends with it:
# its volumes and its startup files must come from one kit.
kit_beta() {
    if [ -e "$W/dl/nullmoth-v3-kit-3.0.0-beta.8.tar.gz" ]; then echo 8; else echo 12; fi
}
BETA=$(kit_beta)
REL=https://github.com/nullmoth/liberator/releases/download/v3.0.0-beta.$BETA
ZIP=Liberator-Mac-0.$BETA.0.zip
TGZ=nullmoth-v3-kit-3.0.0-beta.$BETA.tar.gz
if [ "$BETA" = 8 ]; then
    ZIP_SHA=eef056757a083b0414ccc760191db43ebfd8215dab2d5140c9f29b2e48ef7ddf
    TGZ_SHA=1ed23f809342f9e12dc7b97962e69814a01265dd1a0b0eb9af52c269c3aee887
else
    ZIP_SHA=632befd709b91093bb930c2ca560eb36ed2b1db364e3a3c86cc87250570ca97d
    TGZ_SHA=252f94b17d1fb63524f6e05964eb9ff46573767afa5f0a79b8524b370b2ced62
fi
KDK_DMG=Kernel_Debug_Kit_27.2_build_26B123.dmg
KDK_SHA=c582c072188a15d8dbe0b878ab84563af8fb2baa25da2ea9565140de3df2228c
CSR_A03=AwoAAA==      # csr-active-config 0x00000A03, little-endian, base64
INSTANCE=ORCHARD27    # OpenCore InstanceIdentifier of 27's config

say() { echo "ORCHARD27-BUILD: $*"; }
ok() { say "OK $STEP${1:+ $1}"; exit 0; }
die() { say "FAIL $STEP $*"; exit 1; }
sha() { shasum -a 256 "$1" 2>/dev/null | awk '{print $1}'; }

[ "$(id -u)" = 0 ] || die "needs root"

mount_esp() {
    [ -d "$ESP/EFI" ] && return 0
    local d; d=$(diskutil list | awk '/OPENCORE/ {print $NF; exit}')
    [ -n "$d" ] && diskutil mount "$d" >/dev/null 2>&1
    [ -d "$ESP/EFI/OC" ]
}

# Background steps: run "$@" detached with a log, so a dropped connection does not stop them;
# the host asks for "status <step>" until it reads OK or FAIL.
background() {
    mkdir -p "$S"
    if [ -f "$S/$STEP.exit" ] && [ "$(cat "$S/$STEP.exit")" = 0 ]; then ok "already done"; fi
    if [ -f "$S/$STEP.pid" ] && kill -0 "$(cat "$S/$STEP.pid")" 2>/dev/null; then say "RUNNING $STEP"; exit 0; fi
    rm -f "$S/$STEP.exit"
    # Isolate steps using set -e or exit so the supervisor always records the result.
    (
        trap '' HUP
        cd /tmp
        ( "$@" ) > "$S/$STEP.log" 2>&1
        echo $? > "$S/$STEP.exit.tmp" && mv "$S/$STEP.exit.tmp" "$S/$STEP.exit"
    ) > /dev/null 2>&1 < /dev/null &
    echo $! > "$S/$STEP.pid"
    disown 2>/dev/null || true
    say "STARTED $STEP"
    exit 0
}

# Kernel.Add index of a bundle in an OpenCore config, or nothing.
kext_index() {
    local i=0 bp
    while bp=$(plutil -extract "Kernel.Add.$i.BundlePath" raw -o - "$1" 2>/dev/null); do
        [ "$bp" = "$2" ] && { echo $i; return 0; }
        i=$((i + 1))
    done
    return 1
}

do_fetch() {
    set -e
    mkdir -p "$W/dl"; cd "$W/dl"
    for f in "$ZIP:$ZIP_SHA" "$TGZ:$TGZ_SHA"; do
        n=${f%%:*}; want=${f##*:}
        [ "$(sha "$n")" = "$want" ] && continue
        echo "downloading $n"
        curl -fL --retry 5 --retry-delay 10 -C - -o "$n" "$REL/$n" || curl -fL --retry 5 -o "$n" "$REL/$n"
        got=$(sha "$n"); [ "$got" = "$want" ] || { echo "SHA-256 mismatch for $n: $got"; rm -f "$n"; exit 3; }
    done
    if [ ! -x "$KIT/laydown/lay-down-27.sh" ]; then
        rm -rf "$W/kit"; mkdir -p "$W/kit"
        tar -xzf "$TGZ" -C "$W/kit"
        chown -R root:wheel "$W/kit"
    fi
    if [ ! -f "$GG" ]; then
        rm -rf "$W/gg" "$W/dl/zip"; mkdir -p "$W/gg"
        ditto -x -k "$ZIP" "$W/dl/zip"
        cp "$W/dl/zip/Liberator.app/Contents/Resources/nullmoth-golden-gate.sh" "$GG"
        chown root:wheel "$GG"; chmod 755 "$GG"
    fi
    [ -f "$KIT/system/install-system.sh" ] && [ -f "$GG" ]
}

# The Kernel Debug Kit the user downloaded from Apple (developer.apple.com) and passed to
# `wsm macos27 build --kdk`. The host serves it on its bridge for this step only.
do_kdk() {
    set -e
    mkdir -p -m 700 "$KCWORK"
    dmg="$KCWORK/$KDK_DMG"
    if [ "$(sha "$dmg")" != "$KDK_SHA" ]; then
        [ -n "${ORCHARD27_KDK_URL:-}" ] || { echo "no KDK to fetch: run wsm macos27 build --kdk <file>"; exit 4; }
        echo "copying the Kernel Debug Kit from the host"
        curl -fsS --retry 3 -o "$dmg.part" "$ORCHARD27_KDK_URL"
        got=$(sha "$dmg.part")
        [ "$got" = "$KDK_SHA" ] || { echo "KDK SHA-256 mismatch: $got"; rm -f "$dmg.part"; exit 3; }
        mv -f "$dmg.part" "$dmg"
    fi
    if [ ! -d "$KDK/IOAcceleratorFamily2.kext" ]; then
        out=$(hdiutil attach -readonly -nobrowse -noautoopen "$dmg")
        m=$(echo "$out" | tail -1 | awk -F'\t' '{print $NF}')
        rm -rf "$KDKX"
        pkgutil --expand-full "$m/KernelDebugKit.pkg" "$KDKX" >/dev/null
        hdiutil detach "$m" -quiet || true
    fi
    [ -d "$KDK/IOAcceleratorFamily2.kext" ]
}

do_collections() {
    set -e
    # A resumed build can inherit group-writable directories from the APFS mount.
    mkdir -p -m 700 "$KC" "$KCWORK"
    chmod go-w "$W"
    chmod 700 "$KC" "$KCWORK"
    dmg="$KCWORK/$KDK_DMG"
    [ "$(sha "$dmg")" = "$KDK_SHA" ] || { echo "the Kernel Debug Kit is missing or changed (run the kdk step)"; exit 4; }
    mkc="$KIT/laydown/make-kernel-collections.sh"
    echo "URLs named by the kit's kernel collection script (for the record):"
    grep -Eo 'https?://[^"'"'"' )]+' "$mkc" | sort -u | sed 's/^/  /' || true
    extra=
    grep -q -- '--kdk' "$mkc" && extra="--kdk $dmg"
    # No network for the kit here: it must use the user's KDK placed in its work folder, never a
    # copy from another host. An unreachable proxy makes any download fail instead.
    # shellcheck disable=SC2086
    env http_proxy=http://127.0.0.1:9 https_proxy=http://127.0.0.1:9 HTTP_PROXY=http://127.0.0.1:9 \
        HTTPS_PROXY=http://127.0.0.1:9 ALL_PROXY=http://127.0.0.1:9 all_proxy=http://127.0.0.1:9 \
        bash "$mkc" --out "$KC" --work "$KCWORK" $extra --apply
    got=$(sha "$dmg"); [ "$got" = "$KDK_SHA" ] || { echo "KDK SHA-256 changed during the build: $got"; exit 3; }
    [ -n "$(ls "$KC" 2>/dev/null)" ]
}

do_laydown() {
    chmod go-w "$W" || exit 1
    bash "$KIT/laydown/lay-down-27.sh" --work "$LAY" --kernel-collections "$KC" --user "$U" --enable-ssh --apply
}

do_install() {
    set -e
    diskutil enableOwnership "$SYS27" >/dev/null
    diskutil enableOwnership "$DATA27" >/dev/null
    bash "$KIT/system/install-system.sh" --payload "$KIT/system" --system "$SYS27" --data "$DATA27" --esp "$ESP" --apply
}

# Right after a restart macOS may answer before it mounts the work disk. Wait for it, and mount
# it if macOS did not.
if [ ! -d "$W" ] && diskutil info OrchardWork >/dev/null 2>&1; then
    for _ in $(seq 1 30); do
        [ -d "$W" ] && break
        diskutil mount OrchardWork >/dev/null 2>&1 || true
        sleep 2
    done
fi

# The laydown leaves macOS 27's volumes unmounted, and a restart does too: later steps mount them.
case "$STEP" in
laydown|install|fixconfig|data|activate)
    for v in "macOS 27" "macOS 27 - Data"; do
        [ -d "/Volumes/$v" ] || diskutil mount "$v" >/dev/null 2>&1 || true
    done ;;
esac

case "$STEP" in
prepare)
    ver=$(sw_vers -productVersion)
    case "$ver" in 26.*) ;; *) die "run from macOS 26 (this is $ver)";; esac
    mount_esp || die "OpenCore's partition (OPENCORE) is not there"
    if [ ! -d "$W" ]; then
        # The work disk: a whole disk of at least 100 GB with nothing on it. Never by number:
        # numbers shift when disks are added.
        disk=
        for d in $(diskutil list | awk '/^\/dev\/disk[0-9]+ \(.*physical\)/ {sub("/dev/","",$1); print $1}'); do
            bytes=$(diskutil info "$d" | awk -F'[(]' '/Disk Size/ {split($2,a," "); print a[1]; exit}')
            parts=$(diskutil list "$d" | awk 'NR>2 && $1 ~ /^[0-9]+:$/' | wc -l | tr -d ' ')
            [ "${bytes:-0}" -ge 100000000000 ] && [ "$parts" -le 1 ] || continue
            diskutil list "$d" | grep -qE "Apple_APFS|EFI EFI|Microsoft" && continue
            disk=$d
        done
        [ -n "$disk" ] || die "Orchard's empty work disk was not found"
        diskutil eraseDisk APFS OrchardWork GPT "$disk" >/dev/null || die "could not format the work disk $disk"
    fi
    [ -d "$W" ] || die "the work disk did not mount"
    chmod go-w "$W" || die "cannot prepare the work volume for kernel collections"
    mkdir -p "$S"
    free=$(df -g "$W" | awk 'NR==2 {print $4}')
    [ "${free:-0}" -ge 60 ] || die "the work disk has only ${free} GB free"
    ok "work=$W"
    ;;
sip)
    mount_esp || die "OpenCore's partition is not there"
    C=$ESP/EFI/OC/config.plist
    K=NVRAM.Add.7C436110-AB2A-4BBB-A880-FE41995C9F82.csr-active-config
    cur=$(plutil -extract "$K" raw -o - "$C" 2>/dev/null)
    if [ "$cur" = "$CSR_A03" ]; then
        # In effect once the running macOS started with it (NVRAM holds what OpenCore set).
        nvram csr-active-config 2>/dev/null | grep -q '%03%0a%00%00' && ok
        ok "REBOOT"
    fi
    [ -f "$ESP/EFI/OC/config.plist.orchard26-orig" ] || cp "$C" "$ESP/EFI/OC/config.plist.orchard26-orig"
    plutil -replace "$K" -data "$CSR_A03" "$C" || die "could not change csr-active-config"
    plutil -lint "$C" >/dev/null || { cp "$ESP/EFI/OC/config.plist.orchard26-orig" "$C"; die "the changed config did not check out"; }
    ok "REBOOT"
    ;;
fetch) [ -d "$W" ] || die "no work disk"; background do_fetch ;;
kdk) [ -d "$W" ] || die "no work disk"; background do_kdk ;;
collections)
    [ -x "$KIT/laydown/make-kernel-collections.sh" ] || die "run fetch first"
    [ -d "$KDK/IOAcceleratorFamily2.kext" ] || die "run kdk first"
    background do_collections
    ;;
laydown)
    [ -n "$U" ] || die "no user given (ORCHARD27_USER)"
    [ -d "$KC" ] && [ -n "$(ls "$KC" 2>/dev/null)" ] || die "run collections first"
    [ -d "$DATA27/private/var" ] && [ -f "$SYS27/System/Library/CoreServices/SystemVersion.plist" ] &&
        [ -f "$S/laydown.exit" ] && [ "$(cat "$S/laydown.exit")" = 0 ] && ok "already done"
    background do_laydown
    ;;
install)
    [ -d "$DATA27/private/var" ] || die "macOS 27's volumes are not there (laydown)"
    mount_esp || die "OpenCore's partition is not there"
    background do_install
    ;;
stage)
    mount_esp || die "OpenCore's partition is not there"
    [ -f "$ESP/EFI/OC-27-staged/config.plist" ] && ok "already staged"
    [ -f "$ESP/EFI/OC-26/config.plist" ] && ok "already active"
    mkdir -p "$S"
    (cd /tmp; bash "$GG" stage --root "$ESP" --kit "$KIT") > "$S/stage.log" 2>&1 || die "golden-gate stage failed: $(tail -3 "$S/stage.log" | tr '\n' ' ')"
    [ -f "$ESP/EFI/OC-27-staged/config.plist" ] || die "golden-gate stage left no EFI/OC-27-staged"
    ok
    ;;
fixconfig)
    # The same edits as orchard's OpenCore generator applies with its macOS 27 flag
    # (wsm-integration opencore::apply_macos27_boot_config).
    mount_esp || die "OpenCore's partition is not there"
    C=$ESP/EFI/OC-27-staged/config.plist
    [ -f "$C" ] || { [ -f "$ESP/EFI/OC-26/config.plist" ] && ok "already active"; die "nothing staged"; }
    [ -f "$C.orchard-orig" ] || cp "$C" "$C.orchard-orig"
    # NVRM is the NVIDIA driver: there is no NVIDIA card in the VM.
    i=$(kext_index "$C" NVRM.kext) && plutil -replace "Kernel.Add.$i.Enabled" -bool false "$C"
    # reims-vgpu's Metal driver: the kit capped it at 26.99.99 (it only knows NVIDIA).
    for k in Graft.kext ReimsGraphics.kext RgfxGate.kext; do
        i=$(kext_index "$C" $k) || die "$k is missing from the staged config (is this the reims-vgpu OpenCore image?)"
        plutil -replace "Kernel.Add.$i.MaxKernel" -string 99.99.99 "$C"
    done
    # 27's kernelmanagerd crashes under the translator, so kexts from the system collection never
    # register; ReimsGraphics waits on these three Apple kexts: OpenCore injects them from the KDK.
    if ! kext_index "$C" AppleGraphicsDeviceControl.kext >/dev/null; then
        [ -d "$KDK" ] || die "the 27.2 KDK is not expanded (kdk)"
        for n in AppleGPUWrangler IOAcceleratorFamily2 AppleGraphicsDeviceControl; do
            src=$(find "$KDK" -maxdepth 5 -type d -name "$n.kext" | head -1)
            [ -n "$src" ] || die "$n.kext is not in the KDK"
            rm -rf "$ESP/EFI/OC-27-staged/Kexts/$n.kext"
            cp -R "$src" "$ESP/EFI/OC-27-staged/Kexts/" || die "could not copy $n.kext (OpenCore's partition full?)"
            plutil -insert Kernel.Add.0 -xml "<dict><key>Arch</key><string>x86_64</string><key>BundlePath</key><string>$n.kext</string><key>Comment</key><string>Orchard: macOS 27 graphics (KDK 26B123)</string><key>Enabled</key><true/><key>ExecutablePath</key><string>Contents/MacOS/$n</string><key>MaxKernel</key><string></string><key>MinKernel</key><string>27.0.0</string><key>PlistPath</key><string>Contents/Info.plist</string></dict>" "$C" ||
                die "could not add $n.kext"
        done
        [ "$(kext_index "$C" AppleGraphicsDeviceControl.kext)" = 0 ] && [ "$(kext_index "$C" AppleGPUWrangler.kext)" = 2 ] ||
            die "the Apple graphics kexts landed in the wrong order"
    fi
    # The translator's hang watchdog restarts slow (disk-bound) first boots: off.
    BA=NVRAM.Add.7C436110-AB2A-4BBB-A880-FE41995C9F82.boot-args
    args=$(plutil -extract "$BA" raw -o - "$C")
    case " $args " in *" a2x_hangwd=0 "*) ;; *) args="$args a2x_hangwd=0";; esac
    # Liberator's bring-up switches print every kernel and PCI message on the screen, a third of a
    # second or more a line in a VM. Without them macOS boots quietly.
    args=$(printf '%s\n' $args | grep -v -E -- '^(-v|a2x_conlive=.*|pci_log=.*|pci_log_mode=.*)$' | tr '\n' ' ' | sed 's/ *$//')
    plutil -replace "$BA" -string "$args" "$C"
    # 27's kernelmanagerd crashes under the translator and never checks in with the kernel, so the
    # IOKit root stays busy and WindowServer waits 240 s at every boot. These stop the kernel from
    # marking it busy (from WSM; see macos27_root_busy_patches in opencore.rs).
    if ! plutil -extract Kernel.Patch xml1 -o - "$C" 2>/dev/null | grep -q "Orchard: IOKit root"; then
        n=$(plutil -extract Kernel.Patch raw -o - "$C" 2>/dev/null) || { n=0; plutil -insert Kernel.Patch -xml "<array/>" "$C"; }
        for p in "StartIOKitMatching|SIuAMAYAAL4BAAAASIPECFtd/+A=|SIuAMAYAAL4AAAAASIPECFtd/+A=" \
                 "iokitDaemonLaunched|SIsHvv//////kDAGAAA=|SIsHvgAAAAD/kDAGAAA="; do
            IFS='|' read -r what find repl <<< "$p"
            plutil -insert "Kernel.Patch.$n" -xml "<dict><key>Arch</key><string>x86_64</string><key>Base</key><string></string><key>Comment</key><string>Orchard: IOKit root not held for kernelmanagerd ($what)</string><key>Count</key><integer>1</integer><key>Enabled</key><true/><key>Find</key><data>$find</data><key>Identifier</key><string>kernel</string><key>Limit</key><integer>0</integer><key>Mask</key><data></data><key>MaxKernel</key><string>27.99.99</string><key>MinKernel</key><string>27.0.0</string><key>Replace</key><data>$repl</data><key>ReplaceMask</key><data></data><key>Skip</key><integer>0</integer></dict>" "$C" ||
                die "could not add the IOKit root patch"
            n=$((n + 1))
        done
    fi
    # Start 27 with no picker. This config names itself ORCHARD27: 26's boot entry is hidden for it
    # alone (activate), so 27 is the first entry and boots by itself, while 26's own config (the
    # copy `wsm macos27 build` kept for Recovery) still sees and starts 26.
    plutil -replace Misc.Boot.ShowPicker -bool false "$C"
    plutil -replace Misc.Boot.InstanceIdentifier -string "$INSTANCE" "$C"
    plutil -lint "$C" >/dev/null || { cp "$C.orchard-orig" "$C"; die "the changed config did not check out"; }
    ok
    ;;
data)
    [ -n "$U" ] && [ -n "$UH" ] || die "no user given (ORCHARD27_USER, ORCHARD27_HOME)"
    [ -d "$DATA27/private/var" ] || die "macOS 27's Data volume is not mounted"
    [ -f /private/etc/kcpassword ] || die "automatic login is not set up in macOS 26: run wsm autologin first"
    DS="$DATA27/private/var/db/dslocal/nodes/Default"
    uid=$(dscl -f "$DS" localonly -read "/Local/Target/Users/$U" UniqueID 2>/dev/null | awk '{print $2}')
    [ -n "$uid" ] || die "the laydown did not create the user $U in macOS 27"
    H="$DATA27/Users/$U"
    mkdir -p "$H/Library/LaunchAgents" "$H/Library/Application Support" "$H/Library/Preferences"
    # Automatic login with the same password (the laydown carried the user and password over).
    cp /private/etc/kcpassword "$DATA27/private/etc/kcpassword"
    chown root:wheel "$DATA27/private/etc/kcpassword"; chmod 600 "$DATA27/private/etc/kcpassword"
    defaults write "$DATA27/Library/Preferences/com.apple.loginwindow" autoLoginUser -string "$U"
    defaults write "$DATA27/Library/Preferences/com.apple.loginwindow" DisableScreenLock -bool true
    # The login window cannot use preferences only root can read (after WSM PR #344).
    chmod 644 "$DATA27/Library/Preferences/com.apple.loginwindow.plist" 2>/dev/null
    # No Setup Assistant on the first sign-in.
    touch "$DATA27/private/var/db/.AppleSetupDone"
    SA="$H/Library/Preferences/com.apple.SetupAssistant.plist"
    for k in DidSeeAccessibility DidSeeActivationLock DidSeeAppStore DidSeeAppearanceSetup DidSeeApplePaySetup \
             DidSeeAutoUpdatePrompt DidSeeCloudSetup DidSeeDiagnostics DidSeeFileVault DidSeeLockdownMode \
             DidSeePrivacy DidSeeScreenTime DidSeeSiriSetup DidSeeSyncSetup DidSeeSyncSetup2 DidSeeTouchIDSetup \
             DidSeeTrueTone DidSeeIntelligence DidSeeTermsOfAddress DidSeeWallpaper; do
        defaults write "$SA" "$k" -bool true
    done
    defaults write "$SA" MiniBuddyLaunchReason -int 0
    defaults write "$SA" SkipFirstLoginOptimization -bool true
    # orchard-agent and its token, so the host reaches 27 the same way it reaches 26. Whether
    # the agent built in 26 runs under 27's translator has to be checked on a real build.
    for p in .orchard "Library/Application Support/Orchard" Library/LaunchAgents/dev.orchard.agent.plist .zshenv; do
        [ -e "$UH/$p" ] || continue
        rm -rf "${H:?}/$p"
        ditto "$UH/$p" "$H/$p"
    done
    chown -R "$uid" "$H"
    # Liberator's WindowServer gate: the "apple" path starts it on reims-vgpu's Metal driver
    # (any IOAccelerator), not only on NVIDIA.
    mkdir -p "$DATA27/Library/NullMoth/bringup"
    echo apple > "$DATA27/Library/NullMoth/bringup/graphics-path"; chmod 644 "$DATA27/Library/NullMoth/bringup/graphics-path"
    # First-login watchdog and the performance profile (run in 27 by the host after first boot).
    mkdir -p "$DATA27/Library/Orchard"
    printf '%s\n' "$U" > "$DATA27/Library/Orchard/macos27-user"
    for f in orchard27-first-login.sh orchard27-tune.sh orchard27-remove-26.sh; do
        cp "$HERE/$f" "$DATA27/Library/Orchard/$f" && chmod 755 "$DATA27/Library/Orchard/$f" || die "could not copy $f"
    done
    P="$DATA27/Library/LaunchDaemons/dev.orchard.firstlogin27.plist"
    cp "$HERE/dev.orchard.firstlogin27.plist" "$P" || die "could not install the first-login watchdog"
    chown root:wheel "$P"; chmod 644 "$P"
    ok
    ;;
activate)
    mount_esp || die "OpenCore's partition is not there"
    [ -f "$ESP/EFI/OC-26/config.plist" ] && ok "already active"
    C=$ESP/EFI/OC-27-staged/config.plist
    i=$(kext_index "$C" NVRM.kext) && [ "$(plutil -extract "Kernel.Add.$i.Enabled" raw -o - "$C")" = true ] && die "run fixconfig first"
    mkdir -p "$S"
    (cd /tmp; bash "$GG" activate --confirm --root "$ESP" --kit "$KIT") > "$S/activate.log" 2>&1 || die "golden-gate activate failed: $(tail -3 "$S/activate.log" | tr '\n' ' ')"
    [ -f "$ESP/EFI/OC-26/config.plist" ] || die "activate kept no EFI/OC-26"
    # Both systems start from the one Preboot volume, so OpenCore's first entry is 26. Hide 26
    # from the ORCHARD27 config only (OpenCore .contentVisibility with an instance list).
    g=$(diskutil info / | awk -F': *' '/APFS Volume Group/ {print $2; exit}')
    CS=/System/Volumes/Preboot/$g/System/Library/CoreServices
    [ -n "$g" ] && [ -f "$CS/boot.efi" ] || die "26's boot folder in Preboot was not found"
    printf '%s:Disabled' "$INSTANCE" > "$CS/.contentVisibility" || die "could not hide 26 from 27's config"
    ok
    ;;
status)
    STEP=$ARG
    [ -f "$S/$STEP.exit" ] || {
        if [ -f "$S/$STEP.pid" ] && kill -0 "$(cat "$S/$STEP.pid")" 2>/dev/null; then
            say "RUNNING $STEP $(grep -v PROGRESS "$S/$STEP.log" 2>/dev/null | tail -1 | cut -c1-160)"
        else
            say "FAIL $STEP stopped without a result (macOS restarted?)"
        fi
        exit 0
    }
    rc=$(cat "$S/$STEP.exit")
    if [ "$rc" = 0 ]; then
        say "OK $STEP"
    else
        say "FAIL $STEP exit $rc: $(grep -v PROGRESS "$S/$STEP.log" | tail -3 | tr '\n' ' ' | cut -c1-300)"
    fi
    ;;
log) cat "$S/$ARG.log" 2>/dev/null ;;
*) sed -n 2,33p "$0"; exit 2 ;;
esac
