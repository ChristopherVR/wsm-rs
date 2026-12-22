#!/bin/bash
# Orchard (wsm-rs): performance profile for the experimental macOS 27 (Liberator/a2x) build, run
# as root inside 27 by `wsm macos27 build` after the first boot. Idempotent: running it again
# changes nothing. Undo: copy the disabled*.plist.pre-perf backups back.
# Every translated process costs launchd work and cold disk reads, so 27 starts as little as a
# development VM needs. Kept on purpose: iMessage/FaceTime services, launchservices, tcc, secd,
# iconservices, mds (disabling it deadlocks first login), nsurlsessiond, usbmuxd (iOS devices for
# Xcode), FileProvider, sharingd, Safari services.
#
# Adapted from WSM (https://github.com/mxhm11cr/WSM) src/wsm-guest/macos27/wsm27-tune.sh,
# commit 458e134, Copyright 2026 mxhm11cr and WSM contributors, licensed under Apache-2.0.
# Modified by Orchard contributors: runs as root, the user comes from the argument or from
# /Library/Orchard/macos27-user.
#
#   sudo bash orchard27-tune.sh [user]
set -u
[ "$(id -u)" = 0 ] || { echo "needs root" >&2; exit 1; }
USER27=${1:-$(cat /Library/Orchard/macos27-user 2>/dev/null)}
[ -n "$USER27" ] || { echo "no user given" >&2; exit 1; }
LD=/private/var/db/com.apple.xpc.launchd
cp -n $LD/disabled.plist $LD/disabled.plist.pre-perf 2>/dev/null || true
U=$(id -u "$USER27") || { echo "no user $USER27" >&2; exit 1; }
cp -n "$LD/disabled.$U.plist" "$LD/disabled.$U.plist.pre-perf" 2>/dev/null || true
SYS="com.apple.AirPlayXPCHelper com.apple.AmbientDisplayAgent com.apple.AppSSODaemon
com.apple.AssetCacheLocatorService com.apple.AssetCacheManagerService com.apple.GameController.gamecontrollerd
com.apple.PerfPowerServices com.apple.PerfPowerTelemetryClientRegistrationService com.apple.ReportMemoryException
com.apple.WirelessRadioManager com.apple.accessoryupdaterd com.apple.analyticsd com.apple.aned
com.apple.attentionawarenessd com.apple.cloudtelemetryd com.apple.cmio.uvcassistantextension
com.apple.cmio.videodriverkithostextension com.apple.corespeechd_system com.apple.countryd
com.apple.diagnosticservicesd com.apple.findmy.findmybeaconingd com.apple.gamepolicyd
com.apple.managedappdistributiond com.apple.modelcatalogd com.apple.modelmanagerd com.apple.nearbyd com.apple.nfcd
com.apple.osanalytics.osanalyticshelper com.apple.rtcreportingd com.apple.symptomsd-diag
com.apple.systemstats.analysis com.apple.triald.system com.apple.uarpassetmanagerd com.apple.uarpd
com.apple.wifip2pd com.apple.remotemanagementd com.apple.mobile.softwareupdated com.apple.softwareupdated
com.apple.suhelperd com.apple.spindump com.apple.coresymbolicationd
com.apple.audiomxd"
# audiomxd: 2.6 min of translated CPU per boot; coreaudiod keeps the sound device working without it.

USR="com.apple.AMPDeviceDiscoveryAgent com.apple.AirPlayUIAgent com.apple.BTServer.cloudpairing
com.apple.CampoRemoteService com.apple.CommCenter com.apple.GenerativeFunctions.agentstored com.apple.ModelCatalogAgent
com.apple.ScreenTimeSettingsAgent com.apple.SoftwareUpdateNotificationManager
com.apple.StatusKitAgent com.apple.ThreadCommissionerService com.apple.accessibility.axassetsd
com.apple.accessibility.heard com.apple.amsengagementd com.apple.analyticsagent
com.apple.ap.promotedcontentd com.apple.appplaceholdersyncd com.apple.askpermissiond com.apple.assessmentagent
com.apple.assistant_cdmd com.apple.calaccessd com.apple.campo com.apple.chronod com.apple.ciphermld
com.apple.cksharingmanagementd com.apple.cmfsyncagent com.apple.cmio.ContinuityCaptureAgent
com.apple.communicationtrustd com.apple.contacts.donation-agent com.apple.diagnostics_agent com.apple.dmd
com.apple.duetexpertd com.apple.financed com.apple.frauddefensed com.apple.geoanalyticsd com.apple.homed
com.apple.homeeventsd com.apple.icdd com.apple.intelligencecontextd com.apple.intelligentroutingd
com.apple.jetpackassetd com.apple.knowledgeconstructiond com.apple.linkd com.apple.liveactivitiesd com.apple.milod
com.apple.mlhostd com.apple.mobiletimerd com.apple.ndoagent com.apple.passd com.apple.rapportd com.apple.remindd
com.apple.replicatord com.apple.routined com.apple.sirittsd com.apple.sociallayerd
com.apple.spotlightknowledged.updater
com.apple.videoconference.camera com.apple.visualintelligenced com.apple.voicebankingd com.apple.corespeechd
com.apple.corespotlightd com.apple.ReportCrash"

for l in $SYS; do launchctl disable system/$l; done
for l in $USR; do launchctl disable gui/$U/$l; done
# Messages, FaceTime, the App Store and iCloud stay available (people sign in to them in the VM):
# make sure an older trim didn't leave them off.
KEEP="com.apple.identityservicesd com.apple.imagent com.apple.imcore.imtransferagent
com.apple.imdpersistence.IMDPersistenceAgent com.apple.telephonyutilities.callservicesd com.apple.cdpd
com.apple.SecureBackupDaemon com.apple.amsaccountsd com.apple.commerce com.apple.syncdefaultsd com.apple.transparencyd"
for l in $KEEP; do launchctl enable gui/$U/$l; done
echo "disabled: system $(launchctl print-disabled system | grep -c '=> disabled'), user $(launchctl print-disabled gui/$U | grep -c '=> disabled')"

# Other APFS volumes on the same disk (26's, a work disk) are not mounted by 27: no Spotlight or fseventsd
# work on them at boot. 27's /etc/fstab lives on 27's Data volume and does not touch 26.
for v in /Volumes/*; do
    case "$v" in "/Volumes/macOS 27"*) continue ;; esac
    u=$(diskutil info "$v" 2>/dev/null | awk -F': *' '/Volume UUID/{print $2}')
    [ -n "$u" ] && ! grep -q "$u" /etc/fstab 2>/dev/null && echo "UUID=$u none apfs rw,noauto" | tee -a /etc/fstab >/dev/null
done
echo "fstab:"; cat /etc/fstab 2>/dev/null
# Tried and dropped: BootCache prefetch (BootCacheControl, arm64e and 26's x86_64 alike, segfaults on 27;
# virtio disks also report Solid State, where BootCache does not prefetch), a lower a2x hot threshold
# (ARM2X86_SLOTS_HOT: no measurable change), cache.no-flush on the host (no measurable change).
