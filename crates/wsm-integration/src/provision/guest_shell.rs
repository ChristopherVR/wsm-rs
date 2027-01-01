//! Lines typed into macOS Recovery's Terminal.
//!
//! Every command is wrapped so that it paints its result (see [`super::screen::Verdict`]):
//! the whole Terminal turns green (exit 0), blue (exit 3, "not available here") or red (any
//! other exit, with the last lines of the step log printed on it). A second line typed after
//! the command paints magenta when the command never ran because the shell could not parse
//! what arrived (lost keystrokes): the host then types it again, slower. The command itself is
//! checked against its checksum before it runs, because a garbled line can still be valid shell.
//!
//! With the setup stick attached, the command is a short call into `orchard-setup.sh`;
//! without it, a compact typed equivalent of the install steps (no secrets are ever typed).
//!
//! The wrapper's behaviour (paint colours, `WSM_RAN`-style parse check, log tail on failure)
//! follows WSM's `provisioner.cpp` (https://github.com/mxhm11cr/WSM, Copyright 2026 mxhm11cr
//! and WSM contributors, Apache-2.0); independent implementation.

use super::payload::{PAYLOAD_DIR, STEPS_FILE, STICK_LABEL};

/// Step log inside Recovery (its /tmp is a writable RAM disk).
pub const STEP_LOG: &str = "/tmp/orchard-step.log";

/// Colour helpers: `F <sgr>` fills the screen with a background colour, `G` green, `R` red.
const COLOUR_FNS: &str = "F(){ printf \"\\033[$1m\\033[2J\\033[3J\\033[H\";i=0;while [ $i -lt 60 ];do printf '%200s\\n' '';i=$((i+1));done;printf '\\033[0m';};G(){ F 42;};R(){ F 41;};";

/// Typed first, before every command: forget the previous parse marker, define the colour
/// helpers and clear the screen to neutral, so a stale green can never pass the next command.
/// The leading newline absorbs a keystroke lost while Terminal's window comes up.
pub fn reset_line() -> String {
    format!("\nunset ORAN; {COLOUR_FNS} printf '\\033[0m\\033[2J\\033[3J\\033[H'\n")
}

/// The full typed text for `command` (ends with a newline). A command that arrived changed
/// paints magenta and does not run; a Recovery without `cksum` runs it unchecked.
pub fn command_line(command: &str) -> String {
    let quoted = command.replace('\'', "'\\''");
    let crc = posix_cksum(command.as_bytes());
    format!(
        "{COLOUR_FNS} printf '\\033[0m\\033[2J\\033[H'; O='{quoted}'; K=$(printf %s \"$O\"|cksum 2>/dev/null); ORAN=1; \
if [ \"${{K:-{crc} }}\" = \"${{K#{crc} }}\" ]; then F 45; else ( eval \"$O\"\n) </dev/null >{STEP_LOG} 2>&1; c=$?; \
if [ $c = 0 ]; then G; elif [ $c = 3 ]; then F 44; else R; printf '\\033[H'; tail -n 20 {STEP_LOG}; fi; fi\n\
[ -n \"$ORAN\" ] || F 45\n"
    )
}

/// The checksum the `cksum` tool prints (POSIX CRC-32, which includes the length).
fn posix_cksum(data: &[u8]) -> u32 {
    let step = |crc: u32, byte: u8| {
        (0..8).fold(crc ^ (u32::from(byte) << 24), |c, _| {
            if c & 0x8000_0000 != 0 { (c << 1) ^ 0x04c1_1db7 } else { c << 1 }
        })
    };
    let mut crc = data.iter().fold(0, |c, b| step(c, *b));
    let mut len = data.len();
    while len > 0 {
        crc = step(crc, (len & 0xff) as u8);
        len >>= 8;
    }
    !crc
}

