#!/bin/bash
# Orchard (wsm-rs): removes macOS 26 (its System + Data volume group) from the disk once the
# experimental macOS 27 build works. Run as root from a booted macOS 27. Leaves the shared
# Preboot/Recovery/VM volumes alone: 26's Recovery is kept, re-homed under 27's volume group.
# Prints machine-readable lines ("ORCHARD27-REMOVE26: ...") for `wsm macos27 remove-26`.
# Uses only tools in the base system (no python3: on 27 it is the Xcode CLT stub).
#
# Adapted from WSM (https://github.com/mxhm11cr/WSM) src/wsm-guest/macos27/wsm27-remove-26.sh,
# commit 458e134, Copyright 2026 mxhm11cr and WSM contributors, licensed under Apache-2.0.
# Modified by Orchard contributors: Orchard names and paths.
#
#   sudo bash orchard27-remove-26.sh            dry run: shows what would go
#   sudo bash orchard27-remove-26.sh --apply    deletes it
set -u
APPLY=0; [ "${1:-}" = "--apply" ] && APPLY=1
PB=/usr/libexec/PlistBuddy
say() { echo "ORCHARD27-REMOVE26: $*"; }
die() { say "FAIL $*"; exit 1; }

[ "$(id -u)" = 0 ] || die "needs root"
ver=$(sw_vers -productVersion)
case "$ver" in 27.*) ;; *) die "not running macOS 27 (found $ver)";; esac

info() { diskutil info "$1" | awk -F': *' -v k="$2" '$1 ~ "^ *"k"$" {print $2; exit}'; }
booted_group=$(info / "APFS Volume Group")
container=$(info / "APFS Container")
[ -n "$booted_group" ] && [ -n "$container" ] || die "can't identify the booted volume group"

# Every volume of the container: role|group|device|name|uuid|bytes used. '|', not tabs: bash's read
# merges empty tab-separated fields.
plist=$(mktemp); diskutil apfs list -plist "$container" > "$plist" || die "diskutil apfs list failed"
rows=$(mktemp); i=0
while dev=$($PB -c "Print :Containers:0:Volumes:$i:DeviceIdentifier" "$plist" 2>/dev/null); do
    g() { $PB -c "Print :Containers:0:Volumes:$i:$1" "$plist" 2>/dev/null; }
    role=$(g Roles:0); grp=$(g VolumeGroupUUID); [ -z "$grp" ] && grp=$(info "$dev" "APFS Volume Group")
    printf '%s|%s|%s|%s|%s|%s\n' "${role:-none}" "${grp:--}" "$dev" "$(g Name)" "$(g APFSVolumeUUID)" "$(g CapacityInUse)" >> "$rows"
    i=$((i + 1))
done
rm -f "$plist"

# The other system: a System-role volume whose group isn't the booted one. Never by name or number.
groups=$(awk -F'|' -v b="$booted_group" '$1=="System" && $2!=b && $2!="-" {print $2}' "$rows" | sort -u)
if [ -z "$groups" ]; then rm -f "$rows"; say "NOTHING macOS 26 is already gone"; exit 0; fi
[ "$(echo "$groups" | wc -l | tr -d ' ')" = 1 ] || { rm -f "$rows"; die "more than one other system found; not touching anything"; }
group=$groups
target=$(awk -F'|' -v g="$group" '$2==g && ($1=="System" || $1=="Data")' "$rows"); rm -f "$rows"
total=0
while IFS='|' read -r role grp dev name uuid used; do
    say "VOLUME $role $dev \"$name\" $uuid $((used / 1000000)) MB"
    total=$((total + used))
done <<< "$target"
total=$((total / 1000000))
say "GROUP $group frees ${total} MB"

[ $APPLY = 1 ] || { say "DRYRUN pass --apply to delete"; exit 0; }

uuids=$(echo "$target" | cut -d"|" -f5)
for u in $uuids; do diskutil unmount force "$u" >/dev/null 2>&1; done

# deleteVolumeGroup also deletes the group's folder on the Recovery volume, which is the only
# Recovery this disk has (27 gets none). Recovery is needed to repair sign-in, so keep a copy and
# put it back afterwards: OpenCore lists Recovery from that folder, it doesn't need the volumes.
recdev=$(diskutil list "$container" 2>/dev/null | awk '/ Recovery /{print $NF; exit}')
recmnt=""; keep=/private/var/tmp/orchard27-recovery-keep
if [ -n "$recdev" ]; then
    recmnt=$(info "$recdev" "Mount Point")
    [ -z "$recmnt" ] && diskutil mount "$recdev" >/dev/null 2>&1 && recmnt=$(info "$recdev" "Mount Point") && mounted_rec=1
    if [ -n "$recmnt" ] && [ -d "$recmnt/$group" ]; then
        rm -rf "$keep"; ditto "$recmnt/$group" "$keep/$group" && say "RECOVERY kept $(du -sm "$keep" | cut -f1) MB"
    fi
fi
if ! diskutil apfs deleteVolumeGroup "$group" >/tmp/orchard27-remove26.log 2>&1; then
    # diskutil without deleteVolumeGroup: Data first, then System.
    for role in Data System; do
        dev=$(echo "$target" | awk -F'|' -v r=$role '$1==r {print $3}')
        [ -n "$dev" ] && diskutil apfs deleteVolume "$dev" >>/tmp/orchard27-remove26.log 2>&1
    done
fi
# Verify by UUID, not by the command's exit code.
for u in $uuids; do
    diskutil info "$u" >/dev/null 2>&1 && die "volume $u still exists (see /tmp/orchard27-remove26.log)"
done

# Drop the noauto lines orchard27-tune.sh added for those volumes, and 26's boot files in Preboot.
if [ -f /etc/fstab ]; then
    cp /etc/fstab /etc/fstab.pre-remove26
    for u in $uuids; do sed -i '' "/$u/d" /etc/fstab; done
fi
[ -d "/System/Volumes/Preboot/$group" ] && rm -rf "/System/Volumes/Preboot/$group"

if [ -d "$keep/$group" ]; then
    [ -z "$recmnt" ] || [ ! -d "$recmnt" ] && { diskutil mount "$recdev" >/dev/null 2>&1; recmnt=$(info "$recdev" "Mount Point"); mounted_rec=1; }
    # Under the booted (27) group's name: OpenCore only lists a Recovery folder whose group still
    # exists (tested 2026-12-08: under 26's old name it was hidden, under 27's it shows).
    if [ -n "$recmnt" ] && ditto "$keep/$group" "$recmnt/$booted_group"; then
        rm -rf "$keep"; say "RECOVERY restored"
    else
        say "WARN Recovery could not be put back; copy left at $keep"
    fi
    [ "${mounted_rec:-0}" = 1 ] && diskutil unmount "$recdev" >/dev/null 2>&1
fi
say "DONE freed ${total} MB"