/// One install or setup step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    /// `true`: confirms Terminal has the keyboard.
    Probe,
    /// The setup stick is mounted.
    StickPresent,
    /// Erase the target disk (by size, in GiB) unless it already has Macintosh HD. `erase`: also
    /// then, when what is on it cannot be used and nobody has used it.
    PrepDisk { disk_gb: u32, erase: bool },
    /// Macintosh HD is mounted and writable.
    PickTarget,
    /// Copy and expand Apple's full installer from the attached package disk of `bytes` bytes
    /// (exit 3 when it is not attached).
    StageInstaller { bytes: u64 },
    /// `startosinstall --agreetolicense` (exit 3 when Recovery has no such tool).
    StartInstall,
    /// Open the installer window for the user (fallback).
    OpenInstaller,
    /// Account, Setup Assistant skip, automatic login, orchard-agent (stick only).
    OfflineSetup,
}

/// Prefix that sources the step script from the stick.
fn from_stick(call: &str) -> String {
    format!("S=$(ls /Volumes/*/{STEPS_FILE} 2>/dev/null | head -1) && . \"$S\" && {call}")
}

/// The command for `step`, using the stick when it is there. `None` when the step needs the
/// stick and it is missing.
pub fn step_command(step: Step, on_stick: bool) -> Option<String> {
    Some(match (step, on_stick) {
        (Step::Probe, _) => "true".into(),
        // macOS 26 Tahoe's Recovery sees the stick but does not mount it (`diskutil mount`
        // fails for FAT there), while the kernel's msdos file system still mounts it.
        (Step::StickPresent, _) => format!(
            "ls /Volumes/*/{STEPS_FILE}||{{ d=$(diskutil list external|grep {STICK_LABEL}|grep -o 'disk[0-9]*s[0-9]*'|head -1);\
[ -n \"$d\" ]&&mkdir -p /Volumes/{STICK_LABEL}&&mount -t msdos -o rdonly /dev/$d /Volumes/{STICK_LABEL};ls /Volumes/*/{STEPS_FILE};}}"
        ),
        (Step::PrepDisk { disk_gb, erase }, true) => {
            from_stick(&format!("orchard_prep_disk {disk_gb}{}", if erase { " erase" } else { "" }))
        }
        (Step::PrepDisk { disk_gb, erase }, false) => {
            let keep = if erase { "" } else { "[ -d '/Volumes/Macintosh HD' ]||" };
            let want = u64::from(disk_gb) * 1_073_741_824;
            let (lo, hi) = (want - want / 33, want + want / 33);
            format!(
                "T=;for d in $(diskutil list internal physical|grep '^/dev/disk'|cut -d' ' -f1);do \
b=$(diskutil info $d|sed -n 's/.*Disk Size:.*(\\([0-9]*\\) Bytes).*/\\1/p');\
[ \"${{b:-0}}\" -ge {lo} ]&&[ \"${{b:-0}}\" -le {hi} ]&&T=$d;done;[ -n \"$T\" ]&&\
{{ {keep}diskutil eraseDisk APFS 'Macintosh HD' GPT $T;}}"
            )
        }
        (Step::PickTarget, true) => from_stick("orchard_pick_target"),
        (Step::PickTarget, false) => "diskutil info '/Volumes/Macintosh HD'|grep -qE '(Volume Read-Only|Read-Only Volume): *No'".into(),
        (Step::StageInstaller { bytes }, true) => from_stick(&format!("orchard_stage_installer {bytes}")),
        // `N`: see orchard_clear_restricted in orchard-setup.sh.
        (Step::StageInstaller { bytes }, false) => format!(
            "V='/Volumes/Macintosh HD';N(){{ chflags norestricted \"$V\" \"$V/Applications\" \"$V/Library\" 2>/dev/null;true;}};S=;for d in $(diskutil list|grep '^/dev/disk'|cut -d' ' -f1);do \
b=$(diskutil info $d|sed -n 's/.*Disk Size:.*(\\([0-9]*\\) Bytes).*/\\1/p');\
[ \"${{b:-0}}\" -ge {bytes} ]&&[ \"${{b:-0}}\" -lt {end} ]&&S=$d;done;[ -n \"$S\" ]||exit 3;\
ls \"$V\"/Applications/Install\\ macOS*.app/Contents/SharedSupport/SharedSupport.dmg&&N&&exit 0;\
P=\"$V/OrchardInstallAssistant.pkg\";dd if=/dev/r${{S#/dev/}} bs=8m|head -c {bytes} >\"$P\";\
[ \"$(stat -f %z \"$P\")\" = {bytes} ]||exit 1;installer -pkg \"$P\" -target \"$V\";\
A=$(ls -d \"$V\"/Applications/Install\\ macOS*.app|tail -1);[ -x \"$A/Contents/Resources/startosinstall\" ]||exit 1;\
mkdir -p \"$A/Contents/SharedSupport\";ln -f \"$P\" \"$A/Contents/SharedSupport/SharedSupport.dmg\"&&rm -f \"$P\"&&N",
            end = bytes + 512
        ),
        (Step::StartInstall, true) => from_stick("orchard_start_install"),
        (Step::StartInstall, false) => "A=;for a in /Install\\ macOS*.app /Volumes/Macintosh\\ HD/Applications/Install\\ macOS*.app;do [ -x \"$a/Contents/Resources/startosinstall\" ]&&A=$a;done;\
[ -n \"$A\" ]||exit 3;\"$A/Contents/Resources/startosinstall\" --agreetolicense --volume '/Volumes/Macintosh HD'".into(),
        (Step::OpenInstaller, true) => from_stick("orchard_open_installer"),
        (Step::OfflineSetup, true) => from_stick(&format!("orchard_offline_setup \"${{S%/*}}/{PAYLOAD_DIR}\"")),
        (Step::OpenInstaller, false) | (Step::OfflineSetup, false) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Same rule as `wsm_hypervisor::keys::is_typable` (printable ASCII, newline, tab).
    fn typable(s: &str) -> bool {
        s.chars()
            .all(|c| c == '\n' || c == '\t' || (' '..='~').contains(&c))
    }

    #[test]
    fn lines_are_typable_ascii() {
        assert!(typable(&reset_line()));
        for step in [
            Step::Probe,
            Step::StickPresent,
            Step::PrepDisk { disk_gb: 80, erase: false },
            Step::PrepDisk { disk_gb: 80, erase: true },
            Step::PickTarget,
            Step::StageInstaller { bytes: 15_667_278_673 },
            Step::StartInstall,
            Step::OpenInstaller,
            Step::OfflineSetup,
        ] {
            for stick in [true, false] {
                if let Some(cmd) = step_command(step, stick) {
                    let line = command_line(&cmd);
                    assert!(typable(&line), "{step:?} {stick}: {line}");
                    assert!(line.ends_with('\n'));
                }
            }
        }
    }

    #[test]
    fn wrapper_paints_each_outcome_and_checks_the_parse() {
        let l = command_line("true");
        assert!(l.contains("O='true'; "));
        assert!(l.contains("( eval \"$O\"\n)"));
        assert!(l.contains("then G;"));
        assert!(l.contains("[ $c = 3 ]; then F 44"));
        assert!(l.contains("else R; printf '\\033[H'; tail -n 20 /tmp/orchard-step.log"));
        assert!(l.ends_with("[ -n \"$ORAN\" ] || F 45\n"));
        // The reset clears the marker so a previous command's run cannot hide a garbled line.
        assert!(reset_line().contains("unset ORAN;"));
        assert!(reset_line().starts_with('\n'));
    }

    #[test]
    fn checksum_matches_the_cksum_tool() {
        assert_eq!(posix_cksum(b"123456789"), 930_766_865);
        assert_eq!(posix_cksum(b""), 4_294_967_295);
    }

    /// Runs what is typed in a real shell: a changed command must not run at all.
    #[cfg(unix)]
    #[test]
    fn a_garbled_but_valid_command_does_not_run() {
        let run = |typed: &str| {
            let typed = typed.replace(STEP_LOG, "/dev/null");
            let out = std::process::Command::new("bash").arg("-c").arg(typed).output().unwrap();
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            ["42", "41", "44", "45"].into_iter().find(|c| text.contains(&format!("\x1b[{c}m")))
        };
        assert_eq!(run(&command_line("S='a b'; [ \"$S\" = 'a b' ]")), Some("42"));
        assert_eq!(run(&command_line("exit 3")), Some("44"));
        assert_eq!(run(&command_line("false")), Some("41"));
        let file = std::env::temp_dir().join(format!("orchard-garbled-{}", std::process::id()));
        let line = command_line(&format!("S=1; touch {}", file.display()));
        assert_eq!(run(&line.replace("S=1", "S+1")), Some("45"));
        assert!(!file.exists());
    }

    #[test]
    fn stick_check_mounts_a_stick_recovery_left_unmounted() {
        let c = step_command(Step::StickPresent, false).unwrap();
        assert!(c.starts_with("ls /Volumes/*/orchard-setup.sh||{ "), "{c}");
        assert!(c.contains("diskutil list external|grep ORCHARD|grep -o 'disk[0-9]*s[0-9]*'"));
        assert!(c.contains("mount -t msdos -o rdonly /dev/$d /Volumes/ORCHARD;"));
        assert!(c.ends_with(";ls /Volumes/*/orchard-setup.sh;}"));
    }

    #[test]
    fn stick_lines_stay_short() {
        for step in [
            Step::PrepDisk { disk_gb: 80, erase: true },
            Step::PickTarget,
            Step::StartInstall,
            Step::OfflineSetup,
        ] {
            let cmd = step_command(step, true).unwrap();
            assert!(cmd.len() < 140, "{step:?}: {} chars", cmd.len());
            assert!(cmd.starts_with("S=$(ls /Volumes/*/orchard-setup.sh"));
        }
        assert!(
            step_command(Step::OfflineSetup, true)
                .unwrap()
                .ends_with("orchard_offline_setup \"${S%/*}/setup\"")
        );
    }

    #[test]
    fn typed_installer_copy_leaves_no_restricted_folders() {
        let c = step_command(Step::StageInstaller { bytes: 9 }, false).unwrap();
        assert!(c.contains("N(){ chflags norestricted \"$V\" \"$V/Applications\" \"$V/Library\" 2>/dev/null;true;};"), "{c}");
        assert!(c.contains("SharedSupport.dmg&&N&&exit 0;"), "{c}");
        // A failed `ln` still fails the step.
        assert!(c.ends_with("&&rm -f \"$P\"&&N"), "{c}");
    }

    #[test]
    fn typed_fallbacks_cover_the_install_but_never_the_secrets() {
        assert!(step_command(Step::OfflineSetup, false).is_none());
        assert!(step_command(Step::OpenInstaller, false).is_none());
        let prep = step_command(Step::PrepDisk { disk_gb: 80, erase: false }, false).unwrap();
        // 80 GiB +- 3 %.
        let want = 80u64 * 1_073_741_824;
        let (lo, hi) = (want - want / 33, want + want / 33);
        assert!(
            prep.contains(&format!("-ge {lo} ]")) && prep.contains(&format!("-le {hi} ]")),
            "{prep}"
        );
        assert!(prep.contains("[ -d '/Volumes/Macintosh HD' ]||diskutil eraseDisk APFS 'Macintosh HD' GPT $T"));
        let erase = |on_stick| step_command(Step::PrepDisk { disk_gb: 80, erase: true }, on_stick).unwrap();
        assert!(erase(false).contains("&&{ diskutil eraseDisk APFS 'Macintosh HD' GPT $T"), "{}", erase(false));
        assert!(erase(true).ends_with("orchard_prep_disk 80 erase"));
        let start = step_command(Step::StartInstall, false).unwrap();
        assert!(start.contains("--agreetolicense") && start.contains("exit 3"));
    }
}
